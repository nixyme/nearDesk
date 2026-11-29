//! Whether a peer address from the rendezvous can name a path from this host.
//!
//! The rendezvous response carries an address and an `is_local` flag. Both can be wrong for a
//! multi-homed peer: on 2026-11-25 the server returned a peer's phone-hotspot address
//! `192.168.43.6` with `is_local: true` to a host on `192.168.0.96`. The client dialled the
//! foreign private address, and `is_local` also shortened the whole direct attempt to one second.
//!
//! A private address is therefore a candidate only when it shares a subnet with one of this
//! host's interfaces. Public IPv4 and global IPv6 stay candidates: they are the addresses that
//! can cross a NAT. If interface enumeration fails, private addresses are kept rather than
//! dropping a LAN path the enumeration could not describe.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PeerScope {
    Unusable,
    Routed,
    Local,
}

pub(super) fn scope(addr: SocketAddr, reported_local: bool) -> PeerScope {
    match hbb_common::try_into_v4(addr).ip() {
        IpAddr::V4(ip) => ipv4_scope(ip, reported_local, local_v4_networks),
        IpAddr::V6(ip) if !usable_v6(ip) => PeerScope::Unusable,
        IpAddr::V6(ip) => {
            if reported_local && default_net::get_interfaces().iter().any(|interface| {
                interface.ipv6.iter().any(|net| {
                    let mask = u128::from(net.netmask);
                    mask != 0 && u128::from(net.addr) & mask == u128::from(ip) & mask
                })
            }) {
                PeerScope::Local
            } else {
                PeerScope::Routed
            }
        }
    }
}

pub(super) fn usable(addr: SocketAddr) -> bool {
    scope(addr, false) != PeerScope::Unusable
}

fn ipv4_scope(
    ip: Ipv4Addr,
    reported_local: bool,
    local_networks: impl FnOnce() -> Vec<(Ipv4Addr, Ipv4Addr)>,
) -> PeerScope {
    if !crate::connection_policy::usable_direct_ip(ip.into()) {
        return PeerScope::Unusable;
    }
    let private = is_private_or_shared(ip);
    if !private && !reported_local {
        return PeerScope::Routed;
    }
    let networks = local_networks();
    let on_link = networks.iter().any(|&(address, netmask)| {
        let mask = u32::from(netmask);
        mask != 0 && u32::from(address) & mask == u32::from(ip) & mask
    });
    if reported_local && on_link {
        PeerScope::Local
    } else if private && !networks.is_empty() && !on_link {
        PeerScope::Unusable
    } else {
        // Unknown interfaces may still permit a LAN dial, but cannot justify its short timeout.
        PeerScope::Routed
    }
}

/// RFC 1918 plus RFC 6598 (carrier-grade NAT). A CGNAT address is not reachable from the public
/// internet even though the standard library does not call it private.
fn is_private_or_shared(ip: Ipv4Addr) -> bool {
    ip.is_private() || (u32::from(ip) & 0xffc0_0000) == 0x6440_0000
}

fn usable_v6(ip: Ipv6Addr) -> bool {
    crate::connection_policy::usable_direct_ip(ip.into())
}

/// Private addresses the peer announced on its last authenticated login.
///
/// The rendezvous answer can only describe the public side of the peer's NAT. Inside a home
/// with more than one router — or between two hosts on one subnet — the shortest path is the
/// peer's private address, and only the peer itself can name it. Those addresses arrive in the
/// login announcement, after the peer has proved its identity, and are stored per contact.
/// They are raced as nearLink candidates beside the public answer: one small probe to the fixed
/// nearLink port, and the handshake still proves which machine answers, so a stale address
/// costs a round rather than a wrong connection.
///
/// RFC 1918 only. CGNAT/shared space (100.64/10, where Tailscale lives) is a VPN overlay rather
/// than the local wire, and this host's own addresses cannot name a peer. Loopback, link-local
/// and multicast are already rejected when the announcement is stored.
pub(super) fn announced_private_addresses(id: &str) -> Vec<IpAddr> {
    let config = hbb_common::config::PeerConfig::load(id);
    private_addresses_from(&crate::peer_history::stored_addresses(id, &config))
}

fn private_addresses_from(stored: &str) -> Vec<IpAddr> {
    let own: Vec<IpAddr> = local_v4_networks()
        .into_iter()
        .map(|(address, _)| IpAddr::V4(address))
        .collect();
    private_addresses_from_own(stored, &own)
}

fn private_addresses_from_own(stored: &str, own: &[IpAddr]) -> Vec<IpAddr> {
    let mut out: Vec<IpAddr> = Vec::new();
    for value in stored.split(", ") {
        let Ok(IpAddr::V4(v4)) = value.parse::<IpAddr>() else {
            continue;
        };
        let address = IpAddr::V4(v4);
        if !v4.is_private()
            || own.contains(&address)
            || !crate::connection_policy::usable_direct_ip(address)
        {
            continue;
        }
        if !out.contains(&address) {
            out.push(address);
        }
    }
    out
}

