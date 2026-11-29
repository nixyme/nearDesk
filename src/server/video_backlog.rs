//! A byte budget for one connection's outbound video queue.
//!
//! ## The defect this exists for
//!
//! `tx_video` is an `mpsc::unbounded_channel`, so nothing bounds what one unresponsive connection
//! can accumulate. The capture loop waits for every subscriber to fetch its frame, but only for up
//! to three seconds (`video_service`), after which it proceeds and queues the frame anyway. A
//! connection whose socket is open but whose peer has stopped consuming therefore grows its queue by
//! one full-quality frame per wait, forever. With `quality_first` an I-frame at 4K can be megabytes,
//! so this is an unbounded-memory path, not just a latency one.
//!
//! ## Why the budget is measured in bytes and not frames
//!
//! Frame sizes in this product span three orders of magnitude: an I-frame is 150-500 KB while a
//! static-screen P-frame is 0.5-2 KB (`参考/技术方向-帧策略与画质杠杆.md`). A count cap that is
//! generous for one frame is meaningless for the other, so the cap counts bytes.
//!
//! ## Why dropping a frame here is only half the job
//!
//! Every encoded frame after the first is a predictor of the frames before it, and a normal session
//! runs with `kf_mode = DISABLED` -- there are no periodic keyframes to heal from. So a frame
//! dropped *here* is invisible to the client (the transport is ordered and reliable: it cannot
//! detect a gap) and the client has no way to ask for what it missed. Left alone, that is not
//! "degraded video", it is **permanently corrupted video that no counter reports**.
//!
//! Which is why dropping and recovering are one mechanism here, exactly as they are on the client:
//! `video_queue.rs` sets `awaiting_key` when it discards and asks for a refresh, for the same
//! reason. On the host side the recovery is the existing `OPTION_REFRESH` path. It is *not* free --
//! that path restarts the video service, which is shared by every subscriber -- so it is
//! rate-limited here to at most one per [`REFRESH_MIN_INTERVAL`], which is deliberately gentler than
//! the client's own `REFRESH_RETRY` of one second.
//!
//! ## The invariant
//!
//! **A frame this budget drops is always followed by a refresh request.** Not "usually", not "when
//! the link recovers": always, within one interval. The alternative is a client showing torn pixels
//! indefinitely with every health counter green, which is the one failure mode this project's
//! discipline forbids most explicitly (`需求/需求04-体验验收标准.md` 红线).

use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

// `hbb_common::tokio`, not the `tokio` crate: this workspace reaches tokio through `hbb_common`, and
// whose `Instant` is in play matters -- tokio's is a distinct type from `std::time::Instant`, so
// mixing the two fails to compile rather than silently comparing different clocks.
use hbb_common::tokio::sync::Notify;
use hbb_common::tokio::time::Instant;

/// The cap, in bytes of encoded video held for one connection.
///
/// 16 MiB matches the bound the client already applies to its own decode queue
/// (`client/video_queue.rs`: `MAX_PENDING_BYTES`), so the two ends of one connection give up at the
/// same depth instead of one of them absorbing what the other refuses. At a typical office bitrate
/// this is tens of seconds of video; the point is that it is finite.
pub const DEFAULT_MAX_PENDING_BYTES: usize = 16 * 1024 * 1024;

const MAX_QUEUED_VIDEO_AGE: Duration = Duration::from_millis(100);
const MAX_SMALL_BACKLOG_AGE: Duration = Duration::from_millis(250);
const SMALL_BACKLOG_BYTES: usize = 32 * 1024;
const SMALL_BACKLOG_PICTURES: usize = 4;

/// Minimum spacing between host-initiated refresh requests.
///
/// Deliberately much larger than the client's `REFRESH_RETRY` (1 s). A refresh restarts the shared
/// video service, so the failure mode to avoid is not "recovered too slowly" but "a congested link
/// triggers a restart, whose I-frame spike makes the congestion worse, which triggers another
/// restart". Ten seconds is the same spacing the client's `fps_control` falls back to after its
/// first twenty refreshes -- i.e. the value this project already decided was the safe cadence.
pub const REFRESH_MIN_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Default)]
struct ReferenceRecovery {
    lost_at: Option<Instant>,
    recovered_displays: HashSet<i32>,
    refresh_pending: bool,
}

