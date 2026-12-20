//! Discover the peer's actual UDP port before connecting the socket to KCP.
//!
//! An endpoint-dependent NAT gives signaling and the peer different public ports. A connected
//! UDP socket silently discards the latter, even when its packet reaches this machine. Keep the
//! socket unconnected until a challenge or the peer's KCP handshake proves the candidate.

use super::{punch_packet, punch_tid, PUNCH_ACK, PUNCH_PROBE};
use crate::nearlink_transport::{mapped_udp, Mode};
use hbb_common::{
    anyhow::bail,
    bytes::BytesMut,
    log, rand, tokio,
    tokio::{
        net::UdpSocket,
        time::{Duration, Instant},
    },
    ResultType,
};
use std::{net::SocketAddr, sync::Arc};

/// How far the controller's port sweep may stray from the signaled port.
///
/// Every swept port is a distinct NAT mapping when the router is symmetric-NAT. The sweep
/// used to span 4097 ports; measured on 2026-11-26 against the 9950 host, a punch request
/// whose peer did not dial made the listener sweep that whole span, after which every
/// later punch answer (UDP and TCP alike) was lost for one to two minutes - the router's
/// mapping table was full. Even 257 ports per listener sweep still exhausted the table after
/// about eight burst requests, so the sweeps are now sized to the measured mapping budget.
const RADIUS: usize = 32;

/// The listener's sweep starts only after the controller's dial budget has elapsed, so it
/// covers late retries rather than the primary dial. Keep it small: it is the side that
/// accumulated mappings in the measured burst, and a large offset on the controller's port
/// is the controller's sweep's job to cover.
const LISTEN_RADIUS: usize = 8;
/// The primary socket and the extra local mappings raced by punch_symmetric.
const SYMMETRIC_CANDIDATES: usize = 4;
const BATCH: usize = 16;
const TICK: Duration = Duration::from_millis(20);
const SEARCH_DELAY: Duration = Duration::from_millis(300);
pub(crate) const SEARCH_WINDOW: Duration = Duration::from_secs(6);
const BUDGET: Duration = Duration::from_secs(14);

pub(crate) fn needs_candidate_search(peer: SocketAddr) -> bool {
    match peer.ip() {
        std::net::IpAddr::V4(ip) => {
            let octets = ip.octets();
            peer.port() >= 1024
                && !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_unspecified()
                && !ip.is_multicast()
                && !ip.is_broadcast()
                && !(octets[0] == 100 && (64..128).contains(&octets[1]))
        }
        _ => false,
    }
}

fn candidate_port(base: u16, index: usize) -> Option<u16> {
    if index > RADIUS * 2 {
        return None;
    }
    let offset = if index % 2 == 1 {
        (index as i32 + 1) / 2
    } else {
        -(index as i32 / 2)
    };
    let port = base as i32 + offset;
    (1024..=65535).contains(&port).then_some(port as u16)
}

#[derive(Debug)]
pub(crate) enum Transport {
    Kcp(Option<BytesMut>),
    Nearlink(SocketAddr),
}

/// The controller searches first while the listener keeps its destination fixed, so both NAT
/// mappings do not move simultaneously from the outset. In the second window the listener
/// searches and the controller revisits its candidates: earlier NAT filters may have expired.
/// Search at most `RADIUS * 2 + 1` distinct ports on the signaled IP, with two passes for the
/// controller and one for the listener, plus bounded keepalives. Session authentication follows
/// unchanged: a punch response establishes reachability, never the identity of the peer.
pub(crate) async fn punch(
    socket: Arc<UdpSocket>,
    advertised: SocketAddr,
    listen: bool,
    mode: Mode,
) -> ResultType<Transport> {
    // IPv6 already has a signaled socket at both ends. Allow the normal connected
    // UDP handshake budget and send only to that endpoint.
    let budget = if advertised.is_ipv6() { Duration::from_secs(3) } else { BUDGET };
    let defaults = base::nearlink_policy::StrategyParams {
        punch_interval_ms: 100, probe_interval_ms: TICK.as_millis() as u64, ..Default::default()
    };
    let policy = super::network_policy(defaults).await;
    search(socket, advertised, listen, mode, budget, if listen { LISTEN_RADIUS } else { RADIUS },
        policy.punch_interval(), Duration::from_millis(policy.probe_interval_ms)).await
}

