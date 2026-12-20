use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(crate) const PRODUCT_NAME: &str = "AI时代的分布式PC";
pub(crate) const DEFAULT_TRUST_GROUP_ID: &str = "private-trust-group";
pub(crate) const DEFAULT_CONTROL_CENTER_ID: &str = "7950";

pub(crate) const PERMISSIONS: &[&str] = &[
    "agent_command",
    "agent_file_read",
    "agent_file_write",
    "agent_file_delete",
    "agent_process",
    "agent_service",
    "agent_software",
    "agent_system",
    "agent_firewall",
    "agent_restart",
    "agent_gpu",
    "agent_ssh_config",
    "agent_codex_config",
    "desktop_view",
    "desktop_input",
    "clipboard",
    "file_transfer",
    "ssh_proxy",
    "port_forward",
    "resource_share",
    "relay",
];

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Policy {
    pub schema_version: u32,
    pub product_name: String,
    pub trust_group_id: String,
    pub trust_group_name: String,
    pub control_center_id: String,
    pub emergency_stopped: bool,
    pub emergency_stopped_at_ms: Option<u64>,
    pub emergency_stopped_by: Option<String>,
    pub hosts: BTreeMap<String, Host>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            schema_version: 1,
            product_name: PRODUCT_NAME.into(),
            trust_group_id: DEFAULT_TRUST_GROUP_ID.into(),
            trust_group_name: "我的私人主机组".into(),
            control_center_id: DEFAULT_CONTROL_CENTER_ID.into(),
            emergency_stopped: false,
            emergency_stopped_at_ms: None,
            emergency_stopped_by: None,
            hosts: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Host {
    pub host_id: String,
    pub alias: String,
    pub trust_group_id: String,
    pub device_public_key: String,
    pub peer_public_key: String,
    pub certificate: String,
    pub mutually_authenticated: bool,
    pub user_confirmed: bool,
    pub revoked: bool,
    pub joined_at_ms: u64,
    pub confirmed_at_ms: Option<u64>,
    pub confirmed_by: Option<String>,
    pub revoked_at_ms: Option<u64>,
    pub permissions: BTreeMap<String, bool>,
    pub permissions_updated_at_ms: Option<u64>,
    pub permissions_updated_by: Option<String>,
    pub previous_device_public_key: Option<String>,
    pub previous_peer_public_key: Option<String>,
    pub previous_key_valid_until_ms: Option<u64>,
    pub last_key_rotation_at_ms: Option<u64>,
    pub selected_route: Option<String>,
    pub last_path: Option<String>,
    pub last_path_at_ms: Option<u64>,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            host_id: String::new(),
            alias: String::new(),
            trust_group_id: DEFAULT_TRUST_GROUP_ID.into(),
            device_public_key: String::new(),
            peer_public_key: String::new(),
            certificate: String::new(),
            mutually_authenticated: false,
            user_confirmed: false,
            revoked: false,
            joined_at_ms: 0,
            confirmed_at_ms: None,
            confirmed_by: None,
            revoked_at_ms: None,
            permissions: default_permissions(false),
            permissions_updated_at_ms: None,
            permissions_updated_by: None,
            previous_device_public_key: None,
            previous_peer_public_key: None,
            previous_key_valid_until_ms: None,
            last_key_rotation_at_ms: None,
            selected_route: None,
            last_path: None,
            last_path_at_ms: None,
        }
    }
}

pub(crate) fn default_permissions(enabled: bool) -> BTreeMap<String, bool> {
    PERMISSIONS.iter().map(|name| ((*name).into(), enabled)).collect()
}

