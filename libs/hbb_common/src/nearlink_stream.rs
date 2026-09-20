//! RustDesk's messages, carried over a nearlink link.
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
//! the bytes on this transport are identical to the bytes on TCP by construction.
//!
//! **Encryption is deliberately absent.** RustDesk encrypts frames itself with a secretbox key
//! exchanged during its handshake, and nearlink carries its own AES-GCM with forward secrecy. Doing
//! both would pay twice for the same property and add a second thing to get wrong, so
//! [`NearlinkStream::set_key`] is accepted and ignored -- the session is *still* encrypted, by the
//! layer underneath. That is worth stating loudly because "set_key does nothing" otherwise reads
//! like a hole.
//!
//! **Sync meets async in one place.** nearlink's `Link` is blocking (a UDP socket and a receive
//! loop, no runtime), while everything above here is tokio. One thread owns the link's receive side
//! and hands whole messages to an async channel; sending happens on the caller's thread, because a
//! UDP send of an already-encrypted datagram is not a place worth spending a thread on.
//!
//! ## The limit this transport has, measured rather than assumed
//!
//! RustDesk's frames do not fit one datagram, so a frame is sent as several and reassembled by the
//! receiver. The substrate is UDP and does not retransmit, so losing any one of those datagrams loses
//! the whole frame -- and the frame is a *session* message, not a picture: the stream framing is
//! corrupted, not merely one image. Measured on loopback with a burst of datagrams: 8 KB and 60 KB
//! arrive intact, a 300 KB frame (about 280 datagrams) lost one at 132 KB.
//!
//! So what is in place is the transport, and what is missing for media is either a reliability layer
//! above the link, or carrying video as individually-lossy frames rather than inside the session's
//! reliable stream. Video frames are hundreds of kilobytes; until one of those two exists, a session
//! over this transport will tear down and reconnect whenever a burst loses a datagram. The reassembly
//! is bounded ([`FRAME_STALL`]) so that this shows up as a broken connection rather than as a hang.
//!
//! **`rx_progress` is answered, unlike TCP's.** It exists to tell "the peer is mid-message" from
//! "the peer died". TCP answers `None` because its behaviour was left untouched; here the receive
//! side is discrete messages, so the count is free and the distinction is real.

use crate::{bytes_codec::BytesCodec, ResultType};
use bytes::{Bytes, BytesMut};
use sodiumoxide::crypto::secretbox::Key;
use std::io::{self, Error, ErrorKind};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::codec::{Decoder, Encoder};

/// How long the receive thread waits for a datagram before looking at whether it should stop.
///
/// Short enough that the thread notices a shutdown promptly; the loop costs nothing while idle
/// because the wait is a blocking read on the socket.
const READ_SLICE: Duration = Duration::from_millis(200);

/// How much of a frame one datagram may carry.
///
/// The engine refuses payloads above `MAX_PAYLOAD` and says so in the error: *"split it at the
/// caller"*, because a fragmented datagram that loses one fragment is lost entirely, and the engine
/// pretending otherwise would hide the loss. The caller here is this module, and RustDesk's frames
/// are routinely much larger than one datagram -- a video frame is hundreds of kilobytes, so this is
/// not an edge case but the normal path.
///
/// The margin below `MAX_PAYLOAD` leaves room for whatever per-message overhead the protocol adds; a
/// chunk sized to the limit exactly would break the day that overhead grows.
const SEND_CHUNK: usize = nearlink_protocol::MAX_PAYLOAD - 128;

/// How long reassembling one frame may stall before it is declared lost.
///
/// A frame larger than one datagram arrives as several, and the substrate is UDP: a lost chunk leaves
/// a frame that can never complete, and the receiver has no way to ask for it again -- the engine does
/// not fragment and does not retransmit, deliberately (see `MAX_PAYLOAD`: a frame missing a fragment
/// is lost anyway, and pretending otherwise hides the loss).
///
/// Without this bound the receiver waits forever for the rest of a frame that is not coming. That is
/// worse than the loss: a hang has no symptom at all, while a broken frame is a broken *session*,
/// which the layer above already knows how to handle -- RustDesk tears the connection down and
/// reconnects. So this returns an error and lets that happen.
const FRAME_STALL: Duration = Duration::from_secs(2);

