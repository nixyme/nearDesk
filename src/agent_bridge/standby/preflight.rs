//! Move the ordinary signed greeting ahead of OPEN. The one-time key stays
//! with the parked stream and is consumed only after rechecking both peers.
//! Neither a password challenge nor any desktop data is prepared in advance.
use super::*;
use hbb_common::{
    bytes::BytesMut, bytes_codec::BytesCodec, sodiumoxide::crypto::box_, tcp::Encrypt,
    tokio_util::codec::Encoder,
};

// Version 2 appears only inside a negotiated READY. The outer handshake and
// older workers keep using version 1. No receipt is sent to a legacy viewer.
pub(super) const VERSION: u32 = 2;
pub(super) const CONFIRMED: &[u8] = b"NearDesk standby active 2";

pub(crate) struct Greeting {
    pub bytes: Vec<u8>,
    pub secret: box_::SecretKey,
    id: String,
    public: Vec<u8>,
}

impl Greeting {
    pub fn new(id: &str, key: &[u8]) -> ResultType<Self> {
        let (secret, public) = Config::get_key_pair();
        let sk =
            sign::SecretKey::from_slice(&secret).ok_or_else(|| anyhow!("invalid device key"))?;
        let mut greeting = Self::signed(Config::get_id(), public, &sk)?;
        if crate::contact_access::relay_member(id, key) {
            let mut msg = Message::parse_from_bytes(&greeting.bytes)?;
            msg.mut_signed_id().device_relay_allowed = true;
            greeting.bytes = msg.write_to_bytes()?;
        }
        Ok(greeting)
    }

    pub fn signed(id: String, public: Vec<u8>, sk: &sign::SecretKey) -> ResultType<Self> {
        let (mut msg, secret) = crate::server::signed_greeting(id.clone(), sk, String::new())?;
        msg.mut_signed_id().standby_version = VERSION;
        Ok(Self {
            bytes: msg.write_to_bytes()?,
            secret,
            id,
            public,
        })
    }

    pub fn current(&self) -> bool {
        self.id == Config::get_id() && self.public == Config::get_key_pair().1
    }

    // Recheck the signed role against the original per-park challenge and peer.
    pub(crate) async fn finish(
        self,
        stream: &mut Stream,
        contact: &str,
        key: &[u8],
    ) -> ResultType<u32> {
        finish(stream, self.secret, Some((&self.bytes, contact, key))).await
    }
}

pub(super) fn parse_ready<'a>(
    ready: &'a [u8],
    outer: &Stream,
    id: &str,
    pin: &[u8],
) -> ResultType<(bool, Option<&'a [u8]>)> {
    let native = ready.starts_with(READY_NATIVE) && matches!(outer, Stream::Nearlink(_));
    let hello = ready
        .strip_prefix(if native { READY_NATIVE } else { READY })
        .ok_or_else(|| anyhow!("unexpected standby reply"))?;
    if hello.is_empty() {
        return Ok((native, None));
    }
    if hello.len() > 1024 || !verify_greeting(hello, id, pin)?.1 {
        bail!("invalid standby greeting");
    }
    Ok((native, Some(hello)))
}

pub(super) async fn activate(
    stream: Stream,
    id: &str,
    pin: &[u8],
    hello: Option<&[u8]>,
) -> ResultType<Stream> {
    match hello {
        Some(bytes) => answer_greeting(stream, id, pin, bytes).await,
        None => pinned_inner(stream, id, pin).await,
    }
}

// Deliver exactly one standard FramedStream record to a different GUI
// process. Subsequent bytes pass through the existing encrypted bridge.
pub(super) async fn forward_greeting(local: &mut TcpStream, bytes: &[u8]) -> ResultType<()> {
    let mut framed = BytesMut::new();
    BytesCodec::new().encode(bytes.to_vec().into(), &mut framed)?;
    local.write_all(&framed).await?;
    Ok(())
}

pub(super) fn relay_offer(bytes: &[u8]) -> Option<bool> {
    let msg = Message::parse_from_bytes(bytes).ok()?;
    let si = msg.signed_id();
    (si.device_relay_version == 1).then_some(si.device_relay_allowed)
}

pub(super) fn supports_role(offer: Option<bool>, role: u32) -> bool {
    use super::super::peer_relay::{DELIVER, REQUEST};
    matches!((offer, role), (Some(true), REQUEST) | (Some(_), DELIVER))
}

