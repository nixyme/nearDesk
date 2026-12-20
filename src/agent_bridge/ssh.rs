//! OpenSSH uses one contact/service host identity across both byte transports.
use super::{ssh_profiles::{self, Profiles}, ssh_trust};
use hbb_common::{
    base64::{engine::general_purpose::STANDARD, Engine},
    config::{Config, PeerConfig},
};
use serde_json::{json, Map, Value};
use std::{
    fs,
    io::{self, Read, Write},
    net::{IpAddr, Shutdown, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

pub(crate) const REPORT: &str = "neardesk_ssh_v1";
const TRUST: &str = "ssh-paired-login-v1";
const IP: &str = "ssh-advertised-tail-ip";
const KEY: &str = "ssh-advertised-host-key";
const FIRST_KEY: &str = "ssh-first-host-key";

pub(super) fn tail_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.octets()[0] == 100 && (64..128).contains(&v.octets()[1]),
        IpAddr::V6(v) => v.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

pub(super) fn public_key(line: &str) -> Option<String> {
    let mut fields = line.split_ascii_whitespace();
    if fields.next()? != "ssh-ed25519" {
        return None;
    }
    let b64 = fields.next()?;
    if b64.len() != 68 {
        return None;
    }
    let key = STANDARD.decode(b64).ok()?;
    (key.len() == 51 && key.starts_with(b"\0\0\0\x0bssh-ed25519\0\0\0\x20"))
        .then(|| format!("ssh-ed25519 {b64}"))
}

pub(crate) fn announce(additions: &mut Map<String, Value>, _interfaces: &[default_net::Interface], ssh_allowed: bool) {
    #[cfg(windows)]
    let ip = hbb_common::webrtc::tailscale_ips().ok().and_then(|ips|
        ips.into_iter().filter(|ip| tail_ip(*ip)).min_by_key(|ip| ip.is_ipv6()));
    #[cfg(not(windows))]
    let ip = _interfaces
        .iter()
        .filter(|i| {
            i.name.to_ascii_lowercase().starts_with("tailscale")
                || i.friendly_name.iter().chain(i.description.iter()).any(|s| {
                    s.eq_ignore_ascii_case("Tailscale")
                        || s.eq_ignore_ascii_case("Tailscale Tunnel")
                })
                || i.ipv6.iter().any(|v| tail_ip(IpAddr::V6(v.addr)))
        })
        .flat_map(|i| {
            i.ipv4
                .iter()
                .map(|v| IpAddr::V4(v.addr))
                .chain(i.ipv6.iter().map(|v| IpAddr::V6(v.addr)))
        })
        .find(|ip| tail_ip(*ip));
    #[cfg(windows)]
    let path = std::env::var_os("ProgramData")
        .map(|p| PathBuf::from(p).join("ssh/ssh_host_ed25519_key.pub"));
    #[cfg(not(windows))]
    let path = Some(PathBuf::from("/etc/ssh/ssh_host_ed25519_key.pub"));
    let key = path
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| public_key(&s));
    let mut report = json!({"ip":ip,"key":key});
    if cfg!(windows) {
        let raw = ssh_trust::local_profiles();
        if !ssh_allowed {
            report["profiles"] = json!({});
        } else if raw.is_empty() {
            report["profiles"] = Value::Null;
        } else {
            // A malformed saved profile must never silently select another account.
            let profiles = Profiles::parse(&raw).unwrap_or_default();
            report[ssh_trust::OFFER] = json!(profiles.windows.as_ref()
                .is_some_and(|p| ssh_trust::authority(&p.user).is_some()));
            report["profiles"] = json!(profiles);
        }
    }
    additions.insert(REPORT.into(), report);
}

pub(crate) fn remember(config: &mut PeerConfig, additions: &Value) {
    let Some(report) = additions[REPORT].as_object() else {
        config.options.remove(TRUST);
        return;
    };
    if report.get(ssh_trust::OFFER) == Some(&Value::Bool(true)) {
        config.options.insert(TRUST.into(), "Y".into());
    } else {
        config.options.remove(TRUST);
    }
    match report.get("profiles") {
        Some(Value::Null) => { config.options.insert(ssh_profiles::PEER.into(), "null".into()); }
        Some(value) => {
            let profiles = Profiles::parse(&value.to_string()).unwrap_or_default();
            config.options.insert(ssh_profiles::PEER.into(), json!(profiles).to_string());
        }
        None => { config.options.remove(ssh_profiles::PEER); }
    }
    let ip = report
        .get("ip")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<IpAddr>().ok())
        .filter(|ip| tail_ip(*ip));
    let key = report
        .get("key")
        .and_then(Value::as_str)
        .and_then(public_key);
    for (option, value) in [(IP, ip.map(|v| v.to_string())), (KEY, key.clone())] {
        if let Some(v) = value {
            config.options.insert(option.into(), v);
        } else {
            config.options.remove(option);
        }
    }
    if let Some(k) = key {
        config.options.entry(FIRST_KEY.into()).or_insert(k);
    }
}

pub(super) fn valid_id(peer: &str) -> bool {
    !peer.is_empty() && peer.len() <= 128 && peer.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn validate(peer: &str, target: &str, route: &str) -> Result<(), String> {
    if !valid_id(peer)
        || !matches!(target, "windows" | "wsl" | "wsl-sshd")
        || !matches!(route, "auto" | "neardesk" | "tailscale")
    {
        return Err("Invalid SSH contact, shell or route".into());
    }
    Ok(())
}

fn peer_ip(status: &Value, hostname: &str) -> Option<IpAddr> {
    if hostname.is_empty() || status["BackendState"] != "Running" {
        return None;
    }
    let mut peers = status["Peer"].as_object()?.values().filter(|p| {
        p["HostName"]
            .as_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(hostname))
    });
    let only = peers.next()?;
    if peers.next().is_some() {
        return None;
    }
    only["TailscaleIPs"]
        .as_array()?
        .iter()
        .filter_map(|ip| ip.as_str()?.parse().ok())
        .filter(|ip| tail_ip(*ip))
        .min_by_key(|ip| ip.is_ipv6())
}

