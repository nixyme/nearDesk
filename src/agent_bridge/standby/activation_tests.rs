//! Measure from dialing (or consuming an existing reservation) to the host
//! confirming the signed exchange to the viewer. No login or real user keys.
use super::*;
use hbb_common::{
    nearlink_engine::{Identity, Link, SessionId},
    nearlink_stream::NearlinkStream,
    sodiumoxide::crypto::box_,
    tcp::Encrypt,
};
use std::net::UdpSocket;

const LIMIT: Duration = Duration::from_secs(5);
const PEER: &str = "standby-test";

async fn greeting(host: &mut Stream, sk: &sign::SecretKey) -> box_::SecretKey {
    let (msg, secret) = crate::server::signed_greeting(PEER.into(), sk, String::new()).unwrap();
    host.send(&msg).await.unwrap();
    secret
}

async fn signed_exchange(
    viewer: Stream,
    host: &mut Stream,
    pk: &sign::PublicKey,
    sk: &sign::SecretKey,
) -> Stream {
    let serve = async {
        let secret = greeting(host, sk).await;
        let msg = Message::parse_from_bytes(&host.next().await.unwrap().unwrap()).unwrap();
        let key = msg.public_key();
        assert!(key.standby_proof.is_empty());
        host.set_key(
            Encrypt::decode(&key.symmetric_value, &key.asymmetric_value, &secret).unwrap(),
        );
    };
    let (result, ()) = tokio::join!(pinned_inner(viewer, PEER, &pk.0), serve);
    result.unwrap()
}

#[tokio::test]
async fn activation_requires_the_current_contact_id_and_signature() {
    let (pk, sk) = sign::gen_keypair();
    let (other, _) = sign::gen_keypair();
    for (id, key, accept) in [
        (PEER, pk.0, true),
        ("other", pk.0, false),
        (PEER, other.0, false),
    ] {
        let (a, b) = tokio::io::duplex(2048);
        let addr = "127.0.0.1:1".parse().unwrap();
        let viewer = Stream::Tcp(FramedStream::from(a, addr));
        let mut host = Stream::Tcp(FramedStream::from(b, addr));
        if accept {
            let mut viewer = signed_exchange(viewer, &mut host, &pk, &sk).await;
            host.send_raw(b"receipt".to_vec()).await.unwrap();
            expect(&mut viewer, b"receipt", LIMIT).await.unwrap();
        } else {
            let _ = greeting(&mut host, &sk).await;
            assert!(pinned_inner(viewer, id, &key).await.is_err());
            assert!(host.next().await.is_none());
        }
    }
}

// A loopback link with the same one-way delay for every packet, including
// the transport handshake. Both endpoints are new on every trial.
async fn delayed_pair(delay: Duration) -> (Stream, Stream, tokio::task::JoinHandle<()>) {
    let bind = || UdpSocket::bind("127.0.0.1:0").unwrap();
    let (a, b) = (bind(), bind());
    let (client, server) = (a.local_addr().unwrap(), b.local_addr().unwrap());
    let pipe = bind();
    let addr = pipe.local_addr().unwrap();
    let sender = pipe.try_clone().unwrap();
    pipe.set_nonblocking(true).unwrap();
    let pipe = tokio::net::UdpSocket::from_std(pipe).unwrap();
    // Windows' ordinary async timer can add a full system tick per packet.
    // Use absolute delivery deadlines on the production high resolution timer.
    let (tx, rx) = std::sync::mpsc::channel::<(Instant, std::net::SocketAddr, Vec<u8>)>();
    std::thread::spawn(move || {
        let mut timer = hbb_common::windows_timer::SessionTimer::new();
        while let Ok((at, to, bytes)) = rx.recv() {
            timer.sleep(at.saturating_duration_since(Instant::now()));
            sender.send_to(&bytes, to).unwrap();
        }
    });
    let run = tokio::spawn(async move {
        let mut buf = [0; 65535];
        loop {
            let (n, from) = pipe.recv_from(&mut buf).await.unwrap();
            let to = if from == client {
                server
            } else if from == server {
                client
            } else {
                continue;
            };
            tx.send((Instant::now() + delay, to, buf[..n].to_vec()))
                .unwrap();
        }
    });
    let accept =
        tokio::task::spawn_blocking(move || Link::accept(b, &Identity::generate(), LIMIT).unwrap());
    let dial = tokio::task::spawn_blocking(move || {
        Link::handshake(a, addr, &Identity::generate(), LIMIT, SessionId::random()).unwrap()
    });
    let open = |link| {
        Stream::Nearlink(
            NearlinkStream::open_with_service_slice(link, Duration::from_millis(2)).unwrap(),
        )
    };
    (open(dial.await.unwrap()), open(accept.await.unwrap()), run)
}