/// How many whole messages may be waiting for the async reader before the receive thread blocks.
///
/// The thread blocking is the correct backpressure: it stops reading the socket, which lets the
/// kernel's receive buffer fill, which the peer's congestion control eventually notices. Dropping
/// instead would turn a slow consumer into silent message loss.
const CHANNEL_DEPTH: usize = 64;

/// A RustDesk frame stream carried by a nearlink link.
pub struct NearlinkStream {
    /// Shared with the receive thread. `send` takes `&self`, so no lock is needed to write.
    link: Arc<nearlink_engine::Link>,
    /// Whole datagrams from the peer, still framed. Deframed by `next_timeout`.
    rx: mpsc::Receiver<BytesMut>,
    /// The same codec the TCP transport uses, in both directions.
    codec: BytesCodec,
    /// Counts messages handed to the async side, for `rx_progress`.
    progress: Arc<AtomicU64>,
    /// The address this end's link is bound to, for the session's local-address bookkeeping.
    local: SocketAddr,
}

impl NearlinkStream {
    /// Takes a link that is already established and turns it into a transport.
    ///
    /// The link must be *established* (a nearlink handshake completed), not merely punched: this
    /// function does no authentication, and pretending otherwise would put the trust decision in a
    /// constructor instead of in the signalling/identity check that earned it.
    pub fn open(link: nearlink_engine::Link) -> ResultType<Self> {
        let local = link.local_addr();
        let link = Arc::new(link);
        let (tx, rx) = mpsc::channel(CHANNEL_DEPTH);
        let progress = Arc::new(AtomicU64::new(0));

        let reader_link = link.clone();
        let reader_progress = progress.clone();
        std::thread::spawn(move || loop {
            match reader_link.recv(READ_SLICE) {
                // `recv` answers the peer's keep-alives on the way, which is why it is the call
                // used here rather than reading the socket directly.
                Ok(Some(datagram)) => {
                    if tx.blocking_send(BytesMut::from(&datagram[..])).is_err() {
                        // The async side is gone; the session is over and nothing is reading.
                        break;
                    }
                    reader_progress.fetch_add(1, Ordering::Relaxed);
                }
                // Nothing yet. Not an error: a quiet link is normal.
                Ok(None) => {}
                // A broken link is reported by ending this thread, which drops the sender and makes
                // every waiting `next_timeout` return `None` -- the same signal a closed TCP
                // connection gives, so callers need no new case.
                Err(_) => break,
            }
        });

        Ok(Self { link, rx, codec: BytesCodec::new(), progress, local })
    }

    /// The underlying link, for the few callers that need its measurements.
    pub fn link(&self) -> &Arc<nearlink_engine::Link> {
        &self.link
    }