// Older hosts can omit their virtual adapter. Tailscale supplies a candidate address;
// OpenSSH still verifies the key enrolled for this contact/service before authenticating.
fn lookup_peer_ip(hostname: &str) -> Option<IpAddr> {
    use std::{
        process::{Command, Stdio},
        sync::mpsc,
        time::Instant,
    };
    if hostname.is_empty() {
        return None;
    }
    #[cfg(windows)]
    let program = PathBuf::from(std::env::var_os("ProgramFiles")?).join("Tailscale/tailscale.exe");
    #[cfg(not(windows))]
    let program = [
        "/usr/bin/tailscale",
        "/usr/local/bin/tailscale",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.is_file())?;
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(winapi::um::winbase::CREATE_NO_WINDOW);
    }
    let mut child = command
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let output = child.stdout.take()?;
    let (tx, rx) = mpsc::sync_channel(1);
    let deadline = Instant::now() + Duration::from_secs(3);
    const LIMIT: u64 = 4 << 20;
    let reader = std::thread::Builder::new()
        .name("tailscale-status".into())
        .spawn(move || {
            let mut buf = Vec::new();
            let read = output.take(LIMIT + 1).read_to_end(&mut buf);
            let _ = tx.send(read.ok().filter(|n| *n <= LIMIT as usize).map(|_| buf));
        });
    let bytes = if reader.is_ok() {
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .ok()
            .flatten()
    } else {
        None
    };
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if bytes.is_some() && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    if !success {
        return None;
    }
    peer_ip(&serde_json::from_slice(&bytes?).ok()?, hostname)
}

struct Service {
    alias: String,
    ip: Option<IpAddr>,
    port: u16,
    user: String,
    key: Option<String>,
    distribution: String,
}
impl Service {
    fn from_config(peer: &str, target: &str, route: &str, config: PeerConfig) -> Result<Self, String> {
        if config.password.is_empty() && ssh_trust::saved_pin(&config).is_none() {
            return Err("请先在主页验证这台电脑。".into());
        }
        let linux = target == "wsl-sshd";
        if !linux && !config.info.platform.eq_ignore_ascii_case("windows") {
            return Err("请先连接并验证 Windows 联系人，或选择 WSL 的 SSH 服务。".into());
        }
        let kind = if linux { "linux" } else { "windows" };
        let opt = |name: &str| config.options.get(name).map(String::as_str).unwrap_or("");
        let saved = opt(&format!("ssh-{kind}-port"));
        let published = config.options.get(ssh_profiles::PEER).filter(|s| s.as_str() != "null")
            .map(|s| Profiles::parse(s)).transpose()?;
        let endpoint = published.as_ref().map(|p| p.endpoint(target)).transpose()?;
        let port = if let Some((_, port, _)) = endpoint {
            port
        } else if saved.is_empty() {
            if linux {
                2222
            } else {
                22
            }
        } else {
            saved
                .parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or("SSH 端口无效")?
        };
        let mut user = endpoint.map(|e| e.0.to_owned()).unwrap_or_else(|| opt(&format!("ssh-{kind}-user")).to_owned());
        if user.is_empty() && (!linux || config.info.platform.eq_ignore_ascii_case("linux")) {
            user = config.info.username.clone();
        }
        if user.is_empty()
            || user.starts_with('-')
            || user.len() > 256
            || user.chars().any(char::is_control)
        {
            return Err("请在 SSH 连接选项中填写此服务的登录用户名。".into());
        }
        let custom_ip = opt(&format!("ssh-{kind}-tail-ip"));
        let ip = if custom_ip.is_empty() {
            opt(IP)
        } else {
            custom_ip
        };
        let ip = if ip.is_empty() {
            if route == "neardesk" {
                None
            } else {
                lookup_peer_ip(&config.info.hostname)
            }
        } else {
            Some(
                ip.parse::<IpAddr>()
                    .ok()
                    .filter(|i| tail_ip(*i))
                    .ok_or("请输入对端的 Tailscale IP")?,
            )
        };
        let key = if !linux && !opt(FIRST_KEY).is_empty() {
            if opt(KEY) != opt(FIRST_KEY) {
                return Err("对端 SSH 主机密钥已变化或撤下，请在对端核对指纹后重新确认。".into());
            }
            Some(public_key(opt(KEY)).ok_or("无效的 SSH 主机密钥")?)
        } else {
            None
        };
        Ok(Self {
            alias: format!("nd-{}-{kind}-{port}", hex::encode(peer)),
            ip,
            port,
            user,
            key,
            distribution: endpoint.map(|e| e.2.to_owned()).unwrap_or_default(),
        })
    }
}

