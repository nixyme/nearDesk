use hbb_common::Stream;
use std::net::{IpAddr, SocketAddr};

pub(super) async fn label(stream: &Stream, transport: &'static str) -> &'static str {
    classify(
        transport,
        stream.local_addr(),
        stream.webrtc_remote_ipv6().await,
    )
}

fn classify(transport: &'static str, local: SocketAddr, ice_ipv6: Option<bool>) -> &'static str {
    match transport {
        "IPv6" => return "UDP/IPv6",
        "UDP" => return "UDP/IPv4",
        "WebRTC" => {
            return match ice_ipv6 {
                Some(true) => "WebRTC/IPv6",
                Some(false) => "WebRTC/IPv4",
                None => "WebRTC",
            }
        }
        _ => {}
    }
    if local.ip().is_unspecified() || local.port() == 0 {
        return transport;
    }
    let ipv6 = matches!(local.ip(), IpAddr::V6(ip) if ip.to_ipv4_mapped().is_none());
    match (transport, ipv6) {
        ("TCP", true) => "TCP/IPv6",
        ("TCP", false) => "TCP/IPv4",
        ("Relay", true) => "Relay/IPv6",
        ("Relay", false) => "Relay/IPv4",
        ("WebSocket", true) => "WebSocket/IPv6",
        ("WebSocket", false) => "WebSocket/IPv4",
        _ => transport,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kcp_uses_the_verified_udp_family_not_its_internal_loopback() {
        let loopback = "127.0.0.1:1234".parse().unwrap();
        assert_eq!(classify("IPv6", loopback, None), "UDP/IPv6");
        assert_eq!(classify("UDP", loopback, None), "UDP/IPv4");
    }
    #[test]
    fn tcp_and_relay_use_the_connected_socket_family() {
        assert_eq!(
            classify("TCP", "[2001:4860::42]:1234".parse().unwrap(), None),
            "TCP/IPv6"
        );
        assert_eq!(
            classify("Relay", "192.168.0.2:1234".parse().unwrap(), None),
            "Relay/IPv4"
        );
        assert_eq!(
            classify("WebSocket", "[2001:4860::42]:1234".parse().unwrap(), None),
            "WebSocket/IPv6"
        );
    }
    #[test]
    fn ipv4_mapped_socket_is_not_reported_as_native_ipv6() {
        assert_eq!(
            classify("TCP", "[::ffff:192.168.0.2]:1234".parse().unwrap(), None),
            "TCP/IPv4"
        );
    }
    #[test]
    fn ice_uses_its_selected_remote_candidate_and_preserves_unknown_state() {
        let local = "127.0.0.1:1234".parse().unwrap();
        assert_eq!(classify("WebRTC", local, Some(true)), "WebRTC/IPv6");
        assert_eq!(classify("WebRTC", local, Some(false)), "WebRTC/IPv4");
        assert_eq!(classify("WebRTC", local, None), "WebRTC");
    }
    #[test]
    fn missing_socket_metadata_does_not_invent_an_address_family() {
        for local in ["0.0.0.0:0", "[::]:0", "192.168.0.2:0"] {
            assert_eq!(classify("TCP", local.parse().unwrap(), None), "TCP");
        }
    }
}
