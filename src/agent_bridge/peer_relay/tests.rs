use super::*;
use hbb_common::{
    protobuf::Message as _,
    rendezvous_proto::{IdPk, PunchHoleResponse, RendezvousMessage},
    sodiumoxide::crypto::{secretbox, sign},
    tcp::FramedStream,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

mod parked;

#[test]
fn an_assisted_address_is_one_global_ipv6_endpoint() {
    for ip in [
        "[::1]:55000",
        "[fe80::1]:55000",
        "[fc00::1]:55000",
        "[ff00::1]:55000",
        "[2001:db8::1]:55000",
        "[2001:4860::1]:443",
        "192.0.2.1:5000",
    ] {
        assert!(!direct::public(ip.parse().unwrap()));
    }
    assert!(direct::public("[2001:4860::1]:55000".parse().unwrap()));
}

#[tokio::test]
async fn assisted_ipv6_exchanges_addresses_and_releases_the_helper() {
    use hbb_common::tokio::net::UdpSocket;
    timeout(Duration::from_secs(4), async {
        let (left, right) = pair();
        let caller = Arc::new(UdpSocket::bind("[::1]:0").await.unwrap());
        let listener = Arc::new(UdpSocket::bind("[::1]:0").await.unwrap());
        let (client, host) = tokio::join!(
            direct::negotiate(left, true, Some(caller), |a| a.ip().is_loopback()),
            direct::negotiate(right, false, Some(listener), |a| a.ip().is_loopback())
        );
        let (mut client, mut host) = (client.unwrap(), host.unwrap());
        assert!(client.kcp.is_some() && host.kcp.is_some());
        assert!(client.stream.is_secured() && host.stream.is_secured());
        assert_eq!(
            crate::client::connection_status::label(&client.stream, "TCP").await,
            "UDP/IPv6"
        );
        host.stream
            .send_raw(b"direct desktop".to_vec())
            .await
            .unwrap();
        assert_eq!(
            read(&mut client.stream, 32).await.unwrap(),
            b"direct desktop"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn unavailable_or_asymmetric_candidates_keep_both_sides_on_the_working_route() {
    use hbb_common::tokio::net::UdpSocket;
    for advertised in [false, true] {
        let (left, right) = pair();
        let caller = Arc::new(UdpSocket::bind("[::1]:0").await.unwrap());
        let listener = Arc::new(UdpSocket::bind("[::1]:0").await.unwrap());
        // A peer with a valid local address can still reject our address.
        let local = listener.local_addr().unwrap();
        let (client, host) = tokio::join!(
            direct::negotiate(left, true, Some(caller), |_| true),
            direct::negotiate(right, false, advertised.then_some(listener), |a| a == local)
        );
        let (mut client, mut host) = (client.unwrap(), host.unwrap());
        assert!(client.kcp.is_none() && host.kcp.is_none());
        client.stream.send_raw(b"ready".to_vec()).await.unwrap();
        assert_eq!(read(&mut host.stream, 16).await.unwrap(), b"ready");
    }
}
fn identity(id: &str) -> (channel::Identity, Member) {
    let (pk, secret) = sign::gen_keypair();
    (
        channel::Identity {
            id: id.into(),
            secret,
        },
        Member {
            id: id.into(),
            key: pk.0.to_vec(),
        },
    )
}
fn pair() -> (Stream, Stream) {
    let (l, r) = tokio::io::duplex(8192);
    let addr = "127.0.0.1:41234".parse().unwrap();
    let mut a = Stream::Tcp(FramedStream::from(l, addr));
    let mut b = Stream::Tcp(FramedStream::from(r, addr));
    let key = secretbox::gen_key();
    a.set_key(key.clone());
    b.set_key(key);
    prepare(&mut a, true).unwrap();
    prepare(&mut b, false).unwrap();
    (a, b)
}

#[tokio::test]
async fn direct_wins_without_a_probe_and_denials_are_terminal() {
    let never = || async { panic!("unnecessary helper request") };
    let got = dial::race(async { Ok(1) }, never(), async {})
        .await
        .unwrap();
    assert_eq!(got, 1);
    for text in [
        "Key mismatch",
        "ID does not exist",
        "Permission denied",
        "Standby device identity changed or could not be verified",
    ] {
        let error = dial::race::<i32>(async { Err(anyhow!(text)) }, never(), async {})
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), text);
    }
    let network = || async { Err(anyhow!("No direct transport available")) };
    assert_eq!(
        dial::race(network(), async { Some(2) }, std::future::pending())
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        dial::race::<i32>(network(), async { None }, async {})
            .await
            .unwrap_err()
            .to_string(),
        "No direct transport available"
    );
    assert_eq!(
        dial::race(std::future::pending(), async { Some(3) }, async {})
            .await
            .unwrap(),
        3
    );
}

#[tokio::test]
async fn direct_can_still_win_during_setup_and_cancels_the_helper() {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let (dropped, rx_drop) = tokio::sync::oneshot::channel::<()>();
    let direct = async {
        rx.await.unwrap();
        Ok(42)
    };
    let alternate = async move {
        let _hold = dropped;
        tx.send(()).unwrap();
        std::future::pending().await
    };
    assert_eq!(dial::race(direct, alternate, async {}).await.unwrap(), 42);
    assert!(rx_drop.await.is_err());
}

#[test]
fn an_introduction_is_verified_by_the_configured_root_and_bound_to_the_id() {
    let (root, sk) = sign::gen_keypair();
    let pk = sign::gen_keypair().0;
    let signed = sign::sign(
        &IdPk {
            id: "B".into(),
            pk: pk.0.to_vec().into(),
            ..Default::default()
        }
        .write_to_bytes()
        .unwrap(),
        &sk,
    );
    let mut reply = RendezvousMessage::new();
    reply.set_punch_hole_response(PunchHoleResponse {
        pk: signed.into(),
        socket_addr: vec![1].into(),
        ..Default::default()
    });
    let key = crate::encode64(root.0);
    assert_eq!(
        introduction::verify("B", reply.clone(), &key).unwrap(),
        pk.0
    );
    assert!(introduction::verify("A", reply.clone(), &key).is_err());
    assert!(introduction::verify("B", reply, &crate::encode64(pk.0)).is_err());
    for other in ["", "127.0.0.1", "evil.net:1234", "A@other", "B:123", "::1"] {
        assert!(!valid(other));
    }
}

#[tokio::test]
async fn three_devices_negotiate_exchange_large_frames_and_stop_on_revocation() {
    timeout(Duration::from_secs(5), async {
        let (b, source) = identity("B");
        let (c, target) = identity("C");
        let (b_leg, mut left) = pair();
        let (mut right, c_leg) = pair();
        let allowed = Arc::new(AtomicBool::new(true));
        let auth = allowed.clone();
        let helper = tokio::spawn(async move {
            transfer(
                &mut left,
                &mut right,
                || auth.load(Ordering::Acquire),
                Duration::from_millis(10),
            )
            .await
        });
        let (out, incoming) = tokio::join!(
            channel::initiate(Leg::incoming(b_leg), &b, "A", &target),
            channel::receive(Leg::incoming(c_leg), &source, "A", &c)
        );
        let (mut session, mut host) = (out.unwrap(), incoming.unwrap());
        assert!(session.is_secured() && host.is_secured());
        assert_eq!(
            crate::client::connection_status::label(&session, "Relay").await,
            "PeerRelay"
        );
        let file: Vec<u8> = (0..512 * 1024 + 37).map(|i| i as u8).collect();
        let (sent, received) =
            tokio::join!(session.send_raw(file.clone()), read(&mut host, file.len()));
        sent.unwrap();
        assert_eq!(received.unwrap(), file);
        host.send_raw(b"frame receipt".to_vec()).await.unwrap();
        assert_eq!(read(&mut session, 32).await.unwrap(), b"frame receipt");
        allowed.store(false, Ordering::Release);
        assert!(helper
            .await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("withdrawn"));
        assert!(read(&mut session, 10).await.is_err());
        assert!(read(&mut host, 10).await.is_err());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_helper_cannot_change_identities_or_join_two_different_routes() {
    for changed in ["source", "target", "helper"] {
        let (b, mut source) = identity("B");
        let (c, mut target) = identity("C");
        if changed == "source" {
            source.key = identity("B").1.key;
        }
        if changed == "target" {
            target.key = identity("C").1.key;
        }
        let helper = if changed == "helper" {
            "different"
        } else {
            "A"
        };
        let (left, right) = pair();
        let (client, host) = timeout(Duration::from_secs(2), async {
            tokio::join!(
                channel::initiate(Leg::incoming(left), &b, "A", &target),
                channel::receive(Leg::incoming(right), &source, helper, &c)
            )
        })
        .await
        .unwrap();
        assert!(client.is_err() && host.is_err());
    }
}

#[tokio::test]
async fn forwarding_exposes_only_ciphertext_and_modifications_fail_closed() {
    timeout(Duration::from_secs(3),async {
        let (b,source)=identity("B"); let (c,target)=identity("C");
        let (first,mut left)=pair(); let (mut right,last)=pair();
        let (mut viewer, mut host) = {
            let handshake = async {tokio::join!(channel::initiate(Leg::incoming(first),&b,"A",&target), channel::receive(Leg::incoming(last),&source,"A",&c))};
            tokio::select! {
                (a,c) = handshake => (a.unwrap(),c.unwrap()),
                _ = transfer(&mut left,&mut right,||true,Duration::from_secs(1)) => panic!("setup failed"),
            }
        };
        let secret = b"a private desktop message hidden from A";
        viewer.send_raw(secret.to_vec()).await.unwrap();
        let mut observed = read(&mut left,CHUNK).await.unwrap();
        assert!(!observed.windows(secret.len()).any(|p| p==secret));
        *observed.last_mut().unwrap()^=1;
        right.send_raw(observed).await.unwrap();
        assert!(host.next().await.unwrap().is_err());
    }).await.unwrap();
}

#[tokio::test]
async fn a_short_frame_cannot_bypass_device_session_authentication() {
    let (mut send, recv) = tokio::io::duplex(256);
    let mut stream = FramedStream::from(recv, "127.0.0.1:9".parse().unwrap());
    stream.set_session_keys(secretbox::gen_key(), secretbox::gen_key());
    use hbb_common::tokio::io::AsyncWriteExt;
    send.write_all(&[4, 0]).await.unwrap();
    assert!(stream.next().await.unwrap().is_err());
}