    /// Sends one whole message, framed exactly as the TCP transport would frame it.
    ///
    /// Framed once and then split across datagrams. No extra header marks the split: the frame header
    /// already carries its length, so the receiver's decoder knows when a frame is complete and
    /// simply keeps feeding it chunks. (See [`NearlinkStream::next_timeout`], whose loop exists for
    /// exactly this.)
    pub async fn send_bytes(&mut self, bytes: Bytes) -> ResultType<()> {
        let mut framed = BytesMut::new();
        self.codec.encode(bytes, &mut framed)?;
        if framed.len() <= SEND_CHUNK {
            return self.link.send(&framed).map_err(send_error);
        }
        for chunk in framed.chunks(SEND_CHUNK) {
            self.link.send(chunk).map_err(send_error)?;
        }
        Ok(())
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
    /// `None` means "nothing arrived in time, or the link is gone" -- exactly what the TCP transport
    /// reports, and deliberately not improved on here: callers already distinguish the two cases
    /// with [`NearlinkStream::rx_progress`].
    pub async fn next_timeout(&mut self, ms: u64) -> Option<Result<BytesMut, io::Error>> {
        let mut buf = match tokio::time::timeout(Duration::from_millis(ms), self.rx.recv()).await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => return None,
            Err(_) => return None,
        };
        loop {
            match self.codec.decode(&mut buf) {
                Ok(Some(payload)) => return Some(Ok(payload)),
                // A frame split across datagrams: keep collecting. The codec holds the partial
                // state, so this is the same machine that would be used by a TCP peer.
                Ok(None) => match tokio::time::timeout(FRAME_STALL, self.rx.recv()).await {
                    Ok(Some(more)) => buf.extend_from_slice(&more),
                    Ok(None) => return None,
                    Err(_) => return Some(Err(frame_lost(buf.len()))),
                },
                Err(e) => return Some(Err(e)),
            }
        }
    }

