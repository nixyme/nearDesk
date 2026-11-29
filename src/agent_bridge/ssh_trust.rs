//! Account-scoped, short-lived OpenSSH credentials for a mutually trusted contact.
use super::{ssh, ssh_profiles};
use hbb_common::config::{Config, PeerConfig};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet}, fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(super) const PIN: &str = "ssh-mutual-device-key-v1";
const REQUEST: &str = "ssh-trust:";

#[derive(Clone, Serialize, Deserialize)]
struct Device {
    key: String,
    platform: String,
}

fn devices() -> Result<BTreeMap<String, Device>, String> {
    let path = Config::path("ssh-trusted-devices.json");
    match fs::read(&path) {
        Ok(bytes) if bytes.len() <= 1_048_576 => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Ok(_) => Err("SSH trusted-device file is too large".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(windows)]
pub(super) fn service_trusts(id: &str, key: &[u8]) -> bool {
    service_peer_key(id).as_deref() == Some(key)
}

#[cfg(windows)]
pub(super) fn service_peer_key(id: &str) -> Option<Vec<u8>> {
    if !ssh::valid_id(id) { return None; }
    hex::decode(&devices().ok()?.get(id)?.key).ok().filter(|v| v.len() == 32)
}

fn store_device(id: &str, key: &str, platform: &str, replace: bool) -> Result<(), String> {
    if !ssh::valid_id(id) || hex::decode(key).map_or(true, |v| v.len() != 32) {
        return Err("Invalid SSH device identity".into());
    }
    static EDIT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = EDIT.lock().unwrap();
    let path = Config::path("ssh-trusted-devices.json");
    let _lease = neardesk_update::Lease::acquire(&path.with_extension("lock")).map_err(|e| e.to_string())?;
    let mut peers = devices()?;
    if peers.get(id).is_some_and(|p| p.key != key) && !replace {
        return Err("SSH contact identity changed. Verify the contact in NearDesk again.".into());
    }
    peers.insert(id.to_owned(), Device { key: key.into(), platform: platform.into() });
    neardesk_update::atomic_write(&path, &serde_json::to_vec(&peers).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())
}

pub(crate) fn service_request(name: &str) -> Option<String> {
    let raw = name.strip_prefix(REQUEST)?;
    let result = (|| -> Result<Value, String> {
        if raw.len() > 4096 { return Err("SSH device request is too large".into()); }
        let request: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        if request["op"] == "list" { return serde_json::to_value(devices()?).map_err(|e| e.to_string()); }
        if hbb_common::config::is_disable_settings() { return Err("管理员已禁用设置修改".into()); }
        let id = request["peer"].as_str().ok_or("Missing contact")?;
        if request["op"] == "revoke" {
            let path = Config::path("ssh-trusted-devices.json");
            let _lease = neardesk_update::Lease::acquire(&path.with_extension("lock")).map_err(|e| e.to_string())?;
            let mut peers = devices()?;
            if peers.remove(id).is_some() {
                neardesk_update::atomic_write(&path, &serde_json::to_vec(&peers).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            }
            return Ok(serde_json::json!({"ok":true}));
        }
        let key = request["key"].as_str().ok_or("Missing device identity")?;
        if request["op"] != "pair" { return Err("Invalid SSH device operation".into()); }
        store_device(id, key, request["platform"].as_str().unwrap_or_default(), true)?;
        Ok(serde_json::json!({"ok":true}))
    })();
    Some(result.unwrap_or_else(|error| serde_json::json!({"error":error})).to_string())
}

fn local_request(value: Value) -> Result<Value, String> {
    let raw = crate::ipc::get_config(&format!("{REQUEST}{value}"))
        .map_err(|e| e.to_string())?.ok_or("NearDesk SSH trust service is unavailable")?;
    let reply: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    if let Some(error) = reply["error"].as_str() { return Err(error.into()); }
    Ok(reply)
}

pub(super) fn paired_config(id: &str) -> Result<PeerConfig, String> {
    if disabled_peers()?.contains(id) { return Err("已取消这台电脑的 SSH 免密信任，请重新验证联系人".into()); }
    let mut config = PeerConfig::load(id);
    if config.options.contains_key(PIN) {
        if saved_pin(&config).is_none() { return Err("SSH 对端设备身份已变化，请重新验证联系人".into()); }
        return Ok(config);
    }
    let peers = match local_request(serde_json::json!({"op":"list"})) {
        Ok(peers) => peers,
        Err(_) if !config.password.is_empty() => return Ok(config),
        Err(error) => return Err(error),
    };
    if let Some(peer) = peers.get(id) {
        let device: Device = serde_json::from_value(peer.clone()).map_err(|e| e.to_string())?;
        if config.options.get(crate::contact_access::IDENTITY).is_some_and(|key| key != &device.key) {
            return Err("SSH 对端设备身份已变化，请重新验证联系人".into());
        }
        config.options.insert(PIN.into(), device.key.clone());
        config.options.insert(crate::contact_access::IDENTITY.into(), device.key);
        if config.info.platform.is_empty() { config.info.platform = device.platform; }
    }
    Ok(config)
}

pub(crate) fn saved_pin(config: &PeerConfig) -> Option<Vec<u8>> {
    let key = config.options.get(PIN)?;
    if config.options.get(crate::contact_access::IDENTITY) != Some(key) { return None; }
    hex::decode(key).ok().filter(|key| key.len() == 32)
}

#[cfg(windows)]
pub(super) fn remember_trust(id: &str, key: &[u8], platform: &str, confirmed: bool, revision: Option<&str>) -> Result<(), String> {
    let _lease = client_trust_lock()?;
    let mut disabled = disabled_peers()?;
    let config = PeerConfig::load(id);
    if saved_pin(&config).as_deref() != Some(key)
        || (confirmed && (config.password.is_empty() || config.password_revision() != revision))
        || config.options.get("remember-password").is_some_and(|v| v == "N")
        || (disabled.contains(id) && !confirmed) { return Ok(()); }
    local_request(serde_json::json!({"op":"pair", "peer":id,
        "key":hex::encode(key), "platform":platform}))?;
    if disabled.remove(id) { store_disabled(&disabled)?; }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn remember_local(id: String, key: Vec<u8>, platform: String, confirmed: bool) {
    let revision = PeerConfig::load(&id).password_revision().map(str::to_owned);
    let task = std::thread::Builder::new().name("neardesk-ssh-pair".into()).spawn(move || {
        let result = remember_trust(&id, &key, &platform, confirmed, revision.as_deref());
        if let Err(error) = result {
            hbb_common::log::warn!("NearDesk SSH pairing: {error}");
        }
    });
    if let Err(error) = task { hbb_common::log::warn!("NearDesk SSH pairing: {error}"); }
}

fn disabled_peers() -> Result<BTreeSet<String>, String> {
    match fs::read(Config::path("ssh-client/disabled-peers.json")) {
        Ok(bytes) if bytes.len() <= 1_048_576 => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Ok(_) => Err("SSH trust settings are too large".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(windows)]
fn client_trust_lock() -> Result<neardesk_update::Lease, String> {
    let dir = Config::path("ssh-client");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    neardesk_update::Lease::acquire(&dir.join("trust.lock")).map_err(|e| e.to_string())
}

#[cfg(windows)]
fn store_disabled(peers: &BTreeSet<String>) -> Result<(), String> {
    neardesk_update::atomic_write(&Config::path("ssh-client/disabled-peers.json"),
        &serde_json::to_vec(peers).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

#[cfg(windows)]
pub(crate) fn forget_local(id: &str) {
    let result = (|| -> Result<(), String> {
        if !ssh::valid_id(id) { return Ok(()); }
        let _lease = client_trust_lock()?;
        let mut disabled = disabled_peers()?;
        disabled.insert(id.to_owned());
        store_disabled(&disabled)?;
        local_request(serde_json::json!({"op":"revoke", "peer":id}))?;
        Ok(())
    })();
    if let Err(error) = result { hbb_common::log::warn!("NearDesk SSH trust revocation: {error}"); }
}

#[cfg(windows)]
pub(crate) fn trusted_login(lr: &base::message_proto::LoginRequest, identity: Option<&str>) -> bool {
    if !lr.ssh_login { return false; }
    let Some(identity) = identity else { return false };
    let Ok(peers) = devices() else { return false };
    if !peers.get(&lr.my_id).is_some_and(|peer| peer.key == identity) { return false; }
    let Some(base::message_proto::login_request::Union::PortForward(pf)) = &lr.union else { return false };
    if pf.host != "127.0.0.1" { return false; }
    if pf.multiplex && pf.port == 0 { return true; }
    ssh_profiles::Profiles::parse(&local_profiles()).ok().and_then(|p| p.windows)
        .is_some_and(|w| i32::from(w.port) == pf.port)
}

#[cfg(windows)]
pub(crate) fn accept_pair(lr: &base::message_proto::LoginRequest, identity: Option<String>) -> Result<(), String> {
    if lr.ssh_pair {
        if let Some(identity) = identity { store_device(&lr.my_id, &identity, &lr.my_platform, false)?; }
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn remember_pair(config: &mut hbb_common::config::PeerConfig, verified: Option<&[u8]>, choice: Option<bool>) -> bool {
    if choice == Some(false) {
        return config.options.remove(PIN).is_some();
    }
    if config.password.is_empty() { return false; }
    if let Some(key) = verified.filter(|s| s.len() == 32) {
        let encoded = hex::encode(key);
        if config.options.get(PIN) != Some(&encoded) && (choice == Some(true) || !config.options.contains_key(PIN)) {
            config.options.insert(PIN.into(), encoded);
            return true;
        }
    }
    false
}

#[cfg(windows)]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct SshContact {
    pub names: Vec<String>,
    pub windows: bool,
    #[serde(skip)]
    pub key: String,
}

#[cfg(windows)]
pub(super) fn short_name(raw: &str) -> Option<String> {
    let name = raw.trim().to_ascii_lowercase();
    let bytes = name.as_bytes();
    (bytes.len() <= 63 && bytes.first()?.is_ascii_alphanumeric() && bytes.last()?.is_ascii_alphanumeric()
        && bytes.iter().any(u8::is_ascii_alphabetic)
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && !name.starts_with("nd-") && !matches!(name.as_str(), "localhost" | "localhost6" | "ip6-localhost"))
        .then_some(name)
}

#[cfg(windows)]
fn unique_names(contacts: &mut BTreeMap<String, SshContact>) {
    let mut counts = BTreeMap::new();
    for contact in contacts.values_mut() {
        contact.names.sort();
        contact.names.dedup();
        for name in &contact.names { *counts.entry(name.clone()).or_insert(0usize) += 1; }
    }
    for contact in contacts.values_mut() { contact.names.retain(|name| counts[name] == 1); }
}

#[cfg(windows)]
pub(crate) fn contacts(reconcile: bool) -> Result<BTreeMap<String, SshContact>, String> {
    let disabled = disabled_peers()?;
    let mut devices: BTreeMap<String, Device> = serde_json::from_value(local_request(serde_json::json!({"op":"list"}))?)
        .map_err(|e| e.to_string())?;
    for id in &disabled {
        if devices.remove(id).is_some() && reconcile { local_request(serde_json::json!({"op":"revoke", "peer":id}))?; }
    }
    devices.retain(|id, d| ssh::valid_id(id) && hex::decode(&d.key).is_ok_and(|key| key.len() == 32));
    let mut names = BTreeMap::<String, Vec<String>>::new();
    for (id, _, profile) in PeerConfig::peers(None) {
        if disabled.contains(&id) || !ssh::valid_id(&id) { continue; }
        let key = profile.options.get(crate::contact_access::IDENTITY);
        if let Some(key) = key.filter(|k| hex::decode(k).is_ok_and(|v| v.len() == 32)) {
            if (saved_pin(&profile).is_some() || !profile.password.is_empty())
                && profile.options.get("remember-password").is_none_or(|v| v != "N") {
                devices.entry(id.clone()).or_insert_with(|| Device {
                    key: key.clone(), platform: profile.info.platform.clone(),
                });
            }
        }
        if let Some(device) = devices.get(&id) {
            if key.is_some_and(|k| !device.key.eq_ignore_ascii_case(k))
                || (profile.options.contains_key(PIN) && saved_pin(&profile).is_none()) {
                devices.remove(&id);
            } else {
                let entry = names.entry(id).or_default();
                entry.extend(profile.options.get("alias").and_then(|v| short_name(v)));
                entry.extend(short_name(&profile.info.hostname));
            }
        }
    }
    let path = Config::path("agent-controller.json");
    if path.is_file() {
        match neardesk_agent::native::Controller::from_file(&path) {
            Ok(controller) => for (alias, peer) in controller.peers {
                if devices.get(&peer.id).is_some_and(|d| d.key.eq_ignore_ascii_case(&peer.public_key)) {
                    if let Some(name) = short_name(&alias) { names.entry(peer.id).or_default().push(name); }
                }
            },
            Err(e) => hbb_common::log::debug!("NearDesk SSH aliases: {e}"),
        }
    }
    let mut contacts = devices.into_iter().map(|(id, d)| {
        let names = names.remove(&id).unwrap_or_default();
        (id, SshContact { names, windows: d.platform.eq_ignore_ascii_case("windows"), key: d.key })
    }).collect();
    unique_names(&mut contacts);
    Ok(contacts)
}

#[cfg(windows)]
pub(crate) fn setup_client() {
    use std::{os::windows::process::CommandExt, sync::Once};
    static UPDATE: Once = Once::new();
    if crate::get_app_name() != "NearDesk" || !crate::platform::is_installed() { return; }
    UPDATE.call_once(|| {
        let result = std::thread::Builder::new().name("neardesk-ssh-client".into()).spawn(|| {
            let mut previous = None;
            let mut last_error = String::new();
            loop {
                let result = (|| -> Result<(), String> {
                    let peers = contacts(true)?;
                    // WSL registration belongs to the interactive user.
                    let registry = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
                    let distro = registry.open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Lxss")
                        .and_then(|k| k.get_value::<String, _>("DefaultDistribution")).ok();
                    let signature = (peers.clone(), distro.clone());
                    if previous.as_ref() == Some(&signature) { return Ok(()); }
                    let dir = Config::path("ssh-client");
                    client_key(&dir)?;
                    let _lease = neardesk_update::Lease::acquire(&dir.join("setup.lock")).map_err(|e| e.to_string())?;
                    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                    ssh::setup_windows_aliases(&exe, &peers)?;
                    if distro.is_some() {
                        let path = dir.join("wsl.py");
                        neardesk_update::atomic_write(&path, include_bytes!("../../res/neardesk-ssh.py")).map_err(|e| e.to_string())?;
                        let wsl = PathBuf::from(std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?).join("System32/wsl.exe");
                        let out = Command::new(wsl).creation_flags(winapi::um::winbase::CREATE_NO_WINDOW)
                            .args(["--exec", "/bin/sh", "-c", r#"exec /usr/bin/python3 "$(wslpath -u "$1")" install "$(wslpath -u "$2")""#, "neardesk"])
                            .arg(path).arg(exe).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
                        if !out.status.success() { return Err(format!("WSL SSH setup failed ({})", out.status)); }
                    }
                    previous = Some(signature);
                    Ok(())
                })();
                if let Err(error) = result {
                    if error != last_error { hbb_common::log::warn!("NearDesk SSH setup: {error}"); last_error = error; }
                } else { last_error.clear(); }
                std::thread::sleep(std::time::Duration::from_secs(15));
            }
        });
        if let Err(e) = result { hbb_common::log::warn!("NearDesk SSH client: {e}"); }
    });
}

pub(super) const OFFER: &str = "paired_login";
pub(super) const CERT: &str = "user_certificate";
pub(super) const CERT_TYPE: &str = "ssh-ed25519-cert-v01@openssh.com";

pub(super) fn principal(user: &str) -> bool {
    !user.is_empty() && user.len() <= 256 && user.trim() == user && !user.starts_with('-')
        && !user.chars().any(|c| c.is_control() || ",*?!\"\\%$".contains(c))
}

fn keygen() -> Result<Command, String> {
    #[cfg(windows)]
    let path = PathBuf::from(std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?)
        .join("System32/OpenSSH/ssh-keygen.exe");
    #[cfg(not(windows))]
    let path = PathBuf::from("/usr/bin/ssh-keygen");
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(winapi::um::winbase::CREATE_NO_WINDOW);
    }
    cmd.stdin(Stdio::null());
    Ok(cmd)
}

fn run(cmd: &mut Command) -> Result<Vec<u8>, String> {
    let out = cmd.output().map_err(|e| format!("OpenSSH: {e}"))?;
    if !out.status.success() { return Err(format!("ssh-keygen failed ({})", out.status)); }
    Ok(out.stdout)
}

pub(super) fn client_key(dir: &Path) -> Result<(PathBuf, String), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join("id_ed25519");
    match fs::symlink_metadata(&path) {
        Ok(m) if !m.is_file() => return Err("Invalid SSH identity path".into()),
        Ok(_) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let tmp = tempfile::tempdir_in(dir).map_err(|e| e.to_string())?;
            let candidate = tmp.path().join("identity");
            run(keygen()?.args(["-q", "-t", "ed25519", "-N", "", "-C", "NearDesk", "-f"]).arg(&candidate))?;
            match fs::hard_link(&candidate, &path) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e.to_string()),
            }
        }
        Err(e) => return Err(e.to_string()),
    }
    let bytes = run(keygen()?.args(["-y", "-P", "", "-f"]).arg(&path))?;
    let public = ssh::public_key(&String::from_utf8_lossy(&bytes)).ok_or("Invalid local SSH public key")?;
    Ok((path, public))
}

#[cfg(windows)]
fn authority_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("ProgramData")?).join("ssh/NearDeskTrust"))
}

pub(super) fn authority(user: &str) -> Option<PathBuf> {
    if !principal(user) { return None; }
    #[cfg(windows)]
    {
        let base = authority_dir()?;
        let key = base.join("authority");
        let account = fs::read_to_string(base.join("account")).ok()?;
        if account.trim().eq_ignore_ascii_case(user) && key.is_file() { return Some(key); }
    }
    None
}

pub(super) fn issue(ca: &Path, user: &str, public: &str) -> Result<String, String> {
    let key = ssh::public_key(public).filter(|key| key == public).ok_or("Invalid SSH login key")?;
    if !principal(user) { return Err("Invalid SSH account".into()); }
    let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let request = tmp.path().join("login.pub");
    fs::write(&request, key).map_err(|e| e.to_string())?;
    run(keygen()?.args(["-q", "-s"]).arg(ca).args(["-I", "NearDesk", "-n", &user.to_ascii_lowercase(),
        "-V", "-30s:+2m", "-O", "clear", "-O", "permit-pty", "-O", "permit-port-forwarding"]).arg(request))?;
    let text = fs::read_to_string(tmp.path().join("login-cert.pub")).map_err(|e| e.to_string())?;
    certificate(&text)
}

pub(super) fn certificate(text: &str) -> Result<String, String> {
    let mut fields = text.trim_end().split_ascii_whitespace();
    let kind = fields.next().unwrap_or_default();
    let data = fields.next().unwrap_or_default();
    if kind != CERT_TYPE || !(128..=8192).contains(&data.len())
        || !data.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'=')) {
        return Err("Invalid OpenSSH user certificate".into());
    }
    Ok(format!("{kind} {data}"))
}

pub(crate) async fn answer(report: &mut Value, public: String, trusted: bool) {
    if report[OFFER] != true { return; }
    let result = if !trusted {
        Err("对端尚未将这台设备授权为可使用终端的已验证联系人".to_owned())
    } else {
        let account = ssh_profiles::Profiles::parse(&local_profiles())
            .ok().and_then(|p| p.windows).map(|p| p.user).unwrap_or_default();
        hbb_common::tokio::task::spawn_blocking(move || {
            let ca = authority(&account).ok_or("本机 SSH 免密授权已关闭")?;
            issue(&ca, &account, &public)
        }).await.unwrap_or_else(|e| Err(e.to_string()))
    };
    match result {
        Ok(cert) => report[CERT] = Value::String(cert),
        Err(e) => report["certificate_error"] = Value::String(e),
    }
}

pub(crate) fn local_profiles() -> String {
    let raw = Config::get_option(ssh_profiles::LOCAL);
    #[cfg(windows)]
    if raw.is_empty() {
        if let Some(dir) = authority_dir() {
            if let (Ok(account), Ok(port)) = (fs::read_to_string(dir.join("account")), fs::read_to_string(dir.join("port"))) {
                if let Some(port) = port.trim().parse::<u16>().ok().filter(|p| *p != 0) {
                    if principal(account.trim()) {
                        return serde_json::json!({"windows":{"user":account.trim(),"port":port}}).to_string();
                    }
                }
            }
        }
    }
    raw
}

/// What the terminal settings page reports: the state NearDesk has enforced here.
/// `password_off` is None when the host config does not decide it explicitly.
pub(crate) fn local_status() -> String {
    #[cfg(windows)]
    {
        let dir = authority_dir();
        let ca = dir.as_ref().is_some_and(|dir| dir.join("authority").is_file());
        let account = dir
            .as_ref()
            .and_then(|dir| fs::read_to_string(dir.join("account")).ok())
            .map(|text| text.trim().to_owned())
            .unwrap_or_default();
        let port = dir
            .as_ref()
            .and_then(|dir| fs::read_to_string(dir.join("port")).ok())
            .and_then(|text| text.trim().parse::<u16>().ok());
        let config = PathBuf::from(std::env::var_os("ProgramData").unwrap_or_default())
            .join("ssh/sshd_config");
        // OpenSSH honours the first occurrence, and provisioned hosts put the NearDesk
        // policy at the top, so the first keyword decides the effective login method.
        let password_off = fs::read_to_string(config).ok().and_then(|text| {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.starts_with('#') && !line.is_empty())
                .find_map(|line| {
                    let mut parts = line.split_whitespace();
                    (parts.next()?.eq_ignore_ascii_case("passwordauthentication"))
                        .then(|| parts.next().is_some_and(|value| value.eq_ignore_ascii_case("no")))
                })
        });
        return serde_json::json!({
            "ca": ca, "account": account, "port": port, "password_off": password_off,
        })
        .to_string();
    }
    #[cfg(not(windows))]
    {
        "{}".to_owned()
    }
}

