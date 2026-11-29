//! NearLink on the UDP socket whose peer address the rendezvous punch confirmed.

use super::{identity, StopDial, MIN_BUDGET};
use hbb_common::{
    anyhow::anyhow,
    config, log,
    nearlink_engine::{Identity, Link, Message},
    nearlink_stream::NearlinkStream,
    tokio::{self, net::UdpSocket},
    ResultType, Stream,
};
use std::{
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

pub(crate) async fn connect(socket: Arc<UdpSocket>, expected: [u8; 32]) -> ResultType<Stream> {
    open(socket, identity()?, Some(expected)).await
}

pub(crate) async fn accept(socket: Arc<UdpSocket>) -> ResultType<Stream> {
    open(socket, identity()?, None).await
}

async fn open(
    mut socket: Arc<UdpSocket>,
    identity: Identity,
    expected: Option<[u8; 32]>,
) -> ResultType<Stream> {
    let peer = socket.peer_addr()?;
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
    let cadence = base::nearlink_policy::punch_interval();
    let cancel = StopDial(Arc::new(AtomicBool::new(false)));
    let stop = cancel.0.clone();
    let link = tokio::task::spawn_blocking(move || -> ResultType<Link> {
        let stopped = || stop.load(Ordering::Acquire);
        if let Some(key) = expected {
            let link = Link::connect_with_cadence_until(
                socket, peer, &identity, MIN_BUDGET, cadence, &stopped,
            )?;
            if link.peer_identity() != key {
                return Err(anyhow!(
                    "NearLink identity differs from the signed peer on the confirmed UDP path"
                ));
            }
            Ok(link)
        } else {
            Ok(Link::accept_with_probe_cadence(
                socket,
                &identity,
                MIN_BUDGET,
                &[],
                &stopped,
                cadence,
            )?)
        }
    })
    .await??;
    log::info!("NearLink handshake completed on the confirmed UDP path");
    Ok(Stream::Nearlink(NearlinkStream::open(link)?))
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
        if controller_addr.is_ipv6() {
            // The rendezvous has connected the caller's socket to the advertised IPv6 endpoint.
            controller.connect(listener_addr).await.unwrap();
        }
        let device = Identity::generate();
        let key = if trust_listener {
            device.public_key()
        } else {
            Identity::generate().public_key()
        };
        let connect = async move {
            assert!(matches!(
                punch(controller.clone(), listener_addr, false, Mode::Only).await?,
                Transport::Nearlink
            ));
            assert_eq!(controller.peer_addr()?, listener_addr);
            open(controller, Identity::generate(), Some(key)).await
        };
        let listen = async move {
            assert!(matches!(
                punch(listener.clone(), controller_addr, true, Mode::Prefer).await?,
                Transport::Nearlink
            ));
            assert_eq!(listener.peer_addr()?, controller_addr);
            open(listener, device, None).await
        };
        tokio::join!(connect, listen)
    }

    #[tokio::test]
    async fn sends_and_receives_over_the_confirmed_socket() {
        for bind in ["127.0.0.1:0", "[::1]:0"] {
            confirmed_round_trip(bind).await;
        }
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