/// The shared byte budget for one connection's video queue.
///
/// One instance is shared by the producer (`ConnInner`, which is called from the video service
/// thread) and the consumer (the connection's own loop). Admission stays lock-free
/// until overflow; only recovery synchronizes the loss boundary and repaired displays.
pub struct VideoBacklog {
    max_bytes: usize,
    pending_bytes: AtomicUsize,
    /// Set when video was dropped or expired; cleared by the consumer when it handles recovery.
    recovery_pending: AtomicBool,
    reference_lost: AtomicBool,
    recording: AtomicBool,
    reference: Mutex<ReferenceRecovery>,
    flushed_frames: AtomicU64,
    /// Wakes the consumer when a frame is refused. Without this the producer's refusal would be
    /// silent -- it sends nothing, so nothing would wake the consumer's `select!` to notice.
    notifier: Notify,
    dropped_frames: AtomicU64,
    dropped_bytes: AtomicU64,
    overflow_episodes: AtomicU64,
    age_recoveries: AtomicU64,
    refreshes: AtomicU64,
    last_refresh: Mutex<Option<Instant>>,
}

impl Default for VideoBacklog {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_PENDING_BYTES,
            pending_bytes: AtomicUsize::new(0),
            recovery_pending: AtomicBool::new(false),
            reference_lost: AtomicBool::new(false),
            recording: AtomicBool::new(false),
            reference: Mutex::new(ReferenceRecovery::default()),
            flushed_frames: AtomicU64::new(0),
            notifier: Notify::new(),
            dropped_frames: AtomicU64::new(0),
            dropped_bytes: AtomicU64::new(0),
            overflow_episodes: AtomicU64::new(0),
            age_recoveries: AtomicU64::new(0),
            refreshes: AtomicU64::new(0),
            last_refresh: Mutex::new(None),
        }
    }
}

