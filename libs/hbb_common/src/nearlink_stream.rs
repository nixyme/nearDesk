//! RustDesk's messages, carried over a nearlink link — reliably.
//!
//! ## Why this exists
//!
//! RustDesk's transport is an enum of TCP, WebSocket and WebRTC ([`crate::stream::Stream`]), chosen
//! by the connection setup. A nearlink link is a fourth possibility with different properties:
//! a punched UDP path with its own authenticated encryption, established by its own signalling.
//! This module makes it usable as a transport without any of the session code above knowing.
//!
//! ## The three differences that matter, and how each is handled
//!
//! **Framing is reused, not reimplemented.** RustDesk's frame header is not a plain length prefix
//! (the low two bits of the first byte say how many bytes the length occupies), and a second
//! implementation of it would be a second thing to keep in step. [`BytesCodec`] is used directly, so
//! the payload bytes on this transport are identical to the bytes on TCP by construction.
//!
//! **Encryption is deliberately absent.** RustDesk encrypts frames itself with a secretbox key
//! exchanged during its handshake, and nearlink carries its own AES-GCM with forward secrecy. Doing
//! both would pay twice for the same property and add a second thing to get wrong, so
//! [`NearlinkStream::set_key`] is accepted and ignored -- the session is *still* encrypted, by the
//! layer underneath. That is worth stating loudly because "set_key does nothing" otherwise reads
//! like a hole.
//!
//! **Sync meets async in one place.** nearlink's `Link` is blocking (a UDP socket and a receive
//! loop, no runtime), while everything above here is tokio. Two threads own the link: one receives
//! and reassembles, one paces, windows and retransmits. `send_bytes` hands frames to the sender
//! through a bounded tokio channel. A separate byte and frame budget stays attached until ACK,
//! so moving a frame to the retransmit queue cannot defeat async backpressure. Dropping the
//! stream cancels both workers, including waits on full channels, without joining on a runtime
//! thread. Pending writes are discarded on close; queue acceptance is not delivery confirmation.
//!
//! ## The reliability layer: why it is here and what it guarantees
//!
//! The substrate is UDP: datagrams are lost, duplicated and reordered, and the engine below
//! deliberately does none of that repair. A file-transfer block is 128 KiB — about 123 datagrams —
//! and a session over a bare pipe loses the whole frame when any one of them drops (measured on
//! loopback, before this layer existed: a 300 KiB frame died at 132 KiB). So this module *is* the
//! reliability layer:
//!
//! - every datagram carries a segment header `(kind, frame_id, chunk_idx, chunk_count)`, so the
//!   receiver reassembles by identifier rather than by guessing from a length prefix;
//! - the receiver answers with ACK segments: a cumulative frame number plus a bitmap of the chunks
//!   missing from the frame it is currently reassembling (a NACK). A frame's *completion* ACK is
//!   sent unconditionally, outside the ACK rate limiter: it is the one ACK that releases the
//!   sender's window, and rate-limiting it wedged both sides permanently. Segments for frames
//!   already delivered are answered too (rate-limited) — a retransmitting sender is evidence the
//!   last cumulative ACK was lost;
//! - the sender keeps unacknowledged frames and retransmits selectively from the bitmap, or whole
//!   frames on a timeout as the fallback;
//! - a congestion window bounds the unacknowledged bytes in flight (additive increase, halve on
//!   loss), and pacing spreads bursts so the kernel's buffers are not the first thing to drop.
//!   The window governs only how far *ahead* of the head of the line the sender may run: the
//!   front frame is always allowed to finish sending, because its completion is the only event
//!   that can ever reopen the window — a window allowed to stall the front frame mid-body
//!   deadlocks against its own recovery;
//! - delivery to the session is in frame-id order, exactly-once — the same reliable ordered
//!   message semantics the TCP transport has, which is what the session layer above was written
//!   against.
//!
//! A stall therefore no longer means a broken session: a frame with missing chunks is asked for
//! again, while the stream is open. An idle `Link::recv` returns a timeout, not a death signal;
//! session-level receive deadlines decide when to close a silent peer. Dropping the stream or
//! either worker exiting cancels the workers and makes the receive side reach EOF.
//! Desktop streams send a best-effort authenticated FIN on local drop. Lost FINs
//! and older peers still rely on the same session-level deadlines.
//!
//! **The engine had to change with this layer, and they must move together.** The engine's replay
//! check used to reject any datagram below the newest sequence number seen, which made ordinary
//! IP reordering look like a replay and dropped it. It now tolerates reordering within a bounded
//! window (`RecvWindow` in the engine). Running the *old* stream against the new engine would
//! append reordered chunks out of order and corrupt frames; running the new stream against the old
//! engine silently loses reordered segments to a counter. The two changes are one atomic upgrade.
//!
//! **`rx_progress` is answered, unlike TCP's.** It counts segments that arrived, including
//! duplicates: the caller wants "is the peer still saying anything", and a duplicated datagram is
//! evidence of life exactly as a fresh one is.

#[path = "nearlink_stream/lifecycle.rs"]
mod lifecycle;
#[path = "nearlink_stream/pacing.rs"]
mod pacing;
#[path = "nearlink_stream/path_policy.rs"]
mod path_policy;
#[path = "nearlink_stream/multipath.rs"]
mod multipath;
pub use multipath::DesktopPaths;
use multipath::Paths;
#[cfg(test)]
#[path = "nearlink_stream/path_tests.rs"]
mod path_tests;
#[cfg(windows)]
#[path = "windows_timer.rs"]
pub mod windows_timer;

use lifecycle::{CancelOnDrop, OutboundFrame, SendBudget};
use crate::{bytes_codec::BytesCodec, traffic_lane::TrafficLane, ResultType};
use bytes::{Bytes, BytesMut};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Error, ErrorKind};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Notify};
use tokio_util::codec::Decoder;
use tokio_util::sync::CancellationToken;

/// How long the receive thread waits for a datagram before checking its own timers.
///
/// Short, because the receive loop's idle work (refreshing ACKs for a stalled frame) wants to run
/// promptly; the wait itself is a blocking read, so an idle link costs nothing.
const READ_SLICE: Duration = Duration::from_millis(25);

/// How much of a frame one datagram may carry.
///
/// The engine refuses payloads above `MAX_PAYLOAD` and says so in the error: *"split it at the
/// caller"*. The caller here is this module; the margin below the limit covers the segment header
/// and whatever per-message overhead the protocol adds.
const SEND_CHUNK: usize = nearlink_protocol::MAX_PAYLOAD - 128;

/// The data segment header: kind, frame id, chunk index, chunk count.
const SEGMENT_HEADER: usize = 1 + 4 + 2 + 2;

/// The largest frame this layer will accept, in either direction.
///
/// Session messages are at most a file-transfer block plus protobuf overhead (128 KiB + a few
/// hundred bytes); 8 MiB is headroom, not invitation. A peer declaring more chunks than this adds
/// up to is ignored, and its segments are recovered only when it re-sends something sane — a bogus
/// `chunk_count` cannot make the receiver allocate.
const MAX_FRAME_BYTES: usize = 8 << 20;

/// Maximum number of hole bitmaps per ACK. Large video frames also need a byte limit.
const MAX_ACK_ENTRIES: usize = 24;

/// How many frames beyond the current one the receiver will buffer chunks for.
///
/// The sender's window lets it run ahead; buffering ahead-of-order frames is what makes that useful
/// rather than wasteful. Bounded so a misbehaving peer cannot pin unbounded memory.
const MAX_FUTURE_FRAMES: usize = 256;

/// How many whole messages may wait for the async reader before the receive thread blocks.
///
/// The thread blocking is backpressure through the whole stack: it stops reading the socket, the
/// kernel buffer fills, the sender's window closes. Dropping here instead would turn a slow
/// consumer into silent message loss, which the reliability layer exists precisely to prevent.
const CHANNEL_DEPTH: usize = 64;

/// Channel messages, including ACKs. Budget waits happen before enqueueing a frame, so a full
/// frame budget cannot stop ACKs from reaching the sender and releasing that same budget.
const CONTROL_RESERVE_FRAMES: usize = 32;
const SEND_QUEUE_DEPTH: usize = SEND_BUFFER_FRAMES + CONTROL_RESERVE_FRAMES + 96;

/// Total encoded payload retained across the channel and retransmit queue, plus a conservative
/// four-byte framing allowance per frame. The separate frame limit also bounds tiny-frame metadata.
///
/// Every frame reserves its whole payload before it is queued, so this budget must exceed the
/// largest single message (a quality-first 4K keyframe, or a file block) or that message could
/// never be admitted. The queue it permits is nonetheless a latency bound for a caller that
/// writes faster than the path drains; relays that carry an interactive session pace themselves
/// against [`NearlinkStream::queued_bytes`] rather than letting that queue fill.
const SEND_BUFFER_BYTES: usize = 16 << 20;
const SEND_BUFFER_FRAMES: usize = 128;

/// Unacknowledged bytes the sender may put on the wire before waiting for ACKs.
///
/// These three are sized for *pipelined repair*, which is the whole game on a lossy path: with
/// one 128 KiB frame's worth of window, every frame's delivery serialises behind its own
/// report-hole → retransmit → complete round trip (~100 ms measured on loopback with 5% loss —
/// 1.1 MiB/s, whatever the path could do). Half a mebibyte keeps at least four file blocks in
/// flight, so the per-frame bitmaps in each ACK drive four repairs at once. AIMD on any-loss
/// events cannot be the congestion signal here: 5% *random* loss makes every frame "evidence",
/// the window pins to its floor, and the collapse is the mechanism, not the network (TCP's
/// classic weakness on lossy links, which a selective-retransmit protocol has no reason to
/// inherit). Scattered loss is what the bitmap repair is *for*; only an RTO stall — the
/// cumulative ack not advancing at all — halves the window.
const INITIAL_CWND: usize = 1024 * 1024;
const MAX_CWND: usize = 4 * 1024 * 1024;
const MIN_CWND: usize = 512 * 1024;
const CWND_GROWTH: usize = 64 * 1024;