#[cfg(test)]
pub(crate) async fn finish_activation(
    stream: &mut Stream,
    secret: box_::SecretKey,
) -> ResultType<()> {
    finish(stream, secret, None).await.map(|_| ())
}

async fn finish(
    stream: &mut Stream,
    secret: box_::SecretKey,
    parked: Option<(&[u8], &str, &[u8])>,
) -> ResultType<u32> {
    let bytes = tokio::time::timeout(ACTIVATION_TIMEOUT, stream.next())
        .await?
        .ok_or_else(|| anyhow!("standby closed"))??;
    if bytes.len() > 1024 {
        bail!("oversize standby key reply");
    }
    let Some(message::Union::PublicKey(pk)) = Message::parse_from_bytes(&bytes)?.union else {
        bail!("expected standby key reply");
    };
    if pk.device_relay != 0 {
        let (hello, contact, key) = parked.ok_or_else(|| anyhow!("unexpected hop"))?;
        let msg = Message::parse_from_bytes(hello)?;
        let id = verified(
            pk.device_relay,
            &msg.signed_id().id,
            &pk.asymmetric_value,
            &pk.symmetric_value,
            &pk.standby_proof,
            key,
        );
        if id.as_deref() != Some(contact)
            || pk.standby_native
            || pk.standby_preflight
            || !supports_role(relay_offer(hello), pk.device_relay)
        {
            bail!("invalid parked device request");
        }
    } else if !pk.standby_proof.is_empty() {
        bail!("nested standby request");
    }
    stream.set_key(Encrypt::decode(
        &pk.symmetric_value,
        &pk.asymmetric_value,
        &secret,
    )?);
    if pk.standby_preflight {
        stream.send_raw(CONFIRMED.to_vec()).await?;
    }
    Ok(pk.device_relay)
}

#[cfg(test)]
#[tokio::test]
async fn only_a_signed_request_can_activate_a_parked_helper() {
    use super::super::peer_relay::{DELIVER, REQUEST};
    let (host, sk) = sign::gen_keypair();
    let (viewer, signer) = sign::gen_keypair();
    assert!(!supports_role(None, REQUEST));
    assert!(!supports_role(None, DELIVER));
    for (offered, signed, role, expected) in [
        (false, REQUEST, REQUEST, false),
        (true, REQUEST, DELIVER, false),
        (true, DELIVER, REQUEST, false),
        (true, REQUEST, REQUEST, true),
        (false, DELIVER, DELIVER, true),
    ] {
        let mut hello = Greeting::signed("helper".into(), host.0.to_vec(), &sk).unwrap();
        let mut msg = Message::parse_from_bytes(&hello.bytes).unwrap();
        msg.mut_signed_id().device_relay_allowed = offered;
        hello.bytes = msg.write_to_bytes().unwrap();
        let (ephemeral, _) = verify_greeting(&hello.bytes, "helper", &host.0).unwrap();
        let (public, sealed, session) = crate::create_symmetric_key_msg(ephemeral);
        let body = [
            proof_domain(signed).unwrap(),
            &msg.signed_id().id,
            &public,
            &sealed,
            b"viewer",
        ]
        .concat();
        let proof = [sign::sign_detached(&body, &signer).as_ref(), b"viewer"].concat();
        let mut reply = Message::new();
        reply.set_public_key(PublicKey {
            asymmetric_value: public,
            symmetric_value: sealed,
            standby_proof: proof.into(),
            device_relay: role,
            ..Default::default()
        });
        let (left, right) = tokio::io::duplex(2048);
        let addr = "127.0.0.1:1".parse().unwrap();
        let mut left = Stream::Tcp(FramedStream::from(left, addr));
        let mut right = Stream::Tcp(FramedStream::from(right, addr));
        left.send(&reply).await.unwrap();
        left.set_key(session);
        let result = hello.finish(&mut right, "viewer", &viewer.0).await;
        if expected {
            assert_eq!(result.unwrap(), role);
            right.send_raw(b"accepted".to_vec()).await.unwrap();
            expect(&mut left, b"accepted", ACTIVATION_TIMEOUT)
                .await
                .unwrap();
        } else {
            assert!(result.is_err());
        }
    }
}
