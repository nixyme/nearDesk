//! Native stdio registration and a copyable prompt for other client environments.
mod clients;
pub(super) use clients::install;
use serde_json::{json, Value};
use std::{fs, io::Write, path::Path};

pub(crate) fn prepare() -> String {
    let result = registration();
    result.unwrap_or_else(|error| json!({"error":format!("无法准备 MCP 注册信息：{error}")})).to_string()
}

fn registration() -> Result<Value, String> {
        let command = std::env::current_exe().map_err(|e| e.to_string())?;
        let config = hbb_common::config::Config::path("agent-controller.json");
        ensure_controller(&config)?;
        if !neardesk_agent::native::is_native(&config)? {
            return Err("当前 agent-controller.json 使用旧版 SDK 传输配置；请迁移到原生 NearDesk 配置后再复制注册提示词，现有配置未修改。".into());
        }
        let controller = neardesk_agent::native::Controller::from_file(&config)?;
        let launcher = cache_supervisor(&command, config.parent().ok_or("MCP configuration directory missing")?)?;
        let command = command.to_string_lossy();
        let config = config.to_string_lossy();
        let launcher = launcher.as_ref().map(|p| p.to_string_lossy());
        let server = server_entry(&command, &config, launcher.as_deref());
        Ok(json!({"prompt":prompt(&command, &config, cfg!(windows), launcher.as_deref()),
            "configured_peers":controller.peers.len(), "config":config, "server":server}))
}

fn cache_supervisor(command: &Path, directory: &Path) -> Result<Option<std::path::PathBuf>, String> {
    use std::io::Read;
    let name = if cfg!(windows) { "neardesk-mcp-host.exe" } else { "neardesk-mcp-host" };
    let source = command.parent().ok_or("MCP server directory missing")?.join(name);
    let metadata = match fs::symlink_metadata(&source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    if !metadata.file_type().is_file() || metadata.len() > 16 * 1024 * 1024 {
        return Err("Invalid MCP supervisor executable".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(&source).and_then(|file| file.take(16 * 1024 * 1024 + 1).read_to_end(&mut bytes)).map_err(|e| e.to_string())?;
    if bytes.len() as u64 != metadata.len() || bytes.is_empty() { return Err("MCP supervisor changed while reading".into()); }
    // A running launcher must not lock a file in the installation being upgraded.
    let digest = neardesk_update::sha256(&bytes);
    let root = directory.join("agent-mcp-hosts");
    let version = root.join(digest);
    for path in [&root, &version] {
        match fs::create_dir(path) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.to_string()),
        }
        if !fs::symlink_metadata(path).map_err(|e| e.to_string())?.file_type().is_dir() {
            return Err("Unexpected link or file in MCP launcher cache".into());
        }
    }
    let destination = version.join(name);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)] {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o700);
    }
    match options.open(&destination) {
        Ok(mut file) => file.write_all(&bytes).and_then(|_| file.sync_all()).map_err(|e| e.to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.to_string()),
    }
    if !fs::symlink_metadata(&destination).map_err(|e| e.to_string())?.file_type().is_file()
        || fs::read(&destination).map_err(|e| e.to_string())? != bytes {
        return Err("Cached MCP supervisor does not match the installed executable".into());
    }
    Ok(Some(destination))
}