/// Segments sent back-to-back before the sender thread yields for one tick.
///
/// Spreading bursts costs a little latency and saves the kernel's buffers from being the first
/// thing on the path to drop.
const PACING_BURST: usize = 256;
// Keep an interactive repaint from putting hundreds of UDP fragments on the
// link in a single tick. File/forwarding streams retain their bulk window.
const DESKTOP_PACING_BURST: usize = 8;
const SENDER_TICK: Duration = Duration::from_millis(1);

// A dense loss report on a large message can contain thousands of fragments. Limit
// that queued repair across the entire connection, leaving small repairs immediate.
const LARGE_FRAME_CHUNKS: u16 = 64;
const IMMEDIATE_REPAIR_CHUNKS: usize = 8;
const REPAIR_CHUNKS_PER_TICK: usize = 3;

/// Minimum time between ACKs the receiver sends for the same state.
///
/// Answering every arrival would be too many; this still reports a burst's gaps quickly enough
/// that the sender's retransmits are bitmap-driven rather than timeout-driven.
const ACK_MIN_INTERVAL: Duration = Duration::from_millis(5);

/// How often the receiver refreshes the NACK for a frame that is making no progress.
const ACK_REFRESH: Duration = Duration::from_millis(30);

/// At most three probes of the oldest single-datagram message before normal timeout recovery.
const MAX_SMALL_PROBES: u8 = 3;

// Tiny receipts/input can be the only message able to reopen the opposite video
// window. One spaced copy avoids a full recovery RTT if that last datagram is lost.
// The size and per-tick limits keep picture/file payloads out of this policy.
const EARLY_COPY_BYTES: usize = 64;
const EARLY_COPY_DELAY: Duration = Duration::from_millis(3);
const EARLY_COPIES_PER_TICK: usize = 2;

/// Distinct later chunks needed to distinguish a missing frame from brief reordering.
const HEAD_GAP_THRESHOLD: usize = 3;
/// A missing frame has not advertised its size. Ask for its first eight chunks using
/// the ordinary one-byte bitmap understood by existing senders for short frames.
const MISSING_HEAD_BITMAP: [u8; 1] = [0xff];

/// Minimum time between bitmap-driven retransmissions of the same frame.
///
/// Duplicate NACKs for the same loss arrive with every refreshed ACK; re-sending on each would
/// multiply the retransmits by the refresh rate.
const RETRANSMIT_MIN_INTERVAL: Duration = Duration::from_millis(15);

/// Fallback retransmission timeout, clamped from the link's measured RTT.
const MIN_RTO: Duration = Duration::from_millis(60);
const MAX_RTO: Duration = Duration::from_millis(1_000);
const RTO_CEILING: Duration = Duration::from_millis(2_000);

/// How often the window may halve at most. Multiplicative decrease needs a per-round-trip
/// cadence; anything faster punishes one loss event many times over.
const CWND_SHRINK_INTERVAL: Duration = Duration::from_millis(50);

/// Segment kinds on the wire.
const KIND_DATA: u8 = 1;
const KIND_ACK: u8 = 2;
const KIND_ACK_REQUEST: u8 = 3;
const KIND_REPLACE_VIDEO: u8 = 4;
const LANE_OFFER: &[u8] = b"\xf0NDL\x01";
const LANE_ACCEPT: &[u8] = b"\xf1NDL\x01";
// An optional lane carries only a replaceable preview. Its full picture always
// travels on reliable video, so loss must never hold up an input or a picture.
const PREVIEW_ACCEPT: &[u8] = b"\xf6NDL\x01";
const PREVIEW: usize = 4;
const LANES: usize = 5;
fn disposable(lane: usize) -> bool { lane == TrafficLane::Audio as usize || lane == PREVIEW }
// A best-effort FIN inside the authenticated Link. Old readers ignore lane 15.
// Include the three reliable lanes' next IDs so a reordered FIN cannot cut off
// their last datagrams. Lossy audio never holds a closing session open.
const STREAM_FIN: &[u8; 5] = b"\xf2NDL\x01";
const RELIABLE_LANES: [usize; 3] = [
    TrafficLane::Control as usize, TrafficLane::Video as usize, TrafficLane::Bulk as usize,
];

fn stream_fin(next: [u32; 3]) -> [u8; 17] {
    let mut packet = [0; 17];
    packet[..5].copy_from_slice(STREAM_FIN);
    for (slot, id) in packet[5..].chunks_exact_mut(4).zip(next) {
        slot.copy_from_slice(&id.to_be_bytes());
    }
    packet
}

#[derive(Default)]
struct StreamState {
    progress: AtomicU64,
    local_close: AtomicBool,
    watch_forward: AtomicBool,
}

// A short-lived SSH proxy can exit before its worker sends FIN. The receiving
// host must release the forwarding socket even when both applications are idle.
// Reuse authenticated ACK requests, never inject bytes into the forwarded stream.
struct ForwardWatch {
    due: Instant,
    progress: u64,
    unanswered: u8,
}

impl ForwardWatch {
    const INTERVAL: Duration = Duration::from_secs(10);
    const PROBES: u8 = 3;

    fn new(now: Instant) -> Self {
        Self { due: now + Self::INTERVAL, progress: 0, unanswered: 0 }
    }

    fn on_silence(&mut self, now: Instant, state: &StreamState, link: &impl PacketLink) -> bool {
        // Count actual probe intervals. A scheduler stall or a suspended PC
        // must not consume the whole allowance in a single wakeup.
        self.due = now + Self::INTERVAL;
        if !state.watch_forward.load(Ordering::Relaxed) {
            return true;
        }
        let progress = state.progress.load(Ordering::Relaxed);
        if self.progress != progress {
            self.progress = progress;
            self.unanswered = 0;
        } else if self.unanswered == Self::PROBES {
            return false;
        } else {
            let _ = link.send(&[KIND_ACK_REQUEST]);
            self.unanswered += 1;
        }
        true
    }
}

const AUDIO_MAX_CHUNKS: u16 = 32;
const AUDIO_LIFETIME: Duration = Duration::from_millis(60);

/// What the async side and the reader thread tell the sender thread.
enum ToSender {
    Frame(OutboundFrame),
    /// Cumulative ack plus per-frame hole bitmaps (`frame id`, missing-chunk bitmap).
    Ack { cum: u32, entries: Vec<(u32, Vec<u8>)> },
}

#[derive(Default)]
struct LaneHandoff {
    last_legacy: [Option<u32>; LANES],
    waiting: [VecDeque<OutboundFrame>; LANES],
}

impl LaneHandoff {
    fn route<L: PacketLink>(&mut self, lanes: &mut [Sender<L>; LANES], lane: usize, msg: ToSender, ready: bool) {
        match msg {
            ToSender::Frame(frame) if lane != 0 && !ready => {
                self.last_legacy[lane] = Some(lanes[0].next_id);
                lanes[0].handle(ToSender::Frame(frame));
            }
            ToSender::Frame(frame) if lane != 0 && self.last_legacy[lane].is_some() => {
                // These frames retain their byte and frame reservations while the old lane drains.
                self.waiting[lane].push_back(frame);
            }
            ToSender::Ack { cum, entries } if lane == 0 => {
                lanes[0].on_ack(cum, entries);
                let first_pending = lanes[0].flight.front().map_or(lanes[0].next_id, |f| f.id);
                for (class, sender) in lanes.iter_mut().enumerate().skip(1) {
                    if self.last_legacy[class].is_some_and(|id| id_before(id, first_pending)) {
                        self.last_legacy[class] = None;
                        for frame in self.waiting[class].drain(..) {
                            sender.handle(ToSender::Frame(frame));
                        }
                    }
                }
            }
            other => lanes[lane].handle(other),
        }
    }
}

/// An already authenticated datagram session. Implementations must remain attached to that
/// exact session; reconnecting to even the same device requires a fresh reliable stream.
pub trait PacketLink: Send + Sync + 'static {
    fn send(&self, bytes: &[u8]) -> Result<(), String>;
    fn repair(&self, bytes: &[u8]) -> Result<(), String> { self.send(bytes) }
    fn redundant(&self, _now: Instant) -> bool { false }
    fn video_burst(&self) -> usize { DESKTOP_PACING_BURST }
    fn recv(&self, timeout: Duration) -> Result<Option<Vec<u8>>, String>;
    fn local_addr(&self) -> SocketAddr;
    fn metrics(&self) -> nearlink_engine::LinkMetrics;
}

impl PacketLink for nearlink_engine::Link {
    fn send(&self, bytes: &[u8]) -> Result<(), String> {
        nearlink_engine::Link::send(self, bytes).map_err(|e| e.to_string())
    }
    fn recv(&self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        nearlink_engine::Link::recv(self, timeout).map_err(|e| e.to_string())
    }
    fn local_addr(&self) -> SocketAddr { nearlink_engine::Link::local_addr(self) }
    fn metrics(&self) -> nearlink_engine::LinkMetrics { nearlink_engine::Link::metrics(self) }
}

/// A RustDesk frame stream carried by a nearlink link.
pub struct NearlinkStream<L: PacketLink = nearlink_engine::Link> {
    /// Shared with both threads. `send` takes `&self`, so no lock is needed to write.
    link: Arc<L>,
    paths: Arc<Paths<L>>,
    /// Whole framed messages from the peer, reassembled and in order. Deframed by `next_timeout`.
    rx: mpsc::Receiver<BytesMut>,
    /// Frames and incoming ACKs for the sender worker.
    tx: mpsc::Sender<(usize, ToSender)>,
    budget: SendBudget,
    control_reserve: SendBudget,
    ack_progress: Arc<Notify>,
    lanes_ready: Arc<AtomicBool>,
    preview_ready: Arc<AtomicBool>,
    desktop_pacing: Arc<AtomicBool>,
    cancel: CancellationToken,
    /// Admission deadline, in milliseconds; zero leaves it to the session's cancellation policy.
    send_timeout: u64,
    /// The same codec the TCP transport uses, in both directions.
    codec: BytesCodec,
    /// Segment count and local shutdown signal shared with the workers.
    state: Arc<StreamState>,
    /// The address this end's link is bound to, for the session's local-address bookkeeping.
    local: SocketAddr,
}

impl NearlinkStream<nearlink_engine::Link> {
    pub fn receive_loss_percent(&self) -> Option<f64> {
        self.paths.best_link().receive_loss_percent()
    }
}

