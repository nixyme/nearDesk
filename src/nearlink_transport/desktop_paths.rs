//! Add direct links only after desktop authorization. The primary, encrypted Link carries
//! the offer. Neither endpoint accepts a destination IP from a path offer. UDP ports are
//! observations of the candidate socket itself. No media or credentials go to rendezvous.
use super::{identity, Mode};
use hbb_common::{
    anyhow::anyhow,
    bail,
    config::Config,
    log,
    nearlink_engine::{Identity, Link, SessionId},
    nearlink_stream::{DesktopPaths, NearlinkStream},
    sodiumoxide::{crypto::auth, utils::memcmp},
    tokio::{self, net::UdpSocket, sync::mpsc, time},
    tokio_util::sync::CancellationToken,
    ResultType,
};
use std::{
    net::{IpAddr, SocketAddr, UdpSocket as Socket},
    sync::Arc,
    time::{Duration, Instant},
};

const READY: u8 = 1;
const OFFER: u8 = 2;
const ANSWER: u8 = 3;
const RETRY: Duration = Duration::from_millis(200);
const SETUP: Duration = Duration::from_secs(6);
const HANDSHAKE: Duration = Duration::from_millis(1800);
const MAPPING: Duration = Duration::from_millis(850);
const SLOTS: usize = 3;

pub(crate) fn enabled() -> bool {
    cfg!(all(windows, feature = "flutter"))
        && !Config::is_proxy()
        && !crate::common::is_udp_disabled()
        && Config::get_option("enable-desktop-multipath") != "N"
        && super::mode() != Mode::Off
}

pub(crate) fn remember_alternate(link: &NearlinkStream, addr: SocketAddr) {
    if addr.port() != 0
        && eligible(addr.ip())
        && crate::connection_policy::usable_direct_ip(addr.ip())
    {
        link.set_alternate_ip(addr.ip());
    }
}

fn eligible(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            crate::common::get_udp_punch_enabled() && !matches!(v4.octets(), [100, 64..=127, _, _])
        }
        IpAddr::V6(v6) => v6.to_ipv4_mapped().is_none() && crate::common::get_ipv6_punch_enabled(),
    }
}

pub(crate) fn host(paths: DesktopPaths) {
    start(paths, true)
}
pub(crate) fn controller(paths: DesktopPaths) {
    start(paths, false)
}

fn start(paths: DesktopPaths, host: bool) {
    if !enabled() {
        return;
    }
    let Some((rx, cancel, peer, alternate, pin)) = paths.begin() else {
        return;
    };
    if !eligible(peer.ip()) || !crate::connection_policy::usable_direct_ip(peer.ip()) {
        return;
    }
    tokio::spawn(async move {
        let Ok(identity) = identity() else {
            return;
        };
        let session = Session {
            paths,
            rx,
            cancel: cancel.clone(),
            host,
            identity,
            pin,
            peer,
            alternate: alternate.filter(|ip| eligible(*ip)),
        };
        tokio::select! {
            _ = cancel.cancelled() => (),
            result = session.run() => if let Err(err) = result {
                log::debug!("nearLink auxiliary paths unavailable: {err}");
            },
        }
    });
}

struct Session {
    paths: DesktopPaths,
    rx: mpsc::Receiver<Vec<u8>>,
    cancel: CancellationToken,
    host: bool,
    identity: Identity,
    pin: [u8; 32],
    peer: SocketAddr,
    alternate: Option<IpAddr>,
}

struct Candidate {
    socket: Socket,
    port: u16,
    peer: IpAddr,
}

// Select a second physical IPv4 interface only when the current route is itself physical.
// Do not route around a tunnel. Neither changing the default route nor binding a fixed port
// is necessary. The opposite endpoint confirms the real source of this socket before dialing.
fn second_interface(peer: SocketAddr) -> Option<IpAddr> {
    use default_net::interface::InterfaceType;
    if !peer.is_ipv4() || peer.ip().is_loopback() {
        return None;
    }
    let probe = Socket::bind("0.0.0.0:0").ok()?;
    probe.connect(peer).ok()?;
    let current = probe.local_addr().ok()?.ip();
    let adapters = default_net::get_interfaces();
    let physical = |nic: &&default_net::Interface| {
        matches!(
            nic.if_type,
            InterfaceType::Ethernet | InterfaceType::Wireless80211
        ) && nic.gateway.is_some()
            && nic.mac_addr.is_some()
    };
    let active = adapters
        .iter()
        .filter(physical)
        .find(|nic| nic.ipv4.iter().any(|ip| IpAddr::V4(ip.addr) == current))?;
    adapters
        .iter()
        .filter(physical)
        .filter(|nic| nic.index != active.index)
        .flat_map(|nic| nic.ipv4.iter())
        .filter(|ip| ip.addr.is_private())
        .map(|ip| IpAddr::V4(ip.addr))
        .find(|ip| *ip != current)
}

