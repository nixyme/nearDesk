use crate::{distributed_pc::Policy as DistributedPcPolicy, lock};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const SCHEMA_VERSION: u32 = 1;
const MAX_POLICY_BYTES: u64 = 1024 * 1024;
const AUDIT_MAX_BYTES: u64 = 16 * 1024 * 1024;
const SSH_MARKER_BEGIN: &str = "# BEGIN NearDesk managed hosts v1";
const SSH_MARKER_END: &str = "# END NearDesk managed hosts v1";

#[derive(Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Settings {
    pub policy_file: Option<PathBuf>,
    pub audit_file: Option<PathBuf>,
    pub ssh_config: Option<PathBuf>,
}

impl Settings {
    pub(crate) fn resolve(&mut self, parent: &Path) {
        for path in [&mut self.policy_file, &mut self.audit_file, &mut self.ssh_config] {
            if let Some(value) = path.as_mut() {
                if value.is_relative() {
                    *value = parent.join(&*value);
                }
            }
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ManagedState {
    Discovered,
    Paired,
    Trusted,
    Managed,
    BootstrapPending,
    Bootstrapping,
    Healthy,
    Drifted,
    Failed,
    Suspended,
}

impl Default for ManagedState {
    fn default() -> Self {
        Self::Discovered
    }
}

#[derive(Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ControlCenter {
    pub host_id: String,
    pub hostname: String,
    pub user: String,
    pub public_key_fingerprint: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SshProfile {
    pub user: String,
    pub lan_address: Option<String>,
    pub tailnet_address: Option<String>,
    pub port: u16,
    pub identity_file: PathBuf,
    pub public_key: String,
    pub authorized_keys_path: Option<PathBuf>,
}

impl Default for SshProfile {
    fn default() -> Self {
        Self {
            user: String::new(),
            lan_address: None,
            tailnet_address: None,
            port: 22,
            identity_file: PathBuf::new(),
            public_key: String::new(),
            authorized_keys_path: None,
        }
    }
}

#[derive(Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct CodexProfile {
    pub path: Option<PathBuf>,
    pub approval_policy: Option<String>,
    pub sandbox_mode: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct BootstrapProfile {
    pub bootstrap_version: String,
    pub ssh: SshProfile,
    pub source_addresses: Vec<String>,
    pub codex: CodexProfile,
}

#[derive(Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct HostRecord {
    pub host_id: String,
    pub peer: String,
    pub hostname: String,
    pub os: String,
    pub group: String,
    pub trusted: bool,
    pub state: ManagedState,
    pub profile: BootstrapProfile,
    pub last_bootstrap: Option<Value>,
    pub last_error: Option<String>,
    pub consecutive_failures: u32,
    pub updated_at_ms: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct RetryPolicy {
    pub max_attempts: u32,
    pub interval_ms: u64,
    pub max_concurrent: u32,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            interval_ms: 5 * 60 * 1000,
            max_concurrent: 1,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ManagedPolicy {
    pub schema_version: u32,
    pub control_center: ControlCenter,
    pub hosts: BTreeMap<String, HostRecord>,
    pub retry: RetryPolicy,
    pub distributed_pc: DistributedPcPolicy,
}

impl Default for ManagedPolicy {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            control_center: ControlCenter::default(),
            hosts: BTreeMap::new(),
            retry: RetryPolicy::default(),
            distributed_pc: DistributedPcPolicy::default(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Manager {
    policy_file: PathBuf,
    audit_file: PathBuf,
    ssh_config: PathBuf,
}

impl Manager {
    pub(crate) fn new(settings: Settings) -> Self {
        let root = default_root();
        let policy_file = settings
            .policy_file
            .unwrap_or_else(|| root.join("policy.json"));
        let audit_file = settings
            .audit_file
            .unwrap_or_else(|| root.join("audit.jsonl"));
        let ssh_config = settings.ssh_config.unwrap_or_else(default_ssh_config);
        Self {
            policy_file,
            audit_file,
            ssh_config,
        }
    }

    pub(crate) fn paths(&self) -> Value {
        json!({
            "policy_file": self.policy_file,
            "audit_file": self.audit_file,
            "ssh_config": self.ssh_config,
        })
    }

    pub(crate) fn read(&self) -> Result<ManagedPolicy, String> {
        let mut file = match fs::File::open(&self.policy_file) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(ManagedPolicy::default()),
            Err(error) => return Err(format!("managed host policy: {error}")),
        };
        let mut bytes = Vec::new();
        std::io::Read::by_ref(&mut file)
            .take(MAX_POLICY_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("managed host policy: {error}"))?;
        if bytes.len() as u64 > MAX_POLICY_BYTES {
            return Err("managed host policy exceeds 1 MiB".into());
        }
        let policy: ManagedPolicy = serde_json::from_slice(&bytes).map_err(|error| format!("managed host policy: {error}"))?;
        validate_policy(&policy)?;
        Ok(policy)
    }

    pub(crate) fn write(&self, policy: &ManagedPolicy) -> Result<(), String> {
        validate_policy(policy)?;
        let bytes = serde_json::to_vec_pretty(policy).map_err(|error| error.to_string())?;
        atomic_write(&self.policy_file, &bytes)
    }

    pub(crate) fn lock(&self) -> Result<std::fs::File, String> {
        ensure_parent(&self.policy_file)?;
        lock::acquire(&self.policy_file.with_extension("lock"))
    }

    pub(crate) fn audit_event(&self, action: &str, host_id: Option<&str>, details: Value) -> Result<String, String> {
        ensure_parent(&self.audit_file)?;
        if self.audit_file.exists() && self.audit_file.metadata().map_err(|e| e.to_string())?.len() > AUDIT_MAX_BYTES {
            return Err("managed host audit log exceeds 16 MiB".into());
        }
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let event_id = format!("audit-{}-{}-{}", now_ms(), std::process::id(), SEQUENCE.fetch_add(1, Ordering::Relaxed));
        let record = json!({
            "event_id": event_id,
            "at_unix_ms": now_ms(),
            "action": action,
            "host_id": host_id,
            "details": details,
        });
        let mut line = serde_json::to_vec(&record).map_err(|e| e.to_string())?;
        line.push(b'\n');
        let mut file = OpenOptions::new().create(true).append(true).open(&self.audit_file).map_err(|e| e.to_string())?;
        file.write_all(&line).and_then(|_| file.flush()).map_err(|e| e.to_string())?;
        Ok(record["event_id"].as_str().unwrap_or_default().into())
    }

    pub(crate) fn audit(&self, action: &str, host_id: Option<&str>, details: Value) -> Result<(), String> {
        self.audit_event(action, host_id, details).map(|_| ())
    }

    pub(crate) fn set_state(&self, policy: &mut ManagedPolicy, host_id: &str, state: ManagedState, report: Option<Value>, error: Option<String>) -> Result<(), String> {
        let host = policy.hosts.get_mut(host_id).ok_or("managed host is not registered")?;
        host.state = state;
        host.last_bootstrap = report;
        host.last_error = error;
        host.updated_at_ms = now_ms();
        if host.last_error.is_some() { host.consecutive_failures = host.consecutive_failures.saturating_add(1); }
        else { host.consecutive_failures = 0; }
        Ok(())
    }

    pub(crate) fn ensure_ssh_aliases(&self, policy: &ManagedPolicy) -> Result<Value, String> {
        let managed = render_ssh_config(policy)?;
        ensure_parent(&self.ssh_config)?;
        let current = if self.ssh_config.exists() { fs::read_to_string(&self.ssh_config).map_err(|e| e.to_string())? } else { String::new() };
        let merged = merge_marked_block(&current, &managed);
        if merged != current {
            let backup = self.policy_file.with_file_name("ssh-config.before");
            if !backup.exists() { atomic_write(&backup, current.as_bytes())?; }
            atomic_write(&self.ssh_config, merged.as_bytes())?;
        }
        self.audit("ssh_aliases", None, json!({"changed": merged != current, "path": self.ssh_config}))?;
        Ok(json!({"path":self.ssh_config,"changed":merged != current,"hosts":policy.hosts.keys().collect::<Vec<_>>() }))
    }

    pub(crate) fn remove_ssh_aliases(&self) -> Result<Value, String> {
        if !self.ssh_config.exists() { return Ok(json!({"path":self.ssh_config,"changed":false})); }
        let current = fs::read_to_string(&self.ssh_config).map_err(|e| e.to_string())?;
        let cleaned = remove_marked_block(&current);
        if cleaned != current { atomic_write(&self.ssh_config, cleaned.as_bytes())?; }
        self.audit("ssh_aliases_rollback", None, json!({"changed": cleaned != current, "path": self.ssh_config}))?;
        Ok(json!({"path":self.ssh_config,"changed":cleaned != current}))
    }
}

fn default_root() -> PathBuf {
    if let Some(program_data) = std::env::var_os("ProgramData") {
        return PathBuf::from(program_data).join("NearDesk/managed-hosts");
    }
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir())
        .join("NearDesk/managed-hosts")
}

fn default_ssh_config() -> PathBuf {
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        PathBuf::from(home).join(".ssh/config")
    } else {
        PathBuf::from(".ssh/config")
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub(crate) fn now_ms_for_tools() -> u64 {
    now_ms()
}

pub(crate) fn remote_profile(profile: &BootstrapProfile) -> Value {
    json!({
        "ssh_user": profile.ssh.user,
        "public_key": profile.ssh.public_key,
        "authorized_keys_path": profile.ssh.authorized_keys_path,
        "source_addresses": profile.source_addresses,
        "codex_path": profile.codex.path,
        "codex_approval_policy": profile.codex.approval_policy,
        "codex_sandbox_mode": profile.codex.sandbox_mode,
    })
}

fn ensure_parent(path: &Path) -> Result<(), String> {
    let parent = path.parent().ok_or("managed host path has no parent")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    ensure_parent(path)?;
    let temp = path.with_extension(format!("pending-{}", std::process::id()));
    if temp.exists() { fs::remove_file(&temp).map_err(|e| e.to_string())?; }
    let mut file = OpenOptions::new().write(true).create_new(true).open(&temp).map_err(|e| e.to_string())?;
    file.write_all(bytes).and_then(|_| file.sync_all()).map_err(|e| e.to_string())?;
    drop(file);
    fs::rename(&temp, path).map_err(|e| e.to_string())
}

fn validate_policy(policy: &ManagedPolicy) -> Result<(), String> {
    if policy.schema_version != SCHEMA_VERSION { return Err(format!("unsupported managed host policy schema {}", policy.schema_version)); }
    if policy.hosts.len() > 256 { return Err("managed host policy contains too many hosts".into()); }
    for (id, host) in &policy.hosts {
        valid_id(id)?;
        valid_id(&host.host_id)?;
        valid_id(&host.peer)?;
        if host.host_id != *id { return Err(format!("host record key does not match host_id: {id}")); }
        if host.profile.ssh.port == 0 { return Err(format!("host {id} has invalid SSH port")); }
        if host.profile.bootstrap_version.len() > 64 { return Err(format!("host {id} bootstrap version is too long")); }
        if host.profile.ssh.public_key.contains(['\r', '\n']) { return Err(format!("host {id} public key contains a line break")); }
        if host.profile.source_addresses.len() > 32 { return Err(format!("host {id} has too many source addresses")); }
    }
    if !(1..=32).contains(&policy.retry.max_attempts) || policy.retry.max_concurrent == 0 { return Err("invalid managed host retry policy".into()); }
    crate::distributed_pc::validate(&policy.distributed_pc)?;
    Ok(())
}

fn valid_id(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 128 || !value.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
        return Err("managed host identifiers must contain 1..128 simple characters".into());
    }
    Ok(())
}

fn render_ssh_config(policy: &ManagedPolicy) -> Result<String, String> {
    let mut text = String::new();
    text.push_str(SSH_MARKER_BEGIN);
    text.push('\n');
    for (id, host) in &policy.hosts {
        if !host.trusted || matches!(host.state, ManagedState::Suspended) { continue; }
        let profile = &host.profile.ssh;
        let address = profile.tailnet_address.as_deref().or(profile.lan_address.as_deref()).ok_or_else(|| format!("host {id} has no LAN or Tailscale address"))?;
        let alias = if host.peer.is_empty() { id } else { &host.peer };
        text.push_str(&format!("Host {alias}\n  HostName {address}\n  User {}\n  Port {}\n  IdentityFile {}\n  IdentitiesOnly yes\n  ServerAliveInterval 5\n  ServerAliveCountMax 3\n  StrictHostKeyChecking accept-new\n\n", profile.user, profile.port, profile.identity_file.display()));
        if let Some(lan) = &profile.lan_address { text.push_str(&format!("Host {alias}-lan\n  HostName {lan}\n  User {}\n  Port {}\n  IdentityFile {}\n  IdentitiesOnly yes\n\n", profile.user, profile.port, profile.identity_file.display())); }
        if let Some(tailnet) = &profile.tailnet_address { text.push_str(&format!("Host {alias}-tailnet\n  HostName {tailnet}\n  User {}\n  Port {}\n  IdentityFile {}\n  IdentitiesOnly yes\n\n", profile.user, profile.port, profile.identity_file.display())); }
    }
    text.push_str(SSH_MARKER_END);
    text.push('\n');
    Ok(text)
}

fn merge_marked_block(current: &str, block: &str) -> String {
    if let (Some(start), Some(end)) = (current.find(SSH_MARKER_BEGIN), current.find(SSH_MARKER_END)) {
        let end = end + SSH_MARKER_END.len();
        let mut result = String::with_capacity(current.len() + block.len());
        result.push_str(&current[..start]);
        result.push_str(block);
        result.push_str(&current[end..]);
        return result;
    }
    let mut result = current.to_owned();
    if !result.is_empty() && !result.as_bytes().last().is_some_and(|byte| *byte == b'\n' || *byte == b'\r') { result.push('\n'); }
    result.push_str(block);
    result
}

fn remove_marked_block(current: &str) -> String {
    let Some(start) = current.find(SSH_MARKER_BEGIN) else { return current.to_owned(); };
    let Some(end) = current[start..].find(SSH_MARKER_END).map(|offset| start + offset + SSH_MARKER_END.len()) else { return current.to_owned(); };
    let mut result = String::with_capacity(current.len());
    result.push_str(&current[..start]);
    let rest = current[end..].trim_start_matches(|character| character == '\r' || character == '\n');
    result.push_str(rest);
    result
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct RemoteGrant {
    pub bootstrap: bool,
    pub ssh: bool,
    pub firewall: bool,
    pub codex: bool,
    pub key_rotation: bool,
}

pub(crate) fn accepts_operation(op: &str) -> bool {
    matches!(op, "managed_probe" | "managed_bootstrap" | "managed_verify" | "managed_rollback" | "managed_rotate_keys")
}

pub(crate) fn remote_respond(grant: Option<&RemoteGrant>, operation: &str, args: &Value, directory: &Path) -> Result<Value, String> {
    let grant = grant.ok_or("managed host operations are not granted to this controller")?;
    match operation {
        "managed_probe" => run_remote(grant, "probe", args, directory),
        "managed_bootstrap" => {
            if !grant.bootstrap { return Err("managed bootstrap is not granted to this controller".into()); }
            check_allowed_operations(grant, args)?;
            run_remote(grant, "bootstrap", args, directory)
        }
        "managed_verify" => run_remote(grant, "verify", args, directory),
        "managed_rollback" => {
            if !grant.bootstrap { return Err("managed rollback is not granted to this controller".into()); }
            run_remote(grant, "rollback", args, directory)
        }
        "managed_rotate_keys" => {
            if !grant.key_rotation { return Err("managed key rotation is not granted to this controller".into()); }
            if !grant.ssh { return Err("managed SSH changes are not granted to this controller".into()); }
            run_remote(grant, "rotate_keys", args, directory)
        }
        _ => Err("unknown managed host operation".into()),
    }
}

fn check_allowed_operations(grant: &RemoteGrant, args: &Value) -> Result<(), String> {
    let allowed = args.get("allowed_operations").and_then(Value::as_array).ok_or("allowed_operations is required")?;
    for operation in allowed {
        let operation = operation.as_str().ok_or("allowed_operations must contain strings")?;
        let permitted = match operation {
            "install_openssh" | "configure_sshd" | "authorized_keys" | "restart_sshd" => grant.ssh,
            "firewall" => grant.firewall,
            "codex" => grant.codex,
            _ => false,
        };
        if !permitted { return Err(format!("managed operation {operation} is not granted")); }
    }
    Ok(())
}

fn run_remote(grant: &RemoteGrant, mode: &str, args: &Value, directory: &Path) -> Result<Value, String> {
    #[cfg(not(windows))]
    {
        let _ = (grant, mode, args, directory);
        return Err("Windows Managed Host Bootstrap is unavailable on this host".into());
    }
    #[cfg(windows)]
    {
        let timeout_ms = args.get("timeout_ms").and_then(Value::as_u64).unwrap_or(120_000);
        if !(100..=600_000).contains(&timeout_ms) { return Err("timeout_ms must be between 100 and 600000".into()); }
        let root = directory.join("managed-hosts");
        safe_directory(&root)?;
        let script = root.join("Invoke-NearDeskManagedHost.ps1");
        if !script.exists() || std::fs::read_to_string(&script).map_err(|e| e.to_string())? != include_str!("../../../res/managed-host/Invoke-NearDeskManagedHost.ps1") {
            atomic_write(&script, include_str!("../../../res/managed-host/Invoke-NearDeskManagedHost.ps1").as_bytes())?;
        }
        let request = root.join(format!("request-{}-{}.json", std::process::id(), now_ms()));
        let mut payload = args.clone();
        payload["mode"] = json!(mode);
        atomic_write(&request, serde_json::to_vec(&payload).map_err(|e| e.to_string())?.as_slice())?;
        let powershell = PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot is unavailable")?).join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let result = crate::release::run_json_program(&powershell, &[
            "-NoLogo".into(), "-NoProfile".into(), "-NonInteractive".into(),
            "-ExecutionPolicy".into(), "Bypass".into(), "-File".into(), script.clone().into_os_string(),
            "-RequestPath".into(), request.clone().into_os_string(),
        ], Duration::from_millis(timeout_ms));
        let _ = fs::remove_file(&request);
        let mut result = result?;
        result["mode"] = json!(mode);
        result["granted"] = json!({"bootstrap":grant.bootstrap,"ssh":grant.ssh,"firewall":grant.firewall,"codex":grant.codex,"key_rotation":grant.key_rotation});
        Ok(result)
    }
}

#[cfg(windows)]
fn safe_directory(path: &Path) -> Result<(), String> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if !metadata.is_dir() || metadata.file_type().is_symlink() { return Err("managed host staging directory is redirected".into()); }
    } else { fs::create_dir_all(path).map_err(|e| e.to_string())?; }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_defaults_to_empty_and_is_safe_to_read_without_creating_files() {
        let root = std::env::temp_dir().join(format!("neardesk-managed-policy-{}", now_ms()));
        let manager = Manager::new(Settings { policy_file: Some(root.join("policy.json")), audit_file: Some(root.join("audit.jsonl")), ssh_config: Some(root.join("ssh")) });
        let policy = manager.read().unwrap();
        assert_eq!(policy.schema_version, SCHEMA_VERSION);
        assert!(!root.exists());
    }

    #[test]
    fn managed_ssh_block_is_replaced_without_touching_unmanaged_text() {
        let policy = ManagedPolicy { hosts: BTreeMap::new(), ..ManagedPolicy::default() };
        let block = render_ssh_config(&policy).unwrap();
        let old = "Host personal\n  HostName example.invalid\n\n# BEGIN NearDesk managed hosts v1\nold\n# END NearDesk managed hosts v1\n";
        let merged = merge_marked_block(old, &block);
        assert!(merged.contains("Host personal"));
        assert!(!merged.contains("old"));
        assert_eq!(merged.matches(SSH_MARKER_BEGIN).count(), 1);
    }

    #[test]
    fn managed_ssh_rollback_removes_only_the_owned_block() {
        let old = "Host personal\n  HostName example.invalid\n\n# BEGIN NearDesk managed hosts v1\nHost 9950\n  HostName 192.0.2.10\n# END NearDesk managed hosts v1\nHost after\n  HostName example.test\n";
        let cleaned = remove_marked_block(old);
        assert!(cleaned.contains("Host personal"));
        assert!(cleaned.contains("Host after"));
        assert!(!cleaned.contains(SSH_MARKER_BEGIN));
    }

    #[test]
    fn remote_operations_require_explicit_grants() {
        let error = remote_respond(None, "managed_bootstrap", &json!({}), Path::new("."))
            .unwrap_err();
        assert!(error.contains("not granted"));
    }
}
