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

use lifecycle::{CancelOnDrop, OutboundFrame, SendBudget};
use crate::{bytes_codec::BytesCodec, ResultType};
use bytes::{Bytes, BytesMut};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Error, ErrorKind};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_util::codec::{Decoder, Encoder};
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

/// Hole bitmaps carried by one ACK, at most. Bounds the ACK datagram: each entry is a frame id
/// plus at most ~16 bytes of bitmap for a file-block-sized frame, so 24 entries stay well inside
/// the engine's 1200-byte datagram ceiling.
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
const SEND_QUEUE_DEPTH: usize = 128;

/// Total encoded payload retained across the channel and retransmit queue, plus a conservative
/// four-byte framing allowance per frame. The separate frame limit also bounds tiny-frame metadata.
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
const SENDER_TICK: Duration = Duration::from_millis(1);

/// Minimum time between ACKs the receiver sends for the same state.
///
/// Answering every arrival would be too many; this still reports a burst's gaps quickly enough
/// that the sender's retransmits are bitmap-driven rather than timeout-driven.
const ACK_MIN_INTERVAL: Duration = Duration::from_millis(5);

/// How often the receiver refreshes the NACK for a frame that is making no progress.
const ACK_REFRESH: Duration = Duration::from_millis(30);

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

/// What the async side and the reader thread tell the sender thread.
enum ToSender {
    Frame(OutboundFrame),
    /// Cumulative ack plus per-frame hole bitmaps (`frame id`, missing-chunk bitmap).
    Ack { cum: u32, entries: Vec<(u32, Vec<u8>)> },
}

/// An already authenticated datagram session. Implementations must remain attached to that
/// exact session; reconnecting to even the same device requires a fresh reliable stream.
pub trait PacketLink: Send + Sync + 'static {
    fn send(&self, bytes: &[u8]) -> Result<(), String>;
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
    /// Whole framed messages from the peer, reassembled and in order. Deframed by `next_timeout`.
    rx: mpsc::Receiver<BytesMut>,
    /// Frames and incoming ACKs for the sender worker.
    tx: mpsc::Sender<ToSender>,
    budget: SendBudget,
    cancel: CancellationToken,
    /// Admission deadline, in milliseconds; zero leaves it to the session's cancellation policy.
    send_timeout: u64,
    /// The same codec the TCP transport uses, in both directions.
    codec: BytesCodec,
    /// Counts segments received, for `rx_progress`.
    progress: Arc<AtomicU64>,
    /// The address this end's link is bound to, for the session's local-address bookkeeping.
    local: SocketAddr,
}