    /// Receives one message, waiting until one arrives or the link ends.
    pub async fn next(&mut self) -> Option<Result<BytesMut, io::Error>> {
        let mut buf = self.rx.recv().await?;
        loop {
            match self.codec.decode(&mut buf) {
                Ok(Some(payload)) => return Some(Ok(payload)),
                // Bounded, exactly as in `next_timeout`: "wait until a message arrives" must not
                // mean "wait for a message that can no longer arrive".
                Ok(None) => match tokio::time::timeout(FRAME_STALL, self.rx.recv()).await {
                    Ok(Some(more)) => buf.extend_from_slice(&more),
                    Ok(None) => return None,
                    Err(_) => return Some(Err(frame_lost(buf.len()))),
                },
                Err(e) => return Some(Err(e)),
            }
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
    pub fn set_key(&mut self, _key: Key) {
        log::debug!("nearlink transport: ignoring the session secretbox key; the link is already AEAD-encrypted");
    }

    /// Always true: the link authenticates the peer and encrypts every frame. Callers use this to
    /// decide whether they may send secrets, and the answer is yes.
    pub fn is_secured(&self) -> bool {
        true
    }

    /// Messages received so far. Unlike the TCP transport this can answer, because each datagram is
    /// a discrete message rather than a byte stream.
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

/// The frame that stopped arriving, and why that is reported rather than waited on.
fn frame_lost(received: usize) -> Error {
    let detail = format!(
        "nearlink transport: a frame stalled after {received} bytes; a datagram was lost and this substrate does not retransmit"
    );
    Error::new(ErrorKind::UnexpectedEof, detail)
}

/// Maps a link failure onto the io error the transport callers already understand.
///
/// They treat a failed send as the connection being over, which is what a link error means here.
fn send_error(e: nearlink_engine::LinkError) -> anyhow::Error {
    anyhow::Error::new(Error::new(ErrorKind::NotConnected, format!("nearlink link: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Establishes a nearlink link on loopback, without any signalling: this test is about the
    /// transport, and a rendezvous would make it about the rendezvous too.
    fn loopback_link() -> (nearlink_engine::Link, nearlink_engine::Link) {
        let a = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let b = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr_b = b.local_addr().unwrap();
        let id_a = nearlink_engine::Identity::generate();
        let id_b = nearlink_engine::Identity::generate();
        let session = nearlink_engine::SessionId::random();

        let accepting = std::thread::spawn(move || {
            nearlink_engine::Link::accept(b, &id_b, Duration::from_secs(5)).expect("accept")
        });
        let link_a = nearlink_engine::Link::handshake(a, addr_b, &id_a, Duration::from_secs(5), session)
            .expect("handshake");
        (link_a, accepting.join().unwrap())
    }

    #[tokio::test]
    async fn a_frame_that_stops_arriving_is_reported_rather_than_waited_on() {
        // The failure mode this exists to prevent, found by a test that hung for a minute instead of
        // failing: a frame split across datagrams, one lost, and a receiver with no way to ask for it
        // again. Waiting is the worst outcome -- it has no symptom -- so the reassembly is bounded and
        // reports, letting the session layer tear the connection down as it already knows how to do.
        let (link_a, link_b) = loopback_link();
        let mut a = NearlinkStream::open(link_a).expect("wrap a");
        let mut b = NearlinkStream::open(link_b).expect("wrap b");

        // A frame whose header promises more than the bytes that follow: exactly what a lost chunk
        // looks like from the receiver's side.
        let mut framed = BytesMut::new();
        a.codec
            .encode(Bytes::from(vec![7u8; 4_000]), &mut framed)
            .expect("frame");
        // One datagram's worth, and then silence: the rest of this frame never arrives. (Sending the
        // whole half-frame as one datagram would be refused by the engine as too large -- which is
        // itself the rule that makes the split necessary.)
        a.link
            .send(&framed[..SEND_CHUNK])
            .expect("send the first chunk only");

        let started = std::time::Instant::now();
        let outcome = b.next_timeout(10_000).await.expect("must answer, not hang");
        assert!(
            outcome.is_err(),
            "an incomplete frame must be reported as an error, not silently waited for"
        );
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "and it must be reported within the stall bound, took {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn payloads_cross_a_nearlink_link_unchanged() {
        // The transport's own property: bytes handed to `send_bytes` arrive framed exactly as the TCP
        // transport would have framed them, so nothing above this layer has to know which transport it
        // is on. The proof that *RustDesk's own messages* survive the trip belongs one layer up, in
        // `base`, where those message types live -- this crate cannot name them without a cycle.
        let (link_a, link_b) = loopback_link();
        let mut a = NearlinkStream::open(link_a).expect("wrap a");
        let mut b = NearlinkStream::open(link_b).expect("wrap b");

        let payload: Vec<u8> = b"a whole message, framed once".to_vec();
        a.send_bytes(Bytes::from(payload.clone())).await.expect("send");
        let got = b
            .next_timeout(3_000)
            .await
            .expect("a message must arrive")
            .expect("and must be readable");
        assert_eq!(got.as_ref(), &payload[..], "the payload must arrive unchanged");
        assert!(a.rx_progress().is_some(), "this transport can report arrival progress");
    }

    #[tokio::test]
    async fn a_large_payload_survives_a_single_message_boundary() {
        // RustDesk's frame header is variable-length, so the interesting sizes are the ones where
        // the header itself changes width. Around 64 bytes the length field goes from one byte to
        // two, and a codec mistake shows up as a truncated or offset payload rather than an error.
        let (link_a, link_b) = loopback_link();
        let mut a = NearlinkStream::open(link_a).expect("wrap a");
        let mut b = NearlinkStream::open(link_b).expect("wrap b");

        // Sizes chosen around the two places a mistake hides: where RustDesk's frame header changes
        // width (63/64/65), and where a frame stops fitting in one datagram (MAX_PAYLOAD onward).
        //
        // Media-sized frames are deliberately absent: a frame of hundreds of kilobytes needs several
        // hundred datagrams, loses one on a busy loopback, and then cannot be reassembled at all. That
        // limitation is real and is pinned by the test below rather than hidden by a size this loop
        // happens to survive.
        for size in [1usize, 63, 64, 65, 16_383, 16_384, 1_100, 1_201, 8_000, 60_000] {
            let payload: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            a.send_bytes(Bytes::from(payload.clone())).await.expect("send");
            let got = b
                .next_timeout(5_000)
                .await
                .expect("a message must arrive")
                .expect("readable");
            assert_eq!(got.len(), size, "size {size} must survive the frame header");
            assert_eq!(got.as_ref(), &payload[..], "size {size} must arrive unchanged");
        }
    }
}
