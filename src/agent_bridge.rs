//! Start the user-scoped host and serve authenticated Agent requests.
pub(crate) mod registration;
mod defaults;
pub(crate) mod diagnostics;
pub(crate) mod operations;
pub(crate) mod ssh;
mod ssh_profiles;
pub(crate) mod ssh_trust;
#[cfg(windows)]
pub(crate) mod standby;
use std::{
    path::PathBuf,
    sync::{atomic::AtomicBool, Once},
};

pub(crate) fn cli() -> Option<i32> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) != Some("--agent") {
        return None;
    }
    // Keep protocol stdout clean while retaining the normal bounded connection logs.
    let _logger = if matches!(args.get(1).map(String::as_str), Some("mcp" | "host")) {
        hbb_common::init_log(false, "agent")
    } else {
        None
    };
    let result = run_cli(&args[1..]);
    Some(match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("NearDesk Agent: {error}");
            1
        }
    })
}

pub(crate) fn start_user_host(default_config: PathBuf) {
    #[cfg(windows)]
    crate::auto_update::peer_sync::start();
    static START: Once = Once::new();
    START.call_once(|| {
        #[cfg(windows)]
        ssh_trust::setup_client();
        #[cfg(windows)]
        standby::start();
        let path = match std::env::var_os("NEARDESK_AGENT_HOST_CONFIG") {
            Some(path) => PathBuf::from(path),
            None => {
                if let Err(error) = defaults::initialize(&default_config, &base::agent_face::policy_directory()) {
                    hbb_common::log::warn!("Could not prepare NearDesk Agent defaults: {error}");
                    return;
                }
                default_config
            }
        };
        if !path.is_file() {
            return;
        }
        // This hook is called only by the ordinary user UI/tray, never --server/--service.
        // A second UI/tray shares an OS file lock so it cannot register the same identity twice.
        let result = std::thread::Builder::new()
            .name("neardesk-agent-host".into())
            .spawn(move || {
                let mut delay = 2;
                let mut previous_error = String::new();
                loop {
                    match run_host(&path) {
                        Ok(()) => return,
                        Err(error) => {
                            if error != previous_error {
                                hbb_common::log::warn!("NearDesk Agent host (will retry): {error}");
                                previous_error = error;
                            }
                        }
                    }
                    // A tray that initially lost the identity lock takes over when its UI exits;
                    // an offline signalling service can also recover without restarting NearDesk.
                    std::thread::sleep(std::time::Duration::from_secs(delay));
                    delay = (delay * 2).min(30);
                }
            });
        if let Err(error) = result {
            hbb_common::log::error!("NearDesk Agent thread: {error}");
        }
    });
}

fn run_host(path: &std::path::Path) -> Result<(), String> {
    #[cfg(windows)]
    crate::auto_update::start_scheduler();
    #[cfg(windows)]
    let store = crate::auto_update::agent_store_directory().map_err(|error| error.to_string())?;
    #[cfg(not(windows))]
    let store = hbb_common::config::Config::path("updates");
    #[cfg(windows)]
    let activity: Option<neardesk_agent::OperationGuardFactory> = Some(std::sync::Arc::new(|| {
        let guard = crate::auto_update::activity::enter_session().map_err(|error| error.to_string())?;
        Ok(Box::new(guard) as Box<dyn Send>)
    }));
    #[cfg(not(windows))]
    let activity = None;
    if neardesk_agent::native::is_native(path)? {
        #[cfg(windows)]
        let maintenance = || crate::auto_update::activity::maintenance_requested().unwrap_or(false);
        #[cfg(not(windows))]
        let maintenance = || false;
        let contact_info = neardesk_agent::native::contact_info::ContactInfoAccess::new(
            base::agent_face::policy_directory().join("fleet-policy.json"), crate::contact_access::permits_contact_system_info);
        neardesk_agent::native::run_host_with_contacts(path, identity()?, &hbb_common::config::Config::path(""),
            &store, activity, &AtomicBool::new(false), maintenance, Some(contact_info))
    } else {
        neardesk_agent::run_client_host(path, &hbb_common::config::Config::path(""), &store, activity, &AtomicBool::new(false))
    }
}

pub(crate) fn identity() -> Result<neardesk_agent::native::Identity, String> {
    let identity = crate::nearlink_transport::identity().map_err(|error| error.to_string())?;
    neardesk_agent::native::Identity::from_pkcs8(&identity.to_pkcs8()).map_err(|error| error.to_string())
}

