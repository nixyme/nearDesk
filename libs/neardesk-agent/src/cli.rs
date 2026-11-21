//! Shared CLI entry for NearDesk.exe and the small development harness.
use crate::{load_identity, ControllerSettings};
use nearlink_fleet::{
    access::{public_key_hex, AuthorizedExecutor},
    runtime::HostConfig,
};
use nearlink_sdk::Identity;
use serde_json::json;
use std::{fs::OpenOptions, io::Write, path::Path, sync::atomic::AtomicBool};

pub const HELP: &str = "NearDesk --agent <command> <path>\n\
  identity-new <private.pk8>   Create a device identity; never overwrite\n\
  identity-show <private.pk8>  Print only the pairing public key\n\
  init-host <directory> <signaling-ip:port> <device-id>\n\
  init-controller <directory> <signaling-ip:port> <device-id>\n\
  check-host <host.json>       Validate grants and identity, without listening\n\
  check-controller <controller.json>  Validate local configuration, without connecting\n\
  host <host.json>             Run the executor as the current user\n\
  mcp <controller.json>        Serve Agent tools on stdin/stdout\n\
The normal user client also loads agent-host.json from its config directory when present.\n\
An empty controller grant map permits nothing. Never put private keys in source control.";

pub fn run(args: &[String]) -> Result<(), String> {
    if args.is_empty() || args == ["--help"] || args == ["help"] {
        println!("{HELP}");
        return Ok(());
    }
    if matches!(
        args.first().map(String::as_str),
        Some("init-host" | "init-controller")
    ) && args.len() == 4
    {
        return initialize(&args[0], Path::new(&args[1]), &args[2], &args[3]);
    }
    if args.len() != 2 {
        return Err(HELP.into());
    }
    let path = Path::new(&args[1]);
    match args[0].as_str() {
        "identity-new" => {
            let identity = Identity::generate();
            create(path, &identity.to_pkcs8(), true)?;
            println!("{}", public_key_hex(&identity.public_key()));
        }
        "identity-show" => println!("{}", public_key_hex(&load_identity(path)?.public_key())),
        "check-host" => {
            let config = HostConfig::from_file(path)?;
            let _ = AuthorizedExecutor::new(&config.controllers)?;
            let key = load_identity(&config.identity_file)?.public_key();
            println!(
                "{}",
                json!({"valid":true,"public_key":public_key_hex(&key),"controllers":config.controllers.len(),"network_started":false})
            );
        }
        "check-controller" => {
            let _ = ControllerSettings::from_file(path)?.build()?;
            println!("{}", json!({"valid":true,"network_started":false}));
        }
        "host" => crate::run_configured_host(path, &AtomicBool::new(false))?,
        "mcp" => ControllerSettings::from_file(path)?
            .build()?
            .serve(std::io::stdin().lock(), std::io::stdout().lock())
            .map_err(|e| e.to_string())?,
        _ => return Err(HELP.into()),
    }
    Ok(())
}

fn create(path: &Path, bytes: &[u8], private: bool) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(if private { 0o600 } else { 0o644 });
    }
    #[cfg(not(unix))]
    let _ = private; // Inherit the current user's configuration-directory ACL.
    let mut file = options
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())
}

fn initialize(mode: &str, directory: &Path, server: &str, id: &str) -> Result<(), String> {
    let server: std::net::SocketAddr = server
        .parse()
        .map_err(|_| "signaling address must be IP:port")?;
    if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
        return Err("invalid device ID".into());
    }
    // Require a new directory, so initialization cannot replace keys or user configuration.
    std::fs::create_dir(directory).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
    }
    let identity = Identity::generate();
    create(&directory.join("identity.pk8"), &identity.to_pkcs8(), true)?;
    let config = if mode == "init-host" {
        json!({"local_id":id,"identity_file":"identity.pk8","signaling_server":server.to_string(),"controllers":{}})
    } else {
        std::fs::create_dir(directory.join("downloads")).map_err(|e| e.to_string())?;
        json!({"connection":{"local_id":id,"identity_file":"identity.pk8","signaling_server":server.to_string(),"connect_timeout_ms":30000,"peers":{}},
            "download_root":"downloads","collections":{}})
    };
    let name = if mode == "init-host" {
        "agent-host.json"
    } else {
        "agent-controller.json"
    };
    create(
        &directory.join(name),
        &serde_json::to_vec_pretty(&config).map_err(|e| e.to_string())?,
        false,
    )?;
    println!(
        "{}",
        json!({"config":directory.join(name),"public_key":public_key_hex(&identity.public_key()),"paired":false})
    );
    Ok(())
}
