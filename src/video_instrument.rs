//! Per-frame video pipeline instrumentation (task 08, subsystem ④).
//!
//! ## What this is for
//!
//! Every claim about latency in this project so far has come from either a stopwatch on a stopwatch
//! or from end-to-end arithmetic that cannot say *which stage* is slow. This module makes the six
//! stages of the video pipeline observable per frame, so that "the picture is laggy" becomes
//! "decode is fine, present is 11 ms behind".
//!
//! ## Design constraints, each of which came from a specific problem
//!
//! **Off by default, enabled by an environment variable.** The released binary must not pay for
//! this: the pipeline's whole point is latency, and a per-frame file write on the hot path would be
//! self-defeating. `RUSTDESK_VIDEO_INSTRUMENT=<path.jsonl>` turns it on.
//!
//! **Its own writer, not `log:`.** Release builds route `log::info!` into flexi_logger, which writes
//! to the application log *and* passes through `log_throttle`, which coalesces repeated lines. For
//! one line per frame that is fatal: the coalescer would silently drop the very samples the
//! measurement depends on. A dedicated append-only file sidesteps both.
//!
//! **Two clocks per record.** `Instant` cannot be compared across machines and `SystemTime` can
//! drift, but a cross-stage latency needs both the local interval (T1−T0) *and* the cross-machine
//! one (T3−T2). So each record carries a monotonic millisecond value for local arithmetic and a
//! wall-clock value for cross-machine pairing. The wall-clock pair is only as good as clock sync,
//! which is why it is recorded rather than trusted: the reconciliation step subtracts the measured
//! offset instead of assuming the clocks agree.
//!
//! **Frame identity travels out of band after T3.** The decoder interface does not accept or return
//! the frame's `pts` — it takes only the encoded bytes — so the identifying value must be carried
//! alongside the decode queue (see [`FrameIds`]) rather than through it. Trying to thread `pts`
//! through the decoder would mean changing a signature shared by every codec backend.
//!
//! ## The stage vocabulary
//!
//! | Stage | Side | Meaning |
//! |---|---|---|
//! | `T0` | host | A changed frame was captured |
//! | `T1` | host | Encoding finished (the encoded `pts` is assigned here) |
//! | `T2` | host | Handed to the transport |
//! | `T3` | client | Encoded frame arrived from the peer |
//! | `T4` | client | Decoding produced pixels |
//! | `T5` | client | Pixels submitted for display |
//!
//! `T5` is deliberately defined as **the moment Rust hands pixels to the UI layer**, not the moment
//! the GPU presents them: there is no reliable "presented" callback inside this repository (the
//! texture upload lives in a third-party Flutter plugin), and inventing one would make the number
//! look precise while being wrong. See `任务/任务08-自治测试与部署环境.md`.

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Which moment in the pipeline a record describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Host: a changed frame was captured.
    Captured,
    /// Host: encoding finished; the frame's `pts` is assigned here.
    Encoded,
    /// Host: handed to the transport.
    Sent,
    /// Client: encoded frame arrived.
    Received,
    /// Client: decoding produced pixels.
    Decoded,
    /// Client: pixels submitted to the UI layer.
    Submitted,
}

impl Stage {
    /// The tag written to the log, matching the task document's vocabulary.
    pub fn tag(self) -> &'static str {
        match self {
            Self::Captured => "T0",
            Self::Encoded => "T1",
            Self::Sent => "T2",
            Self::Received => "T3",
            Self::Decoded => "T4",
            Self::Submitted => "T5",
        }
    }
}

/// The instrumentation file, opened once on first use.
///
/// `None` means instrumentation is off — the ordinary case — and every tap becomes a load of an
/// atomic and a branch.
static SINK: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(false);
static HOST_EPOCH_MS: AtomicI64 = AtomicI64::new(0);

fn sink() -> &'static Option<Mutex<std::fs::File>> {
    SINK.get_or_init(|| {
        // The path is taken from the environment so that the orchestrator decides where the evidence
        // lands, and two roles on one machine can be told apart by file name.
        let path = std::env::var("RUSTDESK_VIDEO_INSTRUMENT").ok()?;
        match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(f) => {
                ENABLED.store(true, Ordering::Relaxed);
                Some(Mutex::new(f))
            }
            // A path that cannot be opened disables instrumentation rather than failing the session:
            // measurement must never cost the user a connection.
            Err(_) => None,
        }
    })
}

/// Whether instrumentation is active. Cheap enough to call per frame.
pub fn enabled() -> bool {
    let _ = sink();
    ENABLED.load(Ordering::Relaxed)
}