impl<L: PacketLink> NearlinkStream<L> {
    /// Takes a link that is already established and turns it into a transport.
    ///
    /// The link must be *established* (a nearlink handshake completed), not merely punched: this
    /// function does no authentication, and pretending otherwise would put the trust decision in a
    /// constructor instead of in the signalling/identity check that earned it.
    pub fn open(link: L) -> ResultType<Self> {
        Self::open_inner(link, READ_SLICE, false)
    }

    pub fn open_with_service_slice(link: L, slice: Duration) -> ResultType<Self> {
        Self::open_inner(link, slice, true)
    }

    fn open_inner(link: L, slice: Duration, negotiate: bool) -> ResultType<Self> {
        let slice = slice.max(Duration::from_millis(1));
        let local = link.local_addr();
        let link = Arc::new(link);
        let (tx, rx) = mpsc::channel::<BytesMut>(CHANNEL_DEPTH);
        let (stx, srx) = mpsc::channel(SEND_QUEUE_DEPTH);
        let state = Arc::new(StreamState::default());
        let cancel = CancellationToken::new();
        let lanes_ready = Arc::new(AtomicBool::new(false));
        let peer_lanes = lanes_ready.clone();
        let preview_ready = Arc::new(AtomicBool::new(false));
        let peer_preview = preview_ready.clone();

        // Receiver: owns the socket's read side, reassembles frames by identifier, answers ACKs.
        let paths = Arc::new(Paths::new(link.clone(), cancel.clone()));
        let reader_link = paths.clone();
        let reader_state = state.clone();
        let reader_to_sender = stx.clone();
        let trace = std::env::var("ND_STREAM_TRACE").is_ok();
        let reader_guard = CancelOnDrop(cancel.clone());
        std::thread::Builder::new().name("nearlink-reader".into()).spawn(move || {
            let _guard = reader_guard;
            let reader_cancel = &_guard.0;
            let mut lanes: [(Reassembler, AckTimer); LANES] = std::array::from_fn(|_| (Reassembler::new(), AckTimer::new(Instant::now())));
            let mut ack = Vec::with_capacity(7);
            let mut closing: Option<([u8; 17], Instant)> = None;
            let mut offers_left = if negotiate { 12 } else { 0 };
            let mut next_offer = Instant::now();
            let mut watch = ForwardWatch::new(next_offer);
            let (mut acks_out, mut last_trace) = (0u64, Instant::now());
            while !reader_cancel.is_cancelled() {
                if trace && last_trace.elapsed() >= Duration::from_millis(300) {
                    let reasm = &lanes[0].0;
                    last_trace = Instant::now();
                    let holes = reasm.current.as_ref().map(|f| usize::from(f.count - f.received));
                    eprintln!(
                        "rx: next_id={} current_holes={:?} future={} future_bytes={} delivered_q={} acks_out={}",
                        reasm.next_id,
                        holes,
                        reasm.future.len(),
                        reasm.future_bytes,
                        reasm.delivered.len(),
                        acks_out
                    );
                }
                // Incoming ACKs are not receive-side progress. Check repair deadlines
                // even on a busy duplex link, and do not round a 5 ms gap to a read slice.
                let now = Instant::now();
                let mut wait = slice;
                if let Some((last, deadline)) = &closing {
                    if now >= *deadline || *last == stream_fin(RELIABLE_LANES.map(|i| lanes[i].0.next_id)) {
                        return;
                    }
                    wait = wait.min(*deadline - now);
                }
                if offers_left > 0 && now >= next_offer && !peer_lanes.load(Ordering::Acquire) {
                    let _ = reader_link.send(LANE_OFFER);
                    next_offer = now + Duration::from_millis(if offers_left > 9 { 100 } else { 500 });
                    offers_left -= 1;
                }
                for (lane, (reasm, ack_timer)) in lanes.iter_mut().enumerate() {
                    if disposable(lane) { continue; }
                    if let Some(reason) = ack_timer.due(now, reasm.in_progress()) {
                        reasm.write_ack(reason, lane, &mut ack);
                        let _ = reader_link.send(&ack);
                        ack_timer.sent(now);
                        acks_out += 1;
                    }
                    wait = wait.min(ack_timer.read_timeout(now, reasm.in_progress(), slice));
                }
                match reader_link.recv(wait) {
                    Ok(Some(mut datagram)) => {
                        if reader_link.consume_signal(&datagram) { continue; }
                        reader_state.progress.fetch_add(1, Ordering::Relaxed);
                        if negotiate && (datagram == LANE_OFFER || datagram == LANE_ACCEPT) {
                            if datagram == LANE_OFFER { let _ = reader_link.send(LANE_ACCEPT); }
                            if !peer_lanes.swap(true, Ordering::AcqRel) { let _ = reader_link.send(PREVIEW_ACCEPT); }
                            continue;
                        }
                        if negotiate && datagram == PREVIEW_ACCEPT {
                            peer_preview.store(true, Ordering::Release);
                            continue;
                        }
                        let Some(kind) = datagram.first_mut() else { continue };
                        let lane = usize::from(*kind >> 4);
                        if lane >= lanes.len() {
                            if negotiate && closing.is_none() && datagram.starts_with(STREAM_FIN) {
                                if let Ok(packet) = std::convert::TryInto::try_into(datagram.as_slice()) {
                                    // A missing tail is no longer repairable after the peer exits.
                                    // Repeated FINs must never extend the grace period.
                                    closing = Some((packet, Instant::now() + MAX_RTO));
                                }
                            }
                            continue;
                        }
                        if lane > 0 && !negotiate { continue; }
                        let replace = *kind == ((TrafficLane::Video as u8) << 4 | KIND_REPLACE_VIDEO);
                        *kind = if replace { KIND_DATA } else { *kind & 0xf };
                        let (reasm, ack_timer) = &mut lanes[lane];
                        match Segment::parse(&datagram) {
                            Some(Segment::Data { frame, idx, count, payload }) => {
                                if replace && id_before(reasm.next_id, frame) {
                                    if !valid_chunk(idx, count, payload.len()) { continue; }
                                    reasm.supersede_before(frame);
                                }
                                if disposable(lane) {
                                    if count == 0 || count > AUDIO_MAX_CHUNKS || idx >= count || payload.len() > SEND_CHUNK { continue; }
                                    if id_before(reasm.next_id, frame) {
                                        reasm.current = None;
                                        reasm.next_id = frame;
                                    }
                                    reasm.feed(frame, idx, count, payload);
                                    if let Some(media) = reasm.next_delivered() {
                                        if !lifecycle::deliver(&tx, media, reader_cancel) { return; }
                                    }
                                    continue;
                                }
                                ack_timer.last_data = Instant::now();
                                let outcome = reasm.feed(frame, idx, count, payload);
                                if outcome.gap && !ack_timer.pending && lane == TrafficLane::Video as usize
                                    && reader_link.has_secondary(ack_timer.last_data) {
                                    // A faster path can overtake adjacent video fragments. Bound
                                    // the wait from the first hole, never from the latest arrival.
                                    ack_timer.reorder_until = Some(ack_timer.last_data + Duration::from_millis(2));
                                }
                                ack_timer.pending |= outcome.gap || outcome.dup;
                                // A completed frame's ACK is sent unconditionally, limiter be
                                // damned: it is the one ACK that releases the sender's window,
                                // and in a burst the last chunk can land inside the limiter's
                                // 5 ms shadow — skipping it there wedged both sides forever
                                // (observed: sender pinned at MIN_CWND re-sending frame 0 on
                                // every RTO, receiver silently discarding the duplicates).
                                // Rate-limited gaps and duplicates retain their deadline,
                                // even if no more data arrives after this packet.
                                if outcome.completed
                                    || ((outcome.gap || outcome.dup) && ack_timer.due(Instant::now(), true).is_some())
                                {
                                    reasm.write_ack(AckReason::Arrival, lane, &mut ack);
                                    let _ = reader_link.send(&ack);
                                    ack_timer.sent(Instant::now());
                                    acks_out += 1;
                                }
                                // Completed frames go to the session in order.
                                while let Some(complete) = reasm.next_delivered() {
                                    if !lifecycle::deliver(&tx, complete, reader_cancel) {
                                        // The async side is gone; the session is over.
                                        return;
                                    }
                                }
                            }
                            Some(Segment::Ack { cum, entries }) => {
                                // Forwarded, not acted on here: the sender owns flight state.
                                if !lifecycle::deliver(&reader_to_sender, (lane, ToSender::Ack { cum, entries }), reader_cancel) {
                                    return;
                                }
                            }
                            Some(Segment::AckRequest) => {
                                reasm.write_ack(AckReason::Refresh, lane, &mut ack);
                                let _ = reader_link.send(&ack);
                                ack_timer.sent(Instant::now());
                                acks_out += 1;
                            }
                            None => {
                                // Not one of ours (too short, unknown kind, absurd counts). A
                                // stale or foreign datagram is not a reason to end a session.
                            }
                        }
                    }
                    Ok(None) => {
                        if now >= watch.due && closing.is_none()
                            && !watch.on_silence(now, &reader_state, &*reader_link)
                        {
                            log::info!("nearlink stream: forwarded peer stopped answering");
                            return;
                        }
                    }
                    Err(error) => {
                        // The engine reports timeouts as Ok(None); only a real socket error
                        // reaches here. Ending the stream silently would leave the session's
                        // 10054 as the only evidence, so name the link failure where it happens.
                        log::warn!("nearlink stream: link receive failed: {error}");
                        break;
                    }
                }
            }
        })?;

        // The guard also cancels the reader if spawning the sender fails.
        let sender = Sender::new(paths.clone(), cancel.clone());
        let desktop_pacing = sender.desktop_pacing.clone();
        let ack_progress = sender.ack_progress.clone();
        let negotiated = lanes_ready.clone();
        let sender_state = state.clone();
        let sender_guard = CancelOnDrop(cancel.clone());
        std::thread::Builder::new().name("nearlink-sender".into()).spawn(move || {
            let _guard = sender_guard;
            sender.run(srx, negotiated, negotiate.then_some(&sender_state));
        })?;

        Ok(Self {
            link, paths, rx, tx: stx, codec: BytesCodec::new(), state, local,
            budget: SendBudget::new(SEND_BUFFER_BYTES, SEND_BUFFER_FRAMES),
            control_reserve: SendBudget::new(256 * 1024, CONTROL_RESERVE_FRAMES),
            ack_progress,
            lanes_ready,
            preview_ready,
            desktop_pacing,
            cancel, send_timeout: 0,
        })
    }