#[tokio::test]
async fn cross_process_greeting_is_one_use_and_waits_for_remote_confirmation() {
    let (pk, sk) = sign::gen_keypair();
    for revoked in [true, false] {
        let hello = preflight::Greeting::signed(PEER.into(), pk.0.to_vec(), &sk).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let socket = TcpStream::connect(addr).await.unwrap();
        let (mut local, _) = listener.accept().await.unwrap();
        let viewer = Stream::from(socket, addr);
        let (a, b) = tokio::io::duplex(2048);
        let mut host = Stream::Tcp(FramedStream::from(a, addr));
        let mut worker = Stream::Tcp(FramedStream::from(b, addr));
        let key = hbb_common::sodiumoxide::crypto::secretbox::gen_key();
        host.set_key(key.clone());
        worker.set_key(key);
        let server = async move {
            let ok = wait_for_activation(&mut host, false, Some(&hello.bytes), || !revoked).await;
            if revoked {
                assert!(ok.is_err());
                return;
            }
            assert!(!ok.unwrap());
            let mut inner = Stream::from(TcpStream::connect(addr).await.unwrap(), addr);
            let proxy = listener.accept().await.unwrap().0;
            let pump = tokio::spawn(bridge(proxy, host));
            finish_activation(&mut inner, hello.secret).await.unwrap();
            expect(&mut inner, b"after-confirmation", LIMIT)
                .await
                .unwrap();
            pump.abort();
        };
        let client = async move {
            let ready = worker.next().await.unwrap().unwrap();
            assert!(preflight::parse_ready(&ready, &worker, "other", &pk.0).is_err());
            let (_, hello) = preflight::parse_ready(&ready, &worker, PEER, &pk.0).unwrap();
            worker.send_raw(OPEN.to_vec()).await.unwrap();
            preflight::forward_greeting(&mut local, hello.unwrap())
                .await
                .unwrap();
            let pump = tokio::spawn(bridge(local, worker));
            let result = pinned_inner(viewer, PEER, &pk.0).await;
            if revoked {
                assert!(result.is_err());
            } else {
                result
                    .unwrap()
                    .send_raw(b"after-confirmation".to_vec())
                    .await
                    .unwrap();
                return;
            }
            pump.abort();
        };
        tokio::time::timeout(LIMIT, async { tokio::join!(server, client) })
            .await
            .unwrap();
    }
}

#[tokio::test]
#[ignore = "loopback delay benchmark, no rendezvous, login, capture or display"]
async fn activation_after_parking_vs_new_direct_link() {
    let (pk, sk) = sign::gen_keypair();
    let mut results = [Vec::new(), Vec::new(), Vec::new()];
    let mut rtts = Vec::new();
    for trial in 0..20 {
        for index in [trial % 3, (trial + 1) % 3, (trial + 2) % 3] {
            let mut start = Instant::now();
            let (mut viewer, mut host, run) = delayed_pair(Duration::from_millis(15)).await;
            if index != 0 {
                viewer = signed_exchange(viewer, &mut host, &pk, &sk).await;
                let prepared = (index == 2)
                    .then(|| preflight::Greeting::signed(PEER.into(), pk.0.to_vec(), &sk).unwrap());
                let take = async {
                    let ready = viewer.next().await.unwrap().unwrap();
                    let (native, greeting) =
                        preflight::parse_ready(&ready, &viewer, PEER, &pk.0).unwrap();
                    assert!(native);
                    let (guard, mut requests) = offer([41; 32], PEER, &pk.0);
                    start = Instant::now();
                    let response = request_native(&[41; 32], PEER, &pk.0).unwrap();
                    let request = requests.recv().await.unwrap();
                    viewer.send_raw(OPEN_NATIVE.to_vec()).await.unwrap();
                    drop(guard);
                    let viewer = preflight::activate(viewer, PEER, &pk.0, greeting)
                        .await
                        .unwrap();
                    assert!(request.send(viewer).is_ok());
                    response.await.unwrap()
                };
                let serve = async {
                    let bytes = prepared.as_ref().map(|p| p.bytes.as_slice());
                    assert!(wait_for_activation(&mut host, true, bytes, || true)
                        .await
                        .unwrap());
                    if let Some(hello) = prepared {
                        finish_activation(&mut host, hello.secret).await.unwrap();
                    } else {
                        let secret = greeting(&mut host, &sk).await;
                        finish_activation(&mut host, secret).await.unwrap();
                        host.send_raw(preflight::CONFIRMED.to_vec()).await.unwrap();
                    }
                };
                let ((), activated) =
                    tokio::time::timeout(LIMIT, async { tokio::join!(serve, take) })
                        .await
                        .unwrap();
                viewer = activated;
            } else {
                viewer = tokio::time::timeout(LIMIT, signed_exchange(viewer, &mut host, &pk, &sk))
                    .await
                    .unwrap();
                host.send_raw(preflight::CONFIRMED.to_vec()).await.unwrap();
            }
            if index != 2 {
                expect(&mut viewer, preflight::CONFIRMED, LIMIT)
                    .await
                    .unwrap();
            }
            results[index].push(start.elapsed().as_micros());
            let check = Instant::now();
            viewer.send_raw(b"check".to_vec()).await.unwrap();
            expect(&mut host, b"check", LIMIT).await.unwrap();
            host.send_raw(b"receipt".to_vec()).await.unwrap();
            expect(&mut viewer, b"receipt", LIMIT).await.unwrap();
            rtts.push(check.elapsed().as_micros());
            run.abort();
        }
    }
    rtts.sort_unstable();
    eprintln!(
        "application_rtt_us n={} p50={} p95={}",
        rtts.len(),
        rtts[29],
        rtts[56]
    );
    for (label, mut samples) in ["cold", "standby", "preflight"].into_iter().zip(results) {
        samples.sort_unstable();
        eprintln!(
            "{label} confirmed=20/20 delay_each_way_ms=15 confirmation_received_us p50={} p95={}",
            samples[9], samples[18]
        );
    }
}
