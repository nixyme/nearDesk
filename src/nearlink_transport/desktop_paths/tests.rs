use super::*;
use hbb_common::{
    bytes::Bytes,
    protobuf::Message as _,
    rendezvous_proto::{RendezvousMessage, TestNatResponse},
};

fn local() -> Socket {
    Socket::bind("127.0.0.1:0").unwrap()
}

fn pair() -> [(NearlinkStream, Identity); 2] {
    let (a, b) = (local(), local());
    let peer = b.local_addr().unwrap();
    let first = Identity::generate();
    let second = Identity::generate();
    let listener =
        std::thread::spawn(move || (Link::accept(b, &second, HANDSHAKE).unwrap(), second));
    let link = Link::handshake(a, peer, &first, HANDSHAKE, SessionId::random()).unwrap();
    let (other, second) = listener.join().unwrap();
    [(link, first), (other, second)].map(|(l, id)| {
        (
            NearlinkStream::open_with_service_slice(l, Duration::from_millis(5)).unwrap(),
            id,
        )
    })
}
fn session(stream: &NearlinkStream, identity: Identity, host: bool) -> Session {
    let paths = stream.desktop_paths();
    let (rx, cancel, peer, alternate, pin) = paths.begin().unwrap();
    assert!(paths.begin().is_none(), "one enrollment per session");
    Session {
        paths,
        rx,
        cancel,
        peer,
        alternate,
        pin,
        host,
        identity,
    }
}

#[tokio::test]
async fn authorized_direct_links_exchange_the_same_desktop_over_v4_and_v6() {
    let [(mut a, id_a), (mut b, id_b)] = pair();
    for s in [&a, &b] {
        s.set_alternate_ip("::1".parse().unwrap());
    }
    let host = session(&b, id_b, true);
    let client = session(&a, id_a, false);
    let started = Instant::now();
    let ctrl = tokio::spawn(client.run());
    time::sleep(Duration::from_millis(75)).await;
    assert_eq!(a.joined_paths(), 1);
    a.send_bytes(Bytes::from_static(b"login")).await.unwrap();
    assert_eq!(&b.next_timeout(800).await.unwrap().unwrap()[..], b"login");
    let join = tokio::spawn(host.run());
    // Neither login nor the first full picture waits for a helper to join.
    b.send_bytes(Bytes::from_static(b"first picture"))
        .await
        .unwrap();
    assert_eq!(
        &a.next_timeout(800).await.unwrap().unwrap()[..],
        b"first picture"
    );
    ctrl.await.unwrap().unwrap();
    join.await.unwrap().unwrap();
    time::timeout(Duration::from_secs(5), async {
        while a.joined_paths() != 3 || b.joined_paths() != 3 || !a.has_backup() || !b.has_backup() {
            time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("authenticated IPv4 and IPv6 helpers");
    eprintln!(
        "encrypted loopback: paths={} joined after {:?} including 75ms simulated login",
        a.joined_paths(),
        started.elapsed()
    );
    // Exercise a burst larger than both queues while the viewer drains it.
    let send = async {
        for i in 0..150u16 {
            a.send_bytes(Bytes::copy_from_slice(&i.to_be_bytes()))
                .await
                .unwrap();
        }
    };
    let receive = async {
        for i in 0..150u16 {
            assert_eq!(
                &b.next_timeout(1000).await.unwrap().unwrap()[..],
                &i.to_be_bytes()
            );
        }
    };
    time::timeout(Duration::from_secs(5), async {
        tokio::join!(send, receive)
    })
    .await
    .expect("the reliable stream drains while the viewer consumes frames");
    assert!(b.next_timeout(60).await.is_none());
    let closed = a.closed();
    drop(a);
    time::timeout(Duration::from_secs(1), closed).await.unwrap();
    assert!(time::timeout(Duration::from_secs(2), b.next())
        .await
        .unwrap()
        .is_none());
}

#[test]
fn different_egress_ip_must_prove_the_current_desktop_before_joining() {
    let host = Socket::bind("127.0.0.2:0").unwrap();
    let viewer = local();
    let correct = host.local_addr().unwrap();
    let previous = local();
    let expected = previous.local_addr().unwrap();
    let target = viewer.local_addr().unwrap();
    let host_key = Identity::generate();
    let viewer_key = Identity::generate();
    let host_pk = host_key.public_key();
    let viewer_pk = viewer_key.public_key();
    let ticket = auth::gen_key();
    let copy = ticket.clone();
    let stranger = local();
    stranger.send_to(&[1u8; 32], target).unwrap();
    let handle = std::thread::spawn(move || {
        bind(
            host,
            target,
            &host_key,
            viewer_pk,
            &ticket,
            3,
            true,
            &CancellationToken::new(),
        )
    });
    let client = bind(
        viewer,
        expected,
        &viewer_key,
        host_pk,
        &copy,
        3,
        false,
        &CancellationToken::new(),
    )
    .unwrap();
    let server = handle.join().unwrap().unwrap();
    assert_eq!(client.peer_addr(), correct);
    assert_eq!(server.peer_addr(), target);
}

#[test]
fn foreign_session_or_identity_cannot_attach() {
    for wrong_device in [false, true] {
        let (a, b) = (local(), local());
        let (addr_a, addr_b) = (a.local_addr().unwrap(), b.local_addr().unwrap());
        let (first, second) = (Identity::generate(), Identity::generate());
        let (pk_a, pk_b) = (first.public_key(), second.public_key());
        let left_key = auth::gen_key();
        let right_key = if wrong_device {
            left_key.clone()
        } else {
            auth::gen_key()
        };
        let other = std::thread::spawn(move || {
            bind(
                b,
                addr_a,
                &second,
                pk_a,
                &right_key,
                1,
                true,
                &CancellationToken::new(),
            )
        });
        let err = bind(
            a,
            addr_b,
            &first,
            if wrong_device { [0; 32] } else { pk_b },
            &left_key,
            1,
            false,
            &CancellationToken::new(),
        )
        .err()
        .unwrap();
        assert!(
            err.to_string()
                .contains(if wrong_device { "identity" } else { "proof" }),
            "{err}"
        );
        assert!(other.join().unwrap().is_err());
    }
}

#[tokio::test]
async fn only_signaling_can_report_the_mapping_of_this_socket() {
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let source = server.local_addr().unwrap();
    let measured = observed_port(socket.clone(), source);
    let answer = async {
        let mut buf = [0; 128];
        let (_, target) = server.recv_from(&mut buf).await.unwrap();
        assert_eq!(target, socket.local_addr().unwrap());
        let reply = |port| {
            let mut r = RendezvousMessage::new();
            r.set_test_nat_response(TestNatResponse {
                port,
                ..Default::default()
            });
            r.write_to_bytes().unwrap()
        };
        local().send_to(&reply(44444), target).unwrap();
        time::sleep(Duration::from_millis(15)).await;
        server.send_to(&reply(58931), target).await.unwrap();
    };
    let (port, ()) = time::timeout(Duration::from_secs(2), async {
        tokio::join!(measured, answer)
    })
    .await
    .unwrap();
    assert_eq!(port.unwrap(), 58931);
}
