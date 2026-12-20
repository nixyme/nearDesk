//! Use the authenticated introduction as a second signaling channel. Exchange
//! one fresh IPv6 endpoint per side inside the encrypted session. There is no
//! redirect from A and no public listener. Keep A until both endpoints agree.
use super::*;
use crate::kcp_stream::KcpStream;
use hbb_common::{sodiumoxide::crypto::secretbox, tokio::net::UdpSocket};
use std::{
    net::{Ipv6Addr, SocketAddr},
    sync::Arc,
};

const PROBE: Duration = Duration::from_millis(750);
const CONFIRM: &[u8] = b"NearDesk verified direct path 1";

pub(crate) struct Path {
    pub stream: Stream,
    pub kcp: Option<KcpStream>,
}
impl Path {
    pub fn forwarded(stream: Stream) -> Self {
        Self { stream, kcp: None }
    }
}

pub(super) async fn select(stream: Stream, caller: bool, paired: bool) -> ResultType<Path> {
    // Only an existing pair may ask a device to use an additional address.
    let socket =
        if paired && enabled() && crate::get_ipv6_punch_enabled() && !crate::is_udp_disabled() {
            timeout(Duration::from_millis(100), crate::get_ipv6_socket())
                .await
                .ok()
                .flatten()
                .map(|(s, _)| s)
        } else {
            None
        };
    negotiate(stream, caller, socket, public).await
}

pub(super) fn public(addr: SocketAddr) -> bool {
    matches!(addr,SocketAddr::V6(a) if a.port() >= 1024 && a.ip().segments()[0] & 0xe000 == 0x2000
        && !a.ip().segments().starts_with(&[0x2001,0xdb8]) && crate::connection_policy::usable_direct_ip(addr.ip()))
}

// Fresh, independent transmit keys travel only inside the mutually authenticated channel.
fn offer(addr: SocketAddr, key: &secretbox::Key) -> Vec<u8> {
    let SocketAddr::V6(v6) = addr else {
        return vec![0];
    };
    [
        v6.ip().octets().as_slice(),
        &v6.port().to_be_bytes(),
        &key.0,
    ]
    .concat()
}
fn parse(data: &[u8], usable: impl Fn(SocketAddr) -> bool) -> Option<(SocketAddr, secretbox::Key)> {
    if data.len() != 18 + secretbox::KEYBYTES {
        return None;
    }
    let ip = Ipv6Addr::from(<[u8; 16]>::try_from(&data[..16]).ok()?);
    let peer = SocketAddr::new(ip.into(), u16::from_be_bytes([data[16], data[17]]));
    usable(peer).then_some((peer, secretbox::Key::from_slice(&data[18..])?))
}

pub(super) async fn negotiate(
    mut relay: Stream,
    caller: bool,
    socket: Option<Arc<UdpSocket>>,
    usable: impl Fn(SocketAddr) -> bool,
) -> ResultType<Path> {
    let socket = socket.filter(|s| s.local_addr().is_ok_and(&usable));
    let send = secretbox::gen_key();
    let mine = match socket.as_ref() {
        Some(s) => offer(s.local_addr()?, &send),
        None => vec![0],
    };
    relay.send_raw(mine).await?;
    let reply = read(&mut relay, 18 + secretbox::KEYBYTES).await?;
    if reply == [0] || socket.is_none() {
        return Ok(Path::forwarded(relay));
    }
    let candidate = async {
        let (peer, receive) =
            parse(&reply, usable).ok_or_else(|| anyhow!("invalid direct candidate"))?;
        let socket = socket.ok_or_else(|| anyhow!("missing UDP socket"))?;
        socket.connect(peer).await?;
        let packet = crate::punch_udp(socket.clone(), !caller).await?;
        let (kcp, mut direct) = if caller {
            KcpStream::connect(socket, PROBE).await?
        } else {
            KcpStream::accept(socket, PROBE, packet).await?
        };
        let Stream::Tcp(tcp) = &mut direct else {
            bail!("unexpected direct transport")
        };
        tcp.set_session_keys(receive, send);
        direct.send_raw(CONFIRM.to_vec()).await?;
        if read(&mut direct, CONFIRM.len()).await? != CONFIRM {
            bail!("direct path unconfirmed");
        }
        Ok::<_, hbb_common::anyhow::Error>(Path {
            stream: direct,
            kcp: Some(kcp),
        })
    };
    let ready = timeout(PROBE, candidate).await.ok().and_then(Result::ok);
    relay.send_raw(vec![u8::from(ready.is_some())]).await?;
    let peer_ready = read(&mut relay, 1).await? == [1];
    match ready {
        Some(mut path) if peer_ready => {
            // Both peers keep the forwarding pipe open until both votes arrived.
            path.stream.send_raw(CONFIRM.to_vec()).await?;
            if timeout(
                Duration::from_secs(2),
                read(&mut path.stream, CONFIRM.len()),
            )
            .await??
                != CONFIRM
            {
                bail!("direct commit failed");
            }
            Ok(path)
        }
        _ => Ok(Path::forwarded(relay)),
    }
}
