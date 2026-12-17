//! Bounded, authenticated Agent frames inside an existing NearDesk byte stream.
//! NearDesk handles discovery, login and routing. The inner proof also protects the
//! user-owned loopback endpoint from other local users and pins each controller grant.
use crate::{bytes_codec::BytesCodec, reliable::NearlinkStream, SessionLink};
use bytes::{Bytes, BytesMut};
use futures::{SinkExt, StreamExt};
use nearlink_engine::{EphemeralKey, Identity, SessionKey};
use nearlink_protocol::{HandshakeRole, Message, SessionId};
use std::{collections::BTreeMap, io, time::Duration};
use tokio::net::TcpStream;
use tokio_util::codec::Framed;

const MAX_FRAME: usize = 1024 * 1024;
const DOMAIN: &[u8] = b"NearDesk-Agent-Native-v1\0";
const OVERHEAD: usize = 8 + 12 + 16 + DOMAIN.len();
type Wire = Framed<TcpStream, BytesCodec>;

pub(super) enum Stream {
    Sdk(NearlinkStream<SessionLink>),
    Native(Sealed),
}

impl Stream {
    pub(super) async fn send_bytes(&mut self, bytes: Bytes) -> anyhow::Result<()> {
        match self {
            Self::Sdk(stream) => stream.send_bytes(bytes).await,
            Self::Native(stream) => stream.send(bytes).await,
        }
    }
    pub(super) async fn next(&mut self) -> Option<io::Result<BytesMut>> {
        match self {
            Self::Sdk(stream) => stream.next().await,
            Self::Native(stream) => stream.next().await,
        }
    }
}