// The bind address and port can change. The same peer/service alias must match over both routes.
fn hosts_file(service: &Service, enroll: bool) -> Result<PathBuf, String> {
    let dir = Config::path("ssh-hosts");
    let path = dir.join(&service.alias);
    if let Some(key) = &service.key {
        let path = path.with_extension(hex::encode(<sha2::Sha256 as sha2::Digest>::digest(
            key.as_bytes(),
        )));
        let line = format!("{} {key}\n", service.alias);
        match fs::read(&path) {
            Ok(contents) if contents == line.as_bytes() => return Ok(path),
            Ok(_) => return Err("已保存的 SSH 主机密钥与配对记录不符。".into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.to_string()),
        }
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let mut tmp = tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?;
        tmp.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
        match tmp.persist_noclobber(&path) {
            Ok(_) => (),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.error.to_string()),
        }
        if fs::read(&path).map_err(|e| e.to_string())? != line.as_bytes() {
            return Err("已保存的 SSH 主机密钥与配对记录不符。".into());
        }
        return Ok(path);
    }
    if enroll {
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    }
    Ok(path)
}

fn option_path(path: &Path) -> Result<String, String> {
    let s = path.to_str().ok_or("SSH 程序路径无效")?.replace('\\', "/");
    if s.chars()
        .any(|c| c.is_control() || "\"%`$!&|<>^;".contains(c))
    {
        return Err("SSH 程序路径含有不支持的字符".into());
    }
    Ok(format!("\"{s}\""))
}

pub(crate) fn plan(peer: &str, target: &str, route: &str, batch: bool) -> Result<Value, String> {
    validate(peer, target, route)?;
    let config = ssh_trust::paired_config(peer)?;
    let paired = target != "wsl-sshd" && config.options.get(TRUST).is_some_and(|v| v == "Y");
    let service = Service::from_config(peer, target, route, config)?;
    let file = hosts_file(&service, !batch && route != "tailscale")?;
    let enrolled = fs::read_to_string(&file).is_ok_and(|s| {
        s.lines()
            .any(|line| line.split_ascii_whitespace().next() == Some(service.alias.as_str()))
    });
    if !enrolled && (batch || route == "tailscale") {
        return Err(
            "请先在 NearDesk 的 SSH 窗口通过 NearDesk 登录一次，核对并保存此服务的 SSH 指纹。"
                .into(),
        );
    }
    if route == "tailscale" && service.ip.is_none() {
        return Err(
            "尚无这台电脑的 Tailscale 地址。请先配对，或在 SSH 连接选项中填写对端地址。".into(),
        );
    }
    let route = if enrolled { route } else { "neardesk" };
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut args = vec!["-F".to_owned(), "none".into()];
    if paired {
        let (identity, pubkey) = ssh_trust::client_key(&Config::path("ssh-client"))?;
        let (current, cert) = fetch_certificate(peer, pubkey, route)?;
        if current.alias != service.alias || current.user != service.user || service.key.is_none()
            || current.key != service.key { return Err("SSH 配置已变化，请刷新联系人后重试".into()); }
        let cert_file = Config::path("ssh-client").join(format!("{}-cert.pub", service.alias));
        let _lease = neardesk_update::Lease::acquire(&cert_file.with_extension("lock")).map_err(|e| e.to_string())?;
        neardesk_update::atomic_write(&cert_file, cert.as_bytes()).map_err(|e| e.to_string())?;
        args.extend(["-i".into(), identity.to_string_lossy().into_owned(), "-o".into(),
            format!("CertificateFile={}", option_path(&cert_file)?), "-o".into(),
            "IdentitiesOnly=yes".into(), "-o".into(), "PreferredAuthentications=publickey".into()]);
    }
    for option in [
        format!("HostKeyAlias={}", service.alias),
        format!("UserKnownHostsFile={}", option_path(&file)?),
        "GlobalKnownHostsFile=none".into(),
        "HashKnownHosts=no".into(),
        "UpdateHostKeys=no".into(),
        format!(
            "StrictHostKeyChecking={}",
            if enrolled { "yes" } else { "ask" }
        ),
        format!("BatchMode={}", if batch { "yes" } else { "no" }),
        "NumberOfPasswordPrompts=1".into(),
        format!(
            "ProxyCommand={} --agent ssh-proxy {peer} {target} {route}",
            option_path(&exe)?
        ),
    ] {
        args.extend(["-o".into(), option]);
    }
    if route == "tailscale" && !batch {
        args.extend([
            "-o".into(),
            "PermitLocalCommand=yes".into(),
            "-o".into(),
            "LocalCommand=echo SSH authenticated via Tailscale".into(),
        ]);
    }
    args.push(if batch { "-T" } else { "-tt" }.into());
    args.extend([
        "-l".into(),
        service.user.clone(),
        "--".into(),
        service.alias.clone(),
    ]);
    let command_prefix = if target == "wsl" {
        let mut args = vec!["wsl.exe"];
        if !service.distribution.is_empty() {
            args.extend(["--distribution", service.distribution.as_str()]);
        }
        if batch { args.push("--exec"); } else { args.extend(["--cd", "~"]); }
        args
    } else if target == "wsl-sshd" {
        let guard = r#"sh -c 'grep -qi microsoft /proc/sys/kernel/osrelease || { echo "Expected a WSL SSH service" >&2; exit 1; }; exec "$@"' neardesk"#;
        if batch {
            vec![guard]
        } else {
            vec![
                r#"sh -c 'grep -qi microsoft /proc/sys/kernel/osrelease || { echo "Expected a WSL SSH service" >&2; exit 1; }; exec "${SHELL:-/bin/sh}" -l'"#,
            ]
        }
    } else {
        vec![]
    };
    #[cfg(windows)]
    let program = PathBuf::from(std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?)
        .join("System32/OpenSSH/ssh.exe");
    #[cfg(not(windows))]
    let program = PathBuf::from("/usr/bin/ssh");
    if !program.is_file() {
        return Err("本机缺少 OpenSSH 客户端。".into());
    }
    Ok(
        json!({"program":program,"args":args,"command_prefix":command_prefix,"target":target,
        "client_os":std::env::consts::OS,
        "wsl_interop":if cfg!(windows) { Some("In WSL use wslpath -u on program, then invoke that Windows executable with args unchanged.") } else {None},
        "route":route,"peer":peer,"port":service.port,"user":service.user,"enrolled":enrolled,
        "tailscale_ip":service.ip,"state":"prepared"}),
    )
}