    /// The underlying link, for the few callers that need its measurements.
    pub fn link(&self) -> &Arc<L> {
        &self.link
    }

    /// The authenticated desktop session can reach its sender even when a
    /// parked Link is bridged through a loopback socket.
    pub fn desktop_pacing(&self) -> Arc<AtomicBool> {
        self.desktop_pacing.clone()
    }

    /// Keep the background rendezvous heartbeat alive until a transferred
    /// stream closes. The waiter must not keep the stream itself alive.
    pub fn closed(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        self.cancel.clone().cancelled_owned()
    }

    /// Sends one whole message, framed exactly as the TCP transport would frame it.
    ///
    /// Returns once the frame is queued for the wire — like a TCP write returning after the kernel
    /// accepts the bytes, not after the peer has them. Order is the queue's order; delivery is the
    /// reliability layer's problem.
    pub async fn send_bytes(&mut self, bytes: Bytes) -> ResultType<()> {
        self.write_frame(bytes, false, TrafficLane::Control, None).await
    }

    /// Complete after the last chunk first enters the link. The owned write can be
    /// polled alongside reads; retransmission and congestion control stay on the worker.
    pub fn send_paced(&self, msg: &impl protobuf::Message) -> ResultType<futures::future::BoxFuture<'static, ResultType<()>>> {
        self.send_picture(msg, None)
    }

    pub fn send_picture(&self, msg: &impl protobuf::Message, independent_display: Option<i32>) -> ResultType<futures::future::BoxFuture<'static, ResultType<()>>> {
        let bytes = Bytes::from(msg.write_to_bytes()?);
        let lane = TrafficLane::message(msg, &bytes);
        Ok(Box::pin(self.write_frame(bytes, true, lane, independent_display)))
    }

    /// Ordinary ordered admission, with no mutable stream borrow held while it waits.
    pub fn queue_message(&self, msg: &impl protobuf::Message) -> ResultType<futures::future::BoxFuture<'static, ResultType<()>>> {
        let bytes = Bytes::from(msg.write_to_bytes()?);
        let lane = TrafficLane::message(msg, &bytes);
        Ok(Box::pin(self.write_frame(bytes, false, lane, None)))
    }

    pub fn queue_preview(&self, msg: &impl protobuf::Message) -> ResultType<futures::future::BoxFuture<'static, ResultType<()>>> {
        let bytes = Bytes::from(msg.write_to_bytes()?);
        let lane = if self.lanes_ready.load(Ordering::Acquire) && self.preview_ready.load(Ordering::Acquire)
            && bytes.len() + 4 <= SEND_CHUNK * 8 { PREVIEW } else { TrafficLane::Video as usize };
        Ok(Box::pin(self.write_lane(bytes, false, lane, None)))
    }

    fn write_frame(&self, bytes: Bytes, paced: bool, class: TrafficLane, independent_display: Option<i32>) -> impl std::future::Future<Output = ResultType<()>> + Send + 'static {
        self.write_lane(bytes, paced, class as usize, independent_display)
    }

    fn write_lane(&self, bytes: Bytes, paced: bool, lane: usize, independent_display: Option<i32>) -> impl std::future::Future<Output = ResultType<()>> + Send + 'static {
        let ready = self.lanes_ready.load(Ordering::Acquire);
        // Oversized audio from a different codec can still use reliable framing.
        let lane = if lane == TrafficLane::Audio as usize && bytes.len().saturating_add(4) > SEND_CHUNK * usize::from(AUDIO_MAX_CHUNKS) {
            TrafficLane::Control as usize
        } else { lane };
        let expires = (ready && disposable(lane)).then(|| Instant::now() + AUDIO_LIFETIME);
        let budget = if ready && lane <= 1 && bytes.len() + 4 <= 256 * 1024 {
            self.control_reserve.clone()
        } else { self.budget.clone() };
        let mut codec = self.codec;
        let tx = self.tx.clone();
        let cancel = self.cancel.clone();
        let send_timeout = self.send_timeout;
        async move {
            // Reject before copying. Reserve the largest BytesCodec header (four bytes), so its
            // variable-width framing remains defined in one place, including raw mode.
            if bytes.len() > MAX_FRAME_BYTES {
                return Err(frame_too_large(bytes.len()));
            }
            let admission = async {
                let reservation = budget.reserve((bytes.len() + 4) as u32).await;
                let framed = codec.frame(bytes)?;
                if framed.len() > MAX_FRAME_BYTES {
                    return Err(frame_too_large(framed.len()));
                }
                // An empty raw write has no bytes to deliver and must not pin an unacknowledgeable
                // zero-chunk frame. An empty framed message still has its normal codec header.
                if framed.is_empty() {
                    return Ok(());
                }
                let mut frame = reservation.frame(framed);
                frame.expires = expires;
                frame.replaceable_display = independent_display;
                let first_sent = paced.then(|| {
                    let (sent, wait) = tokio::sync::oneshot::channel();
                    frame.first_sent = Some(sent);
                    wait
                });
                tx.send((lane, ToSender::Frame(frame))).await.map_err(|_| send_queue_closed())?;
                if let Some(wait) = first_sent {
                    wait.await.map_err(|_| send_queue_closed())?;
                }
                Ok(())
            };
            let send = async {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Err(send_queue_closed()),
                    result = admission => result,
                }
            };
            if let Some(expires) = expires {
                tokio::time::timeout_at(expires.into(), send).await.unwrap_or(Ok(()))
            } else if send_timeout == 0 {
                send.await
            } else {
                tokio::time::timeout(Duration::from_millis(send_timeout), send)
                    .await.map_err(|_| Error::new(ErrorKind::TimedOut, "nearlink transport: send budget deadline elapsed"))?
            }
        }
    }

    /// Sends bytes that are not a framed message.
    ///
    /// Identical to [`NearlinkStream::send_bytes`] apart from the secretbox step on the TCP
    /// transport, which is skipped here because the link already encrypts. Kept as a separate
    /// function so call sites read the same as they do for the other transports.
    pub async fn send_raw(&mut self, bytes: Vec<u8>) -> ResultType<()> {
        self.send_bytes(Bytes::from(bytes)).await
    }

    /// Sends one protobuf message, as the other transports do.
    pub async fn send(&mut self, msg: &impl protobuf::Message) -> ResultType<()> {
        self.queue_message(msg)?.await
    }

    /// Receives one message, waiting at most `ms`.
    ///
    /// `None` means "nothing arrived in time, or the link is gone" — exactly what the TCP transport
    /// reports, and deliberately not improved on here: callers already distinguish the two cases
    /// with [`NearlinkStream::rx_progress`].
    pub async fn next_timeout(&mut self, ms: u64) -> Option<Result<BytesMut, io::Error>> {
        let mut frame = match tokio::time::timeout(Duration::from_millis(ms), self.rx.recv()).await {
            Ok(Some(frame)) => frame,
            Ok(None) | Err(_) => return None,
        };
        // Every channel item is one complete frame, so one decode finishes the job.
        match self.codec.decode(&mut frame) {
            Ok(Some(payload)) => Some(Ok(payload)),
            Ok(None) => Some(Err(short_frame())),
            Err(e) => Some(Err(e)),
        }
    }

    /// Receives one message, waiting until one arrives or the link ends.
    pub async fn next(&mut self) -> Option<Result<BytesMut, io::Error>> {
        let mut frame = self.rx.recv().await?;
        match self.codec.decode(&mut frame) {
            Ok(Some(payload)) => Some(Ok(payload)),
            Ok(None) => Some(Err(short_frame())),
            Err(e) => Some(Err(e)),
        }
    }

    /// Switches to pass-through: the tunnel uses (port forwarding, IPC) send and receive payloads
    /// with no frame header, and the codec is what knows that.
    pub fn set_raw(&mut self) {
        self.codec.set_raw();
    }

    /// Only the server that owns the forwarded socket probes. A quiet healthy
    /// tunnel retains its ordinary application idle policy.
    pub fn watch_forwarded_peer(&self) {
        self.state.watch_forward.store(true, Ordering::Relaxed);
    }

    /// Accepted and ignored. See the module documentation: nearlink encrypts the link, so applying
    /// RustDesk's secretbox as well would buy nothing and add a second thing to keep correct.
    ///
    /// Logged once at debug level so that a reader of a session log can see the encryption in use is
    /// the link's, not this layer's.
    pub fn set_key<K>(&mut self, _key: K) {
        log::debug!("nearlink transport: ignoring the session secretbox key; the link is already AEAD-encrypted");
    }

    /// Bounds queue admission (budget plus channel), not acknowledgement by the peer. As on TCP,
    /// zero disables this deadline. A cancelled/timed-out admission releases its reservation.
    pub fn set_send_timeout(&mut self, ms: u64) {
        self.send_timeout = ms;
    }

    /// Always true: the link authenticates the peer and encrypts every frame. Callers use this to
    /// decide whether they may send secrets, and the answer is yes.
    pub fn is_secured(&self) -> bool {
        true
    }

    /// Segments received so far, duplicates included. Unlike the TCP transport this can answer,
    /// because each datagram is a discrete message rather than a byte stream.
    pub fn rx_progress(&self) -> Option<u64> {
        Some(self.state.progress.load(Ordering::Relaxed))
    }

    /// Payload accepted and not yet cumulatively acknowledged. See [`Stream::queued_bytes`].
    pub fn queued_bytes(&self) -> usize {
        SEND_BUFFER_BYTES.saturating_sub(self.budget.available_bytes())
            + (256 * 1024usize).saturating_sub(self.control_reserve.available_bytes())
    }

    /// One bridge can wait for cumulative progress while still receiving data.
    /// A stored permit covers an ACK between checking queued_bytes and sleeping.
    /// Wakeups coalesce, so the bridge always rechecks the actual queue depth.
    pub fn ack_progress(&self) -> Arc<Notify> {
        self.ack_progress.clone()
    }

    /// The address this end is bound to.
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// The link's own measurements, for the UI's path description.
    ///
    /// `is_ipv6` and `rtt_ms` come from the engine, so the interface can say "direct" and the
    /// diagnostics can say which family and how fast -- without this module inventing a second
    /// notion of path quality.
    pub fn metrics(&self) -> nearlink_engine::LinkMetrics {
        self.paths.metrics()
    }
}