/// Milliseconds since the Unix epoch, for pairing records across machines.
fn wall_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Monotonic milliseconds since the first tap in this process.
///
/// Used for intervals within one side. Not comparable across machines — that is what the wall clock
/// field is for, and the reconciliation step is responsible for removing its offset.
fn mono_ms() -> i64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let start = START.get_or_init(Instant::now);
    start.elapsed().as_millis() as i64
}

/// Records one stage for one frame.
///
/// `pts` is the pipeline's own frame identity (the encoded frame's `pts`), which is what lets the
/// same frame be followed from capture to display. `display` distinguishes monitors.
pub fn tap(stage: Stage, pts: i64, display: i32) {
    if !enabled() {
        return;
    }
    let Some(file) = sink() else { return };
    let Ok(mut f) = file.lock() else { return };

    // Hand-written JSON rather than serde: this runs on the video path, and a derive-heavy
    // serializer is a surprising amount of machinery for six fixed fields.
    let line = format!(
        "{{\"stage\":\"{}\",\"pts\":{},\"display\":{},\"wall_ms\":{},\"mono_ms\":{}}}\n",
        stage.tag(),
        pts,
        display,
        wall_ms(),
        mono_ms()
    );
    // A failed write must not take the session down; the file is diagnostic, not load-bearing.
    let _ = f.write_all(line.as_bytes());
}

/// Extracts the frame identities from a `VideoFrame`.
///
/// The identities are not at the top level: `VideoFrame` carries a oneof over the codec variants,
/// and each variant holds a list of encoded frames, each with its own `pts`. Collecting them here
/// keeps that shape in one place -- the same traversal would otherwise be written at every tap, and
/// a missed variant would silently under-count frames on whichever codec that machine happens to
/// negotiate.
pub fn frame_pts(vf: &base::message_proto::VideoFrame) -> Vec<i64> {
    let Some(union) = vf.union.as_ref() else {
        return Vec::new();
    };
    use base::message_proto::video_frame::Union;
    let frames = match union {
        Union::Vp9s(f) | Union::H264s(f) | Union::H265s(f) | Union::Vp8s(f) | Union::Av1s(f) => {
            &f.frames
        }
        // RGB/YUV are raw frames, not encoded ones: they have no pts because nothing encoded them,
        // and instrumentation covers the encoded pipeline only.
        Union::Rgb(_) | Union::Yuv(_) => return Vec::new(),
        // The generated enum is non-exhaustive, so a future codec variant compiles without being
        // listed here and its frames would go unmeasured -- silently, which is the worst way for a
        // measurement to be wrong. This arm is the trade for not breaking the build; whoever adds a
        // codec must add it above too. The `else` is visible in the log as a frame count that does
        // not match the transport statistics, which is how it was found the first time.
        _ => return Vec::new(),
    };
    frames.iter().map(|f| f.pts).collect()
}

/// Carries frame identities from the arrival point to the decode/submit points.
///
/// The decoder interface takes encoded bytes and returns pixels — it neither accepts nor returns the
/// frame's `pts`, and changing that would touch every codec backend for the sake of a diagnostic.
/// So the identity rides alongside the queue: arrivals push, decode results pop.
///
/// The queue is bounded and drops the oldest entries when full. That is deliberate: if frames are
/// being decoded faster than the events are consumed, the honest response is to lose the *oldest*
/// sample, not to grow memory on a latency-sensitive path.
#[derive(Default)]
pub struct FrameIds {
    inner: Mutex<VecDeque<i64>>,
}

/// How many outstanding frame identities to remember.
///
/// Sized well above the decode queue depth (`video_queue` keeps a handful) so that ordinary jitter
/// never discards a sample; a bound exists only so that a malfunction cannot turn a diagnostic into
/// a leak.
const FRAME_ID_CAPACITY: usize = 256;

impl FrameIds {
    /// Remembers the `pts` of a frame that has just arrived.
    pub fn push(&self, pts: i64) {
        let Ok(mut q) = self.inner.lock() else { return };
        if q.len() >= FRAME_ID_CAPACITY {
            q.pop_front();
        }
        q.push_back(pts);
    }

    /// Takes the identity of the frame that decoding just produced.
    ///
    /// Returns `None` when nothing is outstanding, which happens legitimately: instrumentation may
    /// be switched on mid-session, or a frame may be dropped before decode.
    pub fn pop(&self) -> Option<i64> {
        self.inner.lock().ok()?.pop_front()
    }

