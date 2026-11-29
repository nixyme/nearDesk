//! Display metadata for remembered peers. Addresses never replace a peer's stable ID.
use hbb_common::config::PeerConfig;
use serde_json::{Map, Value};
use std::{
    collections::BTreeSet,
    net::{IpAddr, SocketAddr},
};

const ADDRESSES: &str = "neardesk_peer_ips";
const LAST_IPS: &str = "last-peer-ips";
const REMEMBER: &str = "remember-password";
const MAX_ADDRESSES: usize = 16;
pub(crate) const INCOMING_NAME: &str = "neardesk-incoming-contact-name";

/// Called by the interactive connection manager only after accepting a login.
/// This records who visited; it never grants reverse access or invents a password.
pub(crate) fn remember_incoming(id: &str, name: &str, platform: &str, ip: &str) {
    if !crate::common::is_valid_untrusted_peer_id(id) { return; }
    let mut config = PeerConfig::load(id);
    apply_incoming(&mut config, id, name, platform, ip);
    config.store(id);
}

fn apply_incoming(config: &mut PeerConfig, id: &str, name: &str, platform: &str, ip: &str) {
    let clean = |value: &str| value.trim().chars()
        .filter(|c| !c.is_control()).take(128).collect::<String>();
    let name = clean(name);
    config.options.insert(INCOMING_NAME.into(), if name.is_empty() { id.into() } else { name });
    if config.info.platform.is_empty() {
        let platform = clean(platform);
        // Recent peers require a platform. Older clients may not report one.
        config.info.platform = if platform.is_empty() { "Unknown".into() } else { platform };
    }
    let known = stored_addresses(id, config);
    let ips = addresses(known.split(", ").chain(std::iter::once(ip)));
    if !ips.is_empty() { config.options.insert(LAST_IPS.into(), ips); }
}

fn display_ip(value: &str) -> Option<IpAddr> {
    let ip = value
        .parse::<IpAddr>()
        .ok()
        .or_else(|| value.parse::<SocketAddr>().ok().map(|a| a.ip()))?;
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        _ => ip,
    };
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return None;
    }
    match ip {
        IpAddr::V4(v4) if v4.is_link_local() || v4.is_broadcast() => None,
        IpAddr::V6(v6) if v6.segments()[0] & 0xffc0 == 0xfe80 => None,
        _ => Some(ip),
    }
}

fn addresses<'a>(values: impl IntoIterator<Item = &'a str>) -> String {
    values
        .into_iter()
        .filter_map(display_ip)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(MAX_ADDRESSES)
        .map(|ip| ip.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Attached only to the authenticated login response, never to public discovery/signalling.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(crate) fn announce(additions: &mut Map<String, Value>, ssh_allowed: bool) {
    let interfaces = default_net::get_interfaces();
    crate::agent_bridge::ssh::announce(additions, &interfaces, ssh_allowed);
    let ips: Vec<String> = interfaces.into_iter()
        .flat_map(|interface| {
            interface
                .ipv4
                .into_iter()
                .map(|v| v.addr.to_string())
                .chain(interface.ipv6.into_iter().map(|v| v.addr.to_string()))
                .collect::<Vec<_>>()
        })
        .collect();
    let ips = addresses(ips.iter().map(String::as_str));
    additions.insert(
        ADDRESSES.into(),
        Value::Array(
            ips.split(", ")
                .filter(|s| !s.is_empty())
                .map(|s| Value::String(s.into()))
                .collect(),
        ),
    );
}

/// An old peer with no extension preserves the last known value. A valid empty list clears it.
pub(crate) fn remember_addresses(config: &mut PeerConfig, additions: &str) {
    let Ok(value) = serde_json::from_str::<Value>(additions) else {
        return;
    };
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    crate::agent_bridge::ssh::remember(config, &value);
    let Some(values) = value.get(ADDRESSES).and_then(Value::as_array) else {
        return;
    };
    if values.len() > MAX_ADDRESSES || values.iter().any(|v| v.as_str().is_none()) {
        return;
    }
    let ips = addresses(values.iter().filter_map(Value::as_str));
    if ips.is_empty() {
        config.options.remove(LAST_IPS);
    } else {
        config.options.insert(LAST_IPS.into(), ips);
    }
}

pub(crate) fn stored_addresses(id: &str, config: &PeerConfig) -> String {
    let ips = addresses(
        config
            .options
            .get(LAST_IPS)
            .into_iter()
            .flat_map(|s| s.split(", ")),
    );
    if ips.is_empty() {
        addresses([id])
    } else {
        ips
    }
}

pub(crate) fn discovered_options<'a>(
    values: impl IntoIterator<Item = &'a str>,
) -> std::collections::HashMap<String, String> {
    std::collections::HashMap::from([(LAST_IPS.into(), addresses(values))])
}

pub(crate) fn discovered_addresses<'a>(values: impl IntoIterator<Item = &'a str>) -> String {
    addresses(values)
}

