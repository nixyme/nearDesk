//! NearLink on the UDP socket whose peer address the rendezvous punch confirmed.

use super::{identity, StopDial, MIN_BUDGET};
use hbb_common::{
    anyhow::anyhow,
    config, log,
    nearlink_engine::{Identity, Link, Message},
    tokio::{self, net::UdpSocket},
    ResultType, Stream,
};
use std::{
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

/// A second, domain-separated echo of the controller's random challenge advertises v1.
/// Legacy peers ignore it and still receive the original ACK. Neither ACK authenticates a peer.
pub(crate) fn offer_ack(transaction: u64) -> u64 {
    transaction ^ u64::from_le_bytes(*b"NearLnk1")
}

pub(crate) fn initial_ack(packet: &[u8]) -> Option<Vec<u8>> {
    if let Ok(Message::Punch { session }) = Message::decode(packet) {
        if packet.len() == 2 + session.0.len() {
            return Some(Message::PunchAck { session }.encode());
        }
    }
    None
}

pub(crate) fn peer_key(peer: &str, signed: &[u8], root: &str) -> Option<[u8; 32]> {
    let root = crate::get_rs_pk(if root.is_empty() {
        config::RS_PUB_KEY
    } else {
        root
    })?;
    let (id, key) = crate::decode_id_pk(signed, &root).ok()?;
    (id == peer).then_some(key)
}

pub(crate) async fn connect(socket: Arc<UdpSocket>, peer: SocketAddr, expected: [u8; 32]) -> ResultType<Stream> {
    open(socket, peer, identity()?, Some(expected)).await
}

pub(crate) async fn accept(socket: Arc<UdpSocket>, peer: SocketAddr) -> ResultType<Stream> {
    open(socket, peer, identity()?, None).await
}

async fn open(
    mut socket: Arc<UdpSocket>,
    peer: SocketAddr,
    identity: Identity,
    expected: Option<[u8; 32]>,
) -> ResultType<Stream> {
    // A short-lived registration resend may still own the socket. Only its sole owner
    // may deregister it from Tokio and switch to the engine's blocking I/O.
    let release_by = Instant::now() + Duration::from_secs(1);
    let socket = loop {
        match Arc::try_unwrap(socket) {
            Ok(socket) => break socket.into_std()?,
            Err(shared) if Instant::now() < release_by => socket = shared,
            Err(_) => return Err(anyhow!("UDP mapping is still in use by signaling")),
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    socket.set_nonblocking(false)?;
    let cancel = StopDial(Arc::new(AtomicBool::new(false)));
    let stop = cancel.0.clone();
    let link = tokio::task::spawn_blocking(move || -> ResultType<Link> {
        let policy = super::dial_policy(MIN_BUDGET, &base::nearlink_policy::local_environment(crate::common::verified_ipv6()));
        let cadence = policy.punch_interval();
        let budget = policy.connect_budget().min(Duration::from_millis(policy.direct_timeout_ms));
        let stopped = || stop.load(Ordering::Acquire);
        if let Some(key) = expected {
            let link = Link::connect_with_cadence_until(
                socket, peer, &identity, budget, cadence, &stopped,
            )?;
            if link.peer_identity() != key {
                return Err(anyhow!(
                    "NearLink identity differs from the signed peer on the confirmed UDP path"
                ));
            }
            Ok(link)
        } else {
            Ok(Link::accept_from(
                socket,
                peer,
                &identity,
                budget,
                &stopped,
                cadence,
            )?)
        }
    })
    .await??;
    log::info!("NearLink handshake completed on the confirmed UDP path");
    Ok(Stream::Nearlink(super::open_stream(link).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        common::udp_candidates::{punch, Transport},
        nearlink_transport::Mode,
    };

    async fn socket(bind: &str) -> Arc<UdpSocket> {
        Arc::new(UdpSocket::bind(bind).await.unwrap())
    }

    async fn native_pair(bind: &str, trust_listener: bool) -> (ResultType<Stream>, ResultType<Stream>) {
        let controller = socket(bind).await;
        let listener = socket(bind).await;
        let controller_addr = controller.local_addr().unwrap();
        let listener_addr = listener.local_addr().unwrap();
        let device = Identity::generate();
        let key = if trust_listener {
            device.public_key()
        } else {
            Identity::generate().public_key()
        };
        let connect = async move {
            let Transport::Nearlink(peer) = punch(controller.clone(), listener_addr, false, Mode::Only).await? else {
                panic!("expected NearLink");
            };
            assert_eq!(peer, listener_addr);
            assert!(controller.peer_addr().is_err());
            open(controller, peer, Identity::generate(), Some(key)).await
        };
        let listen = async move {
            let Transport::Nearlink(peer) = punch(listener.clone(), controller_addr, true, Mode::Prefer).await? else {
                panic!("expected NearLink");
            };
            assert_eq!(peer, controller_addr);
            assert!(listener.peer_addr().is_err());
            open(listener, peer, device, None).await
        };
        tokio::join!(connect, listen)
    }

    #[tokio::test]
    async fn sends_and_receives_over_the_confirmed_socket() {
        for bind in ["127.0.0.1:0", "[::1]:0"] {
            confirmed_round_trip(bind).await;
        }
    }

    #[tokio::test]
    async fn mapped_session_receives_and_replies_after_nat_port_changes() {
        let caller = socket("127.0.0.1:0").await;
        let host = socket("127.0.0.1:0").await;
        let old = socket("127.0.0.1:0").await;
        let new = socket("127.0.0.1:0").await;
        let caller_addr = caller.local_addr().unwrap();
        let host_addr = host.local_addr().unwrap();
        let old_addr = old.local_addr().unwrap();
        let new_addr = new.local_addr().unwrap();
        let (rebind, mut rebound) = tokio::sync::watch::channel(false);
        let forward = tokio::spawn(async move {
            let mut packets = [[0; 2048]; 2];
            let [old_packet, new_packet] = &mut packets;
            loop {
                tokio::select! {
                    result = old.recv_from(old_packet) => {
                        let (n, from) = result.unwrap();
                        if from == host_addr {
                            let source = if *rebound.borrow() { &new } else { &old };
                            source.send_to(&old_packet[..n], caller_addr).await.unwrap();
                        } else if from == caller_addr && !*rebound.borrow() {
                            old.send_to(&old_packet[..n], host_addr).await.unwrap();
                        }
                    }
                    result = new.recv_from(new_packet) => {
                        let (n, from) = result.unwrap();
                        if from == caller_addr && *rebound.borrow() {
                            old.send_to(&new_packet[..n], host_addr).await.unwrap();
                        }
                    }
                    closed = rebound.changed() => if closed.is_err() { break; }
                }
            }
        });
        let receiver = Identity::generate();
        let key = receiver.public_key();
        let client = async {
            let Transport::Nearlink(peer) = punch(caller.clone(), old_addr, false, Mode::Only).await.unwrap() else { panic!("expected NearLink") };
            open(caller, peer, Identity::generate(), Some(key)).await.unwrap()
        };
        let server = async {
            let Transport::Nearlink(peer) = punch(host.clone(), old_addr, true, Mode::Only).await.unwrap() else { panic!("expected NearLink") };
            open(host, peer, receiver, None).await.unwrap()
        };
        let (mut client, mut server) = tokio::join!(client, server);
        rebind.send(true).unwrap();
        server.send_raw(b"after rebind".to_vec()).await.unwrap();
        assert_eq!(&client.next_timeout(3000).await.unwrap().unwrap()[..], b"after rebind");
        // A reply can only travel through the new port once the challenge has returned.
        let Stream::Nearlink(stream) = &client else { panic!("expected NearLink") };
        tokio::time::timeout(Duration::from_secs(3), async {
            while stream.link().peer_addr() != new_addr {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        client.send_raw(b"return path".to_vec()).await.unwrap();
        assert_eq!(&server.next_timeout(3000).await.unwrap().unwrap()[..], b"return path");
        drop(rebind);
        forward.await.unwrap();
    }

    async fn confirmed_round_trip(bind: &str) {
        let (client, host) = native_pair(bind, true).await;
        let (mut client, mut host) = (client.unwrap(), host.unwrap());
        assert!(matches!(
            (&client, &host),
            (Stream::Nearlink(_), Stream::Nearlink(_))
        ));
        client.send_raw(b"file".to_vec()).await.unwrap();
        assert_eq!(
            &host.next_timeout(2000).await.unwrap().unwrap()[..],
            b"file"
        );
        host.send_raw(b"receipt".to_vec()).await.unwrap();
        assert_eq!(
            &client.next_timeout(2000).await.unwrap().unwrap()[..],
            b"receipt"
        );
    }

    #[tokio::test]
    async fn requires_the_enrolled_receiver_identity() {
        for bind in ["127.0.0.1:0", "[::1]:0"] {
            let (client, _) = native_pair(bind, false).await;
            assert!(matches!(client, Err(e) if e.to_string().contains("identity differs")));
        }
    }

    #[tokio::test]
    async fn exact_ipv6_listener_preserves_an_older_callers_first_kcp_syn() {
        let caller = socket("[::1]:0").await;
        let receiver = socket("[::1]:0").await;
        let source = caller.local_addr().unwrap();
        let destination = receiver.local_addr().unwrap();
        let mut syn = kcp_sys::packet_def::KcpPacket::new(0);
        syn.mut_header().set_syn(true);
        let packet = syn.inner();
        caller.send_to(&packet, destination).await.unwrap();
        let first = punch(receiver, source, true, Mode::Prefer).await.unwrap();
        assert!(matches!(first, Transport::Kcp(Some(data)) if data == packet));
    }

    #[tokio::test]
    async fn strict_ipv6_does_not_report_a_legacy_ack_as_a_native_session() {
        let caller = socket("[::1]:0").await;
        let receiver = socket("[::1]:0").await;
        let destination = receiver.local_addr().unwrap();
        receiver.connect(caller.local_addr().unwrap()).await.unwrap();
        caller.connect(destination).await.unwrap();
        let (result, _) = tokio::join!(
            punch(caller, destination, false, Mode::Only),
            crate::punch_udp(receiver, true)
        );
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn exact_ipv6_endpoint_interoperates_with_the_connected_udp_punch_in_either_role() {
        for old_caller in [false, true] {
            let caller = socket("[::1]:0").await;
            let receiver = socket("[::1]:0").await;
            let source = caller.local_addr().unwrap();
            let destination = receiver.local_addr().unwrap();
            caller.connect(destination).await.unwrap();
            receiver.connect(source).await.unwrap();
            let mut syn = kcp_sys::packet_def::KcpPacket::new(0);
            syn.mut_header().set_syn(true);
            let packet = syn.inner();
            let connect = async {
                if old_caller {
                    assert!(crate::punch_udp(caller.clone(), false).await.unwrap().is_none());
                } else {
                    assert!(matches!(punch(caller.clone(), destination, false, Mode::Prefer).await.unwrap(), Transport::Kcp(None)));
                }
                caller.send(&packet).await.unwrap();
            };
            let accept = async {
                let first = if old_caller {
                    punch(receiver, source, true, Mode::Prefer).await.unwrap()
                } else {
                    Transport::Kcp(crate::punch_udp(receiver, true).await.unwrap())
                };
                assert!(matches!(first, Transport::Kcp(Some(data)) if data == packet));
            };
            tokio::join!(connect, accept);
        }
    }

    #[tokio::test]
    async fn a_legacy_peer_in_either_role_receives_the_first_kcp_packet() {
        for (controller_mode, listener_mode) in
            [(Mode::Off, Mode::Prefer), (Mode::Prefer, Mode::Off)]
        {
            let controller = socket("127.0.0.1:0").await;
            let listener = socket("127.0.0.1:0").await;
            let controller_addr = controller.local_addr().unwrap();
            let listener_addr = listener.local_addr().unwrap();
            let mut syn = kcp_sys::packet_def::KcpPacket::new(0);
            syn.mut_header().set_syn(true);
            let packet = syn.inner();
            let connect = async {
                assert!(matches!(
                    punch(controller.clone(), listener_addr, false, controller_mode)
                        .await
                        .unwrap(),
                    Transport::Kcp(None)
                ));
                controller.send(&packet).await.unwrap();
            };
            let listen = async {
                let first = punch(listener, controller_addr, true, listener_mode)
                    .await
                    .unwrap();
                assert!(matches!(first, Transport::Kcp(Some(data)) if data == packet));
            };
            tokio::join!(connect, listen);
        }
    }
}