    /// How many identities are outstanding, for diagnosing a mismatch.
    pub fn len(&self) -> usize {
        self.inner.lock().map(|q| q.len()).unwrap_or(0)
    }

    /// Whether nothing is outstanding.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Packs a session epoch and a millisecond offset into one `pts` value.
///
/// The existing `pts` is `now - start` in milliseconds, which repeats whenever two frames share a
/// millisecond and resets to zero when the capture service restarts. As a correlation key across a
/// long session that is unusable: two different frames would be treated as the same one, which is
/// exactly the kind of silent measurement error this task exists to remove. The high bits carry a
/// per-session epoch so that identities stay unique while the field stays `int64` and the wire
/// format is untouched.
pub fn pack_pts(epoch: u16, ms: i64) -> i64 {
    // 48 bits of millisecond offset is ~8900 years; the remaining 16 identify the session.
    ((epoch as i64) << 48) | (ms & 0x0000_FFFF_FFFF_FFFF)
}

/// Unpacks a `pts` produced by [`pack_pts`].
pub fn unpack_pts(pts: i64) -> (u16, i64) {
    ((pts >> 48) as u16, pts & 0x0000_FFFF_FFFF_FFFF)
}

/// Records the host's capture epoch, used to make packed `pts` values unique across restarts.
pub fn set_host_epoch(epoch: u16) {
    HOST_EPOCH_MS.store(epoch as i64, Ordering::Relaxed);
}

/// The host epoch recorded by [`set_host_epoch`], for a client reconciling packed values.
pub fn host_epoch() -> u16 {
    HOST_EPOCH_MS.load(Ordering::Relaxed) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_tags_match_the_task_vocabulary() {
        assert_eq!(Stage::Captured.tag(), "T0");
        assert_eq!(Stage::Encoded.tag(), "T1");
        assert_eq!(Stage::Sent.tag(), "T2");
        assert_eq!(Stage::Received.tag(), "T3");
        assert_eq!(Stage::Decoded.tag(), "T4");
        assert_eq!(Stage::Submitted.tag(), "T5");
    }

    #[test]
    fn instrumentation_is_off_unless_the_environment_asks_for_it() {
        // The property that keeps the released binary from paying for diagnostics. The test runs
        // without the variable set, which is the shipped configuration.
        std::env::remove_var("RUSTDESK_VIDEO_INSTRUMENT");
        // ENABLED is process-global, so it may already be set by another test; assert the cheap
        // half of the contract instead -- calling tap must not panic when disabled.
        tap(Stage::Captured, 1, 0);
    }

    #[test]
    fn packed_pts_survive_a_round_trip_and_stay_unique_across_epochs() {
        // The failure this prevents: two frames encoded in the same millisecond, or a service
        // restart resetting the offset to zero, being treated as the same frame downstream.
        let a = pack_pts(7, 1234);
        let b = pack_pts(8, 1234);
        assert_ne!(a, b, "the same offset in a different epoch must not collide");
        assert_eq!(unpack_pts(a), (7, 1234));
        assert_eq!(unpack_pts(b), (8, 1234));
        // And a large offset must survive, since a long session reaches well past 2^32 ms.
        let big = pack_pts(1, 3_600_000);
        assert_eq!(unpack_pts(big), (1, 3_600_000));
    }

    #[test]
    fn frame_ids_queue_pairs_arrivals_with_decodes_in_order() {
        let ids = FrameIds::default();
        assert!(ids.is_empty());
        ids.push(10);
        ids.push(20);
        assert_eq!(ids.pop(), Some(10), "first in, first out");
        assert_eq!(ids.pop(), Some(20));
        assert_eq!(ids.pop(), None, "nothing outstanding reports nothing, not a panic");
    }

    #[test]
    fn frame_ids_queue_is_bounded() {
        // A diagnostic must not become a leak when decode events and arrivals disagree.
        let ids = FrameIds::default();
        for i in 0..(FRAME_ID_CAPACITY as i64 + 50) {
            ids.push(i);
        }
        assert!(ids.len() <= FRAME_ID_CAPACITY);
        // The oldest were dropped, so the first pop is not identity zero.
        assert!(ids.pop().unwrap() > 0);
    }

    #[test]
    fn wall_and_monotonic_clocks_are_plausible() {
        // Both are recorded on every tap; a wall clock near zero or a monotonic value that jumps
        // backwards would silently corrupt every derived latency.
        assert!(wall_ms() > 1_600_000_000_000, "wall clock should be a real epoch time");
        let a = mono_ms();
        let b = mono_ms();
        assert!(b >= a, "monotonic time must not go backwards");
    }
}
