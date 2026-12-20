//! Both hops authenticate the helper. Only the endpoints know the session keys.
use super::*;
use hbb_common::{
    sodiumoxide::crypto::{kx, secretbox, sign},
    tcp::FramedStream,
};

pub(super) struct Identity {
    pub id: String,
    pub secret: sign::SecretKey,
}
impl Identity {
    pub fn local() -> ResultType<Self> {
        let (secret, public) = Config::get_key_pair();
        let id = Config::get_id();
        if !ssh::valid_id(&id) || secret.get(32..) != Some(public.as_slice()) {
            bail!("invalid local relay identity");
        }
        Ok(Self {
            id,
            secret: sign::SecretKey::from_slice(&secret)
                .ok_or_else(|| anyhow!("missing device key"))?,
        })
    }
}

// Length-prefix every variable field. The roles, three identities and both fresh
// ephemeral keys are signed so the helper cannot splice two sessions together.
fn transcript(
    source: &str,
    helper: &str,
    target: &str,
    client: &kx::PublicKey,
    server: &kx::PublicKey,
) -> Vec<u8> {
    let mut out = b"NearDesk device session v1\0".to_vec();
    for id in [source, helper, target] {
        out.extend_from_slice(&(id.len() as u32).to_le_bytes());
        out.extend_from_slice(id.as_bytes());
    }
    out.extend_from_slice(&client.0);
    out.extend_from_slice(&server.0);
    out
}

fn check(peer: &Member, data: &[u8], signature: &[u8]) -> ResultType<()> {
    let key =
        sign::PublicKey::from_slice(&peer.key).ok_or_else(|| anyhow!("invalid endpoint key"))?;
    let sig = sign::Signature::from_bytes(signature)
        .map_err(|_| anyhow!("malformed device signature"))?;
    if !sign::verify_detached(&sig, data, &key) {
        bail!("device session signature mismatch");
    }
    Ok(())
}

// Bound the pipe, use the existing desktop framing and retain KCP until disconnect.
fn session(leg: Leg, (receive, send): (kx::SessionKey, kx::SessionKey)) -> Stream {
    let (local, bridge) = tokio::io::duplex(64 * 1024);
    let addr = leg.stream.local_addr();
    tokio::spawn(async move {
        let _owner = leg.owner;
        standby::bridge(bridge, leg.stream).await;
    });
    let mut inner = FramedStream::from(local, addr).with_network_path("PeerRelay");
    inner.set_session_keys(secretbox::Key(receive.0), secretbox::Key(send.0));
    inner.codec_mut().set_max_packet_length(64 * 1024 * 1024);
    Stream::Tcp(inner)
}

const FINISHED: &[u8] = b"NearDesk device session confirmed 1";

pub(super) async fn initiate(
    mut leg: Leg,
    source: &Identity,
    helper: &str,
    target: &Member,
) -> ResultType<Stream> {
    let (public, secret) = kx::gen_keypair();
    leg.stream.send_raw(public.0.to_vec()).await?;
    let reply = read(&mut leg.stream, kx::PUBLICKEYBYTES + sign::SIGNATUREBYTES).await?;
    if reply.len() != kx::PUBLICKEYBYTES + sign::SIGNATUREBYTES {
        bail!("invalid session reply");
    }
    let (remote, signature) = reply.split_at(kx::PUBLICKEYBYTES);
    let remote = kx::PublicKey::from_slice(remote).ok_or_else(|| anyhow!("invalid server key"))?;
    let mut data = transcript(&source.id, helper, &target.id, &public, &remote);
    check(target, &data, signature)?;
    let keys = kx::client_session_keys(&public, &secret, &remote)
        .map_err(|_| anyhow!("invalid session key"))?;
    data.push(1);
    leg.stream
        .send_raw(sign::sign_detached(&data, &source.secret).as_ref().to_vec())
        .await?;
    let mut stream = session(leg, keys);
    if read(&mut stream, FINISHED.len()).await? != FINISHED {
        bail!("missing server confirmation");
    }
    stream.send_raw(FINISHED.to_vec()).await?;
    Ok(stream)
}

pub(super) async fn receive(
    mut leg: Leg,
    source: &Member,
    helper: &str,
    target: &Identity,
) -> ResultType<Stream> {
    let request = read(&mut leg.stream, kx::PUBLICKEYBYTES).await?;
    let remote =
        kx::PublicKey::from_slice(&request).ok_or_else(|| anyhow!("invalid client key"))?;
    let (public, secret) = kx::gen_keypair();
    let keys = kx::server_session_keys(&public, &secret, &remote)
        .map_err(|_| anyhow!("invalid session key"))?;
    let mut data = transcript(&source.id, helper, &target.id, &remote, &public);
    let signature = sign::sign_detached(&data, &target.secret);
    leg.stream
        .send_raw([public.0.as_slice(), signature.as_ref()].concat())
        .await?;
    data.push(1);
    check(
        source,
        &data,
        &read(&mut leg.stream, sign::SIGNATUREBYTES).await?,
    )?;
    let mut stream = session(leg, keys);
    stream.send_raw(FINISHED.to_vec()).await?;
    if read(&mut stream, FINISHED.len()).await? != FINISHED {
        bail!("missing client confirmation");
    }
    Ok(stream)
}
