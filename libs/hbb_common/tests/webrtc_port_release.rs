#![cfg(feature = "webrtc")]

use hbb_common::{config, webrtc::WebRTCStream};
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};
use tokio::time::timeout;

// A separate test binary keeps the loopback ICE configuration private to this process.
#[tokio::test(flavor = "multi_thread")]
async fn closing_during_stun_gather_returns_the_port_on_every_dial() {
    *config::APP_NAME.write().unwrap() = format!("NearDeskIceTest-{}", std::process::id());
    for dial in 1..=12 {
        // Windows reports ICMP port-unreachable on the next receive after a late
        // response reaches a closed socket. Each dial gets its own STUN server.
        let server = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = server.local_addr().unwrap().port();
        config::OVERWRITE_SETTINGS.write().unwrap().insert(
            config::keys::OPTION_ICE_SERVERS.into(),
            format!("stun:127.0.0.1:{port}"),
        );
        let offer = WebRTCStream::new_direct("", 5000).await.unwrap();
        let mut packet = [0u8; 512];
        let (size, caller) = timeout(Duration::from_secs(5), server.recv_from(&mut packet))
            .await
            .expect("the offer must gather via loopback STUN")
            .unwrap();
        assert!(size >= 20);
        assert_eq!(&packet[..2], &[0, 1]); // STUN Binding Request

        timeout(Duration::from_secs(10), offer.close())
            .await
            .expect("closing the offer must finish while STUN is pending");
        drop(offer);
        // Return a valid IPv4 XOR-MAPPED-ADDRESS only after the caller has closed.
        // The original gather task used to register this socket on the closed ICE agent.
        let mut response = packet[..20].to_vec();
        response[..4].copy_from_slice(&[1, 1, 0, 12]);
        response.extend_from_slice(&[0, 32, 0, 8, 0, 1]);
        response.extend_from_slice(&(caller.port() ^ 0x2112u16).to_be_bytes());
        let mapped = u32::from(Ipv4Addr::new(192, 0, 2, 1)) ^ 0x2112a442;
        response.extend_from_slice(&mapped.to_be_bytes());
        server.send_to(&response, caller).await.unwrap();

        let source_port = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, caller.port());
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match UdpSocket::bind(source_port) {
                Ok(_) => break,
                Err(error)
                    if error.kind() == std::io::ErrorKind::AddrInUse
                        && Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!(
                    "dial {dial} retained its UDP port {source_port}: {error}",
                    dial = dial,
                    source_port = source_port,
                    error = error
                ),
            }
        }
    }
}
