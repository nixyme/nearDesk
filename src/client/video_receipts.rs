//! Keep native receiver pacing closed until the first decode attempt has finished.
//! Decoder initialization can exceed the live queue's age limit. Acknowledging arrivals
//! during that interval needlessly fills the queue, drops references and requests a keyframe.

use super::Data;
use hbb_common::{log, rendezvous_proto::ConnType, tokio::sync::mpsc};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

// Both transports complete writes when bytes are buffered, before the peer consumes
// them. Negotiate receipts so their internal queues cannot bypass video backpressure.
pub(super) fn required(kcp: bool, webrtc: bool, kind: ConnType) -> bool {
    (kcp || webrtc) && matches!(kind, ConnType::DEFAULT_CONN | ConnType::VIEW_CAMERA)
}

pub(crate) struct DecoderStartup {
    finished: AtomicBool,
    sender: mpsc::UnboundedSender<Data>,
}

impl DecoderStartup {
    pub fn new(sender: mpsc::UnboundedSender<Data>) -> Arc<Self> {
        Arc::new(Self {
            finished: AtomicBool::new(false),
            sender,
        })
    }

    pub fn attempt(&self) -> Option<Attempt<'_>> {
        (!self.finished.load(Ordering::Acquire)).then(|| Attempt(self))
    }

    pub fn finish(&self) {
        if !self.finished.swap(true, Ordering::AcqRel) {
            if self.sender.send(Data::VideoQueueReady).is_err() {
                log::debug!("video startup finished after the session closed");
            }
        }
    }
}

// Finishing an attempt includes decoder errors and fallback requests. Holding receipts
// until successful output would deadlock a decoder that needs a replacement keyframe.
pub(crate) struct Attempt<'a>(&'a DecoderStartup);
impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        self.0.finish();
    }
}

#[derive(Default)]
pub(crate) struct Pending {
    items: VecDeque<Arc<DecoderStartup>>,
}

impl Pending {
    pub fn push(&mut self, startup: &Arc<DecoderStartup>) -> bool {
        // Receipt-aware hosts send at most two frames. Bound metadata even if a peer
        // ignores the negotiated pacing request while the decoder is initializing.
        if self.items.len() >= 32 {
            return false;
        }
        self.items.push_back(startup.clone());
        true
    }

    pub fn take_ready(&mut self) -> bool {
        if !self
            .items
            .front()
            .is_some_and(|s| s.finished.load(Ordering::Acquire))
        {
            return false;
        }
        self.items.pop_front();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffered_video_transports_require_receipts_without_changing_other_sessions() {
        for (kcp, webrtc) in [(true, false), (false, true)] {
            for kind in [ConnType::DEFAULT_CONN, ConnType::VIEW_CAMERA] {
                assert!(required(kcp, webrtc, kind));
            }
            for kind in [ConnType::FILE_TRANSFER, ConnType::PORT_FORWARD, ConnType::RDP, ConnType::TERMINAL] {
                assert!(!required(kcp, webrtc, kind));
            }
        }
        for kind in [ConnType::DEFAULT_CONN, ConnType::VIEW_CAMERA] {
            assert!(!required(false, false, kind));
        }
    }

    #[test]
    fn initialization_keeps_receipts_pending_until_the_attempt_finishes() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let startup = DecoderStartup::new(tx);
        let mut pending = Pending::default();
        let attempt = startup.attempt().unwrap();
        assert!(pending.push(&startup));
        assert!(pending.push(&startup));
        assert!(!pending.take_ready());
        assert!(rx.try_recv().is_err());
        drop(attempt);
        assert!(matches!(rx.try_recv(), Ok(Data::VideoQueueReady)));
        assert!(pending.take_ready());
        assert!(pending.take_ready());
        assert!(!pending.take_ready());
        assert!(startup.attempt().is_none());
        startup.finish();
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn failed_initial_decode_releases_receipts_for_keyframe_recovery() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let startup = DecoderStartup::new(tx);
        let mut pending = Pending::default();
        assert!(pending.push(&startup));
        let fail_decode = || -> Result<(), ()> {
            let _attempt = startup.attempt();
            Err(())
        };
        assert!(fail_decode().is_err());
        assert!(matches!(rx.try_recv(), Ok(Data::VideoQueueReady)));
        assert!(pending.take_ready());
        assert!(!pending.take_ready());
    }

    #[test]
    fn another_display_cannot_acknowledge_an_earlier_unready_frame() {
        let (tx, _) = mpsc::unbounded_channel();
        let first = DecoderStartup::new(tx.clone());
        let next = DecoderStartup::new(tx);
        let mut pending = Pending::default();
        assert!(pending.push(&first));
        assert!(pending.push(&next));
        next.finish();
        assert!(!pending.take_ready());
        first.finish();
        assert!(pending.take_ready());
        assert!(pending.take_ready());
        assert!(!pending.take_ready());
    }

    #[test]
    fn cancelled_display_releases_its_receipts_without_granting_future_credit() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let startup = DecoderStartup::new(tx);
        let mut pending = Pending::default();
        assert!(pending.push(&startup));
        startup.finish(); // VideoThread::drop uses this when its queue is closed.
        assert!(matches!(rx.try_recv(), Ok(Data::VideoQueueReady)));
        assert!(pending.take_ready());
        assert!(!pending.take_ready());
    }

    #[test]
    fn a_peer_ignoring_receipt_pacing_cannot_grow_pending_metadata_forever() {
        let (tx, _) = mpsc::unbounded_channel();
        let startup = DecoderStartup::new(tx);
        let mut pending = Pending::default();
        let mut accepted = 0;
        for _ in 0..1000 {
            accepted += usize::from(pending.push(&startup));
        }
        assert_eq!(accepted, 32);
        startup.finish();
        for _ in 0..accepted {
            assert!(pending.take_ready());
        }
        assert!(!pending.take_ready());
    }
}