impl<L: PacketLink> Drop for NearlinkStream<L> {
    fn drop(&mut self) {
        if !self.cancel.is_cancelled() {
            self.state.local_close.store(true, Ordering::Release);
            self.cancel.cancel();
        }
    }
}

/// What became of one fed segment.
struct FeedOutcome {
    /// A frame finished reassembling and is ready for the session.
    completed: bool,
    /// A chunk arrived above a hole in the frame being reassembled: the sender should hear now.
    gap: bool,
    /// A segment for a frame that is already delivered. The sender is retransmitting into the
    /// void — almost always because our cumulative ACK was lost — and it must be answered, or a
    /// wedged sender stays wedged forever.
    dup: bool,
}

/// Receiver-side reassembly by frame identifier.
///
/// Frames are delivered strictly in id order. Chunks for frames beyond the current one are kept,
/// bounded by bytes and count, so the sender's window can run ahead of the receiver's current
/// frame without its transmissions being wasted.
struct Reassembler {
    next_id: u32,
    current: Option<PartialFrame>,
    future: BTreeMap<u32, PartialFrame>,
    /// Bytes actually buffered in `future` frames (received chunks only).
    future_bytes: usize,
    /// Completed frames waiting to be handed to the session channel.
    delivered: VecDeque<BytesMut>,
}

enum AckReason {
    Arrival,
    Refresh,
}

// Receive-side repair timers must depend on data progress, not socket silence.
// ACK traffic can stay continuous while a missing picture tail blocks delivery.
struct AckTimer {
    last_ack: Instant,
    last_data: Instant,
    reorder_until: Option<Instant>,
    pending: bool,
}

impl AckTimer {
    fn new(now: Instant) -> Self {
        Self { last_ack: now, last_data: now, reorder_until: None, pending: false }
    }

    fn next(&self, in_progress: bool) -> Option<(Instant, AckReason)> {
        if self.pending {
            let deadline = self.last_ack + ACK_MIN_INTERVAL;
            Some((self.reorder_until.unwrap_or(deadline).max(deadline), AckReason::Arrival))
        } else if in_progress {
            Some((self.last_ack.max(self.last_data) + ACK_REFRESH, AckReason::Refresh))
        } else {
            None
        }
    }

    fn due(&self, now: Instant, in_progress: bool) -> Option<AckReason> {
        self.next(in_progress).and_then(|(deadline, reason)| (now >= deadline).then_some(reason))
    }

    fn read_timeout(&self, now: Instant, in_progress: bool, slice: Duration) -> Duration {
        self.next(in_progress).map_or(slice,
            // Socket read timeouts reject zero; the deadline may pass between checks.
            |(deadline, _)| deadline.saturating_duration_since(now).clamp(Duration::from_millis(1), slice))
    }

    fn sent(&mut self, now: Instant) {
        self.last_ack = now;
        self.reorder_until = None;
        self.pending = false;
    }
}

fn valid_chunk(idx: u16, count: u16, len: usize) -> bool {
    idx < count && usize::from(count) <= MAX_FRAME_BYTES.div_ceil(SEND_CHUNK)
        && len <= SEND_CHUNK && usize::from(idx) * SEND_CHUNK + len <= MAX_FRAME_BYTES
}

struct PartialFrame {
    count: u16,
    // In-order fragments go straight into the buffer delivered to the decoder.
    prefix: BytesMut,
    next: u16,
    pending: BTreeMap<u16, Vec<u8>>,
    observed_end: u16,
    received: u16,
    bytes: usize,
}

impl PartialFrame {
    fn new(count: u16) -> Self {
        Self {
            count, prefix: BytesMut::new(), next: 0, pending: BTreeMap::new(),
            observed_end: 0, received: 0, bytes: 0,
        }
    }

    fn insert(&mut self, idx: u16, payload: &[u8], head: bool) -> bool {
        if idx < self.next {
            return false;
        }
        if idx == self.next {
            if idx == 0 {
                // Do not let a single fragment reserve a whole speculative frame.
                let cap = if head { 256 * 1024 } else { SEND_CHUNK };
                self.prefix.reserve((usize::from(self.count - 1) * SEND_CHUNK + payload.len()).min(cap));
            }
            self.prefix.extend_from_slice(payload);
            self.next += 1;
            while !self.pending.is_empty() {
                let Some(bytes) = self.pending.remove(&self.next) else { break };
                self.prefix.extend_from_slice(&bytes);
                self.next += 1;
            }
        } else if let std::collections::btree_map::Entry::Vacant(entry) = self.pending.entry(idx) {
            entry.insert(payload.to_vec());
        } else {
            return false;
        }
        self.bytes += payload.len();
        self.received += 1;
        self.observed_end = self.observed_end.max(idx + 1);
        self.next == self.count
    }

    /// Keep the full wire width, reporting only the holes below the observed end.
    fn append_missing(&self, packet: &mut Vec<u8>, end: usize) {
        let start = packet.len();
        packet.resize(start + usize::from(self.count).div_ceil(8), 0);
        let bitmap = &mut packet[start..];
        for i in usize::from(self.next)..end {
            bitmap[i / 8] |= 1 << (7 - i % 8);
        }
        for &idx in self.pending.keys() {
            let i = usize::from(idx);
            bitmap[i / 8] &= !(1 << (7 - i % 8));
        }
    }
}

impl Reassembler {
    fn new() -> Self {
        Self { next_id: 0, current: None, future: BTreeMap::new(), future_bytes: 0, delivered: VecDeque::new() }
    }

    fn in_progress(&self) -> bool {
        // A completed head is delivered or promoted in feed().
        self.current.is_some() || !self.future.is_empty()
    }

    fn enough_later_chunks(&self) -> bool {
        self.future.values().take(HEAD_GAP_THRESHOLD)
            .map(|frame| usize::from(frame.received)).sum::<usize>() >= HEAD_GAP_THRESHOLD
    }

    /// Takes one completed frame for the session, oldest first.
    fn next_delivered(&mut self) -> Option<BytesMut> {
        self.delivered.pop_front()
    }

    // An independent picture only supersedes older frames. Later pictures may
    // already have arrived and been acknowledged on this lane.
    fn supersede_before(&mut self, frame: u32) {
        self.current = None;
        self.next_id = frame;
        let bytes = &mut self.future_bytes;
        self.future.retain(|&id, partial| {
            if id_before(id, frame) {
                *bytes -= partial.bytes;
                false
            } else {
                true
            }
        });
        self.promote();
    }

    fn promote(&mut self) {
        while let Some(next) = self.future.remove(&self.next_id) {
            self.future_bytes -= next.bytes;
            if next.next != next.count {
                self.current = Some(next);
                break;
            }
            self.delivered.push_back(next.prefix);
            self.next_id = self.next_id.wrapping_add(1);
        }
    }

    fn feed(&mut self, frame: u32, idx: u16, count: u16, payload: &[u8]) -> FeedOutcome {
        let mut outcome = FeedOutcome { completed: false, gap: false, dup: false };
        if !valid_chunk(idx, count, payload.len()) {
            return outcome;
        }
        if id_before(frame, self.next_id) {
            // Already delivered; a duplicate of something the sender never heard acknowledged.
            outcome.dup = true;
            return outcome;
        }
        if frame == self.next_id {
            let f = self.current.get_or_insert_with(|| PartialFrame::new(count));
            if f.count != count {
                // The same frame id declared two different sizes: believe the first, drop the rest.
                return outcome;
            }
            let done = f.insert(idx, payload, true);
            outcome.gap = !done && (f.received < f.observed_end || !self.future.is_empty());
            if done {
                outcome.completed = true;
                let f = self.current.take().unwrap();
                self.delivered.push_back(f.prefix);
                self.next_id = self.next_id.wrapping_add(1);
                self.promote();
            }
        } else {
            // Count the incoming chunk once. At the frame limit, filling holes
            // in a frame already admitted must still be possible.
            if self.future_bytes + payload.len() > MAX_FRAME_BYTES {
                return outcome;
            }
            let full = self.future.len() >= MAX_FUTURE_FRAMES;
            let f = match self.future.entry(frame) {
                std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::btree_map::Entry::Vacant(e) => {
                    if full {
                        return outcome;
                    }
                    e.insert(PartialFrame::new(count))
                }
            };
            if f.count != count {
                return outcome;
            }
            let previous = f.bytes;
            f.insert(idx, payload, false);
            self.future_bytes += f.bytes - previous;
            // First transmissions are ordered. A later frame makes the earlier frame's missing
            // tail eligible for repair, even if the later frame itself arrived intact.
            // With no head at all, wait for distinct overtaking chunks before spending
            // the ACK interval on a repair. The idle refresh handles a lone later packet.
            outcome.gap = self.current.is_some() || self.enough_later_chunks();
        }
        outcome
    }

    #[cfg(test)]
    fn ack_packet(&self, reason: AckReason) -> Vec<u8> {
        let mut packet = Vec::new();
        self.write_ack(reason, 0, &mut packet);
        packet
    }