fn local_v4_networks() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    default_net::get_interfaces()
        .into_iter()
        .flat_map(|interface| {
            interface
                .ipv4
                .into_iter()
                .map(|ip| (ip.addr, ip.netmask))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usable_v4(ip: Ipv4Addr, networks: impl FnOnce() -> Vec<(Ipv4Addr, Ipv4Addr)>) -> bool {
        ipv4_scope(ip, false, networks) != PeerScope::Unusable
    }

    fn v4(s: &str) -> Ipv4Addr {
        s.parse().expect("IPv4 address")
    }

    fn v6(s: &str) -> Ipv6Addr {
        s.parse().expect("IPv6 address")
    }

    fn net(addr: &str, netmask: &str) -> (Ipv4Addr, Ipv4Addr) {
        (v4(addr), v4(netmask))
    }

    #[test]
    fn announced_addresses_keep_only_private_ones_and_drop_self_and_overlays() {
        let own: Vec<IpAddr> = vec!["192.168.250.13".parse().unwrap()];
        let stored = "192.168.250.13, 192.168.250.14, 10.250.0.8, 100.64.1.2, \
                      203.0.113.7, 127.0.0.1, ::1, fe80::1, 192.168.250.14";
        assert_eq!(
            private_addresses_from_own(stored, &own),
            vec![
                IpAddr::V4("192.168.250.14".parse().unwrap()),
                IpAddr::V4("10.250.0.8".parse().unwrap()),
            ],
            "own address, CGNAT/Tailscale, public, loopback, IPv6 and duplicates are not LAN paths"
        );
    }

    #[test]
    fn a_private_peer_on_our_subnet_is_usable() {
        let locals = vec![net("192.168.0.96", "255.255.255.0")];
        assert!(usable_v4(v4("192.168.0.130"), || locals));
    }

    #[test]
    fn a_private_peer_from_another_network_is_not() {
        // The measured failure: a phone-hotspot peer was advertised to an office host.
        let locals = vec![net("192.168.0.96", "255.255.255.0")];
        assert!(!usable_v4(v4("192.168.43.6"), || locals.clone()));
        assert!(!usable_v4(v4("192.168.32.2"), || locals));
    }

    #[test]
    fn public_addresses_are_still_candidates() {
        assert!(usable_v4(v4("116.147.104.163"), || panic!("unneeded interface lookup")));
        assert!(usable_v4(v4("203.0.113.7"), || panic!("unneeded interface lookup")));
    }

    #[test]
    fn benchmark_addresses_are_never_peers_even_on_a_tun_subnet() {
        for ip in ["198.18.0.0", "198.18.0.1", "198.19.255.255"] {
            for local in [true, false] {
                assert_eq!(ipv4_scope(v4(ip), local, || vec![net("198.18.0.1", "255.254.0.0")]), PeerScope::Unusable);
            }
        }
        assert!(!usable("[::ffff:198.18.0.1]:21520".parse().unwrap()));
        assert!(usable_v4(v4("198.20.0.1"), Vec::new));
    }

    #[test]
    fn short_lan_timeout_requires_a_matching_connected_subnet() {
        let wifi = || vec![net("192.168.0.122", "255.255.255.0")];
        assert_eq!(ipv4_scope(v4("198.18.0.1"), true, wifi), PeerScope::Unusable);
        assert_eq!(ipv4_scope(v4("116.147.104.163"), true, wifi), PeerScope::Routed);
        assert_eq!(ipv4_scope(v4("192.168.0.18"), true, Vec::new), PeerScope::Routed);
        assert_eq!(ipv4_scope(v4("192.168.0.18"), true, wifi), PeerScope::Local);
        assert_eq!(ipv4_scope(v4("192.168.0.18"), false, wifi), PeerScope::Routed);
        assert_ne!(ipv4_scope(v4("116.147.104.163"), true, || vec![net("192.168.0.122", "0.0.0.0")]), PeerScope::Local);
    }

    #[test]
    fn shared_cgnat_is_not_globally_reachable() {
        let locals = vec![net("192.168.0.96", "255.255.255.0")];
        assert!(!usable_v4(v4("100.64.1.2"), || locals));
    }

    #[test]
    fn non_unicast_addresses_are_not_candidates() {
        assert!(!usable_v4(v4("127.0.0.1"), || panic!("unneeded interface lookup")));
        assert!(!usable_v4(v4("169.254.1.1"), || panic!("unneeded interface lookup")));
        assert!(!usable_v4(v4("224.0.0.1"), || panic!("unneeded interface lookup")));
        assert!(!usable_v4(v4("0.0.0.0"), || panic!("unneeded interface lookup")));
    }

    #[test]
    fn global_ipv6_is_a_candidate_and_link_local_is_not() {
        assert!(usable_v6(v6("2408:823c:9c12:4265:cc20:76bb:e77f:654e")));
        assert!(!usable_v6(v6("fe80::1")));
        assert!(!usable_v6(v6("fd7a:115c:a1e0::1")));
        assert!(!usable_v6(v6("::1")));
        assert!(!usable_v6(v6("::")));
    }
}