fn run_cli(args: &[String]) -> Result<(), String> {
    if let [action, client] = args {
        if action == "register-mcp" {
            println!("{}", registration::install(client)?);
            return Ok(());
        }
    }
    if args == ["mcp-registration"] {
        let result = registration::prepare();
        let value: serde_json::Value = serde_json::from_str(&result).map_err(|e| e.to_string())?;
        println!("{result}");
        return if value.get("error").is_some() { Err("MCP registration preparation failed".into()) } else { Ok(()) };
    }
    #[cfg(windows)]
    if args == ["ssh-wsl-contacts"] {
        println!("{}", serde_json::json!(ssh_trust::contacts(false)?.into_keys().collect::<Vec<_>>()));
        return Ok(());
    }
    #[cfg(windows)]
    if args == ["ssh-contact-aliases"] { println!("{}", serde_json::json!(ssh_trust::contacts(false)?)); return Ok(()); }
    if let [cmd, peer] = args {
        if cmd == "ssh-certificate" { return ssh::external_certificate(peer); }
        #[cfg(windows)]
        if cmd == "ssh-prepare" { return ssh::prepare_windows(peer, None); }
    }
    #[cfg(windows)]
    if let [cmd, peer, shortcut] = args {
        if cmd == "ssh-prepare" { return ssh::prepare_windows(peer, Some(shortcut.as_str())); }
    }
    #[cfg(windows)]
    if args == ["ssh-install"] {
        return ssh_trust::install_windows();
    }
    #[cfg(windows)]
    if args == ["ssh-uninstall"] {
        return ssh_trust::uninstall_windows();
    }
    if args == ["ssh-wsl-helper"] {
        print!("{}", include_str!("../res/neardesk-ssh.py"));
        return Ok(());
    }
    if let [cmd, peer, target, route, remote @ ..] = args {
        if cmd == "ssh-run" { return ssh::run_batch(peer, target, route, remote); }
    }
    if args.first().map(String::as_str) == Some("ssh-proxy") {
        return ssh::proxy(&args[1..]);
    }
    if matches!(args.first().map(String::as_str), Some("doctor")) && (2..=3).contains(&args.len()) {
        let result = diagnostics::run(std::path::Path::new(&args[1]), args.get(2).map(|s| diagnostics::Target::NameOrId(s)))?;
        println!("{result}");
        return if result["ok"] == true { Ok(()) } else { Err("diagnostic did not pass; inspect the JSON result".into()) };
    }
    #[cfg(windows)]
    if args == ["plugin-sync-status"] {
        println!("{}", crate::auto_update::peer_sync::status()?);
        return Ok(());
    }
    if args == ["native-info"] {
        println!("{}", serde_json::json!({"id":crate::ipc::get_id(),
            "public_key":hex::encode(identity()?.public_key()),"transport":"native"}));
        return Ok(());
    }
    if args.len() == 2 {
        let path = std::path::Path::new(&args[1]);
        if matches!(args[0].as_str(), "init-native-host" | "init-native-controller") {
            return initialize_native(&args[0], path);
        }
        if args[0] == "host" { return run_host(path); }
        if matches!(args[0].as_str(), "mcp" | "check-controller" | "check-host")
            && neardesk_agent::native::is_native(path)? {
            if args[0] == "check-host" {
                println!("{}", neardesk_agent::native::check_host(path)?);
            } else {
                let runtime = diagnostics::Runtime::load(path)?;
                if args[0] == "mcp" {
                    #[cfg(windows)] {
                        crate::auto_update::start_scheduler();
                        crate::auto_update::peer_sync::register_controller(path)?;
                    }
                    let client = runtime.client();
                    neardesk_agent::serve_mcp_with_client_events(runtime.agent.clone(), client.clone(), client, std::io::stdin().lock(), std::io::stdout()).map_err(|error| error.to_string())?;
                } else {
                    println!("{}", serde_json::json!({"valid":true,"transport":"native","network_started":false}));
                }
            }
            return Ok(());
        }
    }
    neardesk_agent::cli::run(args)
}

fn initialize_native(mode: &str, directory: &std::path::Path) -> Result<(), String> {
    use std::io::Write;
    // No second key or signalling service. Requiring a new directory protects prior grants.
    let public_key = hex::encode(identity()?.public_key());
    std::fs::create_dir(directory).map_err(|error| error.to_string())?;
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).map_err(|error| error.to_string())?;
    }
    let (filename, config) = if mode == "init-native-host" {
        ("agent-host.json", serde_json::json!({"transport":"native","listen_port":neardesk_agent::native::DEFAULT_PORT,"controllers":{}}))
    } else {
        std::fs::create_dir(directory.join("downloads")).map_err(|error| error.to_string())?;
        ("agent-controller.json", serde_json::json!({"transport":"native","peers":{},"download_root":"downloads","collections":{}}))
    };
    let path = directory.join(filename);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)] {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path).map_err(|error| error.to_string())?;
    file.write_all(&serde_json::to_vec_pretty(&config).map_err(|error| error.to_string())?)
        .and_then(|_| file.sync_all()).map_err(|error| error.to_string())?;
    println!("{}", serde_json::json!({"config":path,"id":crate::ipc::get_id(),
        "public_key":public_key,"transport":"native","paired":false}));
    Ok(())
}