pub(crate) fn validate(policy: &Policy) -> Result<(), String> {
    if policy.schema_version != 1 {
        return Err(format!("unsupported distributed PC policy schema {}", policy.schema_version));
    }
    if policy.product_name != PRODUCT_NAME {
        return Err("distributed PC product name is invalid".into());
    }
    validate_id(&policy.trust_group_id, "trust_group_id")?;
    validate_id(&policy.control_center_id, "control_center_id")?;
    if policy.trust_group_name.is_empty() || policy.trust_group_name.len() > 128 {
        return Err("trust_group_name must contain 1..128 characters".into());
    }
    if policy.hosts.len() > 256 {
        return Err("distributed PC policy contains too many hosts".into());
    }
    for (id, host) in &policy.hosts {
        validate_id(id, "host_id")?;
        validate_id(&host.host_id, "host_id")?;
        if id != &host.host_id {
            return Err(format!("distributed host key does not match host_id: {id}"));
        }
        validate_id(&host.trust_group_id, "trust_group_id")?;
        if host.trust_group_id != policy.trust_group_id {
            return Err(format!("host {id} belongs to another trust group"));
        }
        if host.alias.is_empty() || host.alias.len() > 128 {
            return Err(format!("host {id} alias must contain 1..128 characters"));
        }
        for (name, value) in [
            ("device_public_key", &host.device_public_key),
            ("peer_public_key", &host.peer_public_key),
            ("certificate", &host.certificate),
        ] {
            if value.len() > 4096 || value.contains(['\r', '\n']) {
                return Err(format!("host {id} {name} is invalid"));
            }
        }
        if host.permissions.len() != PERMISSIONS.len()
            || PERMISSIONS.iter().any(|name| !host.permissions.contains_key(*name))
        {
            return Err(format!("host {id} has an incomplete permission set"));
        }
    }
    Ok(())
}

pub(crate) fn resolve_host_id(policy: &Policy, input: &str) -> Result<String, String> {
    validate_id(input, "host_id or alias")?;
    if policy.hosts.contains_key(input) {
        return Ok(input.into());
    }
    let matches: Vec<_> = policy
        .hosts
        .values()
        .filter(|host| host.alias == input)
        .map(|host| host.host_id.clone())
        .collect();
    match matches.as_slice() {
        [host_id] => Ok(host_id.clone()),
        [] => Err(format!("distributed PC host is unknown: {input}")),
        _ => Err(format!("distributed PC alias is ambiguous: {input}")),
    }
}

pub(crate) fn permission_check(policy: &Policy, host_id: &str, permission: &str) -> Value {
    let base = json!({"host_id":host_id,"permission":permission,"product":PRODUCT_NAME});
    if !PERMISSIONS.contains(&permission) {
        return merge(base, json!({
            "allowed":false,
            "code":"permission_unknown",
            "reason":"unknown distributed PC permission",
            "recovery":"Use neardesk_host_permissions to inspect the supported permissions."
        }));
    }
    if policy.emergency_stopped {
        return merge(base, json!({
            "allowed":false,
            "code":"emergency_stopped",
            "reason":"本机紧急停止已生效",
            "recovery":"在本机执行 neardesk_emergency_stop with enabled=false and local_confirmation=true."
        }));
    }
    let Some(host) = policy.hosts.get(host_id) else {
        return merge(base, json!({
            "allowed":false,
            "code":"trust_group_required",
            "reason":"主机尚未加入私人信任组",
            "recovery":"Complete pairing, mutual authentication and local confirmation first."
        }));
    };
    if host.revoked {
        return merge(base, json!({
            "allowed":false,
            "code":"host_revoked",
            "reason":"主机已撤销",
            "recovery":"Pair the host again after verifying its device identity."
        }));
    }
    if host.trust_group_id != policy.trust_group_id || !host.mutually_authenticated || !host.user_confirmed {
        return merge(base, json!({
            "allowed":false,
            "code":"mutual_auth_required",
            "reason":"主机尚未完成互相认证或本机确认",
            "recovery":"Finish mutual authentication, then confirm the host on the local control center."
        }));
    }
    if !host.permissions.get(permission).copied().unwrap_or(false) {
        return merge(base, json!({
            "allowed":false,
            "code":"permission_disabled",
            "reason":"目标主机的本机权限开关已关闭",
            "recovery":"Enable this permission in neardesk_set_host_permissions on the target host."
        }));
    }
    merge(base, json!({"allowed":true,"code":"allowed","reason":"permission enabled"}))
}