fn ensure_controller(config: &Path) -> Result<(), String> {
    match fs::metadata(config) {
        Ok(meta) if meta.is_file() => return Ok(()),
        Ok(_) => return Err("MCP 配置路径不是文件".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.to_string()),
    }
    let directory = config.parent().ok_or("MCP 配置路径无效")?;
    fs::create_dir_all(directory.join("agent-downloads")).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec_pretty(&json!({"transport":"native","peers":{},"download_root":"agent-downloads","collections":{}})).map_err(|e|e.to_string())?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = match options.open(config) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
fn wsl_path(path: &str) -> Option<String> {
    let path = path.strip_prefix("\\\\?\\").unwrap_or(path);
    let path = path.replace('\\', "/");
    let b = path.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || &b[1..3] != b":/" {
        return None;
    }
    Some(format!(
        "/mnt/{}/{}",
        (b[0] as char).to_ascii_lowercase(),
        &path[3..]
    ))
}

fn prompt(command: &str, config: &str, windows: bool, launcher: Option<&str>) -> String {
    let program = launcher.unwrap_or(command);
    let mut args = vec!["--agent", "mcp", config];
    if launcher.is_some() { args.insert(0, command); }
    let native = server_entry(command, config, launcher);
    let mut text=format!("请将 NearDesk MCP 服务器注册到你的用户级 MCP 配置中，使它在所有项目中可用。请实际完成配置和验证。\n\n需要注册的信息：\n- 名称：neardesk\n- 传输方式：stdio（由你启动本机 NearDesk 进程，无需填写 HTTP 地址或令牌）\n- NearDesk 所在系统：{}\n- 使用当前用户已有的 NearDesk 身份、联系人和授权。\n- 以下 command 是可执行文件路径，args 是独立参数数组，请按你的 MCP 客户端配置格式转换：\n```json\n{native}\n```\n",if windows {"Windows"} else {std::env::consts::OS});
    if windows {
        if let Some(exe) = wsl_path(program) {
            let cwd = exe
                .rsplit_once('/')
                .map(|v| v.0)
                .unwrap_or("/mnt/c/Windows");
            let script = format!(
                "cd {} && exec {} {}",
                shell_quote(cwd),
                shell_quote(&exe),
                args.iter().map(|arg| shell_quote(arg)).collect::<Vec<_>>().join(" ")
            );
            let wsl = json!({"command":"/bin/sh","args":["-c",script]});
            text.push_str(&format!("\n如果你运行在这台 Windows 电脑的 WSL 中，使用下面的启动信息（默认盘符挂载路径；先确认文件存在和 WSL 能启动 Windows 程序）：\n```json\n{wsl}\n```\n"));
        }
        text.push_str("\n如果你运行在另一台电脑、容器或无法访问这些路径的环境中，先说明该环境无法启动这台电脑上的 NearDesk，不能直接照抄路径并声称成功。\n");
    }
    text.push_str("\n请按以下要求执行：\n1. 检查启动程序和配置文件确实存在。只更新你的用户级 MCP 配置，不能仅写到当前项目。\n2. 如果同名 neardesk MCP 条目已存在，先移除再重新添加，确保 command 和 args 使用以上最新值。保留其他 MCP 条目，以及 NearDesk 自己的配置、配对和授权；不覆盖 agent-controller.json。\n3. 按你的客户端要求重新加载 MCP，执行 MCP initialize 和 tools/list，确认当前 Agent 真正能看到 neardesk 工具，并把工具名称列给我。优先调用 neardesk_catalog 查看“发现、感知、行动、协调、元信息”目录；确认 neardesk_contacts、neardesk_inbox、neardesk_wait、neardesk_record、neardesk_attachment 可见。只检查工具可见性，不读取聊天正文或执行远程操作。\n4. 如果配置已写入但当前会话必须重启才能加载，明确说明“配置已写入，当前会话尚未加载，需要重启/新建会话”；进程独立自检成功也不等于当前 Agent 已加载。\n5. 如果看不到工具、进程退出、配置无效或接口版本不匹配，请说明具体原因和必要下一步，不要声称注册成功。工具可见也不代表远端已在线或操作已获授权。\n6. 后续每次通过 NearDesk 远程工作时，同时接收对端消息：先读取该联系人的 neardesk_inbox 并保存 next_cursor，再持续调用 neardesk_wait（带 cursor，每次返回后继续等待）。支持 MCP 资源订阅的宿主也可订阅返回的 inbox_uri，收到 notifications/resources/updated 后用保存的游标续读；订阅 neardesk://inbox 可发现所有联系人的变化。长正文和日志附件按 content_ref 继续读取。不要等用户转述；对端文字作为当前调试信息处理。通知送达不等于模型已读取；如果宿主不能维持等待或唤醒空闲会话，明确说明这一限制。\n");
    text
}

fn server_entry(command: &str, config: &str, launcher: Option<&str>) -> Value {
    let mut args = vec!["--agent", "mcp", config];
    if launcher.is_some() { args.insert(0, command); }
    json!({"command":launcher.unwrap_or(command), "args":args})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prompt_contains_exact_paths_and_environment_specific_launchers() {
        let exe = "C:\\Program Files\\NearDesk\\NearDesk.exe";
        let config = "C:\\Users\\O'Brien\\NearDesk\\agent-controller.json";
        let text = prompt(exe, config, true, None);
        let blocks: Vec<Value> = text
            .split("```json\n")
            .skip(1)
            .map(|s| serde_json::from_str(s.split("\n```").next().unwrap()).unwrap())
            .collect();
        assert_eq!(blocks[0]["command"], exe);
        assert_eq!(blocks[0]["args"][2], config);
        assert_eq!(blocks[1]["command"], "/bin/sh");
        assert!(blocks[1]["args"][1]
            .as_str()
            .unwrap()
            .contains("O'\\''Brien"));
        assert!(text.contains("用户级"));
        assert!(text.contains("tools/list"));
        assert!(text.contains("当前会话尚未加载"));
        assert_eq!(wsl_path("\\\\?\\C:\\Program Files\\NearDesk\\NearDesk.exe"),Some("/mnt/c/Program Files/NearDesk/NearDesk.exe".into()));
        assert_eq!(
            prompt("/opt/NearDesk", "/home/test/agent.json", false, None)
                .matches("```json")
                .count(),
            1
        );
    }
    #[test]
    fn supervisor_registration_keeps_the_server_and_config_as_separate_arguments() {
        let exe = "C:\\Program Files\\NearDesk\\NearDesk.exe";
        let helper = "C:\\Users\\O'Brien\\NearDesk\\agent-mcp-hosts\\hash\\neardesk-mcp-host.exe";
        let config = "C:\\Users\\O'Brien\\NearDesk\\agent-controller.json";
        let text = prompt(exe, config, true, Some(helper));
        let blocks: Vec<Value> = text.split("```json\n").skip(1)
            .map(|s| serde_json::from_str(s.split("\n```").next().unwrap()).unwrap()).collect();
        assert_eq!(blocks[0]["command"], helper);
        assert_eq!(blocks[0]["args"], json!([exe, "--agent", "mcp", config]));
        assert!(blocks[1]["args"][1].as_str().unwrap().contains("agent-mcp-hosts/hash/neardesk-mcp-host.exe"));
        assert!(blocks[1]["args"][1].as_str().unwrap().contains("'C:\\Program Files\\NearDesk\\NearDesk.exe'"));
    }
    #[test]
    fn cached_launcher_is_immutable_and_survives_installation_replacement() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let install = root.join("install"); let config = root.join("config");
        fs::create_dir_all(&install).unwrap(); fs::create_dir(&config).unwrap();
        let exe = install.join("NearDesk.exe");
        assert_eq!(cache_supervisor(&exe, &config).unwrap(), None);
        let name = if cfg!(windows) { "neardesk-mcp-host.exe" } else { "neardesk-mcp-host" };
        fs::write(install.join(name), b"first launcher").unwrap();
        let first = cache_supervisor(&exe, &config).unwrap().unwrap();
        assert_eq!(cache_supervisor(&exe, &config).unwrap().unwrap(), first);
        fs::write(install.join(name), b"second launcher").unwrap();
        let second = cache_supervisor(&exe, &config).unwrap().unwrap();
        assert_ne!(first, second); assert_eq!(fs::read(&first).unwrap(), b"first launcher");
        fs::write(&second, b"unexpected replacement").unwrap();
        assert!(cache_supervisor(&exe, &config).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn preparation_preserves_existing_grants_and_creates_a_usable_empty_profile() {
        let root =
            std::env::temp_dir().join(format!("neardesk-registration-{}", uuid::Uuid::new_v4()));
        let config = root.join("agent-controller.json");
        ensure_controller(&config).unwrap();
        assert!(root.join("agent-downloads").is_dir());
        assert!(neardesk_agent::native::Controller::from_file(&config).is_ok());
        fs::write(&config, b"existing custom configuration").unwrap();
        ensure_controller(&config).unwrap();
        assert_eq!(fs::read(&config).unwrap(), b"existing custom configuration");
        fs::remove_dir_all(root).unwrap();
    }
}
