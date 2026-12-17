//! User-side automatic distribution of confirmed plugins over native NearDesk connections.
use hbb_common::{config::Config, log};
use neardesk_agent::{native::Controller, plugin_sync::Synchronizer};
use neardesk_update::{atomic_write, checked_path, export_active_plugins, Lease, Store};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Once},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const INTERVAL: Duration = Duration::from_secs(15);
const CONTROLLER_OPTION: &str = "agent-controller-config";

pub(super) fn controller_path() -> PathBuf {
    if let Some(path) = std::env::var_os("NEARDESK_AGENT_CONTROLLER_CONFIG") {
        return path.into();
    }
    let registered = Config::get_option(CONTROLLER_OPTION);
    if registered.is_empty() {
        Config::path("agent-controller.json")
    } else {
        registered.into()
    }
}

/// Pairing/configuration is done once. Every later launch uses this same controller file;
/// an AI session is not required to initiate each plugin rollout.
pub(crate) fn register_controller(path: &Path) -> Result<(), String> {
    let path = path.canonicalize().map_err(|e| e.to_string())?;
    let text = path
        .to_str()
        .ok_or("controller configuration path is not UTF-8")?;
    Config::set_option(CONTROLLER_OPTION.into(), text.into());
    start();
    Ok(())
}

pub(crate) fn status() -> Result<Value, String> {
    let file = Config::path("updates-peer-sync").join("status.json");
    match fs::read(file) {
        Ok(bytes) if bytes.len() <= 1024 * 1024 => {
            serde_json::from_slice(&bytes).map_err(|e| e.to_string())
        }
        Ok(_) => Err("plugin synchronization status exceeds size limit".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({"state":"not_started"})),
        Err(e) => Err(e.to_string()),
    }
}

pub(crate) fn start() {
    static START: Once = Once::new();
    if crate::is_server() || !super::owns_product() {
        return;
    }
    START.call_once(|| {
        if super::SHARE_HOST_RELEASE {
            super::peer_host::start();
        }
        if let Err(error) = std::thread::Builder::new()
            .name("neardesk-peer-plugins".into())
            .spawn(run)
        {
            log::error!("cannot start peer plugin synchronization: {error}");
        }
    });
}

fn run() {
    let directory = Config::path("updates-peer-sync");
    let mut reported_error = String::new();
    loop {
        // UI, tray and MCP may all exist, but only one signed-in user worker owns
        // distribution. A successor acquires the kernel lease after its exit.
        if controller_path().is_file() {
            let result = (|| -> super::Result<()> {
                fs::create_dir_all(&directory)?;
                let _owner = Lease::acquire(&checked_path(&directory, "owner.lock")?)?;
                let mut cached: Option<(PathBuf, Vec<u8>, Synchronizer)> = None;
                loop {
                    let result = synchronize(&directory, &mut cached);
                    let (value, error) = match result {
                        Ok(value) => (value, None),
                        Err(error) => (json!({"state":"retry_pending","error":error}), Some(error)),
                    };
                    if let Some(error) = error {
                        if error != reported_error {
                            log::warn!("peer plugins: {error}");
                            reported_error = error;
                        }
                    } else {
                        reported_error.clear();
                    }
                    atomic_write(
                        &checked_path(&directory, "status.json")?,
                        &serde_json::to_vec(&value)?,
                    )?;
                    std::thread::sleep(INTERVAL);
                }
            })();
            if let Err(error) = result {
                let text = error.to_string();
                if text != reported_error {
                    log::debug!("peer plugin worker deferred: {text}");
                    reported_error = text;
                }
            }
        }
        std::thread::sleep(INTERVAL);
    }
}

fn synchronize(
    directory: &Path,
    cached: &mut Option<(PathBuf, Vec<u8>, Synchronizer)>,
) -> Result<Value, String> {
    if !super::enabled() || Config::get_option("enable-peer-plugin-sync") == "N" {
        *cached = None;
        return Ok(json!({"state":"disabled"}));
    }
    let path = controller_path();
    let bytes = fs::read(&path).map_err(|e| format!("controller configuration: {e}"))?;
    if bytes.len() > 1024 * 1024 {
        return Err("controller configuration exceeds size limit".into());
    }
    if cached
        .as_ref()
        .is_none_or(|(old_path, old_bytes, _)| old_path != &path || old_bytes != &bytes)
    {
        let controller = Controller::from_file(&path)?;
        if !controller.sync_plugins {
            *cached = None;
            return Ok(json!({"state":"disabled"}));
        }
        let sync = controller.plugin_synchronizer(
            crate::agent_bridge::identity()?,
            Arc::new(crate::port_forward::agent_native::connect),
        )?;
        *cached = Some((path, bytes, sync));
    }
    let store_path = super::agent_store_directory().map_err(|e| e.to_string())?;
    if !store_path.is_dir() {
        return Ok(json!({"state":"waiting_for_local_plugins"}));
    }
    let store = Store::view(&store_path).map_err(|e| e.to_string())?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    let Some(bundle) =
        export_active_plugins(&store, &directory.join("releases"), &super::platform(), now)
            .map_err(|e| e.to_string())?
    else {
        return Ok(json!({"state":"waiting_for_local_plugins"}));
    };
    let (_, _, sync) = cached
        .as_ref()
        .ok_or("plugin synchronizer is unavailable")?;
    let report = sync.synchronize(&bundle)?;
    let state = if report.peers.is_empty() {
        "no_peers"
    } else if report
        .peers
        .iter()
        .all(|peer| matches!(peer.status.as_str(), "up_to_date" | "newer_on_peer"))
    {
        "synchronized"
    } else {
        "pending"
    };
    Ok(json!({"state":state,"checked_unix":now,"release":report}))
}
