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
    Nearlink,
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
    punch_with_budget(socket, advertised, listen, mode, budget).await
}

async fn punch_with_budget(
    socket: Arc<UdpSocket>,
    advertised: SocketAddr,
    listen: bool,
    mode: Mode,
    budget: Duration,
) -> ResultType<Transport> {
    let tid = rand::random::<u64>();
    let probe = punch_packet(&PUNCH_PROBE, tid);
    let start = Instant::now();
    let deadline = start + budget;
    // A listener's sweep starts after the dial window and only covers the small offsets a
    // late retry can still need; the controller sweeps wider because it opens the path.
    let radius = if listen { LISTEN_RADIUS } else { RADIUS };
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
    let mut tick = tokio::time::interval_at(start, TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut next_probe = start;
    let mut index = 0;
    let mut candidate = None;
    let mut sent = 0u32;
    let mut received = 0u32;
    let mut errors = 0u32;
    let mut data = [0u8; 1500];

    loop {
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => {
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
                    next_probe = now + Duration::from_millis(100);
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
                        socket.connect(from).await?;
                        log::info!("UDP candidate confirmed: advertised {advertised}, actual {from}, {sent} probes, {:?}", start.elapsed());
                        return Ok(if native { Transport::Nearlink } else { Transport::Kcp(None) });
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
                        }
                    }
                    socket.send_to(&punch_packet(&PUNCH_ACK, peer_tid), from).await?;
                    if candidate.is_none() {
                        candidate = Some(from);
                        socket.send_to(&probe, from).await?;
                        sent += 1;
                    }
                } else if listen
                    && (candidate == Some(from) || (advertised.is_ipv6() && mode != Mode::Only))
                    && n >= std::mem::size_of::<kcp_sys::packet_def::KcpPacketHeader>()
                    && punch_tid(&data[..n], &PUNCH_ACK).is_none()
                {
                    socket.connect(from).await?;
                    log::info!("UDP candidate accepted: advertised {advertised}, actual {from}, {sent} probes, {:?}", start.elapsed());
                    if mode != Mode::Off && candidate == Some(from) {
                        if let Some(ack) = mapped_udp::initial_ack(&data[..n]) {
                            socket.send(&ack).await?;
                            return Ok(Transport::Nearlink);
                        }
                    }
                    if mode == Mode::Only {
                        bail!("NearLink-only peer did not select NearLink on the confirmed UDP path");
                    }
                    return Ok(Transport::Kcp(Some(BytesMut::from(&data[..n]))));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            punch_with_budget(c.clone(), advertised, false, Mode::Off, Duration::from_secs(2))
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
            let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
            let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let actual = peer.local_addr().unwrap();
            let advertised = SocketAddr::new(actual.ip(), actual.port() - offset);
            let responder = async move {
                let mut data = [0u8; 32];
                let (_, from) = peer.recv_from(&mut data).await.unwrap(); // first ACK is lost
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
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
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
