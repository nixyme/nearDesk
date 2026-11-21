//! Pace buffered video transports by decoder progress, including after initialization.
//! Granting new sends while pictures remain queued can overflow the live age limit,
//! discard predictive references and repeatedly restart capture and capacity sampling.

use super::{video_queue::VideoQueue, Data};
use hbb_common::{log, rendezvous_proto::ConnType, tokio::sync::mpsc};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Weak,
    },
};

// These transports complete writes when bytes are buffered, before the peer consumes
// them. Negotiate receipts so their internal queues cannot bypass video backpressure.
pub(super) fn required(kcp: bool, webrtc: bool, nearlink: bool, kind: ConnType) -> bool {
    (kcp || webrtc || nearlink) && matches!(kind, ConnType::DEFAULT_CONN | ConnType::VIEW_CAMERA)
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
        // Refresh and close also call this after discarding queued pictures. Wake the
        // receipt loop even if startup already finished: no further dequeue may occur.
        self.finished.store(true, Ordering::Release);
        if self.sender.send(Data::VideoQueueReady).is_err() {
            log::debug!("video queue released after the session closed");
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

struct Receipt {
    startup: Arc<DecoderStartup>,
    queue: Weak<VideoQueue>,
}

#[derive(Default)]
pub(crate) struct Pending {
    items: VecDeque<Receipt>,
}

impl Pending {
    pub fn push(&mut self, startup: &Arc<DecoderStartup>, queue: &Arc<VideoQueue>) -> bool {
        // Receipt-aware hosts send at most two frames. Bound metadata even if a peer
        // ignores the negotiated pacing request while the decoder is initializing.
        if self.items.len() >= 32 {
            return false;
        }
        self.items.push_back(Receipt {
            startup: startup.clone(),
            queue: Arc::downgrade(queue),
        });
        true
    }

    pub fn take_ready(&mut self) -> bool {
        if !self.items.front().is_some_and(|receipt| {
            receipt.startup.finished.load(Ordering::Acquire)
                    // Dequeue grants overlap with the current decode; arrivals alone do not.
                    // A removed display must not hold the global receipt order indefinitely.
                    && receipt.queue.upgrade().map_or(true, |queue| queue.len() == 0)
        }) {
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
        for (kcp, webrtc, nearlink) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            for kind in [ConnType::DEFAULT_CONN, ConnType::VIEW_CAMERA] {
                assert!(required(kcp, webrtc, nearlink, kind));
            }
            for kind in [
                ConnType::FILE_TRANSFER,
                ConnType::PORT_FORWARD,
                ConnType::RDP,
                ConnType::TERMINAL,
            ] {
                assert!(!required(kcp, webrtc, nearlink, kind));
            }
        }
        for kind in [ConnType::DEFAULT_CONN, ConnType::VIEW_CAMERA] {
            assert!(!required(false, false, false, kind));
        }
    }

    #[test]
    fn initialization_keeps_receipts_pending_until_the_attempt_finishes() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let startup = DecoderStartup::new(tx);
        let mut pending = Pending::default();
        let queue = Arc::new(VideoQueue::default());
        let attempt = startup.attempt().unwrap();
        assert!(pending.push(&startup, &queue));
        assert!(pending.push(&startup, &queue));
        assert!(!pending.take_ready());
        assert!(rx.try_recv().is_err());
        drop(attempt);
        assert!(matches!(rx.try_recv(), Ok(Data::VideoQueueReady)));
        assert!(pending.take_ready());
        assert!(pending.take_ready());
        assert!(!pending.take_ready());
        assert!(startup.attempt().is_none());
        startup.finish();
        assert!(matches!(rx.try_recv(), Ok(Data::VideoQueueReady)));
    }

    #[test]
    fn failed_initial_decode_releases_receipts_for_keyframe_recovery() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let startup = DecoderStartup::new(tx);
        let mut pending = Pending::default();
        let queue = Arc::new(VideoQueue::default());
        assert!(pending.push(&startup, &queue));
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
        let queue = Arc::new(VideoQueue::default());
        assert!(pending.push(&first, &queue));
        assert!(pending.push(&next, &queue));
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
        let queue = Arc::new(VideoQueue::default());
        assert!(pending.push(&startup, &queue));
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
        let queue = Arc::new(VideoQueue::default());
        let mut accepted = 0;
        for _ in 0..1000 {
            accepted += usize::from(pending.push(&startup, &queue));
        }
        assert_eq!(accepted, 32);
        startup.finish();
        for _ in 0..accepted {
            assert!(pending.take_ready());
        }
        assert!(!pending.take_ready());
    }

    fn frame(pts: i64, key: bool) -> base::message_proto::VideoFrame {
        use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames, VideoFrame};
        let mut vf = VideoFrame::new();
        vf.set_vp9s(EncodedVideoFrames {
            frames: vec![EncodedVideoFrame {
                pts,
                key,
                data: vec![1; 16].into(),
                ..Default::default()
            }],
            ..Default::default()
        });
        vf
    }

    #[test]
    fn slow_decoder_keeps_receipts_pending_after_startup() {
        let (tx, _) = mpsc::unbounded_channel();
        let startup = DecoderStartup::new(tx);
        startup.finish();
        let queue = Arc::new(VideoQueue::default());
        let mut pending = Pending::default();
        for batch in 0..100 {
            for offset in 0..2 {
                let pts = batch * 2 + offset;
                assert!(!queue.push_frame(frame(pts, pts == 0)));
                assert!(pending.push(&startup, &queue));
                assert!(
                    !pending.take_ready(),
                    "queued pictures must not grant another send"
                );
            }
            assert_eq!(queue.len(), 2);
            assert!(matches!(
                queue.recv().unwrap(),
                super::super::MediaData::VideoFrame(_)
            ));
            assert_eq!(queue.len(), 0);
            assert!(pending.take_ready());
            assert!(pending.take_ready());
            assert!(!pending.take_ready());
            assert!(!queue.refresh_due());
        }
    }

    #[test]
    fn decoder_reset_does_not_reopen_credit_while_pictures_are_queued() {
        let (tx, _) = mpsc::unbounded_channel();
        let startup = DecoderStartup::new(tx);
        startup.finish();
        let queue = Arc::new(VideoQueue::default());
        let mut pending = Pending::default();
        queue.send(super::super::MediaData::Reset).unwrap();
        queue.push_frame(frame(0, true));
        assert!(pending.push(&startup, &queue));
        assert!(matches!(
            queue.recv().unwrap(),
            super::super::MediaData::Reset
        ));
        assert!(!pending.take_ready());
        queue.recv().unwrap();
        assert!(pending.take_ready());
    }

    #[test]
    fn discarded_references_release_credit_for_replacement_keyframe() {
        let (tx, _) = mpsc::unbounded_channel();
        let startup = DecoderStartup::new(tx);
        startup.finish();
        let queue = Arc::new(VideoQueue::default());
        let mut pending = Pending::default();
        queue.push_frame(frame(0, true));
        assert!(pending.push(&startup, &queue));
        assert!(!pending.take_ready());
        queue.discard();
        assert!(pending.take_ready());
        assert!(!queue.push_frame(frame(1, false)));
        assert!(pending.push(&startup, &queue));
        assert!(pending.take_ready());
        assert!(!queue.push_frame(frame(2, true)));
        assert!(pending.push(&startup, &queue));
        assert!(!pending.take_ready());
        queue.recv().unwrap();
        assert!(pending.take_ready());
    }

    #[test]
    fn receipts_wait_for_their_own_display_and_preserve_wire_order() {
        let (tx, _) = mpsc::unbounded_channel();
        let startup = DecoderStartup::new(tx);
        startup.finish();
        let first = Arc::new(VideoQueue::default());
        let next = Arc::new(VideoQueue::default());
        let mut pending = Pending::default();
        first.push_frame(frame(0, true));
        assert!(pending.push(&startup, &first));
        assert!(pending.push(&startup, &next));
        assert!(!pending.take_ready());
        first.recv().unwrap();
        assert!(pending.take_ready());
        assert!(pending.take_ready());
        assert!(!pending.take_ready());
    }

    #[test]
    fn a_removed_queue_does_not_hold_other_displays_receipts() {
        let (tx, _) = mpsc::unbounded_channel();
        let startup = DecoderStartup::new(tx);
        startup.finish();
        let queue = Arc::new(VideoQueue::default());
        let mut pending = Pending::default();
        queue.push_frame(frame(0, true));
        assert!(pending.push(&startup, &queue));
        assert!(!pending.take_ready());
        drop(queue);
        assert!(pending.take_ready());
        assert!(!pending.take_ready());
    }

    #[test]
    fn discarded_or_closed_queue_wakes_receipts_after_initialization() {
        for close in [false, true] {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let startup = DecoderStartup::new(tx);
            startup.finish();
            assert!(matches!(rx.try_recv(), Ok(Data::VideoQueueReady)));
            let queue = Arc::new(VideoQueue::default());
            let mut pending = Pending::default();
            queue.push_frame(frame(0, true));
            assert!(pending.push(&startup, &queue));
            assert!(!pending.take_ready());
            if close {
                queue.close();
            } else {
                queue.discard();
            }
            startup.finish();
            assert!(matches!(rx.try_recv(), Ok(Data::VideoQueueReady)));
            assert!(pending.take_ready());
            assert!(!pending.take_ready());
        }
    }
}