// The managed Host stanza prepares the certificate for the local OpenSSH process
// at connection time. Discovery can run inside a Windows MCP process serving WSL.
#[cfg(windows)]
pub(crate) fn managed_command(peer: &str, target: &str, batch: bool) -> Result<Value, String> {
    validate(peer, target, "auto")?;
    let config = ssh_trust::paired_config(peer)?;
    let pin = ssh_trust::saved_pin(&config);
    if (pin.is_none() && config.password.is_empty()) || !config.info.platform.eq_ignore_ascii_case("windows") {
        return Err("请先在 NearDesk 中验证 Windows 联系人。".into());
    }
    let mut prefix = Vec::new();
    if target == "wsl" {
        prefix.push("wsl.exe".to_owned());
        if let Some(profiles) = config.options.get(ssh_profiles::PEER) {
            let profiles = Profiles::parse(profiles)?;
            profiles.endpoint("windows")?;
            if profiles.wsl.is_some() {
                let (_, _, distro) = profiles.endpoint("wsl")?;
                if !distro.is_empty() { prefix.extend(["--distribution".into(), distro.into()]); }
            }
        }
        prefix.extend(if batch { vec!["--exec".into()] } else { vec!["--cd".into(), "~".into()] });
    }
    let alias = format!("nd-{peer}");
    let args = vec!["-o", "BatchMode=yes", "-o", "HostName=unconfigured.invalid",
        if batch { "-T" } else { "-tt" }, "--", alias.as_str()];
    let program = PathBuf::from(std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?).join("System32/OpenSSH/ssh.exe");
    Ok(json!({"program":program,"args":args,"command_prefix":prefix,"peer":peer,"target":target,
        "route":"auto","destination":alias,"authentication":"paired_certificate","state":"configured",
        "local_clients":["windows","wsl"],"remote_shell":target}))
}

pub(crate) fn run_batch(peer: &str, target: &str, route: &str, remote: &[String]) -> Result<(), String> {
    let plan = plan(peer, target, route, true)?;
    let mut cmd = std::process::Command::new(plan["program"].as_str().ok_or("Missing SSH program")?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // The GUI-subsystem runner may have redirected streams but no console to inherit.
        cmd.creation_flags(winapi::um::winbase::CREATE_NO_WINDOW);
    }
    for key in ["args", "command_prefix"] {
        for arg in plan[key].as_array().ok_or("Missing SSH arguments")? {
            cmd.arg(arg.as_str().ok_or("Invalid SSH argument")?);
        }
    }
    let status = cmd.args(remote).status().map_err(|e| e.to_string())?;
    std::process::exit(status.code().unwrap_or(1))
}