    /// Keep the bitmap length understood by existing senders. While data is arriving, only
    /// holes below an observed chunk are losses. A later frame or an idle refresh can also
    /// identify a lost tail. The head of the line gets first use of the datagram budget.
    fn write_ack(&self, reason: AckReason, lane: usize, packet: &mut Vec<u8>) {
        packet.clear();
        packet.push(KIND_ACK | (lane as u8) << 4);
        packet.extend_from_slice(&self.next_id.to_be_bytes());
        let count_at = packet.len();
        packet.extend_from_slice(&0u16.to_be_bytes());
        let mut entries = 0u16;
        if self.current.is_none() && !self.future.is_empty()
            && (matches!(reason, AckReason::Refresh) || self.enough_later_chunks())
        {
            packet.extend_from_slice(&self.next_id.to_be_bytes());
            packet.extend_from_slice(&1u16.to_be_bytes());
            packet.extend_from_slice(&MISSING_HEAD_BITMAP);
            entries += 1;
        }
        if self.future.is_empty() && self.current.is_none() {
            return;
        }
        // A wrapped frame zero is newer than MAX, even though BTreeMap sorts it first.
        let future = self.future.range(self.next_id..).chain(self.future.range(..self.next_id));
        let newest = future.clone().next_back().map_or(self.next_id, |(&id, _)| id);
        let head = self.current.as_ref().map(|frame| (self.next_id, frame));
        for (id, frame) in head.into_iter().chain(future.map(|(&id, f)| (id, f))) {
            let end = if id != newest || matches!(reason, AckReason::Refresh) {
                usize::from(frame.count)
            } else {
                usize::from(frame.observed_end)
            };
            let bitmap_bytes = usize::from(frame.count).div_ceil(8);
            // A data chunk already fits a single encrypted Link packet on every supported path.
            if usize::from(frame.received) == end || packet.len() + 6 + bitmap_bytes > SEND_CHUNK {
                continue;
            }
            packet.extend_from_slice(&id.to_be_bytes());
            packet.extend_from_slice(&(bitmap_bytes as u16).to_be_bytes());
            frame.append_missing(packet, end);
            entries += 1;
            if usize::from(entries) == MAX_ACK_ENTRIES {
                break;
            }
        }
        packet[count_at..count_at + 2].copy_from_slice(&entries.to_be_bytes());
    }
}

/// Sender-side flight bookkeeping.
struct Sender<L: PacketLink = nearlink_engine::Link> {
    link: Arc<L>,
    lane: u8,
    desktop_pacing: Arc<AtomicBool>,
    ack_progress: Arc<Notify>,
    cancel: CancellationToken,
    next_id: u32,
    flight: VecDeque<FlightFrame>,
    // The link consumes each datagram synchronously. Reuse its storage for repairs too.
    segment: Vec<u8>,
    /// Bytes of frames in `flight` that have been transmitted and not acknowledged.
    unacked: usize,
    cwnd: usize,
    /// When the window last shrank. Multiplicative decrease happens only on RTO stalls and is
    /// rate-limited to one halving per interval, so one stall cannot cost the window twice.
    last_shrink: Instant,
    rto: Duration,
    /// Round trip of small, individually acknowledged frames. Some established Links
    /// have no explicit RTT sample. Their cumulative ACKs still measure the path.
    small_ack_rtt: Option<Duration>,
    // A separate video lane can carry nothing but fragmented pictures. Time the
    // last datagram of a clean picture for edge probes only. This includes any
    // remaining serialization delay, so never feed it into congestion backoff.
    video_tail_rtt: Option<(Instant, Duration)>,
}

struct FlightFrame {
    id: u32,
    data_kind: u8,
    frame: OutboundFrame,
    chunks: u16,
    /// Next chunk never transmitted (the pacing position).
    next_chunk: u16,
    /// Last time this frame was sent to or re-sent (any chunk); drives the fallback RTO.
    last_activity: Instant,
    last_bitmap_retx: Instant,
    previous_holes: Vec<u8>,
    // A second unanswered timeout must still recover with a cumulative-only peer.
    timeout_probe_sent: bool,
    small_probes: u8,
    early_copy_sent: bool,
    desktop_probe_sent: bool,
    // Fragment indices from one receiver report, in transmission order.
    repair: VecDeque<u16>,
    retransmitted: bool,
}

impl FlightFrame {
    fn send_repairs<L: PacketLink>(&mut self, link: &L, segment: &mut Vec<u8>, cancel: &CancellationToken, budget: usize) -> usize {
        let mut sent = 0;
        while sent < budget {
            let Some(&idx) = self.repair.front() else { break };
            if cancel.is_cancelled()
                || !repair_segment(link, segment, self.data_kind, self.id, idx, self.chunks, chunk_at(&self.frame.data, usize::from(idx)))
            {
                break;
            }
            self.repair.pop_front();
            sent += 1;
        }
        if sent > 0 {
            self.last_activity = Instant::now();
            self.last_bitmap_retx = self.last_activity;
            self.retransmitted = true;
        }
        sent
    }
}

impl<L: PacketLink> Sender<L> {
    fn new(link: Arc<L>, cancel: CancellationToken) -> Self {
        let link_rtt = link.metrics().rtt_ms;
        let rto = clamp_rto(link_rtt);
        Self {
            link,
            lane: 0,
            desktop_pacing: Arc::new(AtomicBool::new(false)),
            ack_progress: Arc::new(Notify::new()),
            cancel,
            next_id: 0,
            flight: VecDeque::new(),
            segment: Vec::new(),
            unacked: 0,
            cwnd: INITIAL_CWND,
            last_shrink: Instant::now() - CWND_SHRINK_INTERVAL,
            rto,
            small_ack_rtt: link_rtt.map(|ms| Duration::from_millis(ms.into())),
            video_tail_rtt: None,
        }
    }