pub(crate) fn ensure_permission(policy: &Policy, host_id: &str, permission: &str) -> Result<Value, String> {
    let check = permission_check(policy, host_id, permission);
    if check["allowed"] == true {
        Ok(check)
    } else {
        Err(format!(
            "{}: {}",
            check["code"].as_str().unwrap_or("permission_denied"),
            check["reason"].as_str().unwrap_or("distributed PC permission denied")
        ))
    }
}

pub(crate) fn apply_preset(host: &mut Host, preset: &str) -> Result<(), String> {
    let enabled = match preset {
        "all" => default_permissions(true),
        "none" => default_permissions(false),
        "files" => permissions_for(&["agent_file_read", "agent_file_write", "agent_file_delete", "file_transfer"]),
        "command" => permissions_for(&["agent_command"]),
        "desktop" => permissions_for(&["desktop_view", "desktop_input", "clipboard", "file_transfer"]),
        "diagnostics" => permissions_for(&["agent_command", "agent_file_read", "desktop_view"]),
        _ => return Err("preset must be all, none, files, command, desktop or diagnostics".into()),
    };
    host.permissions = enabled;
    Ok(())
}

fn permissions_for(enabled: &[&str]) -> BTreeMap<String, bool> {
    let enabled: std::collections::BTreeSet<_> = enabled.iter().copied().collect();
    PERMISSIONS.iter().map(|name| ((*name).into(), enabled.contains(name))).collect()
}

fn validate_id(value: &str, label: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 128 || !value.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_..".contains(&b)) {
        return Err(format!("{label} must contain 1..128 simple characters"));
    }
    Ok(())
}

fn merge(mut left: Value, right: Value) -> Value {
    if let (Some(left), Some(right)) = (left.as_object_mut(), right.as_object()) {
        left.extend(right.clone());
    }
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    fn confirmed_policy() -> Policy {
        let mut policy = Policy::default();
        let mut host = Host { host_id: "9950".into(), alias: "build-gpu".into(), device_public_key: "device-key".into(), peer_public_key: "peer-key".into(), mutually_authenticated: true, user_confirmed: true, joined_at_ms: 1, ..Host::default() };
        host.permissions = default_permissions(true);
        policy.hosts.insert(host.host_id.clone(), host);
        policy
    }

    #[test]
    fn trust_group_defaults_to_control_center_and_all_permissions_are_known() {
        let policy = Policy::default();
        assert_eq!(policy.product_name, PRODUCT_NAME);
        assert_eq!(policy.control_center_id, "7950");
        assert_eq!(default_permissions(true).len(), PERMISSIONS.len());
    }

    #[test]
    fn emergency_stop_has_priority_over_an_enabled_host() {
        let mut policy = confirmed_policy();
        assert_eq!(permission_check(&policy, "9950", "agent_command")["allowed"], true);
        policy.emergency_stopped = true;
        let check = permission_check(&policy, "9950", "agent_command");
        assert_eq!(check["allowed"], false);
        assert_eq!(check["code"], "emergency_stopped");
    }

    #[test]
    fn alias_resolution_keeps_one_host_identity() {
        let policy = confirmed_policy();
        assert_eq!(resolve_host_id(&policy, "build-gpu").unwrap(), "9950");
    }

    #[test]
    fn unconfirmed_host_never_gets_default_permissions() {
        let mut policy = Policy::default();
        let host = Host { host_id: "9950".into(), alias: "9950".into(), device_public_key: "device-key".into(), peer_public_key: "peer-key".into(), mutually_authenticated: true, joined_at_ms: 1, ..Host::default() };
        policy.hosts.insert(host.host_id.clone(), host);
        let check = permission_check(&policy, "9950", "agent_command");
        assert_eq!(check["code"], "mutual_auth_required");
    }
}