#[cfg(test)]
async fn punch_with_budget(
    socket: Arc<UdpSocket>,
    advertised: SocketAddr,
    listen: bool,
    mode: Mode,
    budget: Duration,
) -> ResultType<Transport> {
    search(socket, advertised, listen, mode, budget, if listen { LISTEN_RADIUS } else { RADIUS },
        Duration::from_millis(100), TICK).await
}

/// Additional local mappings for a pair of symmetric NATs. Each extra socket contacts only
/// the signalled endpoint; the existing socket retains its normal bounded port search.
pub(crate) async fn punch_symmetric(
    socket: Arc<UdpSocket>, peer: SocketAddr, mode: Mode,
) -> ResultType<(Arc<UdpSocket>, Transport)> {
    use hbb_common::futures::{future::select_ok, FutureExt};
    use std::{collections::HashMap, net::IpAddr, sync::{Mutex, OnceLock}};
    // Stop adding mappings after repeated unsuccessful races on this peer's network.
    // The primary dial still runs and recovery on it clears the cooldown immediately.
    const QUIET: Duration = Duration::from_secs(60);
    static FAILURES: OnceLock<Mutex<HashMap<IpAddr, (u32, Instant)>>> = OnceLock::new();
    let failures = FAILURES.get_or_init(Default::default);
    let limit = super::network_policy(Default::default()).await.failures_before_disable;
    let extra_allowed = {
        let mut history = failures.lock().unwrap();
        history.retain(|_, (_, last)| last.elapsed() < QUIET);
        history.get(&peer.ip()).is_none_or(|(count, _)| *count < limit)
    };
    let mut attempts = Vec::new();
    attempts.push(async move {
        let transport = punch(socket.clone(), peer, false, mode).await?;
        Ok::<_, hbb_common::anyhow::Error>((socket, transport))
    }.boxed());
    let extra_count = if extra_allowed { SYMMETRIC_CANDIDATES - 1 } else { 0 };
    for _ in 0..extra_count {
        attempts.push(async move {
            let extra = Arc::new(UdpSocket::bind("0.0.0.0:0").await?);
            let selected = search(extra.clone(), peer, false, mode, Duration::from_millis(900), 0,
                Duration::from_millis(200), Duration::from_millis(200)).await?;
            Ok((extra, selected))
        }.boxed());
    }
    let result = select_ok(attempts).await.map(|(winner, _)| winner);
    let mut history = failures.lock().unwrap();
    if result.is_ok() {
        history.remove(&peer.ip());
    } else if extra_allowed && (history.len() < 128 || history.contains_key(&peer.ip())) {
        let entry = history.entry(peer.ip()).or_insert((0, Instant::now()));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = Instant::now();
    }
    result
}