    fn run(
        self, mut rx: mpsc::Receiver<(usize, ToSender)>,
        negotiated: Arc<AtomicBool>, state: Option<&StreamState>,
    ) {
        let cancel = self.cancel.clone();
        let desktop = self.desktop_pacing.clone();
        let mut lanes: [Sender<L>; LANES] = std::array::from_fn(|index| {
            let mut sender = Self::new(self.link.clone(), cancel.clone());
            sender.lane = index as u8;
            sender.desktop_pacing = desktop.clone();
            sender.ack_progress = self.ack_progress.clone();
            sender
        });
        lanes[0] = self;
        let mut handoff = LaneHandoff::default();
        let trace = std::env::var("ND_STREAM_TRACE").is_ok();
        let mut pacing = pacing::PacingClock::default();
        #[cfg(windows)]
        let mut timer = None;
        let (mut firsts, mut copies, mut retxs, mut acks_in, mut last_trace) = (0u64, 0u64, 0u64, 0u64, Instant::now());
        while !cancel.is_cancelled() {
            if trace && last_trace.elapsed() >= Duration::from_millis(300) {
                last_trace = Instant::now();
                eprintln!(
                    "tx: flight={} front={:?} unacked={} cwnd={} rto={:?} next_id={} firsts={} copies={} retxs={} acks_in={}",
                    lanes.iter().map(|l| l.flight.len()).sum::<usize>(),
                    lanes[0].flight.front().map(|f| (f.id, f.chunks, f.next_chunk)),
                    lanes.iter().map(|l| l.unacked).sum::<usize>(),
                    lanes[0].cwnd,
                    lanes[0].rto,
                    lanes[0].next_id,
                    firsts,
                    copies,
                    retxs,
                    acks_in
                );
            }
            if lanes.iter().all(|lane| lane.flight.is_empty()) {
                pacing = pacing::PacingClock::default();
                #[cfg(windows)]
                drop(timer.take());
                // Nothing queued, nothing in flight: park until there is. This is the common
                // state of an interactive session, and a busy loop here would be a bug.
                let msg = futures::executor::block_on(async {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => None,
                        msg = rx.recv() => msg,
                    }
                });
                match msg {
                    Some((lane, msg)) => handoff.route(&mut lanes, lane, msg, negotiated.load(Ordering::Acquire)),
                    None => break,
                }
            }
            for _ in 0..SEND_QUEUE_DEPTH {
                let Ok((lane, msg)) = rx.try_recv() else { break };
                if matches!(msg, ToSender::Ack { .. }) {
                    acks_in += 1;
                }
                handoff.route(&mut lanes, lane, msg, negotiated.load(Ordering::Acquire));
            }
            if lanes.iter().all(|lane| lane.flight.is_empty()) {
                continue;
            }
            let ticks = pacing.ticks(Instant::now());
            let mut burst = if desktop.load(Ordering::Relaxed) {
                DESKTOP_PACING_BURST * ticks
            } else { PACING_BURST * ticks.min(1) };
            let bulk_pending = !lanes[3].flight.is_empty();
            for index in [0, 1, PREVIEW, 2, 3] {
                let lane = &mut lanes[index];
                if disposable(index) {
                    let now = Instant::now();
                    while lane.flight.front().is_some_and(|f| f.frame.expires.is_some_and(|end| now >= end)) {
                        let expired = lane.flight.pop_front().unwrap();
                        lane.unacked = lane.unacked.saturating_sub((usize::from(expired.next_chunk) * SEND_CHUNK).min(expired.frame.data.len()));
                    }
                }
                if lane.flight.is_empty() { continue; }
                let reserved = usize::from(lane.lane == TrafficLane::Video as u8 && bulk_pending);
                let mut available = burst.saturating_sub(reserved);
                if desktop.load(Ordering::Relaxed) && (index == TrafficLane::Video as usize
                    || (index == 0 && lane.flight.front().is_some_and(|frame| frame.chunks > 1))) {
                    available = available.min(lane.link.video_burst() * ticks);
                }
                let sent = lane.pace_burst(available);
                burst -= sent;
                firsts += sent as u64;
                if disposable(index) {
                    while lane.flight.front().is_some_and(|f| f.next_chunk == f.chunks) {
                        let done = lane.flight.pop_front().unwrap();
                        lane.unacked = lane.unacked.saturating_sub(done.frame.data.len());
                    }
                } else {
                    retxs += lane.pace_large_repairs(ticks) as u64;
                    copies += lane.pace_small_copies(Instant::now()) as u64;
                    retxs += lane.check_rto() as u64;
                }
            }
            #[cfg(windows)]
            timer.get_or_insert_with(windows_timer::SessionTimer::new).sleep(SENDER_TICK);
            #[cfg(not(windows))]
            std::thread::sleep(SENDER_TICK);
        }
        // Only the local owner initiates close. Never block the async runtime
        // in Drop, and never wait for a reply or retransmit on a closed Link.
        if state.is_some_and(|s| s.local_close.load(Ordering::Acquire)) {
            let last = stream_fin(RELIABLE_LANES.map(|i| lanes[i].next_id));
            let _ = lanes[0].link.send(&last);
        }
    }

    fn handle(&mut self, msg: ToSender) {
        match msg {
            ToSender::Frame(frame) => {
                let supersedes = self.lane == TrafficLane::Video as u8 && frame.replaceable_display.is_some()
                    && !self.flight.is_empty() && self.flight.iter().all(|previous| {
                        previous.frame.first_sent.is_none() && previous.frame.replaceable_display == frame.replaceable_display
                    });
                if supersedes {
                    self.flight.clear();
                    self.unacked = 0;
                }
                let chunks = frame.data.len().div_ceil(SEND_CHUNK) as u16;
                let id = self.next_id;
                self.next_id = self.next_id.wrapping_add(1);
                let now = Instant::now();
                self.flight.push_back(FlightFrame {
                    id,
                    data_kind: self.lane << 4 | if supersedes { KIND_REPLACE_VIDEO } else { KIND_DATA },
                    frame,
                    chunks,
                    next_chunk: 0,
                    last_activity: now,
                    last_bitmap_retx: now - RETRANSMIT_MIN_INTERVAL,
                    previous_holes: Vec::new(),
                    timeout_probe_sent: false,
                    small_probes: 0,
                    early_copy_sent: false,
                    desktop_probe_sent: false,
                    repair: VecDeque::new(),
                    retransmitted: false,
                });
            }
            ToSender::Ack { cum, entries } => self.on_ack(cum, entries),
        }
    }

    fn pace_large_repairs(&mut self, ticks: usize) -> usize {
        let budget = REPAIR_CHUNKS_PER_TICK * ticks;
        let mut sent = 0;
        for f in &mut self.flight {
            if !f.repair.is_empty() {
                sent += f.send_repairs(&*self.link, &mut self.segment, &self.cancel, budget - sent);
                if sent == budget { break; }
            }
        }
        sent
    }

    /// First transmissions, bounded by the congestion window and a pacing burst.
    ///
    /// The window exempts the front frame deliberately: bytes of the frame at the head of the
    /// line are committed the moment its first chunk goes out, and the only thing that can ever
    /// shrink `unacked` again is that frame *completing*. A window allowed to stall the front
    /// frame mid-body therefore deadlocks against its own recovery — observed with the window
    /// collapsed to MIN_CWND (64 KiB) under a 131 KiB file block that had sent 91 of its 123
    /// chunks: the hole could never be filled, so the cum ACK could never advance, so the window
    /// could never reopen. The window governs how far ahead of the head of the line the sender
    /// may run, not whether it may finish what it started.
    #[cfg(test)]
    fn pace(&mut self, ticks: usize) -> usize {
        let burst = if self.desktop_pacing.load(Ordering::Relaxed) {
            DESKTOP_PACING_BURST * ticks
        } else {
            PACING_BURST * ticks.min(1)
        };
        self.pace_burst(burst)
    }

    fn pace_burst(&mut self, burst: usize) -> usize {
        let mut sent = 0;
        'outer: for i in 0..self.flight.len() {
            let f = &mut self.flight[i];
            while (f.next_chunk as usize) < f.chunks as usize {
                if self.cancel.is_cancelled() { return sent; }
                let sz = chunk_size(&f.frame.data, f.next_chunk as usize);
                if (i > 0 && self.unacked + sz > self.cwnd) || sent >= burst {
                    break 'outer;
                }
                if send_segment(&*self.link, &mut self.segment, f.data_kind, f.id, f.next_chunk, f.chunks, chunk_at(&f.frame.data, f.next_chunk as usize)) {
                    sent += 1;
                    self.unacked += sz;
                    f.next_chunk += 1;
                    f.last_activity = Instant::now();
                } else {
                    break 'outer;
                }
            }
            // This frame has crossed the pacing boundary. An ACK can still be in flight.
            if let Some(sent) = f.frame.first_sent.take() {
                let _ = sent.send(());
            }
        }
        sent
    }

    fn pace_small_copies(&mut self, now: Instant) -> usize {
        if self.link.redundant(now) { return 0; }
        let mut sent = 0;
        for frame in &mut self.flight {
            if self.cancel.is_cancelled() || sent == EARLY_COPIES_PER_TICK { break; }
            if frame.chunks != 1 || frame.next_chunk != 1
                || frame.frame.data.len() > EARLY_COPY_BYTES
                || frame.early_copy_sent || frame.retransmitted
            {
                continue;
            }
            let age = now.saturating_duration_since(frame.last_activity);
            if age < EARLY_COPY_DELAY || age >= self.rto { continue; }
            if send_segment(&*self.link, &mut self.segment, frame.data_kind, frame.id, 0, 1, &frame.frame.data) {
                frame.early_copy_sent = true;
                sent += 1;
                // The same frame ID gives exactly-once delivery and releases the
                // original budget once. Preserve first-send time and the RTO:
                // an ACK of this early copy is a conservative RTT upper bound,
                // unlike late probes whose delay grows with the recovery timer.
            }
        }
        sent
    }

    /// Probe a stalled desktop head/tail after two measured round trips. If the probe
    /// is also lost, the original timeout still schedules paced body recovery.
    /// Bulk traffic retains its bitmap-first timeout and second-timeout fallback.
    fn fresh_video_rtt(&self, now: Instant) -> Option<Duration> {
        let (at, rtt) = self.video_tail_rtt?;
        (now.saturating_duration_since(at) < Duration::from_secs(5)).then_some(rtt)
    }

    fn check_rto(&mut self) -> usize {
        let now = Instant::now();
        let desktop = self.desktop_pacing.load(Ordering::Relaxed);
        let rto = self.rto;
        let probe_after = self.small_ack_rtt.map(|rtt| (rtt * 2).max(ACK_REFRESH));
        let edge_probe_after = probe_after.or_else(|| self.fresh_video_rtt(now).map(|rtt| (rtt * 2).max(ACK_REFRESH)));
        let mut probe_sent = 0;
        let mut retransmitted = 0usize;
        let mut request_ack = false;
        for i in 0..self.flight.len() {
            if desktop && retransmitted >= REPAIR_CHUNKS_PER_TICK {
                break;
            }
            let f = &mut self.flight[i];
            if f.next_chunk == 0 || !f.repair.is_empty() {
                continue; // The frame is waiting for its window or already has a repair scheduled.
            }
            let age = now.duration_since(f.last_activity);
            if age > rto {
                f.small_probes = MAX_SMALL_PROBES;
                f.retransmitted = true;
                let count = if f.next_chunk > LARGE_FRAME_CHUNKS || (desktop && f.next_chunk > 1) {
                    if f.timeout_probe_sent {
                        f.repair.extend(0..f.next_chunk);
                        f.timeout_probe_sent = false;
                        f.last_activity = now;
                        continue;
                    }
                    request_ack = true;
                    f.timeout_probe_sent = true;
                    1
                } else {
                    f.next_chunk
                };
                for idx in 0..count {
                    if self.cancel.is_cancelled() { return retransmitted; }
                    if repair_segment(&*self.link, &mut self.segment, f.data_kind, f.id, idx, f.chunks, chunk_at(&f.frame.data, idx as usize)) {
                        retransmitted += 1;
                    }
                }
                f.last_activity = now;
            } else if i == 0 && desktop && f.chunks > 1 && f.next_chunk == f.chunks
                && !f.desktop_probe_sent
                && edge_probe_after.is_some_and(|delay| delay < rto && age >= delay)
            {
                // A wholly missing picture has no receiver-side repair timer. A lost
                // tail can likewise hold the last capture credit. Recover their edges
                // without waiting four RTTs just to ask for a bitmap, then another
                // timeout if that request is lost. At most two datagrams once per frame;
                // do not probe a body still being paced or restart its original deadline.
                for idx in [0, f.chunks - 1] {
                    if self.cancel.is_cancelled() { return retransmitted + probe_sent; }
                    if repair_segment(&*self.link, &mut self.segment, f.data_kind, f.id, idx, f.chunks, chunk_at(&f.frame.data, idx as usize)) {
                        probe_sent += 1;
                    }
                }
                request_ack = true;
                f.desktop_probe_sent = true;
                f.timeout_probe_sent = true;
                f.retransmitted = true;
                // A bitmap arriving in reply must remain eligible immediately: these
                // edge probes are not a repair of the receiver's reported holes.
            } else if i == 0 && f.chunks == 1 && f.small_probes < MAX_SMALL_PROBES
                && probe_after.is_some_and(|delay| {
                    let since_send = if f.small_probes == 0 {
                        age
                    } else {
                        now.duration_since(f.last_bitmap_retx.max(f.last_activity))
                    };
                    let backoff = delay * (1u32 << f.small_probes);
                    backoff < rto && since_send >= backoff
                })
            {
                // A lost video receipt can stop the peer from sending any more frames.
                // Space successive copies exponentially, preserving the original RTO deadline.
                f.small_probes += 1;
                f.retransmitted = true;
                f.last_bitmap_retx = now;
                if repair_segment(&*self.link, &mut self.segment, f.data_kind, f.id, 0, 1, &f.frame.data) {
                    probe_sent = 1;
                }
            }
        }
        if request_ack && !self.cancel.is_cancelled() {
            let _ = self.link.send(&[KIND_ACK_REQUEST | (self.lane << 4)]);
        }
        if retransmitted > 0 {
            self.rto = (self.rto * 2).min(RTO_CEILING);
            // The one congestion signal this protocol acts on: the cumulative ack stopped
            // advancing for a full RTO. Scattered chunk loss never reaches here — the bitmap
            // repair absorbs it — so random loss cannot collapse the window (see the cwnd
            // constants for why that matters).
            if Instant::now().duration_since(self.last_shrink) >= CWND_SHRINK_INTERVAL {
                self.cwnd = (self.cwnd / 2).max(MIN_CWND);
                self.last_shrink = Instant::now();
            }
        }
        retransmitted + probe_sent
    }

    fn on_ack(&mut self, cum: u32, entries: Vec<(u32, Vec<u8>)>) {
        let now = Instant::now();
        let mut advanced = false;
        let mut sample = None;
        while let Some(f) = self.flight.front() {
            // Ids are handed out in order, so every in-flight id is either below `cum` (done) or
            // not, with no wrap inside one session's lifetime; `id_before` names the seam.
            if id_before(f.id, cum) {
                let f = self.flight.pop_front().unwrap();
                let sent_bytes = ((f.next_chunk as usize) * SEND_CHUNK).min(f.frame.data.len());
                self.unacked = self.unacked.saturating_sub(sent_bytes);
                // A cumulative jump or a timeout/bitmap repair cannot time one frame.
                // An early tiny copy still bounds RTT from its original transmission.
                if !advanced && f.id.wrapping_add(1) == cum && f.next_chunk == f.chunks && !f.retransmitted {
                    let elapsed = now.duration_since(f.last_activity).min(RTO_CEILING);
                    if f.chunks == 1 {
                        sample = Some(elapsed);
                    } else if self.lane == TrafficLane::Video as u8 && self.small_ack_rtt.is_none()
                        && self.desktop_pacing.load(Ordering::Relaxed) {
                        let rtt = self.fresh_video_rtt(now).map_or(elapsed, |old| (old * 3 + elapsed) / 4);
                        self.video_tail_rtt = Some((now, rtt));
                    }
                }
                advanced = true;
            } else {
                break;
            }
        }
        if advanced {
            // Frame reservations have already been dropped on all acknowledged bytes.
            self.ack_progress.notify_one();
            if let Some(sample) = sample {
                self.small_ack_rtt = Some(self.small_ack_rtt.map_or(sample, |rtt| (rtt * 7 + sample) / 8));
            }
            // Any cumulative progress is capacity evidence, bitmap or no bitmap: the receiver
            // only advances past frames it genuinely received. Requiring a loss-free ACK to grow
            // meant a path with a standing hole never re-earned window at all.
            self.cwnd = (self.cwnd + CWND_GROWTH).min(MAX_CWND);
            // The link may have no keepalive RTT while application traffic is
            // flowing. An individually acknowledged first transmission also times
            // this path, including the queue that an interactive session sees.
            let measured = self.small_ack_rtt.map(|rtt| rtt.as_millis() as u32);
            self.rto = clamp_rto(measured.or_else(|| self.link.metrics().rtt_ms));
        }
        if entries.is_empty() {
            return;
        }
        // Selective retransmission of exactly what the receiver is missing, **per frame and in
        // parallel**: the ACK's entries cover every frame the receiver can see a hole in, not
        // only the head of the line, so a loss burst costs one repair round trip across all of
        // them instead of one per frame. Per-frame rate limiting stands: refreshed NACKs repeat
        // until the chunks land, and answering each refresh with a resend would multiply the
        // retransmits by the refresh rate.
        let desktop = self.desktop_pacing.load(Ordering::Relaxed);
        let repeat_after = if desktop && (self.lane == TrafficLane::Video as u8 || self.lane == TrafficLane::Control as u8) {
            self.link.metrics().rtt_ms.map(|ms| Duration::from_millis(u64::from(ms).clamp(15,180)))
        } else { None };
        for (id, bitmap) in &entries {
            let Some(i) = self.flight.iter().position(|f| f.id == *id) else {
                // Already delivered (its ack was lost) or never sent: nothing to repair.
                continue;
            };
            let f = &mut self.flight[i];
            // Only the missing head can have unknown width. Its first returned chunk
            // supplies the real count for subsequent selective repairs.
            let head_probe = *id == cum && bitmap.as_slice() == MISSING_HEAD_BITMAP;
            if !head_probe && usize::from(f.chunks).div_ceil(8) != bitmap.len() {
                continue;
            }
            if !f.repair.is_empty() { continue; }
            // A peer can describe unsent fragments. Only schedule data already put on the wire.
            let limit = usize::from(f.next_chunk).min(bitmap.len() * 8);
            let elapsed = now.duration_since(f.last_bitmap_retx);
            if let Some(rtt) = repeat_after.filter(|_| f.chunks > 1 && !head_probe) {
                // A later ACK can reveal new losses while the first repair is
                // still crossing the network. Suppress only fragments already
                // scheduled, including when ACKs arrive in reverse order.
                f.previous_holes.resize(bitmap.len(), 0);
                if elapsed >= rtt { f.previous_holes.fill(0); }
                for (index, (&reported, prior)) in bitmap.iter().zip(&mut f.previous_holes).enumerate() {
                    let mut fresh = reported & !*prior;
                    while fresh != 0 {
                        let offset = fresh.leading_zeros() as usize;
                        let idx = index * 8 + offset;
                        if idx >= limit { break; }
                        let bit = 0x80 >> offset;
                        fresh &= !bit;
                        *prior |= bit;
                        f.repair.push_back(idx as u16);
                    }
                }
            } else {
                if elapsed < RETRANSMIT_MIN_INTERVAL { continue; }
                f.repair.extend(
                    (0..limit)
                        .filter(|idx| bitmap[idx / 8] & (1 << (7 - idx % 8)) != 0)
                        .map(|idx| idx as u16),
                );
            }
            // A standby bridge slices a large picture into several small frames.
            // Repair their holes from the same per-tick budget as one large frame.
            let dense = f.chunks > LARGE_FRAME_CHUNKS && !head_probe && f.repair.len() > IMMEDIATE_REPAIR_CHUNKS;
            if !f.repair.is_empty() && (desktop || dense) {
                f.timeout_probe_sent = false;
                f.last_bitmap_retx = now;
            } else {
                f.send_repairs(&*self.link, &mut self.segment, &self.cancel, f.repair.len());
            }
        }
    }

}

