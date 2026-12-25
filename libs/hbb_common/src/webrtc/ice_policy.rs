//! ICE route restrictions live at candidate admission, before connectivity checks or payloads.

use crate::{log, ResultType};
use std::net::IpAddr;
use webrtc::{
    ice::candidate::{candidate_base::unmarshal_candidate, Candidate, CandidateType},
    ice_transport::ice_server::RTCIceServer,
    peer_connection::sdp::session_description::RTCSessionDescription,
};

#[cfg(any(not(windows), test))]
use webrtc::util::vnet::interface::Interface;

#[cfg(windows)]
pub(super) mod windows;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IcePolicy {
    All,
    Relay,
    Direct,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    DirectOn(u32),
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    Paired,
}

impl IcePolicy {
    pub(super) fn paired(self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        { self == Self::Paired }
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        { false }
    }
    pub(super) fn is_direct(self) -> bool {
        match self {
            Self::Direct => true,
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            Self::DirectOn(_) => true,
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            Self::Paired => false,
            Self::All | Self::Relay => false,
        }
    }

    pub(super) fn from_relay_flag(relay: bool) -> Self {
        if relay {
            Self::Relay
        } else {
            Self::All
        }
    }

    pub(super) fn servers(self, mut servers: Vec<RTCIceServer>) -> Vec<RTCIceServer> {
        if self.is_direct() {
            for server in &mut servers {
                server
                    .urls
                    .retain(|url| url.starts_with("stun:") || url.starts_with("stuns:"));
            }
            servers.retain(|server| !server.urls.is_empty());
        }
        servers
    }

    pub(super) async fn excluded_local_ips(self) -> Vec<IpAddr> {
        if !self.is_direct() {
            return Vec::new();
        }
        #[cfg(windows)]
        let excluded = match windows::tailscale_ips() {
            Ok(ips) => ips,
            Err(error) => {
                log::warn!("Cannot identify Tailscale adapter addresses: {}", error);
                Vec::new()
            }
        };
        #[cfg(not(windows))]
        let excluded: Vec<IpAddr> = webrtc::util::vnet::net::Net::new(None)
            .get_interfaces()
            .await
            .iter()
            .filter(|interface| is_tailscale_interface(interface))
            .flat_map(|interface| interface.addrs().iter().map(|addr| addr.addr()))
            .collect();
        if !excluded.is_empty() {
            log::info!(
                "Direct ICE excludes Tailscale local addresses: {:?}",
                excluded
            );
        }
        excluded
    }

    pub(super) fn candidate_allowed(self, candidate: &str) -> ResultType<bool> {
        if self.paired() && !candidate.is_empty() {
            let c = unmarshal_candidate(candidate.strip_prefix("candidate:").unwrap_or(candidate))?;
            return Ok(c.candidate_type() == CandidateType::Relay
                && (61000..=61031).contains(&c.port())
                && c.address().parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.is_private()));
        }
        if !self.is_direct() || candidate.is_empty() {
            return Ok(true);
        }
        let candidate =
            unmarshal_candidate(candidate.strip_prefix("candidate:").unwrap_or(candidate))?;
        Ok(!candidate
            .address()
            .parse::<IpAddr>()
            .map(is_tailscale_ipv6)
            .unwrap_or(false)
            && matches!(
                candidate.candidate_type(),
                CandidateType::Host | CandidateType::ServerReflexive | CandidateType::PeerReflexive
            ))
    }

    pub(super) fn description(self, json: &str) -> ResultType<RTCSessionDescription> {
        // Deserialize first: its private parsed cache is empty, so filtering the text also
        // filters what set_remote_description parses. Never mutate an already-parsed SDP.
        let mut description: RTCSessionDescription = serde_json::from_str(json)?;
        if self.is_direct() || self.paired() {
            let mut sdp = String::with_capacity(description.sdp.len());
            for line in description.sdp.lines() {
                if let Some(candidate) = line.strip_prefix("a=candidate:") {
                    if !self.candidate_allowed(candidate)? {
                        continue;
                    }
                }
                sdp.push_str(line);
                sdp.push_str("\r\n");
            }
            description.sdp = sdp;
        }
        Ok(description)
    }
}

// Tailscale's host candidates can traverse its own relay, invisible to ICE's relay type.
// Identify the adapter by its IPv6 allocation, then exclude all of its addresses (including
// IPv4). Do not ban 100.64/10: it is also used by carriers on ordinary physical networks.
fn is_tailscale_ipv6(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V6(v6) if v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0])
}

