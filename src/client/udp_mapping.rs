use super::{PunchHoleRequest, RendezvousMessage, ResultType, Stream, TransportKind};
use hbb_common::{
    log,
    tokio::{self, sync::watch, time::Instant},
};

pub(super) fn punch_type(request: &PunchHoleRequest, allow_tcp: bool) -> String {
    let mut transports = Vec::new();
    if request.udp_port > 0 {
        transports.push(TransportKind::Udp.label());
    }
    if allow_tcp {
        transports.push(TransportKind::Tcp.label());
    }
    if !request.socket_addr_v6.is_empty() {
        transports.push(TransportKind::Ipv6.label());
    }
    if !request.webrtc_sdp_offer.is_empty() {
        transports.push(TransportKind::WebRtc.label());
    }
    if transports.is_empty() {
        "Relay".to_owned()
    } else {
        transports.join("+")
    }
}

pub(super) async fn send_request(
    socket: &mut Stream,
    request: &PunchHoleRequest,
) -> ResultType<()> {
    let mut message = RendezvousMessage::new();
    message.set_punch_hole_request(request.clone());
    socket.send(&message).await
}

/// A late mapping gets one announcement on the original signaling connection while
/// its first request is unanswered. Keep the same offer, permissions and retry deadline.
pub(super) async fn next_reply(
    socket: &mut Stream,
    request: &mut PunchHoleRequest,
    mapping: &mut Option<watch::Receiver<u16>>,
    deadline: Instant,
) -> Option<RendezvousMessage> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let ms = remaining.as_millis().clamp(1, u64::MAX as u128) as u64;
        let read = tokio::time::timeout_at(
            deadline,
            crate::get_next_nonkeyexchange_msg(socket, Some(ms)),
        );
        let Some(rx) = mapping.as_mut() else {
            return read.await.ok().flatten();
        };
        tokio::select! {
            biased;
            reply = read => return reply.ok().flatten(),
            changed = rx.changed() => {
                let port = *rx.borrow_and_update();
                *mapping = None;
                if changed.is_ok() && port > 0 {
                    request.udp_port = i32::from(port);
                    // An older server can have closed its write path after queuing a valid
                    // answer. A failed supplemental send must still let us read that answer.
                    match tokio::time::timeout_at(deadline, send_request(socket, request)).await {
                        Ok(Ok(())) => log::debug!("Added late UDP mapping to pending punch request"),
                        Ok(Err(err)) => log::debug!("Late UDP mapping announcement failed: {err}"),
                        Err(_) => return None,
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::test_udp_uat;
    use hbb_common::{
        protobuf::Message as _,
        rendezvous_proto::{rendezvous_message::Union, PunchHoleResponse, TestNatResponse},
        tokio::{
            net::{TcpListener, TcpStream, UdpSocket},
            sync::oneshot,
            time::{timeout, Duration},
        },
    };
    use std::sync::Arc;

    async fn signaling_pair() -> (Stream, Stream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let local = client.local_addr().unwrap();
        let remote = server.local_addr().unwrap();
        (Stream::from(client, local), Stream::from(server, remote))
    }

    fn nat_reply(port: i32) -> Vec<u8> {
        let mut message = RendezvousMessage::new();
        message.set_test_nat_response(TestNatResponse {
            port,
            ..Default::default()
        });
        message.write_to_bytes().unwrap()
    }

    async fn read_request(stream: &mut Stream) -> PunchHoleRequest {
        match crate::get_next_nonkeyexchange_msg(stream, Some(2000))
            .await
            .unwrap()
            .union
        {
            Some(Union::PunchHoleRequest(request)) => request,
            _ => panic!("expected a punch request"),
        }
    }

    #[tokio::test]
    async fn late_same_socket_mapping_reannounces_only_once_and_preserves_the_offer() {
        let (mut client, mut signal) = signaling_pair().await;
        let session = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (publish, mut result) = watch::channel(0);
        let (_stop, stop_rx) = oneshot::channel();
        let probe = tokio::spawn(test_udp_uat(
            session.clone(),
            server.local_addr().unwrap(),
            publish,
            stop_rx,
        ));
        let mut buf = [0; 128];
        let (_, session_addr) = timeout(Duration::from_secs(2), server.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(session_addr, session.local_addr().unwrap());
        assert!(timeout(Duration::from_millis(20), result.changed())
            .await
            .is_err());
        let mut request = PunchHoleRequest {
            id: "test-peer".into(),
            webrtc_sdp_offer: "test-offer".into(),
            token: "session-token".into(),
            ..Default::default()
        };
        send_request(&mut client, &request).await.unwrap();
        let first = read_request(&mut signal).await;
        assert_eq!(first.udp_port, 0);
        let mut mapping = Some(result);
        let receive = next_reply(
            &mut client,
            &mut request,
            &mut mapping,
            Instant::now() + Duration::from_secs(3),
        );
        let respond = async {
            server
                .send_to(&nat_reply(30401), session_addr)
                .await
                .unwrap();
            let update = read_request(&mut signal).await;
            assert_eq!(
                update,
                PunchHoleRequest {
                    udp_port: 30401,
                    ..first
                }
            );
            let mut reply = RendezvousMessage::new();
            reply.set_punch_hole_response(PunchHoleResponse {
                is_udp: true,
                ..Default::default()
            });
            signal.send(&reply).await.unwrap();
            assert!(crate::get_next_nonkeyexchange_msg(&mut signal, Some(35))
                .await
                .is_none());
        };
        let (answer, ()) = tokio::join!(receive, respond);
        assert!(matches!(answer.unwrap().union, Some(Union::PunchHoleResponse(p)) if p.is_udp));
        assert!(mapping.is_none());
        probe.await.unwrap().unwrap();
        server.send_to(b"peer data", session_addr).await.unwrap();
        let (n, _) = timeout(Duration::from_secs(1), session.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buf[..n], b"peer data");
    }

    #[tokio::test]
    async fn an_existing_direct_answer_proceeds_while_the_mapping_is_pending() {
        let (mut client, mut server) = signaling_pair().await;
        let (_publish, rx) = watch::channel(0);
        let mut pending = Some(rx);
        let mut request = PunchHoleRequest::default();
        let mut reply = RendezvousMessage::new();
        reply.set_punch_hole_response(PunchHoleResponse::default());
        server.send(&reply).await.unwrap();
        let received = next_reply(
            &mut client,
            &mut request,
            &mut pending,
            Instant::now() + Duration::from_secs(1),
        )
        .await;
        assert_eq!(received, Some(reply));
        assert_eq!(request.udp_port, 0);
        assert!(crate::get_next_nonkeyexchange_msg(&mut server, Some(35))
            .await
            .is_none());
    }

    #[tokio::test]
    async fn only_a_valid_port_from_the_configured_rendezvous_finishes_the_probe() {
        let session = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let other = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (publish, mut result) = watch::channel(0);
        let (stop, stop_rx) = oneshot::channel();
        let probe = tokio::spawn(test_udp_uat(
            session,
            server.local_addr().unwrap(),
            publish,
            stop_rx,
        ));
        let mut buf = [0; 128];
        let (_, client) = timeout(Duration::from_secs(2), server.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        other.send_to(&nat_reply(23456), client).await.unwrap();
        for port in [-1, 0, 65536] {
            server.send_to(&nat_reply(port), client).await.unwrap();
        }
        assert!(timeout(Duration::from_millis(75), result.changed())
            .await
            .is_err());
        stop.send(()).unwrap();
        timeout(Duration::from_secs(1), probe)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(*result.borrow(), 0);
    }
}