impl<L: PacketLink> NearlinkStream<L> {
    /// Takes a link that is already established and turns it into a transport.
    ///
    /// The link must be *established* (a nearlink handshake completed), not merely punched: this
    /// function does no authentication, and pretending otherwise would put the trust decision in a
    /// constructor instead of in the signalling/identity check that earned it.
    pub fn open(link: L) -> ResultType<Self> {
        let local = link.local_addr();
        let link = Arc::new(link);
        let (tx, rx) = mpsc::channel::<BytesMut>(CHANNEL_DEPTH);
        let (stx, srx) = mpsc::channel::<ToSender>(SEND_QUEUE_DEPTH);
        let progress = Arc::new(AtomicU64::new(0));
        let cancel = CancellationToken::new();

        // Receiver: owns the socket's read side, reassembles frames by identifier, answers ACKs.
        let reader_link = link.clone();
        let reader_progress = progress.clone();
        let reader_to_sender = stx.clone();
        let trace = std::env::var("ND_STREAM_TRACE").is_ok();
        let reader_guard = CancelOnDrop(cancel.clone());
        std::thread::Builder::new().name("nearlink-reader".into()).spawn(move || {
            let _guard = reader_guard;
            let reader_cancel = &_guard.0;
            let mut reasm = Reassembler::new();
            let mut last_ack = Instant::now();
            let (mut acks_out, mut last_trace) = (0u64, Instant::now());
            while !reader_cancel.is_cancelled() {
                if trace && last_trace.elapsed() >= Duration::from_millis(300) {
                    last_trace = Instant::now();
                    let holes = reasm.current.as_ref().map(|f| f.chunks.len() - f.received as usize);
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
                match reader_link.recv(READ_SLICE) {
                    Ok(Some(datagram)) => {
                        reader_progress.fetch_add(1, Ordering::Relaxed);
                        match Segment::parse(&datagram) {
                            Some(Segment::Data { frame, idx, count, payload }) => {
                                let outcome = reasm.feed(frame, idx, count, payload.to_vec());
                                // A completed frame's ACK is sent unconditionally, limiter be
                                // damned: it is the one ACK that releases the sender's window,
                                // and in a burst the last chunk can land inside the limiter's
                                // 5 ms shadow — skipping it there wedged both sides forever
                                // (observed: sender pinned at MIN_CWND re-sending frame 0 on
                                // every RTO, receiver silently discarding the duplicates).
                                // Gap NACKs and duplicate answers stay rate-limited; they
                                // repeat while the condition persists, so deferring them is
                                // harmless in a way deferring a completion never is.
                                if outcome.completed
                                    || ((outcome.gap || outcome.dup)
                                        && last_ack.elapsed() >= ACK_MIN_INTERVAL)
                                {
                                    reasm.send_ack(&*reader_link);
                                    last_ack = Instant::now();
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
                                if !lifecycle::deliver(&reader_to_sender, ToSender::Ack { cum, entries }, reader_cancel) {
                                    return;
                                }
                            }
                            Some(Segment::AckRequest) => {
                                reasm.send_ack(&*reader_link);
                                last_ack = Instant::now();
                                acks_out += 1;
                            }
                            None => {
                                // Not one of ours (too short, unknown kind, absurd counts). A
                                // stale or foreign datagram is not a reason to end a session.
                            }
                        }
                    }
                    Ok(None) => {
                        // Nothing arrived in this slice. A frame that has been stalled still
                        // deserves its NACK refreshed — that is what asks for its chunks back.
                        if reasm.in_progress() && last_ack.elapsed() >= ACK_REFRESH {
                            reasm.send_ack(&*reader_link);
                            last_ack = Instant::now();
                            acks_out += 1;
                        }
                    }
                    Err(_) => break,
                }
            }
        })?;

        // The guard also cancels the reader if spawning the sender fails.
        let sender_link = link.clone();
        let sender_guard = CancelOnDrop(cancel.clone());
        std::thread::Builder::new().name("nearlink-sender".into()).spawn(move || {
            let _guard = sender_guard;
            Sender::new(sender_link, _guard.0.clone()).run(srx);
        })?;

        Ok(Self {
            link, rx, tx: stx, codec: BytesCodec::new(), progress, local,
            budget: SendBudget::new(SEND_BUFFER_BYTES, SEND_BUFFER_FRAMES),
            cancel, send_timeout: 0,
        })
    }

    /// The underlying link, for the few callers that need its measurements.
    pub fn link(&self) -> &Arc<L> {
        &self.link
    }

    /// Sends one whole message, framed exactly as the TCP transport would frame it.
    ///
    /// Returns once the frame is queued for the wire — like a TCP write returning after the kernel
    /// accepts the bytes, not after the peer has them. Order is the queue's order; delivery is the
    /// reliability layer's problem.
    pub async fn send_bytes(&mut self, bytes: Bytes) -> ResultType<()> {
        // Reject before copying. Reserve the largest BytesCodec header (four bytes), so its
        // variable-width framing remains defined in one place, including raw mode.
        if bytes.len() > MAX_FRAME_BYTES {
            return Err(frame_too_large(bytes.len()));
        }
        let budget = &self.budget;
        let codec = &mut self.codec;
        let tx = &self.tx;
        let cancel = &self.cancel;
        let send_timeout = self.send_timeout;
        let admission = async {
            let reservation = budget.reserve((bytes.len() + 4) as u32).await;
            let mut framed = BytesMut::with_capacity(bytes.len() + 4);
            codec.encode(bytes, &mut framed)?;
            if framed.len() > MAX_FRAME_BYTES {
                return Err(frame_too_large(framed.len()));
            }
            // An empty raw write has no bytes to deliver and must not pin an unacknowledgeable
            // zero-chunk frame. An empty framed message still has its normal codec header.
            if framed.is_empty() {
                return Ok(());
            }
            let frame = reservation.frame(framed.freeze());
            tx.send(ToSender::Frame(frame)).await.map_err(|_| send_queue_closed())
        };
        let send = async {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(send_queue_closed()),
                result = admission => result,
            }
        };
        if send_timeout == 0 {
            send.await
        } else {
            tokio::time::timeout(Duration::from_millis(send_timeout), send)
                .await.map_err(|_| Error::new(ErrorKind::TimedOut, "nearlink transport: send budget deadline elapsed"))?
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
        self.send_bytes(Bytes::from(msg.write_to_bytes()?)).await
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
        Some(self.progress.load(Ordering::Relaxed))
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
        self.link.metrics()
    }
}

impl<L: PacketLink> Drop for NearlinkStream<L> {
    fn drop(&mut self) {
        self.cancel.cancel();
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

struct PartialFrame {
    chunks: Vec<Option<Vec<u8>>>,
    received: u16,
    bytes: usize,
}

impl PartialFrame {
    fn new(count: u16) -> Self {
        Self { chunks: (0..count).map(|_| None).collect(), received: 0, bytes: 0 }
    }

    /// Inserts a chunk; returns whether the frame is now complete.
    fn insert(&mut self, idx: u16, payload: Vec<u8>) -> bool {
        if (idx as usize) >= self.chunks.len() {
            return false;
        }
        if self.chunks[idx as usize].is_none() {
            self.bytes += payload.len();
            self.chunks[idx as usize] = Some(payload);
            self.received += 1;
        }
        self.received == self.chunks.len() as u16
    }

    /// The first index still missing, if any.
    fn first_hole(&self) -> Option<u16> {
        self.chunks.iter().position(|c| c.is_none()).map(|i| i as u16)
    }

    /// Concatenates the chunks into the complete framed message.
    fn assemble(&self) -> BytesMut {
        let mut out = BytesMut::with_capacity(self.bytes);
        for c in &self.chunks {
            if let Some(c) = c {
                out.extend_from_slice(c);
            }
        }
        out
    }

    /// A bitmap of the missing chunks, packed MSB-first per byte.
    fn missing_bitmap(&self) -> Vec<u8> {
        let len = self.chunks.len().div_ceil(8);
        let mut bm = vec![0u8; len];
        for (i, c) in self.chunks.iter().enumerate() {
            if c.is_none() {
                bm[i / 8] |= 1 << (7 - (i % 8));
            }
        }
        bm
    }
}

impl Reassembler {
    fn new() -> Self {
        Self { next_id: 0, current: None, future: BTreeMap::new(), future_bytes: 0, delivered: VecDeque::new() }
    }

    fn in_progress(&self) -> bool {
        self.current.as_ref().map(|f| f.first_hole().is_some()).unwrap_or(false)
    }

    /// Takes one completed frame for the session, oldest first.
    fn next_delivered(&mut self) -> Option<BytesMut> {
        self.delivered.pop_front()
    }

    fn feed(&mut self, frame: u32, idx: u16, count: u16, payload: Vec<u8>) -> FeedOutcome {
        let mut outcome = FeedOutcome { completed: false, gap: false, dup: false };
        if count == 0 || idx >= count || payload.len() > SEND_CHUNK {
            return outcome;
        }
        if frame < self.next_id {
            // Already delivered; a duplicate of something the sender never heard acknowledged.
            outcome.dup = true;
            return outcome;
        }
        if frame == self.next_id {
            let f = self.current.get_or_insert_with(|| PartialFrame::new(count));
            if f.chunks.len() != count as usize {
                // The same frame id declared two different sizes: believe the first, drop the rest.
                return outcome;
            }
            let had_hole = f.first_hole().is_some();
            let done = f.insert(idx, payload);
            outcome.gap = had_hole && !done;
            if done {
                outcome.completed = true;
                let f = self.current.take().unwrap();
                self.delivered.push_back(f.assemble());
                self.next_id = self.next_id.wrapping_add(1);
                // A buffered future frame may already be complete; promote as far as they are.
                while let Some(next) = self.future.remove(&self.next_id) {
                    self.future_bytes = self.future_bytes.saturating_sub(next.bytes);
                    if next.first_hole().is_none() {
                        self.delivered.push_back(next.assemble());
                        self.next_id = self.next_id.wrapping_add(1);
                    } else {
                        self.current = Some(next);
                        break;
                    }
                }
            }
        } else {
            // A frame ahead of the current one: buffer it, bounded by worst-case frame size.
            if count as usize * SEND_CHUNK > MAX_FRAME_BYTES
                || self.future.len() >= MAX_FUTURE_FRAMES
                || self.future_bytes + count as usize * SEND_CHUNK > MAX_FRAME_BYTES
            {
                return outcome;
            }
            if !self.future.contains_key(&frame) {
                self.future.insert(frame, PartialFrame::new(count));
            }
            let f = self.future.get_mut(&frame).unwrap();
            if f.chunks.len() != count as usize {
                return outcome;
            }
            let plen = payload.len();
            let fresh = f.chunks[idx as usize].is_none();
            f.insert(idx, payload);
            if fresh {
                self.future_bytes += plen;
            }
            // A hole anywhere in a buffered future frame is reportable, not only one the arriving
            // chunk sits above: the ACK carries bitmaps for future frames too, and this is the
            // event that gets a fresh hole into one (rate-limited by the reader's ACK limiter).
            outcome.gap = f.first_hole().is_some();
        }
        outcome
    }

    /// Sends the current cumulative ACK: everything below `next_id` is done, plus hole bitmaps
    /// for every frame being reassembled that is missing chunks — the current one *and* the
    /// buffered future ones.
    ///
    /// Reporting future frames' holes is what keeps repair parallel: a bitmap for the current
    /// frame alone serialises recovery one frame at a time (report hole → retransmit → wait for
    /// the frame to complete before the next hole is even describable), which measured at 5%
    /// loss as one frame per ~120 ms — 1.1 MiB/s for 128 KiB frames, whatever the window. Each
    /// entry is at most `count/8` bytes (~16 for a file block), and the number of entries is
    /// bounded so one ACK stays well inside a datagram.
    fn send_ack<L: PacketLink>(&self, link: &L) {
        let mut seg = Vec::with_capacity(SEGMENT_HEADER + 2 + 1024);
        seg.push(KIND_ACK);
        seg.extend_from_slice(&self.next_id.to_be_bytes());

        let mut entries: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut budget = MAX_ACK_ENTRIES;
        if let Some(f) = self.current.as_ref() {
            if f.first_hole().is_some() {
                entries.push((self.next_id, f.missing_bitmap()));
                budget -= 1;
            }
        }
        if budget > 0 {
            for (&id, f) in self.future.range(self.next_id..) {
                if budget == 0 {
                    break;
                }
                if f.first_hole().is_some() {
                    entries.push((id, f.missing_bitmap()));
                    budget -= 1;
                }
            }
        }
        seg.extend_from_slice(&(entries.len() as u16).to_be_bytes());
        for (id, bitmap) in &entries {
            seg.extend_from_slice(&id.to_be_bytes());
            seg.extend_from_slice(&(bitmap.len() as u16).to_be_bytes());
            seg.extend_from_slice(bitmap);
        }
        let _ = link.send(&seg);
    }
}

/// Sender-side flight bookkeeping.
struct Sender<L: PacketLink = nearlink_engine::Link> {
    link: Arc<L>,
    cancel: CancellationToken,
    next_id: u32,
    flight: VecDeque<FlightFrame>,
    /// Bytes of frames in `flight` that have been transmitted and not acknowledged.
    unacked: usize,
    cwnd: usize,
    /// When the window last shrank. Multiplicative decrease happens only on RTO stalls and is
    /// rate-limited to one halving per interval, so one stall cannot cost the window twice.
    last_shrink: Instant,
    rto: Duration,
}

struct FlightFrame {
    id: u32,
    frame: OutboundFrame,
    chunks: u16,
    /// Next chunk never transmitted (the pacing position).
    next_chunk: u16,
    /// Last time this frame was sent to or re-sent (any chunk); drives the fallback RTO.
    last_activity: Instant,
    last_bitmap_retx: Instant,
}

impl<L: PacketLink> Sender<L> {
    fn new(link: Arc<L>, cancel: CancellationToken) -> Self {
        let rto = clamp_rto(link.metrics().rtt_ms);
        Self {
            link,
            cancel,
            next_id: 0,
            flight: VecDeque::new(),
            unacked: 0,
            cwnd: INITIAL_CWND,
            last_shrink: Instant::now() - CWND_SHRINK_INTERVAL,
            rto,
        }
    }

    fn run(mut self, mut rx: mpsc::Receiver<ToSender>) {
        let trace = std::env::var("ND_STREAM_TRACE").is_ok();
        let (mut firsts, mut retxs, mut acks_in, mut last_trace) = (0u64, 0u64, 0u64, Instant::now());
        while !self.cancel.is_cancelled() {
            if trace && last_trace.elapsed() >= Duration::from_millis(300) {
                last_trace = Instant::now();
                eprintln!(
                    "tx: flight={} front={:?} unacked={} cwnd={} rto={:?} next_id={} firsts={} retxs={} acks_in={}",
                    self.flight.len(),
                    self.flight.front().map(|f| (f.id, f.chunks, f.next_chunk)),
                    self.unacked,
                    self.cwnd,
                    self.rto,
                    self.next_id,
                    firsts,
                    retxs,
                    acks_in
                );
            }
            if self.flight.is_empty() {
                // Nothing queued, nothing in flight: park until there is. This is the common
                // state of an interactive session, and a busy loop here would be a bug.
                let msg = futures::executor::block_on(async {
                    tokio::select! {
                        biased;
                        _ = self.cancel.cancelled() => None,
                        msg = rx.recv() => msg,
                    }
                });
                match msg {
                    Some(msg) => self.handle(msg),
                    None => break,
                }
            }
            while !self.cancel.is_cancelled() {
                let Ok(msg) = rx.try_recv() else { break };
                if matches!(msg, ToSender::Ack { .. }) {
                    acks_in += 1;
                }
                self.handle(msg);
            }
            let sent = self.pace();
            firsts += sent as u64;
            retxs += self.check_rto() as u64;
            if !self.flight.is_empty() || sent > 0 {
                std::thread::sleep(SENDER_TICK);
            }
        }
    }

    fn handle(&mut self, msg: ToSender) {
        match msg {
            ToSender::Frame(frame) => {
                let chunks = frame.data.len().div_ceil(SEND_CHUNK) as u16;
                let id = self.next_id;
                self.next_id = self.next_id.wrapping_add(1);
                let now = Instant::now();
                self.flight.push_back(FlightFrame {
                    id,
                    frame,
                    chunks,
                    next_chunk: 0,
                    last_activity: now,
                    last_bitmap_retx: now - RETRANSMIT_MIN_INTERVAL,
                });
            }
            ToSender::Ack { cum, entries } => self.on_ack(cum, entries),
        }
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
    fn pace(&mut self) -> usize {
        let mut sent = 0;
        'outer: for i in 0..self.flight.len() {
            let link = self.link.clone();
            let f = &mut self.flight[i];
            while (f.next_chunk as usize) < f.chunks as usize {
                if self.cancel.is_cancelled() { return sent; }
                let sz = chunk_size(&f.frame.data, f.next_chunk as usize);
                if (i > 0 && self.unacked + sz > self.cwnd) || sent >= PACING_BURST {
                    break 'outer;
                }
                if send_segment(&*link, f.id, f.next_chunk, f.chunks, chunk_at(&f.frame.data, f.next_chunk as usize)) {
                    sent += 1;
                    self.unacked += sz;
                    f.next_chunk += 1;
                    f.last_activity = Instant::now();
                } else {
                    break 'outer;
                }
            }
        }
        sent
    }

    /// Fallback retransmission: a frame that has heard nothing at all for an RTO gets its already
    /// transmitted chunks resent. Bitmap NACKs normally get there first; this is for the case
    /// where the ACKs themselves were the datagrams that got lost.
    fn check_rto(&mut self) -> usize {
        let now = Instant::now();
        let rto = self.rto;
        let mut retransmitted = 0usize;
        for i in 0..self.flight.len() {
            let link = self.link.clone();
            let f = &mut self.flight[i];
            if f.next_chunk == 0 {
                continue; // Never sent: the window, not the network, is holding it.
            }
            if now.duration_since(f.last_activity) > rto {
                for idx in 0..f.next_chunk {
                    if self.cancel.is_cancelled() { return retransmitted; }
                    if send_segment(&*link, f.id, idx, f.chunks, chunk_at(&f.frame.data, idx as usize)) {
                        retransmitted += 1;
                    }
                }
                f.last_activity = now;
            }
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
        retransmitted
    }

    fn on_ack(&mut self, cum: u32, entries: Vec<(u32, Vec<u8>)>) {
        let mut advanced = false;
        while let Some(f) = self.flight.front() {
            // Ids are handed out in order, so every in-flight id is either below `cum` (done) or
            // not, with no wrap inside one session's lifetime; `id_before` names the seam.
            if id_before(f.id, cum) {
                let f = self.flight.pop_front().unwrap();
                let sent_bytes = ((f.next_chunk as usize) * SEND_CHUNK).min(f.frame.data.len());
                self.unacked = self.unacked.saturating_sub(sent_bytes);
                advanced = true;
            } else {
                break;
            }
        }
        if advanced {
            // Any cumulative progress is capacity evidence, bitmap or no bitmap: the receiver
            // only advances past frames it genuinely received. Requiring a loss-free ACK to grow
            // meant a path with a standing hole never re-earned window at all.
            self.cwnd = (self.cwnd + CWND_GROWTH).min(MAX_CWND);
            self.rto = clamp_rto(self.link.metrics().rtt_ms);
        }
        if entries.is_empty() {
            return;
        }
        let now = Instant::now();
        // Selective retransmission of exactly what the receiver is missing, **per frame and in
        // parallel**: the ACK's entries cover every frame the receiver can see a hole in, not
        // only the head of the line, so a loss burst costs one repair round trip across all of
        // them instead of one per frame. Per-frame rate limiting stands: refreshed NACKs repeat
        // until the chunks land, and answering each refresh with a resend would multiply the
        // retransmits by the refresh rate.
        let link = self.link.clone();
        for (id, bitmap) in &entries {
            let Some(i) = self.flight.iter().position(|f| f.id == *id) else {
                // Already delivered (its ack was lost) or never sent: nothing to repair.
                continue;
            };
            let f = &mut self.flight[i];
            if (f.chunks as usize).div_ceil(8) != bitmap.len() {
                // The receiver believes a different chunk count for this frame; believe the
                // frame itself and wait for the fallback RTO rather than act on a mismatched map.
                continue;
            }
            let mut resent = 0usize;
            for idx in 0..f.chunks as usize {
                if self.cancel.is_cancelled() { return; }
                if bitmap[idx / 8] & (1 << (7 - (idx % 8))) != 0
                    && (idx as u16) < f.next_chunk
                    && f.last_bitmap_retx.elapsed() >= RETRANSMIT_MIN_INTERVAL
                    && send_segment(&*link, f.id, idx as u16, f.chunks, chunk_at(&f.frame.data, idx))
                {
                    resent += 1;
                }
            }
            if resent > 0 {
                f.last_bitmap_retx = now;
                f.last_activity = now;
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

fn send_segment<L: PacketLink>(link: &L, id: u32, idx: u16, count: u16, payload: &[u8]) -> bool {
    let mut seg = Vec::with_capacity(SEGMENT_HEADER + payload.len());
    seg.push(KIND_DATA);
    seg.extend_from_slice(&id.to_be_bytes());
    seg.extend_from_slice(&idx.to_be_bytes());
    seg.extend_from_slice(&count.to_be_bytes());
    seg.extend_from_slice(payload);
    link.send(&seg).is_ok()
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