#[cfg(any(not(windows), test))]
fn is_tailscale_interface(interface: &Interface) -> bool {
    interface
        .name()
        .to_ascii_lowercase()
        .starts_with("tailscale")
        || interface
            .addrs()
            .iter()
            .any(|addr| is_tailscale_ipv6(addr.addr()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_admission_excludes_tailscale_without_banning_ula_or_cgnat() {
        for (address, allowed) in [
            ("fd7a:115c:a1e0::4601:7a58", false),
            ("fd7a:115c:a1e0:ffff:ffff:ffff:ffff:ffff", false),
            ("fd7a:115c:a1df::1", true),
            ("fd7a:115c:a1e1::1", true),
            ("fd12:3456::1", true),
            ("2408:823c:1985:cfe5::1", true),
            ("100.117.122.13", true),
            ("192.168.0.96", true),
        ] {
            for typ in ["host", "srflx", "prflx"] {
                let candidate = format!("candidate:1 1 udp 1 {address} 12345 typ {typ}");
                assert_eq!(
                    IcePolicy::Direct.candidate_allowed(&candidate).unwrap(),
                    allowed
                );
                assert!(IcePolicy::All.candidate_allowed(&candidate).unwrap());
                assert!(IcePolicy::Relay.candidate_allowed(&candidate).unwrap());
            }
        }
    }

    #[test]
    fn interface_identity_excludes_both_families_on_windows_guid_adapters() {
        let interface = |name: &str, addresses: &[&str]| {
            Interface::new(
                name.to_owned(),
                addresses
                    .iter()
                    .map(|ip| {
                        Interface::convert(std::net::SocketAddr::new(ip.parse().unwrap(), 0), None)
                            .unwrap()
                    })
                    .collect(),
            )
        };
        assert!(is_tailscale_interface(&interface(
            "{adapter-guid}",
            &["100.117.122.13", "fd7a:115c:a1e0::4601:7a58",]
        )));
        assert!(is_tailscale_interface(&interface(
            "tailscale0",
            &["100.117.122.13"]
        )));
        assert!(!is_tailscale_interface(&interface(
            "Ethernet",
            &["100.117.122.13"]
        )));
        assert!(!is_tailscale_interface(&interface(
            "LAN",
            &["192.168.0.96", "fd12:3456::1"]
        )));
    }

    #[test]
    fn direct_sdp_excludes_overlay_before_ice_checks() {
        let sdp = "v=0\r\na=candidate:1 1 udp 1 fd7a:115c:a1e0::1 12345 typ host\r\na=candidate:2 1 udp 1 fd12:3456::1 12346 typ host\r\n";
        let json = serde_json::json!({"type":"offer", "sdp":sdp}).to_string();
        let direct = IcePolicy::Direct.description(&json).unwrap();
        assert!(!direct.sdp.contains("fd7a:115c:a1e0"));
        assert!(direct.sdp.contains("fd12:3456::1"));
        assert_eq!(IcePolicy::All.description(&json).unwrap().sdp, sdp);
        assert_eq!(IcePolicy::Relay.description(&json).unwrap().sdp, sdp);
    }

    #[test]
    fn direct_servers_drop_turn_even_in_mixed_entries() {
        let servers = vec![RTCIceServer {
            urls: vec!["turn:a".into(), "stun:b".into(), "turns:c".into()],
            ..Default::default()
        }];
        assert_eq!(IcePolicy::All.servers(servers.clone())[0].urls.len(), 3);
        assert_eq!(IcePolicy::Direct.servers(servers)[0].urls, ["stun:b"]);
        assert!(IcePolicy::Direct
            .servers(vec![RTCIceServer {
                urls: vec!["turn:a".into()],
                ..Default::default()
            }])
            .is_empty());
    }

    #[test]
    fn direct_admission_filters_relay_and_rejects_malformed_candidates() {
        for typ in ["host", "srflx", "prflx", "relay"] {
            let candidate = format!("candidate:1 1 udp 1 127.0.0.1 12345 typ {typ}");
            assert_eq!(
                IcePolicy::Direct.candidate_allowed(&candidate).unwrap(),
                typ != "relay"
            );
        }
        assert!(IcePolicy::Direct.candidate_allowed("").unwrap());
        assert!(IcePolicy::Direct.candidate_allowed("garbage").is_err());
    }

    #[test]
    fn direct_sdp_keeps_identity_and_direct_candidates() {
        let sdp = "v=0\r\na=fingerprint:sha-256 identity\r\na=candidate:1 1 udp 1 127.0.0.1 12345 typ host\r\na=candidate:2 1 udp 1 127.0.0.1 12346 typ relay\r\n";
        let json = serde_json::json!({"type":"offer", "sdp":sdp}).to_string();
        let direct = IcePolicy::Direct.description(&json).unwrap();
        assert!(direct.sdp.contains("identity\r\n"));
        assert!(direct.sdp.contains("typ host\r\n"));
        assert!(!direct.sdp.contains("typ relay"));
        assert_eq!(IcePolicy::All.description(&json).unwrap().sdp, sdp);
        assert_eq!(IcePolicy::Relay.description(&json).unwrap().sdp, sdp);
    }
}