pub(super) struct Sealed {
    wire: Wire,
    key: SessionKey,
    // Disjoint even/odd counters prevent the two directions from reusing a nonce.
    send_counter: u64,
    receive_counter: u64,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn wire(socket: std::net::TcpStream) -> Result<Wire, String> {
    socket.set_nonblocking(true).map_err(|e| e.to_string())?;
    socket.set_nodelay(true).map_err(|e| e.to_string())?;
    let mut codec = BytesCodec::new();
    codec.set_max_packet_length(256);
    Ok(Framed::new(
        TcpStream::from_std(socket).map_err(|e| e.to_string())?,
        codec,
    ))
}

async fn hello(wire: &mut Wire) -> Result<Message, String> {
    let bytes = wire
        .next()
        .await
        .ok_or("native Agent handshake closed")?
        .map_err(|e| e.to_string())?;
    if !bytes.starts_with(DOMAIN) {
        return Err("not a native Agent v1 handshake".into());
    }
    Message::decode(&bytes[DOMAIN.len()..]).map_err(|e| e.to_string())
}

async fn send_hello(wire: &mut Wire, message: Message) -> Result<(), String> {
    let mut bytes = DOMAIN.to_vec();
    bytes.extend(message.encode());
    wire.send(bytes.into()).await.map_err(|e| e.to_string())
}

fn seal(
    mut wire: Wire,
    local: EphemeralKey,
    peer: [u8; 32],
    session: SessionId,
    initiator: bool,
) -> Result<Stream, String> {
    let secret = local
        .diffie_hellman(&peer)
        .ok_or("invalid native ephemeral key")?;
    wire.codec_mut().set_max_packet_length(MAX_FRAME + OVERHEAD);
    Ok(Stream::Native(Sealed {
        wire,
        key: secret.derive_session_key(&session),
        send_counter: if initiator { 0 } else { 1 },
        receive_counter: if initiator { 1 } else { 0 },
    }))
}

pub(super) async fn connect(
    socket: std::net::TcpStream,
    identity: &nearlink_sdk::Identity,
    expected: &[u8; 32],
) -> Result<Stream, String> {
    let identity = Identity::from_pkcs8(&identity.to_pkcs8()).map_err(|e| e.to_string())?;
    let mut wire = wire(socket)?;
    let session = SessionId::random();
    let local = EphemeralKey::generate();
    let ephemeral = local.public_key();
    send_hello(
        &mut wire,
        Message::Hello {
            session,
            ephemeral,
            identity: identity.public_key(),
            signature: identity.sign_handshake(HandshakeRole::Initiator, &session, &ephemeral),
        },
    )
    .await?;
    match hello(&mut wire).await? {
        Message::HelloAck {
            session: echoed,
            ephemeral,
            identity,
            signature,
        } if echoed == session
            && &identity == expected
            && Identity::verify_handshake(
                &identity,
                HandshakeRole::Responder,
                &session,
                &ephemeral,
                &signature,
            ) =>
        {
            seal(wire, local, ephemeral, session, true)
        }
        _ => Err("native host key or handshake does not match the pairing".into()),
    }
}

pub(super) async fn accept<T>(
    socket: std::net::TcpStream,
    identity: &nearlink_sdk::Identity,
    grants: &BTreeMap<[u8; 32], T>,
    contact_access: Option<&crate::native::contact_info::ContactInfoAccess>,
) -> Result<(Stream, [u8; 32]), String> {
    let identity = Identity::from_pkcs8(&identity.to_pkcs8()).map_err(|e| e.to_string())?;
    let mut wire = wire(socket)?;
    match hello(&mut wire).await? {
        Message::Hello {
            session,
            ephemeral: remote,
            identity: peer,
            signature,
        } if (grants.contains_key(&peer) || contact_access.is_some())
            && Identity::verify_handshake(
                &peer,
                HandshakeRole::Initiator,
                &session,
                &remote,
                &signature,
            ) =>
        {
            if !grants.contains_key(&peer) {
                let access = contact_access.ok_or("unpaired controller")?;
                if !access.permits(peer).await { return Err("contact information is not authorized".into()); }
            }
            let local = EphemeralKey::generate();
            let ephemeral = local.public_key();
            send_hello(
                &mut wire,
                Message::HelloAck {
                    session,
                    ephemeral,
                    identity: identity.public_key(),
                    signature: identity.sign_handshake(
                        HandshakeRole::Responder,
                        &session,
                        &ephemeral,
                    ),
                },
            )
            .await?;
            Ok((seal(wire, local, remote, session, false)?, peer))
        }
        _ => Err("native controller is not paired or its proof is invalid".into()),
    }
}

impl Sealed {
    async fn send(&mut self, bytes: Bytes) -> anyhow::Result<()> {
        if bytes.len() > MAX_FRAME {
            return Err(invalid("Agent frame exceeds 1 MiB").into());
        }
        let counter = self.send_counter;
        self.send_counter = counter
            .checked_add(2)
            .ok_or_else(|| invalid("Agent counter exhausted"))?;
        let mut plaintext = DOMAIN.to_vec();
        plaintext.extend_from_slice(&bytes);
        let (_, nonce, ciphertext) = self.key.seal(counter, &plaintext)?;
        let mut frame = Vec::with_capacity(20 + ciphertext.len());
        frame.extend_from_slice(&counter.to_be_bytes());
        frame.extend_from_slice(&nonce);
        frame.extend(ciphertext);
        // A send timeout poisons the containing session; callers never replay its command.
        tokio::time::timeout(Duration::from_secs(30), self.wire.send(frame.into())).await??;
        Ok(())
    }

    fn open(&mut self, frame: &[u8]) -> io::Result<BytesMut> {
        if frame.len() < OVERHEAD || frame.len() > MAX_FRAME + OVERHEAD {
            return Err(invalid("invalid native frame size"));
        }
        let counter = u64::from_be_bytes(frame[..8].try_into().map_err(|_| invalid("counter"))?);
        if counter != self.receive_counter {
            return Err(invalid("replayed or reordered native frame"));
        }
        let nonce = frame[8..20].try_into().map_err(|_| invalid("nonce"))?;
        let plaintext = self
            .key
            .open(counter, &nonce, &frame[20..])
            .map_err(|_| invalid("native frame authentication failed"))?;
        if !plaintext.starts_with(DOMAIN) {
            return Err(invalid("native frame domain mismatch"));
        }
        self.receive_counter = counter
            .checked_add(2)
            .ok_or_else(|| invalid("Agent counter exhausted"))?;
        Ok(BytesMut::from(&plaintext[DOMAIN.len()..]))
    }