pub(crate) fn agent_command(peer: &str, target: &str, route: &str, client: Option<&str>) -> Result<Value, String> {
    validate(peer, target, route)?;
    if client.is_some_and(|v| !matches!(v, "windows" | "wsl")) { return Err("Invalid local SSH client".into()); }
    #[cfg(windows)]
    if route == "auto" && target != "wsl-sshd" {
        let config = ssh_trust::paired_config(peer)?;
        if config.options.get(TRUST).is_some_and(|s| s == "Y")
            || (ssh_trust::saved_pin(&config).is_some() && !config.options.contains_key(ssh_profiles::PEER)) {
            if target == "wsl" && config.options.get(ssh_profiles::PEER).and_then(|v| Profiles::parse(v).ok())
                .is_some_and(|p| matches!(p.wsl, Some(ssh_profiles::Wsl::Direct { .. }))) {
                return agent_command(peer, "wsl-sshd", route, client);
            }
            let mut result = managed_command(peer, target, true)?;
            // Use the caller's OpenSSH, also when a WSL MCP client launches the Windows server.
            result["program"] = json!(if client == Some("wsl") { "/usr/bin/ssh" } else { "ssh" });
            result["client_os"] = json!(client.unwrap_or("windows"));
            return Ok(result);
        }
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let program = exe.to_str().ok_or("Invalid NearDesk executable path")?;
    let client = client.unwrap_or(std::env::consts::OS);
    let (program, mut args) = if cfg!(windows) && client == "wsl" {
        ("/bin/sh", vec!["-c", r#"exe=$(wslpath -u "$1") || exit 1; shift; exec "$exe" "$@""#, "neardesk", program])
    } else if client == std::env::consts::OS {
        (program, vec![])
    } else { return Err("This MCP server cannot prepare the requested local SSH client".into()); };
    args.extend(["--agent", "ssh-run", peer, target, route]);
    Ok(json!({"program":program,"args":args,"command_prefix":[],"peer":peer,"remote_shell":target,
        "target":target,"client_os":client,"route":route,"state":"configure_at_connect","authentication":"service_profile"}))
}

fn fetch_certificate(peer: &str, public: String, route: &str) -> Result<(Service, String), String> {
    let mut config = ssh_trust::paired_config(peer)?;
    let pin = ssh_trust::saved_pin(&config).or_else(|| {
        if config.password.is_empty() { return None; }
        hex::decode(config.options.get(crate::contact_access::IDENTITY)?).ok().filter(|key| key.len() == 32)
    }).ok_or("请先在 NearDesk 中核对对端设备身份")?;
    let unavailable = Arc::new(AtomicBool::new(false));
    let direct = || crate::port_forward::agent_native::ssh_peer_info_with_key(peer,
        unavailable.clone(), public.clone(), Some(pin.clone()));
    #[cfg(windows)]
    let attempt = if route == "tailscale" { Err("指定 Tailscale 路径".into()) } else { direct() };
    #[cfg(not(windows))]
    let attempt = direct();
    let info = match attempt {
        Ok(info) => info,
        #[cfg(windows)]
        Err(direct) if (route == "tailscale" || route == "auto" && unavailable.load(Ordering::Acquire)) && !Config::is_proxy() => {
            let Some(ip) = config.options.get(IP).and_then(|s| s.parse().ok()).filter(|ip| tail_ip(*ip)) else { return Err(direct); };
            let info = crate::port_forward::agent_native::tail_certificate(peer, ip, &pin, public)
                .map_err(|e| format!("{direct}；Tailscale 证书连接：{e}"))?;
            eprintln!("Tailscale → {ip} · SSH certificate");
            info
        }
        Err(error) => return Err(error),
    };
    let additions: Value = serde_json::from_str(&info.platform_additions).map_err(|e| e.to_string())?;
    let report = &additions[REPORT];
    if let Some(error) = report["certificate_error"].as_str() { return Err(error.to_owned()); }
    let cert = ssh_trust::certificate(report[ssh_trust::CERT].as_str().ok_or("对端未启用配对设备 SSH 免密登录")?)?;
    remember(&mut config, &additions);
    #[cfg(windows)]
    ssh_trust::remember_pair(&mut config, Some(&pin), None);
    config.info.platform = info.platform;
    config.info.username = info.username;
    config.info.hostname = info.hostname;
    config.store(peer);
    #[cfg(windows)]
    ssh_trust::remember_trust(peer, &pin, &config.info.platform, false, None)?;
    let service = Service::from_config(peer, "windows", "neardesk", config)?;
    if service.key.is_none() { return Err("对端未提供已验证的 SSH 主机密钥".into()); }
    Ok((service, cert))
}

pub(super) fn external_certificate(peer: &str) -> Result<(), String> {
    validate(peer, "windows", "auto")?;
    let mut input = String::new();
    io::stdin().take(1025).read_to_string(&mut input).map_err(|e| e.to_string())?;
    let key = public_key(&input).filter(|_| input.len() <= 1024 && input.trim().lines().count() == 1)
        .ok_or("Expected an OpenSSH Ed25519 public key on stdin")?;
    let (service, certificate) = fetch_certificate(peer, key, "auto")?;
    println!("{}", json!({"certificate":certificate, "host_key":service.key, "alias":service.alias,
        "user":service.user, "port":service.port, "tailscale_ip":service.ip}));
    Ok(())
}

#[cfg(windows)]
fn windows_ssh_dir() -> Result<PathBuf, String> {
    let home = PathBuf::from(std::env::var_os("USERPROFILE").ok_or("Missing Windows user profile")?);
    let dir = neardesk_update::checked_path(&home, ".ssh/neardesk").map_err(|e| e.to_string())?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

// Inspect destination declarations without running user-supplied Match exec commands.
// When a configuration cannot be interpreted, leave its short names to OpenSSH.
#[cfg(windows)]
fn personal_hosts(base: &Path, path: &Path, depth: usize) -> Option<Vec<glob::Pattern>> {
    if depth > 16 { return None; }
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let mut patterns = Vec::new();
    for line in raw.lines() {
        let line = line.trim_start().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') { continue; }
        let (key, rest) = line.split_once(|c: char| c.is_ascii_whitespace() || c == '=')?;
        let args = rest.trim_start().trim_start_matches('=').trim_start();
        if key.eq_ignore_ascii_case("Host") {
            for token in shlex::split(args)? {
                if token != "*" && !token.starts_with('!') {
                    patterns.push(glob::Pattern::new(&token.to_ascii_lowercase()).ok()?);
                }
            }
        } else if key.eq_ignore_ascii_case("Include") {
            for item in shlex::split(&args.replace('\\', "/"))? {
                if item == "~/.ssh/neardesk/contacts.conf" { continue; }
                let pattern = if let Some(rel) = item.strip_prefix("~/") {
                    base.parent()?.join(rel)
                } else { base.join(item) };
                for entry in glob::glob(pattern.to_str()?).ok()? {
                    patterns.extend(personal_hosts(base, &entry.ok()?, depth + 1)?);
                }
            }
        } else if key.eq_ignore_ascii_case("Match") {
            let fields = shlex::split(args)?;
            for pair in fields.windows(2) {
                if matches!(pair[0].to_ascii_lowercase().as_str(), "host" | "originalhost") {
                    for pattern in pair[1].split(',').filter(|s| !s.starts_with('!')) {
                        patterns.push(glob::Pattern::new(&pattern.to_ascii_lowercase()).ok()?);
                    }
                }
            }
        }
    }
    Some(patterns)
}

#[cfg(windows)]
pub(super) fn short_available(name: &str) -> bool {
    if ssh_trust::short_name(name).as_deref() != Some(name) { return false; }
    let Some(home) = std::env::var_os("USERPROFILE") else { return false };
    let base = PathBuf::from(home).join(".ssh");
    personal_hosts(&base, &base.join("config"), 0).is_some_and(|patterns|
        !patterns.iter().any(|pattern| pattern.matches(name)))
}

#[cfg(windows)]
fn match_command(program: &str, literals: &[&str]) -> String {
    // The caller only supplies validated device IDs and short names.
    let list = literals.iter().map(|literal| format!("'{literal}'")).collect::<Vec<_>>().join(",");
    let command = format!("$p = Start-Process -FilePath {program} -ArgumentList '--agent',{list} -NoNewWindow -Wait -PassThru -ErrorAction Stop\nexit $p.ExitCode");
    let encoded = STANDARD.encode(command.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>());
    format!("powershell.exe -NoProfile -NonInteractive -EncodedCommand {encoded}")
}

#[cfg(windows)]
pub(super) fn setup_windows_aliases(exe: &Path, peers: &std::collections::BTreeMap<String, ssh_trust::SshContact>) -> Result<(), String> {
    let dir = windows_ssh_dir()?;
    crate::platform::windows::set_path_permission_for_ssh_dir(&dir).map_err(|e| e.to_string())?;
    let _lease = neardesk_update::Lease::acquire(&dir.join("setup.lock")).map_err(|e| e.to_string())?;
    let base = dir.parent().ok_or("Missing SSH directory")?;
    let path = neardesk_update::checked_path(base, "config").map_err(|e| e.to_string())?;
    let mut existing = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error.to_string()),
    };
    const INCLUDE: &[u8] = b"Include ~/.ssh/neardesk/contacts.conf\n";
    let program = option_path(exe)?;
    let mut rules = String::new();
    // OpenSSH executes Match exec commands found in an included file even when the
    // enclosing Match failed, so the host gate must sit in the same Match as the
    // exec. Split across a route file, every SSH connection would start NearDesk.
    for (peer, contact) in peers {
        if !valid_id(peer) { return Err("Invalid SSH contact".into()); }
        let include = format!("  Include ~/.ssh/neardesk/{peer}.conf\n");
        let prepare = match_command(&program, &["ssh-prepare", peer.as_str()]);
        rules.push_str(&format!("Match originalhost nd-{peer} exec \"{prepare}\"\n{include}"));
        if contact.windows {
            for name in &contact.names {
                let prepare = match_command(&program, &["ssh-prepare", peer.as_str(), name.as_str()]);
                rules.push_str(&format!("Match originalhost {name} exec \"{prepare}\"\n{include}"));
            }
        }
    }
    rules.push_str("Host *\n");
    neardesk_update::atomic_write(&dir.join("contacts.conf"), rules.as_bytes()).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
        if entry.path().extension().and_then(|ext| ext.to_str()) == Some("route") {
            let _ = fs::remove_file(entry.path());
        }
    }
    if !existing.starts_with(INCLUDE) {
        let mut updated = INCLUDE.to_vec();
        updated.append(&mut existing);
        neardesk_update::atomic_write(&path, &updated).map_err(|e| e.to_string())?;
    }
    crate::platform::windows::set_path_permission_for_ssh_file(&path).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(windows)]
pub(super) fn prepare_windows(peer: &str, shortcut: Option<&str>) -> Result<(), String> {
    validate(peer, "windows", "auto")?;
    if shortcut.is_some_and(|name| !short_available(name)) { std::process::exit(1); }
    match write_windows_route(peer) {
        Ok(()) => Ok(()),
        Err(error) => {
            // The route Match has to succeed even when the peer cannot be reached,
            // so OpenSSH fails here instead of falling through to another host.
            eprintln!("NearDesk Agent: {error}");
            let dir = windows_ssh_dir()?;
            neardesk_update::atomic_write(&dir.join(format!("{peer}.conf")),
                b"ProxyCommand cmd.exe /d /c exit 1\nBatchMode yes\n").map_err(|e| e.to_string())
        }
    }
}

#[cfg(windows)]
fn write_windows_route(peer: &str) -> Result<(), String> {
    let dir = windows_ssh_dir()?;
    let _lease = neardesk_update::Lease::acquire(&dir.join(format!("{peer}.lock"))).map_err(|e| e.to_string())?;
    let (identity, public) = ssh_trust::client_key(&Config::path("ssh-client"))?;
    let (service, certificate) = fetch_certificate(peer, public, "auto")?;
    let hosts = hosts_file(&service, true)?;
    let cert = dir.join(format!("{peer}-cert.pub"));
    neardesk_update::atomic_write(&cert, certificate.as_bytes()).map_err(|e| e.to_string())?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let config = format!("User \"{}\"\nPort {}\nHostname 127.0.0.1\nHostKeyAlias {}\nIdentityFile {}\nCertificateFile {}\nUserKnownHostsFile {}\nGlobalKnownHostsFile none\nStrictHostKeyChecking yes\nUpdateHostKeys no\nIdentitiesOnly yes\nPreferredAuthentications publickey\nBatchMode yes\nProxyCommand {} --agent ssh-proxy {peer} windows auto\n",
        service.user, service.port, service.alias, option_path(&identity)?, option_path(&cert)?, option_path(&hosts)?, option_path(&exe)?);
    neardesk_update::atomic_write(&dir.join(format!("{peer}.conf")), config.as_bytes()).map_err(|e| e.to_string())
}

fn refresh_profiles(id: &str, route: &str) -> Result<(), String> {
    if route == "tailscale" { return Ok(()); }
    let failure = Arc::new(AtomicBool::new(false));
    let mut config = ssh_trust::paired_config(id)?;
    let pin = ssh_trust::saved_pin(&config);
    let info = match crate::port_forward::agent_native::ssh_peer_info_with_key(id, failure.clone(), String::new(), pin) {
        Ok(info) => info,
        Err(_) if failure.load(Ordering::Acquire) && route == "auto" => return Ok(()),
        Err(error) => return Err(error),
    };
    let additions = serde_json::from_str::<Value>(&info.platform_additions).unwrap_or(Value::Null);
    let before = config.options.clone();
    remember(&mut config, &additions);
    config.info.platform = info.platform;
    config.info.username = info.username;
    config.info.hostname = info.hostname;
    if !additions[REPORT].is_object() { config.options.remove(ssh_profiles::PEER); }
    if config.options != before { config.store(id); }
    Ok(())
}

fn published_query(id: &str, target: &str, route: &str) -> Result<Value, String> {
    validate(id, "windows", route)?;
    refresh_profiles(id, route)?;
    let config = PeerConfig::load(id);
    let raw = config.options.get(ssh_profiles::PEER);
    if target == "list-profiles" {
        return Ok(json!({"published":raw}));
    }
    if raw.is_some_and(|s| s == "null") {
        return Err("对方尚未提供 SSH 终端，请在对方的「设置 → 本机访问 → 远程终端」配置。".into());
    }
    let target = if target == "published-windows" { "windows" }
        else if let Some(raw) = raw { Profiles::parse(raw)?.wsl_target()? }
        else if config.options.get("ssh-wsl-service").is_some_and(|s| s == "wsl-sshd") { "wsl-sshd" }
        else { "wsl" };
    plan(id, target, route, false)
}

pub(crate) fn query(raw: &str) -> String {
    let result = serde_json::from_str::<[String; 3]>(raw)
        .map_err(|e| e.to_string())
        .and_then(|[id, target, route]| match target.as_str() {
            #[cfg(windows)]
            "paired" => managed_command(&id, "windows", false),
            #[cfg(not(windows))]
            "paired" => published_query(&id, "published-windows", &route),
            "published-windows" | "published-wsl" | "list-profiles" => published_query(&id, &target, &route),
            _ => plan(&id, &target, &route, false),
        });
    result.unwrap_or_else(|e| json!({"error":e})).to_string()
}

pub(crate) fn dial_unavailable(error: &str) -> bool {
    let e = error
        .strip_prefix("No direct connection could be established; nearDesk does not use relays: ")
        .or_else(|| error.strip_prefix(crate::connection_policy::DIRECT_UNAVAILABLE)?.strip_prefix(": "))
        .unwrap_or(error);
    let e = e
        .strip_prefix("WebRTC failed: WebRTC wait_connected timeout; fallback failed: ")
        .unwrap_or(e);
    matches!(e, "No direct transport available" | "no direct path was found within the budget" | "Remote desktop is offline" | "Failed to connect via rendezvous server" |
        "Failed to connect via rendezvous server: Please try later" | "Failed to connect via rendezvous server (second negotiation timed out)" |
        "Failed to connect via rendezvous server: Please try later (second negotiation timed out)") ||
        e.starts_with("UDP candidate search timed out:") || (e.starts_with("no nearLink path to ") && e.contains(" within ")) ||
        (e.starts_with("Failed to connect to ") && (e.ends_with("timed out") || e.ends_with("Please try later")))
}

fn choose_route<T>(
    route: &str,
    has_tail: bool,
    native: impl FnOnce(Arc<AtomicBool>) -> Result<T, String>,
    tailscale: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    if route == "tailscale" {
        return tailscale();
    }
    let unavailable = Arc::new(AtomicBool::new(false));
    match native(unavailable.clone()) {
        Err(error) if route == "auto" && unavailable.load(Ordering::Acquire) => {
            if !has_tail {
                return Err(format!("{error}；尚无此服务的 Tailscale 地址。"));
            }
            eprintln!("NearDesk: {error}");
            tailscale()
        }
        result => result,
    }
}

pub(crate) fn proxy(args: &[String]) -> Result<(), String> {
    let [peer, target, route] = args else {
        return Err("Expected SSH contact, shell and route".into());
    };
    validate(peer, target, route)?;
    let config = ssh_trust::paired_config(peer)?;
    let pin = ssh_trust::saved_pin(&config);
    let service = Service::from_config(peer, target, route, config)?;
    let tail = || {
        let ip = service.ip.ok_or("未发现对端的 Tailscale IP")?;
        let socket = TcpStream::connect_timeout(&(ip, service.port).into(), Duration::from_secs(6))
            .map_err(|e| format!("Tailscale {ip}:{}: {e}", service.port))?;
        eprintln!("Tailscale → {ip}:{} · verifying SSH", service.port);
        Ok::<_, String>(socket)
    };
    let socket = choose_route(
        route,
        service.ip.is_some(),
        |failure| {
            let socket = match &pin {
                Some(pin) => crate::port_forward::agent_native::connect_ssh_port(peer, service.port, failure, pin.clone()),
                None => crate::port_forward::agent_native::connect_port(peer, service.port, Duration::from_secs(15), Some(failure)),
            }.map_err(|error| {
                if error.contains("Failed to access remote") {
                    let host = PeerConfig::load(peer).info.hostname;
                    let name = if host.is_empty() { peer.as_str() } else { host.as_str() };
                    let environment = if target == "wsl-sshd" { "WSL" } else { "Windows" };
                    format!("{name} 的 {environment} SSH 服务未响应（端口 {}）：{error}", service.port)
                } else { error }
            })?;
            eprintln!("NearDesk → {peer} · verifying SSH");
            Ok(socket)
        },
        tail,
    )?;
    let mut send = socket.try_clone().map_err(|e| e.to_string())?;
    let mut recv = socket;
    std::thread::Builder::new()
        .name("ssh-upload".into())
        .spawn(move || {
            let _ = io::copy(&mut io::stdin().lock(), &mut send);
            let _ = send.shutdown(Shutdown::Write);
        })
        .map_err(|e| e.to_string())?;
    let mut stdout = io::stdout().lock();
    let mut buf = [0u8; 32768];
    loop {
        let len = recv.read(&mut buf).map_err(|e| e.to_string())?;
        if len == 0 {
            return Ok(());
        }
        stdout
            .write_all(&buf[..len])
            .and_then(|_| stdout.flush())
            .map_err(|e| e.to_string())?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authenticated_offers_override_legacy_settings_and_withdraw_services() {
        let mut config = PeerConfig::default();
        config.password = vec![1];
        config.info.platform = "Windows".into();
        config.options.insert("ssh-windows-user".into(), "old".into());
        config.options.insert("ssh-windows-port".into(), "2200".into());
        for port in [2227, 2240] {
            remember(&mut config, &json!({REPORT:{"profiles":{
                "windows":{"user":"devwin","port":port},
                "wsl":{"mode":"windows","distribution":"Ubuntu"}}}}));
            let endpoint = Service::from_config("pc", "wsl", "neardesk", config.clone()).unwrap();
            assert_eq!((endpoint.user.as_str(), endpoint.port, endpoint.distribution.as_str()), ("devwin", port, "Ubuntu"));
        }
        remember(&mut config, &json!({REPORT:{"profiles":{}}}));
        assert!(Service::from_config("pc", "windows", "neardesk", config.clone()).is_err());
        remember(&mut config, &json!({REPORT:{}}));
        let previous = Service::from_config("pc", "windows", "neardesk", config).unwrap();
        assert_eq!((previous.user.as_str(), previous.port), ("old", 2200));
    }

    #[test]
    fn only_a_unique_authenticated_hostname_in_the_local_tailnet_supplies_an_address() {
        let peer = json!({"HostName":"Office-PC","TailscaleIPs":["192.168.1.1","fd7a:115c:a1e0::1","100.65.4.3"]});
        let mut status = json!({"BackendState":"Running","Peer":{"id1":peer}});
        assert_eq!(peer_ip(&status, "office-pc"), "100.65.4.3".parse().ok());
        assert!(peer_ip(&status, "office").is_none());
        status["Peer"]["id2"] = peer;
        assert!(peer_ip(&status, "Office-PC").is_none());
        status["BackendState"] = json!("Stopped");
        assert!(peer_ip(&status, "Office-PC").is_none());
    }

    #[test]
    fn fallback_is_only_before_login_and_never_replays_an_established_stream() {
        let denied = |_| Err::<u8, _>("denied".into());
        let unavailable = |flag: Arc<AtomicBool>| {
            flag.store(true, Ordering::Release);
            Err::<u8, _>("timeout".into())
        };
        let unexpected = || -> Result<u8, String> { panic!("unexpected fallback") };
        assert_eq!(
            choose_route("auto", true, denied, unexpected),
            Err("denied".into())
        );
        assert_eq!(choose_route("auto", true, |_| Ok(1), unexpected), Ok(1));
        assert_eq!(choose_route("auto", true, unavailable, || Ok(2)), Ok(2));
        assert!(choose_route("auto", false, unavailable, unexpected).is_err());
        assert!(choose_route("neardesk", true, unavailable, unexpected).is_err());
        assert_eq!(
            choose_route(
                "tailscale",
                true,
                |_| panic!("unexpected primary"),
                || Ok(3)
            ),
            Ok(3)
        );
    }

    #[test]
    fn pairing_keeps_original_key_and_drops_withdrawn_endpoints() {
        let key = |value| {
            let mut bytes = b"\0\0\0\x0bssh-ed25519\0\0\0\x20".to_vec();
            bytes.extend([value; 32]);
            format!("ssh-ed25519 {}", STANDARD.encode(bytes))
        };
        let mut config = PeerConfig::default();
        remember(
            &mut config,
            &json!({REPORT:{"ip":"100.65.0.1","key":key(1)}}),
        );
        assert_eq!(config.options[FIRST_KEY], key(1));
        assert_eq!(config.options[IP], "100.65.0.1");
        remember(
            &mut config,
            &json!({REPORT:{"ip":"192.168.1.1","key":key(2)}}),
        );
        assert_eq!(config.options[KEY], key(2));
        assert_eq!(config.options[FIRST_KEY], key(1));
        assert!(!config.options.contains_key(IP));
        remember(&mut config, &json!({REPORT:{"key":null}}));
        assert!(!config.options.contains_key(KEY));
        assert!(public_key("ssh-ed25519 invalid").is_none());
    }

    #[test]
    fn only_overlay_addresses_and_prelogin_network_errors_qualify() {
        for v in ["100.64.0.0", "100.127.255.255", "fd7a:115c:a1e0::7"] {
            assert!(tail_ip(v.parse().unwrap()));
        }
        for v in ["100.63.0.1", "100.128.0.1", "127.0.0.1", "fd00::1"] {
            assert!(!tail_ip(v.parse().unwrap()));
        }
        assert!(dial_unavailable("Remote desktop is offline"));
        assert!(dial_unavailable("No direct connection could be established; nearDesk does not use relays: no direct path was found within the budget"));
        assert!(dial_unavailable("No direct connection could be established: no direct path was found within the budget"));
        for msg in [
            "key mismatch",
            "NearDesk login refused: Remote desktop is offline",
            "Permission denied",
            "Wrong Password",
        ] {
            assert!(!dial_unavailable(msg));
        }
        assert!(validate("x & whoami", "wsl", "auto").is_err());
    }
}