impl VideoBacklog {
    pub fn new(max_bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            max_bytes,
            ..Self::default()
        })
    }

    /// Producer side: may this message be enqueued?
    ///
    /// `false` means the caller must **not** send it, and the budget has already recorded the drop
    /// and armed the refresh flag. Overflow briefly locks recovery metadata; it
    /// never waits for network I/O or queue space.
    ///
    /// A zero-byte message (`SwitchDisplay`, which shares this channel to preserve ordering against
    /// video) is always admitted: accounting it against a video budget would let a full video queue
    /// drop a control message, and control traffic must not be lost to backpressure from video.
    pub fn reserve(&self, bytes: usize) -> bool {
        if bytes == 0 {
            return true;
        }
        let mut current = self.pending_bytes.load(Ordering::Acquire);
        loop {
            if current + bytes > self.max_bytes {
                self.dropped_frames.fetch_add(1, Ordering::Relaxed);
                self.dropped_bytes
                    .fetch_add(bytes as u64, Ordering::Relaxed);
                self.overflow_episodes.fetch_add(1, Ordering::Relaxed);
                {
                    let mut reference = self.reference.lock().unwrap();
                    reference.lost_at = Some(Instant::now());
                    reference.recovered_displays.clear();
                    reference.refresh_pending = true;
                }
                self.reference_lost.store(true, Ordering::Release);
                self.recovery_pending.store(true, Ordering::Release);
                // `notify_one` stores a permit when nobody is waiting, so a refusal that happens
                // while the consumer is busy is still observed on its next pass.
                self.notifier.notify_one();
                return false;
            }
            match self.pending_bytes.compare_exchange_weak(
                current,
                current + bytes,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
    }

    /// Consumer side: a message left the queue (delivered or discarded).
    pub fn release(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        // Saturating rather than wrapping: a byte count that goes negative is a accounting bug, and
        // silently wrapping it to ~2^64 would turn it into a budget that never fires again.
        let mut current = self.pending_bytes.load(Ordering::Acquire);
        loop {
            let next = current.saturating_sub(bytes);
            match self.pending_bytes.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(observed) => current = observed,
            }
        }
    }

    /// Consumer side: true once per queued-video recovery event.
    ///
    /// Swap rather than load, so two passes cannot both act on one episode and request two
    /// refreshes for a single backlog.
    pub fn take_recovery(&self) -> bool {
        self.recovery_pending.swap(false, Ordering::AcqRel)
    }

    pub fn set_recording(&self, recording: bool) {
        self.recording.store(recording, Ordering::Release);
    }

    /// Catch up only if another ordered picture of this display is actually waiting.
    /// A late receipt can leave a single picture queued after motion stops. Dropping
    /// that last picture would force a new keyframe to show exactly the same desktop.
    pub(super) fn expire_stale_video(
        &self,
        queued_at: Instant,
        now: Instant,
        msg: &Arc<base::message_proto::Message>,
        next: &mut Option<crate::latest_desktop::VideoItem>,
        queue: &mut hbb_common::tokio::sync::mpsc::UnboundedReceiver<crate::latest_desktop::VideoItem>,
    ) -> bool {
        use base::message_proto::message;
        let age = now.saturating_duration_since(queued_at);
        if self.recording.load(Ordering::Acquire) || age < MAX_QUEUED_VIDEO_AGE {
            return false;
        }
        let Some(message::Union::VideoFrame(vf)) = msg.union.as_ref() else {
            return false;
        };
        if vf.latest_desktop || crate::desktop_blocks::is_frame(vf) {
            return false;
        }

        let last_refresh = self.last_refresh.lock().unwrap();
        if last_refresh.is_some_and(|last| {
            now.saturating_duration_since(last) < REFRESH_MIN_INTERVAL
        }) {
            return false;
        }
        // Peek without waiting for capture. Keep the next item for normal delivery,
        // including display switches and frames for another display or codec.
        if next.is_none() {
            *next = queue.try_recv().ok();
        }
        let Some(crate::latest_desktop::VideoItem::Ordered(_, successor)) = next.as_ref() else {
            return false;
        };
        if !matches!(&successor.union, Some(message::Union::VideoFrame(later))
            if !later.latest_desktop && later.display == vf.display
                && crate::latest_desktop::same_picture_codec(vf, later))
        {
            return false;
        }
        // A late viewer receipt can leave a few intact, small pictures waiting.
        // Sending them preserves the prediction chain without restarting the encoder.
        // The current picture and the saved successor are outside the receiver.
        if age < MAX_SMALL_BACKLOG_AGE
            && self.pending_bytes() <= SMALL_BACKLOG_BYTES
            && queue.len() <= SMALL_BACKLOG_PICTURES - 2
        {
            return false;
        }
        let mut reference = self.reference.lock().unwrap();
        if reference.refresh_pending {
            return false;
        }
        reference.lost_at = Some(now);
        reference.recovered_displays.clear();
        reference.refresh_pending = true;
        self.reference_lost.store(true, Ordering::Release);
        self.recovery_pending.store(true, Ordering::Release);
        self.age_recoveries.fetch_add(1, Ordering::Relaxed);
        drop(reference);
        drop(last_refresh);
        self.notifier.notify_one();
        true
    }

    /// Queue depth does not repair a missing prediction reference. Each display
    /// must restart from a keyframe queued after the latest producer-side loss.
    pub fn should_discard_video(
        &self,
        queued_at: Instant,
        msg: &mut Arc<base::message_proto::Message>,
    ) -> bool {
        use base::message_proto::{message, video_frame};
        if !self.reference_lost.load(Ordering::Acquire) {
            return false;
        }
        let Some(message::Union::VideoFrame(vf)) = msg.union.as_ref() else {
            return false;
        };
        if crate::desktop_blocks::is_frame(vf) { return false; }
        let mut reference = self.reference.lock().unwrap();
        let fresh = reference.lost_at.is_some_and(|lost| queued_at > lost);
        if fresh && reference.recovered_displays.contains(&vf.display) {
            return false;
        }
        let first_key = if fresh {
            match vf.union.as_ref() {
                Some(
                    video_frame::Union::Vp8s(f)
                    | video_frame::Union::Vp9s(f)
                    | video_frame::Union::Av1s(f)
                    | video_frame::Union::H264s(f)
                    | video_frame::Union::H265s(f),
                ) => f.frames.iter().position(|p| p.key),
                Some(video_frame::Union::Rgb(_) | video_frame::Union::Yuv(_)) => Some(0),
                _ => None,
            }
        } else {
            None
        };
        if let Some(first_key) = first_key {
            reference.recovered_displays.insert(vf.display);
            if first_key > 0 {
                if let Some(message::Union::VideoFrame(vf)) = Arc::make_mut(msg).union.as_mut() {
                    match vf.union.as_mut() {
                        Some(
                            video_frame::Union::Vp8s(f)
                            | video_frame::Union::Vp9s(f)
                            | video_frame::Union::Av1s(f)
                            | video_frame::Union::H264s(f)
                            | video_frame::Union::H265s(f),
                        ) => {
                            f.frames.drain(..first_key);
                        }
                        _ => {}
                    }
                }
            }
            false
        } else {
            self.flushed_frames.fetch_add(1, Ordering::Relaxed);
            true
        }
    }

    pub fn refresh_pending(&self) -> bool {
        self.reference_lost.load(Ordering::Acquire)
            && self.reference.lock().unwrap().refresh_pending
    }

    pub fn pending_bytes(&self) -> usize {
        self.pending_bytes.load(Ordering::Acquire)
    }

    pub fn recovery_pending(&self) -> bool {
        self.recovery_pending.load(Ordering::Acquire)
    }

    /// A future that completes when the producer refuses or expires video. Used by `select!`.
    pub async fn notified(&self) {
        self.notifier.notified().await
    }

    /// Consumer side: claim the right to send one refresh request, if the spacing allows it.
    ///
    /// Returns `false` when a refresh was requested too recently, in which case the caller must not
    /// send one. The frame drop has already happened and is not undone by this: the picture is
    /// held at its last valid frame until a keyframe arrives. The timer retries
    /// while refresh_pending is set, even if no further overflows occur.
    pub fn claim_refresh(&self, now: Instant) -> bool {
        let mut last = self.last_refresh.lock().unwrap();
        if let Some(prev) = *last {
            if now.duration_since(prev) < REFRESH_MIN_INTERVAL {
                return false;
            }
        }
        *last = Some(now);
        self.reference.lock().unwrap().refresh_pending = false;
        self.refreshes.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// One line of counters for the log, emitted when queue recovery is handled.
    ///
    /// The dropped-frame count is the number that must never be silently non-zero: it is the only
    /// evidence that the picture was allowed to be wrong.
    pub fn summary(&self) -> String {
        format!(
            "video backlog: pending={}B/{}B dropped_frames={} dropped_bytes={} flushed_frames={} overflows={} age_recoveries={} refreshes={}",
            self.pending_bytes(),
            self.max_bytes,
            self.dropped_frames.load(Ordering::Relaxed),
            self.dropped_bytes.load(Ordering::Relaxed),
            self.flushed_frames.load(Ordering::Relaxed),
            self.overflow_episodes.load(Ordering::Relaxed),
            self.age_recoveries.load(Ordering::Relaxed),
            self.refreshes.load(Ordering::Relaxed),
        )
    }
}

/// Bytes of encoded video carried by a protocol message, or 0 for anything that is not one.
///
/// Read off the already-allocated `data` buffers rather than by serializing: this runs in the
/// capture path for every subscriber on every frame, and `compute_size` there would add real work to
/// the hot path to produce a number that a few additions give exactly.
pub fn encoded_video_bytes(msg: &base::message_proto::Message) -> usize {
    let Some(base::message_proto::message::Union::VideoFrame(vf)) = msg.union.as_ref() else {
        return 0;
    };
    let Some(union) = vf.union.as_ref() else {
        return 0;
    };
    use base::message_proto::video_frame::Union;
    let frames = match union {
        Union::Vp9s(f) | Union::H264s(f) | Union::H265s(f) | Union::Vp8s(f) | Union::Av1s(f) => {
            &f.frames
        }
        // RGB/YUV carry raw pixels, which are not encoded frames and are bounded by the resolution
        // rather than by the encoder. They are not counted, and that is a stated limit: a
        // resolution-sized raw frame is still bounded, so the budget stays a budget.
        Union::Rgb(_) | Union::Yuv(_) => return 0,
        // Non-exhaustive generated enum: an unlisted future codec would go unaccounted. The budget
        // degrades to counting nothing for it rather than refusing frames, because refusing on a
        // miscount would drop video that did nothing wrong.
        _ => return 0,
    };
    frames.iter().map(|f| f.data.len()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_over_budget_and_arms_refresh() {
        let b = VideoBacklog::new(100);
        assert!(b.reserve(60));
        assert!(b.reserve(40), "exactly at the cap is still within it");
        assert_eq!(b.pending_bytes(), 100);
        // The next frame does not fit and must not be admitted.
        assert!(!b.reserve(1));
        assert!(b.recovery_pending(), "a refusal must arm the refresh flag");
        assert!(!b.reserve(1), "still refused while the backlog is full");
    }

    #[test]
    fn released_bytes_are_reusable() {
        let b = VideoBacklog::new(100);
        assert!(b.reserve(100));
        assert!(!b.reserve(10));
        b.release(100);
        assert_eq!(b.pending_bytes(), 0);
        assert!(
            b.reserve(100),
            "the budget is a high-water mark, not a total"
        );
    }

    #[test]
    fn zero_byte_messages_are_never_refused() {
        // SwitchDisplay shares the video channel to keep its ordering against video frames. A full
        // video backlog must not be able to drop it.
        let b = VideoBacklog::new(10);
        // On an empty budget a control message passes and, being free, changes nothing -- including
        // the overflow flag, which is what this half of the test is actually about.
        assert!(b.reserve(0));
        assert!(
            !b.recovery_pending(),
            "a passing control message must not arm the flag"
        );
        assert_eq!(b.pending_bytes(), 0);
        // With the budget full, video is refused and control traffic still passes. The flag is set by
        // the refused video frame alone.
        assert!(b.reserve(10));
        assert!(!b.reserve(1), "video is refused while full");
        assert!(b.recovery_pending(), "the refused video frame armed the flag");
        assert!(b.reserve(0), "control traffic still passes");
        assert_eq!(b.pending_bytes(), 10, "a free message consumes no budget");
    }

    #[test]
    fn overflow_is_consumed_exactly_once_per_episode() {
        let b = VideoBacklog::new(10);
        assert!(b.reserve(10));
        assert!(!b.reserve(10));
        assert!(b.take_recovery(), "the recovery is reported once");
        assert!(!b.take_recovery(), "and not a second time");
        // A new episode is reported again.
        assert!(!b.reserve(10));
        assert!(b.take_recovery());
    }

    fn video(display: i32, keys: &[bool]) -> Arc<base::message_proto::Message> {
        use base::message_proto::*;
        let mut vf = VideoFrame::new();
        vf.display = display;
        vf.set_vp9s(EncodedVideoFrames {
            frames: keys
                .iter()
                .map(|&key| EncodedVideoFrame {
                    key,
                    data: vec![1].into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        });
        let mut message = Message::new();
        message.set_video_frame(vf);
        Arc::new(message)
    }

    #[test]
    fn stale_ordered_video_starts_recovery_and_accepts_a_later_keyframe() {
        let b = VideoBacklog::new(100);
        let now = Instant::now();
        let queued_at = now - MAX_SMALL_BACKLOG_AGE;
        let mut stale = video(0, &[false]);

        let (tx, mut queue) = hbb_common::tokio::sync::mpsc::unbounded_channel();
        let newer = video(0, &[false]);
        assert!(tx.send(crate::latest_desktop::VideoItem::Ordered(now, newer.clone())).is_ok());
        let mut next = None;
        assert!(b.expire_stale_video(queued_at, now, &stale, &mut next, &mut queue));
        assert!(Arc::ptr_eq(&next.unwrap().take().1, &newer));
        assert!(b.recovery_pending());
        assert!(b.refresh_pending());
        assert!(b.should_discard_video(queued_at, &mut stale));

        let mut keyframe = video(0, &[true]);
        assert!(!b.should_discard_video(now + Duration::from_nanos(1), &mut keyframe));
    }

    #[test]
    fn a_late_receipt_drains_a_short_intact_chain_but_still_recovers_real_backlogs() {
        use crate::latest_desktop::VideoItem;
        for (bytes, pictures, age, recover) in [
            (SMALL_BACKLOG_BYTES, SMALL_BACKLOG_PICTURES, 100, false),
            (2048, 2, 249, false),
            (2048, 2, 250, true),
            (SMALL_BACKLOG_BYTES + 1, 2, 100, true),
            (2048, SMALL_BACKLOG_PICTURES + 1, 100, true),
        ] {
            let backlog = VideoBacklog::default();
            let (send, mut queue) = hbb_common::tokio::sync::mpsc::unbounded_channel();
            let now = Instant::now();
            let queued_at = now - Duration::from_millis(age);
            let mut current = video(0, &[false]);
            let successor = video(0, &[false]);
            assert!(backlog.reserve(bytes));
            for _ in 1..pictures {
                assert!(send.send(VideoItem::Ordered(now, successor.clone())).is_ok());
            }
            let mut next = None;
            assert_eq!(backlog.expire_stale_video(queued_at, now, &current, &mut next, &mut queue), recover);
            assert!(Arc::ptr_eq(&next.unwrap().take().1, &successor));
            assert_eq!(backlog.should_discard_video(queued_at, &mut current), recover);
            assert_eq!(backlog.refresh_pending(), recover);
        }
    }

    #[test]
    fn late_final_picture_is_sent_across_idle_control_and_other_display_boundaries() {
        use crate::latest_desktop::VideoItem;
        let backlog = VideoBacklog::new(100);
        let (send, mut queue) = hbb_common::tokio::sync::mpsc::unbounded_channel();
        let now = Instant::now();
        let queued = now - MAX_QUEUED_VIDEO_AGE;
        let mut picture = video(0, &[false]);
        let mut next = None;
        assert!(!backlog.expire_stale_video(queued, now, &picture, &mut next, &mut queue));
        for boundary in [Arc::new(base::message_proto::Message::new()), video(1, &[true])] {
            assert!(send.send(VideoItem::Ordered(now, boundary.clone())).is_ok());
            assert!(!backlog.expire_stale_video(queued, now, &picture, &mut next, &mut queue));
            assert!(Arc::ptr_eq(&next.take().unwrap().take().1, &boundary));
        }
        assert!(!backlog.should_discard_video(queued, &mut picture));
        assert!(!backlog.take_recovery());
        assert!(!backlog.refresh_pending());
    }

    #[test]
    fn recording_keeps_old_ordered_video() {
        let b = VideoBacklog::new(100);
        b.set_recording(true);
        let now = Instant::now();
        let queued_at = now - MAX_QUEUED_VIDEO_AGE;

        let (tx, mut queue) = hbb_common::tokio::sync::mpsc::unbounded_channel();
        assert!(tx.send(crate::latest_desktop::VideoItem::Ordered(now, video(0, &[false]))).is_ok());
        let mut next = None;
        assert!(!b.expire_stale_video(queued_at, now, &video(0, &[false]), &mut next, &mut queue));
        assert!(next.is_none());
        assert!(!b.recovery_pending());
        assert!(!b.refresh_pending());
    }

    #[test]
    fn keyframe_at_the_loss_timestamp_is_not_proven_to_follow_the_loss() {
        let b = VideoBacklog::new(1);
        assert!(!b.reserve(2));
        let loss = b.reference.lock().unwrap().lost_at.unwrap();
        assert!(b.should_discard_video(loss, &mut video(0, &[true])));
        assert!(!b.should_discard_video(loss + Duration::from_nanos(1), &mut video(0, &[true])));
    }

    #[test]
    fn drained_queue_and_control_do_not_repair_missing_references() {
        let b = VideoBacklog::new(100);
        let old = Instant::now() - Duration::from_millis(1);
        assert!(b.reserve(100));
        assert!(!b.reserve(1));
        b.release(100);
        let now = b.reference.lock().unwrap().lost_at.unwrap() + Duration::from_nanos(1);
        assert!(b.should_discard_video(old, &mut video(0, &[true])));
        assert!(b.should_discard_video(now, &mut video(0, &[false])));
        let mut control = Arc::new(base::message_proto::Message::new());
        assert!(!b.should_discard_video(now, &mut control));
        assert!(b.should_discard_video(now, &mut video(0, &[false])));
        assert!(!b.should_discard_video(now, &mut video(0, &[true])));
        assert!(!b.should_discard_video(now, &mut video(0, &[false])));
        assert!(b.should_discard_video(now, &mut video(1, &[false])));
        assert!(!b.should_discard_video(now, &mut video(1, &[true])));
    }

    #[test]
    fn repair_trims_predictions_before_key_without_changing_other_subscribers() {
        let b = VideoBacklog::new(1);
        assert!(!b.reserve(2));
        let original = video(0, &[false, true, false]);
        let mut recovering = original.clone();
        let after_loss = b.reference.lock().unwrap().lost_at.unwrap() + Duration::from_nanos(1);
        assert!(!b.should_discard_video(after_loss, &mut recovering));
        assert_eq!(encoded_video_bytes(&original), 3);
        assert_eq!(encoded_video_bytes(&recovering), 2);
    }

    #[test]
    fn second_loss_stays_pending_until_timer_can_request_refresh() {
        let b = VideoBacklog::new(1);
        let now = Instant::now();
        assert!(!b.reserve(2));
        assert!(b.refresh_pending());
        assert!(b.claim_refresh(now));
        assert!(!b.refresh_pending());
        let after_loss = b.reference.lock().unwrap().lost_at.unwrap() + Duration::from_nanos(1);
        assert!(!b.should_discard_video(after_loss, &mut video(0, &[true])));
        assert!(!b.reserve(2));
        assert!(b.should_discard_video(Instant::now(), &mut video(0, &[false])));
        assert!(!b.claim_refresh(now));
        assert!(b.refresh_pending());
        assert!(b.claim_refresh(now + REFRESH_MIN_INTERVAL));
        assert!(!b.refresh_pending());
    }

    #[test]
    fn release_saturates_instead_of_wrapping() {
        // A miscount must not wrap the counter to ~2^64, which would disable the budget for the rest
        // of the session -- the failure would be silent and permanent.
        let b = VideoBacklog::new(100);
        b.release(50);
        assert_eq!(b.pending_bytes(), 0);
        assert!(b.reserve(100), "the budget still works after a miscount");
    }

    #[test]
    fn refresh_is_rate_limited_but_always_eventually_allowed() {
        let b = VideoBacklog::new(1);
        let t0 = Instant::now();
        assert!(b.claim_refresh(t0), "the first request is allowed");
        assert!(!b.claim_refresh(t0), "and not immediately repeated");
        assert!(!b.claim_refresh(t0 + REFRESH_MIN_INTERVAL / 2));
        assert!(
            b.claim_refresh(t0 + REFRESH_MIN_INTERVAL),
            "at the interval the claim succeeds again -- a drop is never left unrepaired"
        );
    }

    #[test]
    fn concurrent_producers_do_not_exceed_the_budget() {
        use std::sync::atomic::AtomicUsize;
        // The producer is single-threaded today, but the accounting is lock-free and must not
        // over-admit if that ever changes.
        let b = VideoBacklog::new(1000);
        let admitted = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let b = b.clone();
            let admitted = admitted.clone();
            handles.push(std::thread::spawn(move || {
                for _ in 0..100 {
                    if b.reserve(10) {
                        admitted.fetch_add(10, Ordering::Relaxed);
                    }
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(admitted.load(Ordering::Relaxed), b.pending_bytes());
        assert!(b.pending_bytes() <= 1000);
    }
}