/// Whether `a` is a frame id strictly before `b` on the session's ordered id line.
///
/// Ids start at 0 and increment per frame; a session would need four billion frames to reach the
/// seam, so plain comparison is what every honest trajectory takes. The helper exists so the seam
/// is a named decision rather than an anonymous `<`.
fn id_before(a: u32, b: u32) -> bool {
    a.wrapping_sub(b) > u32::MAX / 2
}

fn clamp_rto(rtt_ms: Option<u32>) -> Duration {
    rtt_ms
        .map(|r| {
            Duration::from_millis(((r as u64 * 4).clamp(MIN_RTO.as_millis() as u64, MAX_RTO.as_millis() as u64)) as u64)
        })
        .unwrap_or(MAX_RTO)
}

fn chunk_size(data: &[u8], idx: usize) -> usize {
    let start = idx * SEND_CHUNK;
    (data.len() - start).min(SEND_CHUNK)
}

fn chunk_at(data: &[u8], idx: usize) -> &[u8] {
    let start = idx * SEND_CHUNK;
    &data[start..start + chunk_size(data, idx)]
}

fn send_segment<L: PacketLink>(link: &L, seg: &mut Vec<u8>, data_kind: u8, id: u32, idx: u16, count: u16, payload: &[u8]) -> bool {
    encode_segment(seg, data_kind, id, idx, count, payload);
    link.send(seg).is_ok()
}

fn repair_segment<L: PacketLink>(link: &L, seg: &mut Vec<u8>, data_kind: u8, id: u32, idx: u16, count: u16, payload: &[u8]) -> bool {
    encode_segment(seg, data_kind, id, idx, count, payload);
    link.repair(seg).is_ok()
}

fn encode_segment(seg: &mut Vec<u8>, data_kind: u8, id: u32, idx: u16, count: u16, payload: &[u8]) {
    seg.clear();
    seg.reserve(SEGMENT_HEADER + payload.len());
    seg.push(data_kind);
    seg.extend_from_slice(&id.to_be_bytes());
    seg.extend_from_slice(&idx.to_be_bytes());
    seg.extend_from_slice(&count.to_be_bytes());
    seg.extend_from_slice(payload);
}

    /// One parsed datagram from the peer.
    enum Segment<'a> {
        Data { frame: u32, idx: u16, count: u16, payload: &'a [u8] },
        /// Cumulative frame number plus per-frame hole bitmaps.
        Ack { cum: u32, entries: Vec<(u32, Vec<u8>)> },
        AckRequest,
    }

    impl<'a> Segment<'a> {
        fn parse(d: &'a [u8]) -> Option<Self> {
            match d.first()? {
                &KIND_DATA => {
                    if d.len() < SEGMENT_HEADER {
                        return None;
                    }
                    let frame = u32::from_be_bytes([d[1], d[2], d[3], d[4]]);
                    let idx = u16::from_be_bytes([d[5], d[6]]);
                    let count = u16::from_be_bytes([d[7], d[8]]);
                    Some(Segment::Data { frame, idx, count, payload: &d[SEGMENT_HEADER..] })
                }
                &KIND_ACK => {
                    // 7 bytes is a bare cumulative ack with no hole entries — the common,
                    // healthy case, and the one that releases the sender's window.
                    if d.len() < 7 {
                        return None;
                    }
                    let cum = u32::from_be_bytes([d[1], d[2], d[3], d[4]]);
                    let n = u16::from_be_bytes([d[5], d[6]]) as usize;
                    let mut at = 7usize;
                    let mut entries = Vec::with_capacity(n.min(MAX_ACK_ENTRIES));
                    for _ in 0..n {
                        if d.len() < at + 6 {
                            return None;
                        }
                        let id = u32::from_be_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]]);
                        let len = u16::from_be_bytes([d[at + 4], d[at + 5]]) as usize;
                        if d.len() < at + 6 + len {
                            return None;
                        }
                        entries.push((id, d[at + 6..at + 6 + len].to_vec()));
                        at += 6 + len;
                    }
                    Some(Segment::Ack { cum, entries })
                }
                &KIND_ACK_REQUEST => Some(Segment::AckRequest),
                _ => None,
            }
        }
    }

fn frame_too_large(len: usize) -> anyhow::Error {
    anyhow::Error::new(Error::new(
        ErrorKind::InvalidInput,
        format!("nearlink transport: frame of {len} bytes exceeds the {MAX_FRAME_BYTES}-byte ceiling"),
    ))
}

fn send_queue_closed() -> anyhow::Error {
    anyhow::Error::new(Error::new(
        ErrorKind::NotConnected,
        "nearlink transport: the sender is gone; the session is over",
    ))
}

fn short_frame() -> io::Error {
    Error::new(ErrorKind::UnexpectedEof, "nearlink transport: a complete frame decoded to nothing")
}

#[cfg(test)]
#[path = "nearlink_stream/tests.rs"]
mod tests;
