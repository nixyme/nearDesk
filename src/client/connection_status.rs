use hbb_common::{tokio::sync::watch, Stream};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Mutex,
    time::{Duration, Instant},
};

pub(crate) struct LivePath {
    pub label: &'static str,
    ice_changes: Option<watch::Receiver<Option<bool>>>,
}

impl LivePath {
    pub(crate) async fn new(stream: &Stream, transport: &'static str) -> Self {
        let ice_changes = match stream {
            Stream::WebRTC(ice) => Some(ice.watch_remote_family()),
            _ => None,
        };
        Self {
            label: label(stream, transport).await,
            ice_changes,
        }
    }

    pub(crate) fn changed(&mut self, stream: &Stream) -> Option<&'static str> {
        let next = match stream {
            Stream::Nearlink(link) => with_family("Nearlink", Some(link.metrics().is_ipv6)),
            Stream::WebRTC(_) => {
                let updates = self.ice_changes.as_mut()?;
                if !updates.has_changed().ok()? {
                    return None;
                }
                with_family("WebRTC", *updates.borrow_and_update())
            }
            _ => return None,
        };
        if next == self.label {
            return None;
        }
        self.label = next;
        Some(next)
    }
}

pub(crate) async fn label(stream: &Stream, transport: &'static str) -> &'static str {
    match stream {
        Stream::Tcp(tcp) => tcp
            .network_path()
            .unwrap_or_else(|| classify(transport, tcp.local_addr(), None)),
        Stream::Nearlink(link) => with_family("Nearlink", Some(link.metrics().is_ipv6)),
        Stream::WebRTC(_) => with_family("WebRTC", stream.webrtc_remote_ipv6().await),
        Stream::WebSocket(_) => classify("WebSocket", stream.local_addr(), None),
    }
}

fn classify(transport: &'static str, local: SocketAddr, ice_ipv6: Option<bool>) -> &'static str {
    if matches!(transport, "IPv6" | "UDP" | "WebRTC") {
        return with_family(transport, ice_ipv6);
    }
    if local.ip().is_unspecified() || local.ip().is_loopback() || local.port() == 0 {
        return transport;
    }
    let ipv6 = matches!(local.ip(), IpAddr::V6(ip) if ip.to_ipv4_mapped().is_none());
    with_family(transport, Some(ipv6))
}

pub(crate) fn family(path: &str) -> Option<bool> {
    match path.split_once('/')?.1 {
        "IPv6" => Some(true),
        "IPv4" => Some(false),
        _ => None,
    }
}

pub(crate) fn with_family(transport: &str, ipv6: Option<bool>) -> &str {
    if matches!(transport, "IPv6" | "UDP") {
        return if ipv6.unwrap_or(transport == "IPv6") {
            "UDP/IPv6"
        } else {
            "UDP/IPv4"
        };
    }
    let Some(ipv6) = ipv6 else { return transport };
    match (transport, ipv6) {
        ("Nearlink", true) => "Nearlink/IPv6",
        ("Nearlink", false) => "Nearlink/IPv4",
        ("WebRTC", true) => "WebRTC/IPv6",
        ("WebRTC", false) => "WebRTC/IPv4",
        ("TCP", true) => "TCP/IPv6",
        ("TCP", false) => "TCP/IPv4",
        ("Relay", true) => "Relay/IPv6",
        ("Relay", false) => "Relay/IPv4",
        ("WebSocket", true) => "WebSocket/IPv6",
        ("WebSocket", false) => "WebSocket/IPv4",
        _ => transport,
    }
}

// Share only short-lived desktop RTT medians between windows. A peer ID can
// change owners, so match the authenticated public key and never persist it.
const MAX_AGE: Duration = Duration::from_secs(10 * 60);
const MAX_PEERS: usize = 64;
struct Reading {
    peer: [u8; 32],
    at: Instant,
    ms: u32,
}
#[derive(Default)]
struct History {
    network: u64,
    readings: Vec<Reading>,
}
static IPV6_RTT: Mutex<History> = Mutex::new(History {
    network: 0,
    readings: Vec::new(),
});

pub(crate) fn network_changed() {
    let mut history = IPV6_RTT.lock().unwrap();
    history.network = history.network.wrapping_add(1);
    history.readings.clear();
}

pub(super) struct PathLatency {
    peer: [u8; 32],
    network: u64,
    ipv6: bool,
    samples: [u32; 3],
}

impl PathLatency {
    pub(super) fn new(key: Option<[u8; 32]>, path: &str) -> Option<Self> {
        Some(Self {
            peer: key?,
            network: 0,
            ipv6: family(path)?,
            samples: [0; 3],
        })
    }

    pub(super) fn observe(&mut self, ms: u32, now: Instant) {
        if !self.ipv6 || ms == 0 {
            return;
        }
        let mut history = IPV6_RTT.lock().unwrap();
        if history.network != self.network {
            self.network = history.network;
            self.samples = [0; 3];
        }
        self.samples.rotate_left(1);
        self.samples[2] = ms;
        if self.samples[0] == 0 {
            return;
        }
        let mut sorted = self.samples;
        sorted.sort_unstable();
        let readings = &mut history.readings;
        readings.retain(|r| r.peer != self.peer && now.duration_since(r.at) < MAX_AGE);
        if readings.len() == MAX_PEERS {
            readings.remove(0);
        }
        readings.push(Reading {
            peer: self.peer,
            at: now,
            ms: sorted[1],
        });
    }

    pub(super) fn recent_ipv6_ms(&self, now: Instant) -> Option<u32> {
        if self.ipv6 {
            return None;
        }
        IPV6_RTT
            .lock()
            .unwrap()
            .readings
            .iter()
            .find(|r| r.peer == self.peer && now.duration_since(r.at) < MAX_AGE)
            .map(|r| r.ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compare_only_recent_medians_from_the_same_authenticated_desktop() {
        let now = Instant::now();
        let key = Some([1u8; 32]);
        assert!(PathLatency::new(None, "TCP/IPv4").is_none());
        assert!(PathLatency::new(key, "TCP").is_none());
        let mut v6 = PathLatency::new(key, "Nearlink/IPv6").unwrap();
        let v4 = PathLatency::new(key, "TCP/IPv4").unwrap();
        for ms in [0, 30, 800] {
            v6.observe(ms, now);
        }
        assert_eq!(v4.recent_ipv6_ms(now), None);
        v6.observe(35, now);
        assert_eq!(v4.recent_ipv6_ms(now), Some(35));
        assert_eq!(v6.recent_ipv6_ms(now), None);
        let other = PathLatency::new(Some([2; 32]), "TCP/IPv4").unwrap();
        assert_eq!(other.recent_ipv6_ms(now), None);
        assert_eq!(v4.recent_ipv6_ms(now + MAX_AGE), None);
        network_changed();
        v6.observe(90, now);
        assert_eq!(v4.recent_ipv6_ms(now), None);
    }

    #[test]
    fn standby_preserves_the_outer_family_and_old_tickets_stay_unknown() {
        for (kind, v6, v4) in [
            ("Nearlink", "Nearlink/IPv6", "Nearlink/IPv4"),
            ("TCP", "TCP/IPv6", "TCP/IPv4"),
            ("WebRTC", "WebRTC/IPv6", "WebRTC/IPv4"),
        ] {
            assert_eq!(with_family(kind, Some(true)), v6);
            assert_eq!(with_family(kind, Some(false)), v4);
            assert_eq!(with_family(kind, None), kind);
        }
        assert_eq!(
            classify("TCP", "127.0.0.1:3210".parse().unwrap(), None),
            "TCP"
        );
    }
    #[test]
    fn kcp_uses_the_verified_udp_family_not_its_internal_loopback() {
        let loopback = "127.0.0.1:1234".parse().unwrap();
        assert_eq!(classify("IPv6", loopback, None), "UDP/IPv6");
        assert_eq!(classify("UDP", loopback, None), "UDP/IPv4");
        assert_eq!(with_family("UDP", Some(true)), "UDP/IPv6");
        assert_eq!(with_family("IPv6", Some(false)), "UDP/IPv4");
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