async fn observed_port(socket: Arc<UdpSocket>, server: SocketAddr) -> ResultType<u16> {
    let (port, result) = tokio::sync::watch::channel(0);
    let (_stop, stopped) = tokio::sync::oneshot::channel();
    crate::client::test_udp_uat(socket, server, port, stopped).await?;
    let port = *result.borrow();
    if port < 1024 {
        bail!("unusable UDP mapping");
    }
    Ok(port)
}

async fn prepare(peer: IpAddr, bind: Option<IpAddr>) -> ResultType<Candidate> {
    let local = bind.unwrap_or_else(|| Config::get_any_listen_addr(peer.is_ipv4()).ip());
    let socket = Arc::new(UdpSocket::bind(SocketAddr::new(local, 0)).await?);
    let port = if matches!(peer, IpAddr::V4(ip) if !ip.is_private() && !ip.is_loopback()) {
        let server = tokio::net::lookup_host(Config::get_rendezvous_server())
            .await?
            .find(SocketAddr::is_ipv4)
            .ok_or_else(|| anyhow!("no IPv4 signaling address"))?;
        observed_port(socket.clone(), server).await?
    } else {
        socket.local_addr()?.port()
    };
    let socket = Arc::try_unwrap(socket)
        .map_err(|_| anyhow!("mapping still active"))?
        .into_std()?;
    socket.set_nonblocking(false)?;
    Ok(Candidate { socket, port, peer })
}

async fn candidate(ip: Option<IpAddr>, bind: Option<IpAddr>) -> Option<Candidate> {
    time::timeout(MAPPING, prepare(ip?, bind)).await.ok()?.ok()
}

impl Session {
    // Both sides use a stable slot definition: same family, other family, second adapter.
    async fn candidates(&self, mask: u8, extra: Option<IpAddr>) -> [Option<Candidate>; SLOTS] {
        let (primary, alternate, adapter) = tokio::join!(
            candidate((mask & 1 != 0).then_some(self.peer.ip()), None),
            candidate(self.alternate.filter(|_| mask & 2 != 0), None),
            candidate((mask & 4 != 0).then_some(self.peer.ip()), extra)
        );
        [primary, alternate, adapter]
    }

    async fn run(mut self) -> ResultType<()> {
        // The bridge can outlive the login UI. It waits passively for the authorized host
        // before binding a socket or contacting signaling. Older peers simply never offer.
        let mut mask = if self.host {
            1
        } else {
            time::timeout(Duration::from_secs(90), async {
                while let Some(frame) = self.rx.recv().await {
                    if let [READY, flags] = &frame[..] {
                        return Ok(*flags);
                    }
                }
                Err(anyhow!("stream ended"))
            })
            .await??
        };
        let peer = self.peer;
        let extra = time::timeout(
            Duration::from_millis(400),
            tokio::task::spawn_blocking(move || second_interface(peer)),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .flatten();
        if self.host && self.alternate.is_some() {
            mask |= 2;
        }
        if self.alternate.is_none() {
            mask &= !2;
        }
        // Keep one end of the adapter trial on a known address. If both have a
        // second adapter, the host initiates from its second interface.
        let extra = if !self.host && mask & 4 != 0 {
            None
        } else {
            extra
        };
        if extra.is_some() {
            mask |= 4;
        }
        let mut ticket = auth::gen_key();
        let (local, remote_ports) = if self.host {
            let offer = time::timeout(SETUP, self.receive(&[READY, mask], OFFER)).await??;
            ticket.0.copy_from_slice(&offer[1..33]);
            let remote = ports(&offer);
            mask = 0;
            for (i, port) in remote.iter().enumerate() {
                if *port >= 1024 && (i != 1 || self.alternate.is_some()) {
                    mask |= 1 << i;
                }
            }
            let local = self.candidates(mask, extra).await;
            let answer = signal(ANSWER, &ticket, &local);
            let paths = self.paths.clone();
            let cancel = self.cancel.clone();
            tokio::spawn(async move {
                for _ in 0..8 {
                    if cancel.is_cancelled() || !paths.signal(&answer) {
                        break;
                    }
                    time::sleep(RETRY).await;
                }
            });
            (local, remote)
        } else {
            let local = self.candidates(mask, extra).await;
            let offer = signal(OFFER, &ticket, &local);
            let answer = time::timeout(SETUP, self.receive(&offer, ANSWER)).await??;
            if !memcmp(&answer[1..33], &ticket.0) {
                bail!("different desktop offer");
            }
            (local, ports(&answer))
        };
        for (index, (candidate, port)) in local.into_iter().zip(remote_ports).enumerate() {
            let Some(candidate) = candidate else { continue };
            if port < 1024 {
                continue;
            }
            let peer = SocketAddr::new(candidate.peer, port);
            let slot = index + 1;
            let (paths, cancel, pin, identity, host, ticket) = (
                self.paths.clone(),
                self.cancel.clone(),
                self.pin,
                self.identity.clone(),
                self.host,
                ticket.clone(),
            );
            tokio::task::spawn_blocking(move || {
                let connected = bind(
                    candidate.socket,
                    peer,
                    &identity,
                    pin,
                    &ticket,
                    slot,
                    host,
                    &cancel,
                );
                if let Ok(link) = connected {
                    if !cancel.is_cancelled() && paths.join(slot, link) {
                        log::info!(
                            "nearLink desktop joined verified direct path {} (IPv{})",
                            slot,
                            if peer.is_ipv6() { 6 } else { 4 }
                        );
                    }
                } else {
                    log::debug!("nearLink additional path {} unavailable", slot);
                }
            });
        }
        Ok(())
    }

    async fn receive(&mut self, out: &[u8], kind: u8) -> ResultType<Vec<u8>> {
        let mut retry = time::interval(RETRY);
        retry.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = retry.tick() => if !self.paths.signal(out) {bail!("link closed");},
                frame = self.rx.recv() => match frame {
                    Some(frame) if frame.len() == 39 && frame[0] == kind => return Ok(frame),
                    None => bail!("stream closed"),
                    _ => (),
                }
            }
        }
    }
}

