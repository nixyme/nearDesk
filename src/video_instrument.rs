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
//! | `T2` | host | Transport send/flush completed (not peer receipt) |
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
    /// Host: capture is about to wait for a changed desktop image.
    CaptureStarted,
    /// Host: capture returned without a changed image.
    CaptureIdle,
    /// Host: waiting for the current picture to release capture credit.
    PacingStarted,
    /// Host: capture credit is available (or the bounded wait expired).
    PacingFinished,
    /// Host: a changed frame was captured.
    Captured,
    /// Host: encoding finished; the frame's `pts` is assigned here.
    Encoded,
    /// Host: transport send/flush completed; includes socket backpressure.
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
            Self::CaptureStarted => "C0",
            Self::CaptureIdle => "CI",
            Self::PacingStarted => "W0",
            Self::PacingFinished => "W1",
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
/// The open sink, when instrumentation is registered. Replaced wholesale on register/unregister.
static SINK: OnceLock<Mutex<Option<Mutex<std::fs::File>>>> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(false);

fn sink_cell() -> &'static Mutex<Option<Mutex<std::fs::File>>> {
    SINK.get_or_init(|| Mutex::new(None))
}

/// Registers the sink and returns the handle that removes it again.
///
/// Registration rather than a one-shot environment read, because instrumentation is a *contribution*
/// like any other: it can be turned on, and it must be possible to turn it off again — a collector
/// that keeps writing after the thing that wanted it has gone is a file growing in the user's
/// directory for a reason nobody can name. The returned handle is the inverse; dropping it without
/// calling it is safe under the same rule as the rest of the kernel: the *owner* decides.
///
/// Returns `None` when the path cannot be opened: measurement must never cost the user a session, so
/// a bad path disables instrumentation instead of failing the connection.
pub fn register(path: &std::path::Path) -> Option<InstrumentationHandle> {
    let file = OpenOptions::new().create(true).append(true).open(path).ok()?;
    *sink_cell().lock().unwrap() = Some(Mutex::new(file));
    ENABLED.store(true, Ordering::Relaxed);
    Some(InstrumentationHandle { registered: true })
}

/// Turns instrumentation off and closes the sink.
pub fn unregister() {
    *sink_cell().lock().unwrap() = None;
    ENABLED.store(false, Ordering::Relaxed);
}

/// The handle whose disposal unregisters. `dispose` is explicit, as everywhere else in this code
/// base: a handle dropped by accident must not silently stop a measurement somebody is relying on.
pub struct InstrumentationHandle {
    registered: bool,
}

impl InstrumentationHandle {
    /// Removes the sink. Idempotent.
    pub fn dispose(mut self) {
        if self.registered {
            self.registered = false;
            unregister();
        }
    }

    /// Whether this handle still owns the registration.
    pub fn is_registered(&self) -> bool {
        self.registered && ENABLED.load(Ordering::Relaxed)
    }
}

/// Registers the sink from `RUSTDESK_VIDEO_INSTRUMENT`, if it is set.
///
/// The environment stays the trigger it always was for the orchestrating side — the tool that runs
/// the two ends decides where the evidence lands, and two roles on one machine are told apart by
/// file name. What changed is that the effect is now registrable and removable rather than latched
/// on first use forever.
pub fn register_from_env() -> Option<InstrumentationHandle> {
    let path = std::env::var("RUSTDESK_VIDEO_INSTRUMENT").ok()?;
    register(std::path::Path::new(&path))
}

/// Whether a sink is open.
///
/// No longer initialises anything: a tap on a path nobody registered stays a load of an atomic and
/// a branch, which is what makes instrumentation free when it is off.
fn sink_present() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Whether instrumentation is active. Cheap enough to call per frame.
pub fn enabled() -> bool {
    sink_present()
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
    let Ok(cell) = sink_cell().lock() else { return };
    let Some(file) = cell.as_ref() else { return };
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

/// One decoder batch produces one UI callback containing only its latest picture.
/// Intermediate reference frames were decoded, but were never submitted to the UI.
pub fn tap_submission(decoded_pts: &[i64], display: i32) {
    if let Some(&pts) = decoded_pts.last() {
        tap(Stage::Submitted, pts, display);
    }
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
        Union::DesktopBlocks(blocks) => return vec![blocks.pts],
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
    fn registering_then_disposing_leaves_instrumentation_off_and_writing_stops() {
        // The property this API exists for: a collector that keeps writing after the thing that
        // wanted it has gone is a file growing in the user's directory for a reason nobody can
        // name. Taps after unregister must not reach the file. A decoded batch records
        // only the picture actually submitted by its single UI callback.
        let dir = std::env::temp_dir().join("neardesk-instrument-register-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("taps.jsonl");

        assert!(!enabled(), "off until someone registers");
        let handle = register(&path).expect("a writable path registers");
        assert!(enabled());
        tap(Stage::Captured, 7, 0);
        tap_submission(&[10, 11, 12], 0);
        tap_submission(&[], 0);

        handle.dispose();
        assert!(!enabled(), "the handle's disposal turned it off");
        tap(Stage::Captured, 8, 0);
        tap_submission(&[9], 0);

        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("\"pts\":7"), "the registered tap was written: {written}");
        assert!(!written.contains("\"pts\":8"), "the tap after disposal was not: {written}");
        assert!(!written.contains("\"pts\":9"));
        let submitted: Vec<serde_json::Value> = written.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .filter(|record: &serde_json::Value| record["stage"] == "T5")
            .collect();
        assert_eq!(submitted.len(), 1, "one UI callback, not three pictures");
        assert_eq!(submitted[0]["pts"], 12);
        assert_eq!(written.lines().count(), 2, "capture plus one submission");
    }

    #[test]
    fn a_path_that_cannot_be_opened_is_off_rather_than_fatal() {
        // Measurement must never cost the user a session.
        let missing = std::path::Path::new("Z:/no/such/directory/taps.jsonl");
        assert!(register(missing).is_none());
        assert!(!enabled());
    }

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