#[cfg(windows)]
pub(super) fn install_windows() -> Result<(), String> {
    if crate::get_app_name() != "NearDesk" || hbb_common::config::is_outgoing_only() { return Ok(()); }
    let configured = Config::get_option(ssh_profiles::LOCAL);
    let user = if configured.is_empty() {
        authority_dir().and_then(|p| fs::read_to_string(p.join("account")).ok())
            .unwrap_or_else(crate::platform::get_active_username)
    } else {
        let Some(login) = ssh_profiles::Profiles::parse(&configured)?.windows else { return Ok(()) };
        login.user
    };
    let user = user.as_str();
    if !principal(user) { return Err("请输入本机 Windows SSH 的本地账号名".into()); }
    configure_windows_ssh("install", user)
}

#[cfg(windows)]
pub(super) fn uninstall_windows() -> Result<(), String> {
    if crate::get_app_name() != "NearDesk" {
        return Err("SSH removal requires the NearDesk installation identity".into());
    }
    configure_windows_ssh("remove", "")
}

#[cfg(windows)]
fn configure_windows_ssh(operation: &str, user: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let ps = PathBuf::from(std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let result = Command::new(ps).creation_flags(winapi::um::winbase::CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command",
        concat!(include_str!("../../res/PairedSshConfig.ps1"), "\n", include_str!("../../res/Enable-PairedSsh.ps1"))])
        .env("NEARDESK_SSH_OPERATION", operation).env("NEARDESK_SSH_ACCOUNT", user)
        .stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if !result.status.success() {
        let detail: String = String::from_utf8_lossy(&result.stderr).chars().take(2048).collect();
        return Err(format!("Windows SSH 配置失败 ({})\n{}", result.status, detail.trim()));
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn start_installation() {
    if crate::get_app_name() != "NearDesk" || !crate::platform::is_installed()
        || !crate::platform::is_root() || hbb_common::config::is_outgoing_only() { return; }
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        let task = std::thread::Builder::new().name("neardesk-ssh-install".into()).spawn(|| {
            // The terminal settings are edited in the UI process and forwarded here over
            // IPC, so watch the option instead of asking the user to restart the service.
            let mut applied: Option<String> = None;
            let mut last_error = String::new();
            loop {
                let configured = Config::get_option(ssh_profiles::LOCAL);
                if applied.as_deref() != Some(configured.as_str()) {
                    match install_windows() {
                        Ok(()) => { applied = Some(configured); last_error.clear(); }
                        Err(error) => {
                            if error != last_error { hbb_common::log::warn!("NearDesk SSH installation: {error}"); last_error = error; }
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_secs(10));
            }
        });
        if let Err(error) = task { hbb_common::log::warn!("NearDesk SSH installation: {error}"); }
    });
}


#[cfg(all(windows, test))]
mod alias_tests {
    use super::*;
    #[test]
    fn aliases_are_literal_unique_and_never_shadow_stable_ids() {
        for name in ["nd-12", "localhost", "one two", "-a", "42", "a;whoami", "pc%h"] {
            assert!(short_name(name).is_none(), "{name}");
        }
        assert_eq!(short_name(" PC9950 ").as_deref(), Some("pc9950"));
        let mut peers = BTreeMap::from([
            ("1".into(), SshContact { names: vec!["desk".into(), "pc9950".into(), "pc9950".into()], ..Default::default() }),
            ("2".into(), SshContact { names: vec!["desk".into()], ..Default::default() }),
        ]);
        unique_names(&mut peers);
        assert_eq!(peers["1"].names, ["pc9950"]);
        assert!(peers["2"].names.is_empty());
    }
}