// Store the choice separately from the hash: opting out must survive the next connection.
pub(crate) fn remember_password(config: &PeerConfig) -> bool {
    config.options.get(REMEMBER).map_or(true, |v| v != "N")
}
pub(crate) fn set_remember_password(config: &mut PeerConfig, remember: bool) {
    config
        .options
        .insert(REMEMBER.into(), if remember { "Y" } else { "N" }.into());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn incoming_contact_keeps_identity_preferences_and_never_grants_reverse_access() {
        let mut config = PeerConfig::default();
        config.info.hostname = "controller-host".into();
        config.options.insert("alias".into(), "My controller".into());
        set_remember_password(&mut config, false);
        apply_incoming(&mut config, "controller", "  Admin\n  ", "Windows", "::ffff:192.168.0.96");
        assert_eq!(config.options[INCOMING_NAME], "Admin");
        assert_eq!(config.info.hostname, "controller-host");
        assert_eq!(config.info.platform, "Windows");
        assert_eq!(config.options["alias"], "My controller");
        assert_eq!(stored_addresses("controller", &config), "192.168.0.96");
        assert!(config.password.is_empty());
        assert!(!remember_password(&config));
        config.password = vec![7, 8];
        apply_incoming(&mut config, "controller", "New name", "Linux", "127.0.0.1");
        assert_eq!(config.password, vec![7, 8]);
        assert_eq!(config.info.platform, "Windows");
        assert_eq!(stored_addresses("controller", &config), "192.168.0.96");
    }

    #[test]
    fn addresses_are_validated_deduplicated_and_never_inferred_from_an_id() {
        let mut config = PeerConfig::default();
        remember_addresses(
            &mut config,
            &json!({ADDRESSES:["192.168.1.8", "::ffff:192.168.1.8", "2001:db8::9",
            "127.0.0.1", "0.0.0.0", "fe80::1", "224.0.0.1", "not-an-ip"]})
            .to_string(),
        );
        assert_eq!(
            stored_addresses("521851960", &config),
            "192.168.1.8, 2001:db8::9"
        );
        assert_eq!(stored_addresses("521851960", &PeerConfig::default()), "");
        assert_eq!(
            stored_addresses("[2001:db8::8]:21118", &PeerConfig::default()),
            "2001:db8::8"
        );
    }

    #[test]
    fn old_peers_preserve_history_but_a_new_empty_report_clears_stale_ips() {
        let mut config = PeerConfig::default();
        remember_addresses(&mut config, &json!({ADDRESSES:["10.0.0.8"]}).to_string());
        for invalid in ["", "{}", "invalid", "{\"neardesk_peer_ips\":false}"] {
            remember_addresses(&mut config, invalid);
            assert_eq!(stored_addresses("peer", &config), "10.0.0.8");
        }
        remember_addresses(&mut config, &json!({ADDRESSES:[]}).to_string());
        assert_eq!(stored_addresses("peer", &config), "");
    }

    #[test]
    fn remember_defaults_on_and_explicit_opt_out_survives_a_config_roundtrip() {
        let mut config = PeerConfig::default();
        assert!(remember_password(&config));
        set_remember_password(&mut config, false);
        let restored: PeerConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert!(!remember_password(&restored));
        set_remember_password(&mut config, true);
        assert!(remember_password(&config));
    }
}
