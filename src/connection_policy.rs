//! Product constraint: signaling introduces peers; all session traffic uses direct paths.
//! Transport preferences cannot override proxy/privacy intent or enable a relay fallback.

use hbb_common::{bail, ResultType};
use std::net::IpAddr;

pub(crate) const DIRECT_UNAVAILABLE: &str =
    "No direct connection could be established; nearDesk does not use relays";

/// Applies to addresses learned from signaling on either end. TUN adapters can
/// use the RFC 2544 benchmarking block as their own interface or fake DNS range.
pub(crate) fn usable_direct_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            !(ip.is_unspecified() || ip.is_loopback() || ip.is_link_local()
                || ip.is_broadcast() || ip.is_multicast()
                || matches!(ip.octets(), [198, 18 | 19, _, _]))
        }
        IpAddr::V6(ip) => {
            if let Some(v4) = ip.to_ipv4_mapped() {
                return usable_direct_ip(v4.into());
            }
            let prefix = ip.segments()[0];
            !(ip.is_unspecified() || ip.is_loopback() || ip.is_multicast()
                || prefix & 0xffc0 == 0xfe80 || prefix & 0xfe00 == 0xfc00)
        }
    }
}

pub(crate) fn require_direct(proxy: bool, relay_requested: bool) -> ResultType<()> {
    if proxy {
        bail!("nearDesk direct connections are unavailable while a proxy is configured");
    }
    if relay_requested {
        bail!("This connection requires a relay, which nearDesk does not support");
    }
    Ok(())
}

/// Legacy WebSocket signaling marks its request force_relay even for full-ICE offers.
/// Only an explicit full-ICE offer distinguishes that transport hint from privacy intent.
pub(crate) fn remote_requires_relay(force_relay: bool, all_ice_offer: bool) -> bool {
    force_relay && !all_ice_offer
}

/// This is a protocol capability allowlist, separate from upstream public-server/licensing rules.
pub(crate) fn has_direct_signaling(server: &str) -> bool {
    let server = server.strip_suffix(":21116").unwrap_or(server);
    hbb_common::config::RENDEZVOUS_SERVERS.contains(&server)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_signaling_defaults_only_apply_to_our_deployed_server() {
        assert!(has_direct_signaling("119.45.50.106"));
        assert!(has_direct_signaling("119.45.50.106:21116"));
        assert!(!has_direct_signaling("119.45.50.106:21117"));
        assert!(!has_direct_signaling("custom.example.com"));
        assert!(!has_direct_signaling("119.45.50.106.attacker.example"));
    }

    #[test]
    fn direct_policy_never_bypasses_proxy_or_relay_intent() {
        assert!(require_direct(false, false).is_ok());
        assert!(require_direct(true, false).is_err());
        assert!(require_direct(false, true).is_err());
        assert!(require_direct(true, true).is_err());
    }

    #[test]
    fn websocket_signaling_hint_requires_an_explicit_direct_offer() {
        assert!(remote_requires_relay(true, false));
        assert!(!remote_requires_relay(true, true));
        assert!(!remote_requires_relay(false, false));
        assert!(!remote_requires_relay(false, true));
    }
}