async fn search(
    socket: Arc<UdpSocket>, advertised: SocketAddr, listen: bool, mode: Mode,
    budget: Duration, radius: usize, punch_interval: Duration, tick_interval: Duration,
) -> ResultType<Transport> {
    let tid = rand::random::<u64>();
    let probe = punch_packet(&PUNCH_PROBE, tid);
    let start = Instant::now();
    let deadline = start + budget;
    // A listener's sweep starts after the dial window and only covers the small offsets a
    // late retry can still need; the controller sweeps wider because it opens the path.
    let search_start = start
        + SEARCH_DELAY
        + if listen {
            SEARCH_WINDOW
        } else {
            Duration::ZERO
        };
    let first_search_end = search_start + SEARCH_WINDOW;
    let search_end = if listen {
        first_search_end
    } else {
        first_search_end + SEARCH_WINDOW
    };
    let mut retried = false;
    // Keep a fixed cadence: adding TICK to each wake-up accumulates Windows timer rounding.
    let mut tick = tokio::time::interval_at(start, tick_interval.min(punch_interval));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut next_probe = start;
    let mut index = 0;
    let mut candidate = None;
    // The controller can read the ACK on a later mapping first. Only a native
    // handshake can select one of these paths. KCP keeps the nominated path.
    let mut answered = [None; SYMMETRIC_CANDIDATES];
    // Current peers send the NearLink offer and the legacy ACK back to back.
    // UDP may deliver the legacy ACK first. Keep that exact fallback for one
    // tick, without extending the punch deadline or retrying the handshake.
    let mut fallback: Option<(SocketAddr, Instant)> = None;
    let mut sent = 0u32;
    let mut received = 0u32;
    let mut errors = 0u32;
    let mut data = [0u8; 1500];

    loop {
        let until = fallback.map_or(deadline, |(_, at)| at);
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(until) => {
                if let Some((peer, _)) = fallback {
                    socket.connect(peer).await?;
                    return Ok(Transport::Kcp(None));
                }
                bail!("UDP candidate search timed out: {sent} probes sent, {received} received, {errors} socket errors");
            }
            _ = tick.tick() => {
                let now = Instant::now();
                if now >= next_probe {
                    let target = candidate.unwrap_or(advertised);
                    match socket.send_to(&probe, target).await {
                        Ok(_) => sent += 1,
                        Err(_) => errors += 1,
                    }
                    next_probe = now + punch_interval;
                }
                // A port opened by our first sweep may be closed again before the listener's
                // reverse sweep. Revisit once while it searches; keep the first fixed phase.
                if !listen && !retried && now >= first_search_end {
                    index = 0;
                    retried = true;
                }
                if advertised.is_ipv4() && candidate.is_none() && now >= search_start && now < search_end {
                    for _ in 0..BATCH {
                        if index > radius * 2 { break; }
                        if let Some(port) = candidate_port(advertised.port(), index) {
                            let target = SocketAddr::new(advertised.ip(), port);
                            match socket.send_to(&probe, target).await {
                                Ok(_) => sent += 1,
                                Err(_) => errors += 1,
                            }
                        }
                        index += 1;
                    }
                }
            }
            result = socket.recv_from(&mut data) => {
                let (n, from) = match result {
                    Ok(packet) => packet,
                    Err(err) => {
                        errors += 1;
                        if errors == 1 { log::debug!("UDP candidate receive error, continuing within budget: {err}"); }
                        // Closed candidate ports produce ICMP errors; they must not pause the sweep.
                        match err.kind() {
                            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionRefused
                            | std::io::ErrorKind::Interrupted => continue,
                            _ => return Err(err.into()),
                        }
                    }
                };
                // Ignore delayed NAT-test responses and packets unrelated to the signaled peer.
                // A peer on the same LAN is signaled with the address the server observed (its
                // public address), but its packets arrive from its private LAN address. The
                // handshake above this layer is authenticated, so a local source is a valid
                // candidate even when it differs from the signaled address; dropping it breaks
                // the same-LAN direct path (measured 2026-11-27: the host answered the punch and
                // the client dialed, but the host discarded every LAN packet).
                let local_source = match from.ip() {
                    std::net::IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
                    std::net::IpAddr::V6(ip) => ip.is_unique_local() || ip.is_unicast_link_local(),
                };
                if (from.ip() != advertised.ip() && !local_source)
                    || (advertised.is_ipv6() && from.port() != advertised.port())
                {
                    continue;
                }
                let ack = punch_tid(&data[..n], &PUNCH_ACK);
                let native = !listen && mode != Mode::Off && ack == Some(mapped_udp::offer_ack(tid));
                if native || ack == Some(tid) {
                    candidate = Some(from);
                    if !listen && (native || mode != Mode::Only) {
                        if !native && mode == Mode::Prefer {
                            fallback.get_or_insert((from, (Instant::now() + TICK).min(deadline)));
                            continue;
                        }
                        log::info!("UDP candidate confirmed: advertised {advertised}, actual {from}, {sent} probes, {:?}", start.elapsed());
                        if native {
                            return Ok(Transport::Nearlink(from));
                        }
                        socket.connect(from).await?;
                        return Ok(Transport::Kcp(None));
                    }
                } else if let Some(peer_tid) = punch_tid(&data[..n], &PUNCH_PROBE) {
                    // A hairpin/loopback reflection of our probe cannot establish a peer path.
                    if peer_tid == tid {
                        continue;
                    }
                    received += 1;
                    // Keep answering until KCP starts: otherwise one lost ACK strands the other end.
                    if listen && mode != Mode::Off {
                        // An old controller ignores this unmatched ACK and uses the ordinary one.
                        let offer = punch_packet(&PUNCH_ACK, mapped_udp::offer_ack(peer_tid));
                        if let Err(error) = socket.send_to(&offer, from).await {
                            log::debug!("NearLink capability reply failed: {error}");
                        } else if advertised.is_ipv4() && from.ip() == advertised.ip()
                            && !answered.contains(&Some(from))
                        {
                            if let Some(slot) = answered.iter_mut().find(|slot| slot.is_none()) {
                                *slot = Some(from);
                            }
                        }
                    }
                    socket.send_to(&punch_packet(&PUNCH_ACK, peer_tid), from).await?;
                    if candidate.is_none() {
                        candidate = Some(from);
                        socket.send_to(&probe, from).await?;
                        sent += 1;
                    }
                } else if listen && ack.is_none() {
                    if mode != Mode::Off && (candidate == Some(from) || answered.contains(&Some(from))) {
                        if let Some(ack) = mapped_udp::initial_ack(&data[..n]) {
                            socket.send_to(&ack, from).await?;
                            return Ok(Transport::Nearlink(from));
                        }
                    }
                    if !(candidate == Some(from) || (advertised.is_ipv6() && mode != Mode::Only))
                        || n < std::mem::size_of::<kcp_sys::packet_def::KcpPacketHeader>()
                    {
                        continue;
                    }
                    log::info!("UDP candidate accepted: advertised {advertised}, actual {from}, {sent} probes, {:?}", start.elapsed());
                    if mode == Mode::Only {
                        bail!("NearLink-only peer did not select NearLink on the confirmed UDP path");
                    }
                    socket.connect(from).await?;
                    return Ok(Transport::Kcp(Some(BytesMut::from(&data[..n]))));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::nearlink_engine::{Message, SessionId};

    async fn wait_for_offer(socket: &UdpSocket, listener: SocketAddr, tid: u64) {
        socket.send_to(&punch_packet(&PUNCH_PROBE, tid), listener).await.unwrap();
        let mut buf = [0; 64];
        loop {
            let (n, peer) = socket.recv_from(&mut buf).await.unwrap();
            assert_eq!(peer, listener);
            if punch_tid(&buf[..n], &PUNCH_ACK) == Some(mapped_udp::offer_ack(tid)) {
                return;
            }
        }
    }

    #[tokio::test]
    async fn listener_follows_the_mapping_that_won_the_native_race() {
        let listener = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let addr = listener.local_addr().unwrap();
        let mut callers = Vec::new();
        for _ in 0..SYMMETRIC_CANDIDATES {
            callers.push(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        }
        let primary = callers[0].local_addr().unwrap();
        let last = callers.last().unwrap();
        let session = SessionId::random();
        let handshake = Message::Punch { session }.encode();
        let expected = Message::PunchAck { session }.encode();
        let exchange = async {
            // Retries on the initial mapping must not crowd out the other mappings.
            wait_for_offer(&callers[0], addr, 100).await;
            for (i, socket) in callers.iter().enumerate() {
                wait_for_offer(socket, addr, 100 + i as u64).await;
            }
            last.send_to(&handshake, addr).await.unwrap();
            let mut buf = [0; 64];
            loop {
                let (n, peer) = last.recv_from(&mut buf).await.unwrap();
                assert_eq!(peer, addr);
                if buf[..n] == expected { break; }
            }
        };
        let accept = punch_with_budget(listener.clone(), primary, true, Mode::Only, Duration::from_secs(1));
        let (selected, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(accept, exchange)
        }).await.unwrap();
        assert!(matches!(selected.unwrap(), Transport::Nearlink(peer) if peer == last.local_addr().unwrap()));
        assert!(listener.peer_addr().is_err());
    }

    #[tokio::test]
    async fn extra_mapping_requires_a_recorded_offer_and_an_exact_native_handshake() {
        let listener = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let addr = listener.local_addr().unwrap();
        let mut callers = Vec::new();
        for _ in 0..SYMMETRIC_CANDIDATES + 2 {
            callers.push(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        }
        let primary = callers[0].local_addr().unwrap();
        let exchange = async {
            for (i, socket) in callers[..=SYMMETRIC_CANDIDATES].iter().enumerate() {
                wait_for_offer(socket, addr, 100 + i as u64).await;
            }
            let mut packet = Message::Punch { session: SessionId::random() }.encode();
            // One overflow port and one never seen by this listener.
            for socket in &callers[SYMMETRIC_CANDIDATES..] {
                socket.send_to(&packet, addr).await.unwrap();
            }
            packet.push(0);
            callers[1].send_to(&packet, addr).await.unwrap();
            callers[1].send_to(&[0x42; 32], addr).await.unwrap();
        };
        let accept = punch_with_budget(listener.clone(), primary, true, Mode::Prefer, Duration::from_millis(350));
        let (selected, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(accept, exchange)
        }).await.unwrap();
        assert!(selected.unwrap_err().to_string().contains("timed out"));
        assert!(listener.peer_addr().is_err());
    }

    #[test]
    fn search_never_targets_lan_overlay_or_ipv6() {
        for address in [
            "192.168.3.18:22222",
            "10.0.0.1:22222",
            "172.28.1.1:22222",
            "100.115.186.7:22222",
            "127.0.0.1:22222",
            "[2408::1]:22222",
            "1.1.1.1:53",
        ] {
            assert!(!needs_candidate_search(address.parse().unwrap()));
        }
        assert!(needs_candidate_search(
            "116.147.105.154:22433".parse().unwrap()
        ));
        for base in [1024, 20000, 65000, 65535] {
            let ports: std::collections::HashSet<_> = (0..=RADIUS * 2)
                .filter_map(|n| candidate_port(base, n))
                .collect();
            assert!(ports.iter().all(|p| *p >= 1024));
            assert!(ports.contains(&base));
            assert!(candidate_port(base, RADIUS * 2 + 1).is_none());
        }
    }

    #[tokio::test]
    async fn reordered_legacy_ack_does_not_preempt_the_nearlink_offer() {
        for bind in ["[::1]:0", "127.0.0.1:0"] {
            let caller = Arc::new(UdpSocket::bind(bind).await.unwrap());
            let peer = UdpSocket::bind(bind).await.unwrap();
            let addr = peer.local_addr().unwrap();
            let reply = async {
                let mut data = [0; 64];
                let (n, from) = peer.recv_from(&mut data).await.unwrap();
                let tid = punch_tid(&data[..n], &PUNCH_PROBE).unwrap();
                for echo in [tid, mapped_udp::offer_ack(tid)] {
                    peer.send_to(&punch_packet(&PUNCH_ACK, echo), from).await.unwrap();
                }
            };
            let (winner, ()) = tokio::join!(
                punch_with_budget(caller.clone(), addr, false, Mode::Prefer, Duration::from_secs(1)),
                reply
            );
            assert!(matches!(winner.unwrap(), Transport::Nearlink(remote) if remote == addr));
            assert!(caller.peer_addr().is_err());
        }
    }

    #[tokio::test]
    async fn accepts_changed_source_port_and_preserves_first_kcp_packet() {
        let controller = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let listener = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let obsolete = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let controller_addr = controller.local_addr().unwrap();
        let listener_addr = listener.local_addr().unwrap();
        let advertised = obsolete.local_addr().unwrap();
        let mut syn = kcp_sys::packet_def::KcpPacket::new(0);
        syn.mut_header().set_syn(true);
        let syn = syn.inner();
        let expected = syn.clone();
        let c = controller.clone();
        let connect = async move {
            punch_with_budget(c.clone(), advertised, false, Mode::Prefer, Duration::from_secs(2))
                .await
                .unwrap();
            assert_eq!(c.peer_addr().unwrap(), listener_addr);
            c.send(&syn).await.unwrap();
        };
        let l = listener.clone();
        let accept = async move {
            let first = punch_with_budget(l.clone(), controller_addr, true, Mode::Off, Duration::from_secs(2))
                .await
                .unwrap();
            assert_eq!(l.peer_addr().unwrap(), controller_addr);
            assert!(matches!(first, Transport::Kcp(Some(packet)) if packet == expected));
        };
        tokio::join!(connect, accept);
    }

    #[tokio::test]
    async fn searches_remapped_ports_and_retries_a_lost_ack() {
        for offset in [3, 1500] {
            let socket = Arc::new(UdpSocket::bind("127.0.0.4:0").await.unwrap());
            let peer = UdpSocket::bind("127.0.0.4:0").await.unwrap();
            let controller = socket.local_addr().unwrap();
            let actual = peer.local_addr().unwrap();
            let advertised = SocketAddr::new(actual.ip(), actual.port() - offset);
            let responder = async move {
                let mut data = [0u8; 32];
                // A distant remapping is outside the capped sweep. The listener also knows
                // the controller's address from rendezvous and sends its own probe.
                let from = if offset as usize <= RADIUS {
                    peer.recv_from(&mut data).await.unwrap().1
                } else {
                    controller
                };
                peer.send_to(&punch_packet(&PUNCH_PROBE, 900), from)
                    .await
                    .unwrap();
                loop {
                    let (n, from) = peer.recv_from(&mut data).await.unwrap();
                    if let Some(tid) = punch_tid(&data[..n], &PUNCH_PROBE) {
                        peer.send_to(&punch_packet(&PUNCH_ACK, tid), from)
                            .await
                            .unwrap();
                        break;
                    }
                }
            };
            // A discovered port is retained and retried after the peer's probe, even if its ACK is lost.
            // Send that probe after the first search packet, as an actual punching peer would.
            let connector =
                punch_with_budget(socket.clone(), advertised, false, Mode::Off, Duration::from_secs(6));
            let (result, ()) = tokio::time::timeout(Duration::from_secs(7), async {
                tokio::join!(connector, responder)
            })
            .await
            .unwrap();
            assert!(result.is_ok());
            assert_eq!(socket.peer_addr().unwrap(), actual);
        }
    }

    #[tokio::test]
    async fn rejects_unmatched_ack_and_unsolicited_data_until_deadline() {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        peer.send_to(&punch_packet(&PUNCH_ACK, 0), socket.local_addr().unwrap())
            .await
            .unwrap();
        peer.send_to(&[0x42; 32], socket.local_addr().unwrap())
            .await
            .unwrap();
        let result = punch_with_budget(
            socket.clone(),
            peer.local_addr().unwrap(),
            true,
            Mode::Off,
            Duration::from_millis(150),
        )
        .await;
        assert!(result.is_err());
        assert!(socket.peer_addr().is_err());
    }

    #[tokio::test]
    async fn revisits_a_candidate_when_the_peer_opens_its_filter_later() {
        let socket = Arc::new(UdpSocket::bind("127.0.0.5:0").await.unwrap());
        let peer = UdpSocket::bind("127.0.0.5:0").await.unwrap();
        let actual = peer.local_addr().unwrap();
        let advertised = SocketAddr::new(actual.ip(), actual.port() - 3);
        let opens_at = Instant::now() + SEARCH_WINDOW;
        let responder = async move {
            let mut data = [0u8; 32];
            loop {
                let (n, from) = peer.recv_from(&mut data).await.unwrap();
                if Instant::now() < opens_at { continue; }
                if let Some(tid) = punch_tid(&data[..n], &PUNCH_PROBE) {
                    peer.send_to(&punch_packet(&PUNCH_ACK, tid), from).await.unwrap();
                    break;
                }
            }
        };
        let result = tokio::time::timeout(BUDGET + Duration::from_secs(1), async {
            let (result, ()) = tokio::join!(punch(socket.clone(), advertised, false, Mode::Off), responder);
            result
        }).await;
        assert!(matches!(result, Ok(Ok(_))), "candidate was not retried after peer filter opened: {result:?}");
        assert_eq!(socket.peer_addr().unwrap(), actual);
    }
}