fn signal(kind: u8, key: &auth::Key, local: &[Option<Candidate>; SLOTS]) -> [u8; 39] {
    let mut packet = [0; 39];
    packet[0] = kind;
    packet[1..33].copy_from_slice(&key.0);
    for (out, entry) in packet[33..].chunks_exact_mut(2).zip(local) {
        if let Some(candidate) = entry {
            out.copy_from_slice(&candidate.port.to_be_bytes());
        }
    }
    packet
}
fn ports(frame: &[u8]) -> [u16; SLOTS] {
    std::array::from_fn(|i| u16::from_be_bytes([frame[33 + 2 * i], frame[34 + 2 * i]]))
}

// A second uplink can have a different public IP or NAT port. Learn that endpoint
// only from the source of a valid, session-specific datagram, never from a peer-
// supplied address field. Keep sending for one extra round if the peer missed us.
fn confirm_source(
    socket: &Socket,
    target: SocketAddr,
    ticket: &auth::Key,
    host: bool,
    cancel: &CancellationToken,
) -> ResultType<SocketAddr> {
    let proof = |role: bool| {
        auth::authenticate(
            &[b"nearDesk path source v1".as_slice(), &[role as u8]].concat(),
            ticket,
        )
    };
    let local = proof(host);
    let remote = proof(!host);
    let end = Instant::now() + Duration::from_millis(900);
    let mut next = Instant::now();
    let mut buf = [0; 2048];
    while Instant::now() < end && !cancel.is_cancelled() {
        let now = Instant::now();
        if now >= next {
            let _ = socket.send_to(&local.0, target);
            next = now + Duration::from_millis(50);
        }
        socket.set_read_timeout(Some((next - now).max(Duration::from_millis(1))))?;
        match socket.recv_from(&mut buf) {
            Ok((n, addr))
                if addr.port() >= 1024 && addr.is_ipv4() && memcmp(&buf[..n], &remote.0) =>
            {
                if addr.ip().is_loopback() != target.ip().is_loopback() {
                    continue;
                }
                if !target.ip().is_loopback()
                    && (!crate::connection_policy::usable_direct_ip(addr.ip())
                        || !eligible(addr.ip()))
                {
                    continue;
                }
                for _ in 0..2 {
                    socket.send_to(&local.0, addr)?;
                }
                return Ok(addr);
            }
            Ok(_) => (),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                ()
            }
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(e) => return Err(e.into()),
        }
    }
    bail!("second interface path not confirmed")
}

// A valid device key alone cannot join a different desktop of the same two devices.
// Require a role- and slot-specific proof of the one-time key sent inside this session.
fn bind(
    socket: Socket,
    peer: SocketAddr,
    identity: &Identity,
    pin: [u8; 32],
    ticket: &auth::Key,
    slot: usize,
    host: bool,
    cancel: &CancellationToken,
) -> ResultType<Link> {
    let peer = if slot == 3 {
        confirm_source(&socket, peer, ticket, host, cancel)?
    } else {
        peer
    };
    let link = Link::handshake_until(
        socket,
        peer,
        identity,
        HANDSHAKE,
        SessionId::random(),
        &|| cancel.is_cancelled(),
    )?;
    if link.peer_identity() != pin {
        bail!("path identity mismatch");
    }
    let proof = |role: bool| {
        auth::authenticate(
            &[b"nearDesk path v1".as_slice(), &[slot as u8, role as u8]].concat(),
            ticket,
        )
    };
    let local = [b"\xf7NDP\x01".as_slice(), &proof(host).0].concat();
    let remote = [b"\xf7NDP\x01".as_slice(), &proof(!host).0].concat();
    let until = Instant::now() + Duration::from_millis(1100);
    while Instant::now() < until && !cancel.is_cancelled() {
        link.send(&local)?;
        if let Some(packet) = link.recv(Duration::from_millis(60))? {
            if !packet.starts_with(b"\xf7NDP\x01") {
                continue;
            }
            if !memcmp(&packet, &remote) {
                bail!("path proof mismatch");
            }
            for _ in 0..2 {
                link.send(&local)?;
            }
            return Ok(link);
        }
    }
    bail!("desktop path confirmation expired")
}

#[cfg(test)]
mod tests;
