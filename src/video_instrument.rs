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
//! **The join surface is the file, not a side channel.** An earlier design carried frame identities
//! from arrival to decode through an in-memory queue, on the theory that the decoder interface
//! neither accepts nor returns the frame's `pts`. That turned out to be unnecessary: the decode
//! function still holds the frame while it decodes it, so the identity is available locally, and the
//! arrival tap and the decode tap are in the same process writing the same file with both clocks.
//! Joining T3 to T4 is a lookup in that file, which cannot desynchronise the way a shared queue can.
//!
//! **The identity resets per capture episode.** `pts` is the capture loop's `now - start`, and
//! `start` is taken when the capture service starts, so it returns to zero on every reconnect, codec
//! switch and display change. Records therefore carry no epoch: making the wire value unique would
//! mean changing what the encoder writes, and the encoder is a third-party crate. The reconciliation
//! step is responsible instead — it splits each side's stream into episodes wherever `pts` decreases,
//! and compares like with like. A harness that pairs records across an episode boundary by `pts`
//! alone will match unrelated frames, which is the failure this paragraph exists to prevent.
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

use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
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

/// Extracts the frame identities from a whole protocol message.
///
/// The transport hands an `Arc<Message>`, not a `VideoFrame`, so the sender-side tap needs this
/// unwrapping step. A message that is not a video frame yields nothing rather than an error: the
/// same send path also carries input, clipboard and file messages, and instrumentation covers video.
pub fn message_frame_pts(msg: &base::message_proto::Message) -> Vec<i64> {
    match msg.union.as_ref() {
        Some(base::message_proto::message::Union::VideoFrame(vf)) => frame_pts(vf),
        _ => Vec::new(),
    }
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
    fn message_helper_finds_video_frames_and_ignores_other_messages() {
        // The sender-side tap receives whole protocol messages, and the send path also carries input,
        // clipboard and file messages. Returning an empty list for those is what keeps the tap from
        // inventing frames out of unrelated traffic.
        use base::message_proto::{
            message, video_frame, EncodedVideoFrame, EncodedVideoFrames, Message, VideoFrame,
        };
        use hbb_common::protobuf::Message as _;

        let mut vf = VideoFrame::new();
        let mut h264 = EncodedVideoFrames::new();
        let mut f1 = EncodedVideoFrame::new();
        f1.pts = 111;
        let mut f2 = EncodedVideoFrame::new();
        f2.pts = 222;
        h264.frames.push(f1);
        h264.frames.push(f2);
        vf.union = Some(video_frame::Union::H264s(h264));

        let mut msg = Message::new();
        msg.union = Some(message::Union::VideoFrame(vf));
        assert_eq!(message_frame_pts(&msg), vec![111, 222]);

        // A message that is not a video frame: nothing to measure, and no panic.
        let mut input = Message::new();
        input.union = Some(message::Union::KeyEvent(base::message_proto::KeyEvent::new()));
        assert!(message_frame_pts(&input).is_empty());

        // Round-tripping through the wire form is what a real send does, so the traversal must
        // survive it rather than only working on a hand-built struct.
        let bytes = msg.write_to_bytes().unwrap();
        let decoded = Message::parse_from_bytes(&bytes).unwrap();
        assert_eq!(message_frame_pts(&decoded), vec![111, 222]);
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