    async fn next(&mut self) -> Option<io::Result<BytesMut>> {
        match self.wire.next().await? {
            Ok(frame) => Some(self.open(&frame)),
            Err(error) => Some(Err(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (std::net::TcpStream, std::net::TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        (client, server)
    }

    #[tokio::test]
    async fn authenticated_frames_reject_tampering_replay_and_reflection() {
        let a = nearlink_sdk::Identity::generate();
        let b = nearlink_sdk::Identity::generate();
        let (client, server) = pair();
        let grants = BTreeMap::from([(a.public_key(), ())]);
        let key = b.public_key();
        let (client, server) = tokio::join!(connect(client, &a, &key), accept(server, &b, &grants, None));
        let Stream::Native(mut client) = client.unwrap() else {
            panic!()
        };
        let (Stream::Native(mut server), peer) = server.unwrap() else {
            panic!()
        };
        assert_eq!(peer, a.public_key());
        client
            .send(Bytes::from_static(b"private request"))
            .await
            .unwrap();
        let original = server.wire.next().await.unwrap().unwrap();
        assert!(!original
            .windows(15)
            .any(|bytes| bytes == b"private request"));
        let mut damaged = original.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(server.open(&damaged).is_err());
        assert!(
            client.open(&original).is_err(),
            "client cannot accept its own direction"
        );
        assert_eq!(&server.open(&original).unwrap()[..], b"private request");
        assert!(
            server.open(&original).is_err(),
            "same frame must not execute twice"
        );
        server
            .send(Bytes::from_static(b"independent result"))
            .await
            .unwrap();
        assert_eq!(
            &client.next().await.unwrap().unwrap()[..],
            b"independent result"
        );
        let (sent, received) = tokio::join!(client.send(vec![7; MAX_FRAME].into()), server.next());
        sent.unwrap();
        assert_eq!(received.unwrap().unwrap().len(), MAX_FRAME);
        assert!(client.send(vec![0; MAX_FRAME + 1].into()).await.is_err());
    }

    #[tokio::test]
    async fn wrong_pairings_and_unsigned_local_connections_never_reach_dispatch() {
        let a = nearlink_sdk::Identity::generate();
        let b = nearlink_sdk::Identity::generate();
        let (client, server) = pair();
        let key = b.public_key();
        let grants = BTreeMap::<[u8; 32], ()>::new();
        let (client, server) = tokio::join!(connect(client, &a, &key), accept(server, &b, &grants, None));
        assert!(client.is_err());
        assert!(server.is_err());

        let (client, server) = pair();
        let grants = BTreeMap::from([(a.public_key(), ())]);
        let wrong = nearlink_sdk::Identity::generate().public_key();
        let (client, _) = tokio::join!(connect(client, &a, &wrong), accept(server, &b, &grants, None));
        assert!(client.is_err());

        let (client, server) = pair();
        let mut client = wire(client).unwrap();
        client
            .send(Bytes::from_static(b"{\"type\":\"call\"}"))
            .await
            .unwrap();
        assert!(accept(server, &b, &grants, None).await.is_err());
    }

    #[tokio::test]
    async fn receive_cancellation_preserves_partially_arrived_frame() {
        use tokio::io::AsyncWriteExt;
        use tokio_util::codec::Encoder;
        let (client, server) = pair();
        let mut wire = wire(server).unwrap();
        let mut client = TcpStream::from_std({
            client.set_nonblocking(true).unwrap();
            client
        })
        .unwrap();
        let mut encoded = BytesMut::new();
        BytesCodec::new()
            .encode(
                Bytes::from_static(b"hello across a polling deadline"),
                &mut encoded,
            )
            .unwrap();
        client.write_all(&encoded[..2]).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(10), wire.next())
            .await
            .is_err());
        client.write_all(&encoded[2..]).await.unwrap();
        assert_eq!(
            &wire.next().await.unwrap().unwrap()[..],
            b"hello across a polling deadline"
        );
    }
}
