//! Native NearDesk device IDs, with the product supplying its existing identity and connector.
//! The standalone SDK configuration remains available for embedding and transport tests.
pub mod contact_info;
use crate::{
    development, lock, release, tools, Backends, Collection, Grants, OperationGuardFactory, Remote,
    Route,
};
use nearlink_fleet::{access::parse_public_key, agent::Agent, FleetHub, Policy};
pub use nearlink_sdk::Identity;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

pub const DEFAULT_PORT: u16 = 41120;
const MAX_CONFIG: u64 = 1024 * 1024;
const MAX_SESSIONS: usize = 16;

/// Called on a dedicated blocking Agent thread. Connects the named device's
/// authenticated NearDesk port-forward channel to its user Agent loopback port.
pub type Connector = Arc<dyn Fn(&Peer, Duration) -> Result<TcpStream, String> + Send + Sync>;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Peer {
    pub id: String,
    pub public_key: String,
    #[serde(default = "port")]
    pub agent_port: u16,
}
fn port() -> u16 {
    DEFAULT_PORT
}
fn sync_plugins_default() -> bool { true }
fn connect_timeout() -> u64 {
    30_000
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Transport {
    Native,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Controller {
    transport: Transport,
    pub peers: BTreeMap<String, Peer>,
    #[serde(default = "sync_plugins_default")]
    pub sync_plugins: bool,
    #[serde(default)]
    sync_plugin_peers: Option<Vec<String>>,
    download_root: PathBuf,
    #[serde(default)]
    local: Option<crate::host_tools::LocalSettings>,
    #[serde(default)]
    collections: BTreeMap<String, Collection>,
    #[serde(default)]
    release: Option<crate::ReleaseTools>,
    #[serde(default)]
    managed_hosts: crate::managed_hosts::Settings,
    #[serde(default = "connect_timeout")]
    connect_timeout_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Host {
    transport: Transport,
    #[serde(default = "port")]
    listen_port: u16,
    #[serde(default)]
    controllers: BTreeMap<String, Policy>,
    #[serde(default)]
    contact_system_info: bool,
    #[serde(default)]
    development: development::Settings,
}

fn config_bytes(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|e| e.to_string())?
        .take(MAX_CONFIG + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_CONFIG {
        return Err("Agent config exceeds 1 MiB".into());
    }
    Ok(bytes)
}

fn load(path: &Path) -> Result<serde_json::Value, String> {
    serde_json::from_slice(&config_bytes(path)?).map_err(|e| e.to_string())
}

fn revision(bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).into()
}

pub fn is_native(path: &Path) -> Result<bool, String> {
    let value = load(path)?;
    match value.get("transport") {
        None => Ok(false),
        Some(value) if value == "native" => Ok(true),
        _ => Err("unsupported Agent transport".into()),
    }
}

fn name(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
        Err("invalid Agent peer name or NearDesk device ID".into())
    } else {
        Ok(())
    }
}

impl Controller {
    pub fn from_file(path: &Path) -> Result<Self, String> {
        Self::load_snapshot(path).map(|(controller, _)| controller)
    }

    pub fn file_revision(path: &Path) -> Result<[u8; 32], String> {
        Ok(revision(&config_bytes(path)?))
    }

    pub fn load_snapshot(path: &Path) -> Result<(Self, [u8; 32]), String> {
        let bytes = config_bytes(path)?;
        let mut config: Self = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let _ = &config.transport;
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        if config.download_root.is_relative() {
            config.download_root = parent.join(&config.download_root);
        }
        if config.local.is_some() && config.peers.contains_key("local") { return Err("peer name local is reserved for explicit local execution".into()); }
        if let Some(local) = config.local.as_mut() { local.resolve(parent); }
        if let Some(release) = config.release.as_mut() {
            if release.release_root.is_relative() {
                release.release_root = parent.join(&release.release_root);
            }
            let audit = release
                .audit_file
                .take()
                .unwrap_or_else(|| PathBuf::from("release-audit.jsonl"));
            release.audit_file = Some(if audit.is_relative() {
                parent.join(audit)
            } else {
                audit
            });
        }
        config.managed_hosts.resolve(parent);
        if !(100..=60_000).contains(&config.connect_timeout_ms) {
            return Err("connect_timeout_ms must be 100..60000".into());
        }
        for (alias, peer) in &config.peers {
            name(alias)?;
            name(&peer.id)?;
            parse_public_key(&peer.public_key)?;
            if peer.agent_port == 0 {
                return Err("agent_port must not be zero".into());
            }
        }
        if let Some(selected) = &config.sync_plugin_peers {
            let mut seen = std::collections::BTreeSet::new();
            for alias in selected {
                if !config.peers.contains_key(alias) || !seen.insert(alias) {
                    return Err("sync_plugin_peers must name distinct registered peers".into());
                }
            }
        }
        Ok((config, revision(&bytes)))
    }

    pub fn plugin_synchronizer(mut self, identity: Identity, connector: Connector) -> Result<crate::plugin_sync::Synchronizer, String> {
        if !self.sync_plugins { self.peers.clear(); }
        if let Some(selected) = self.sync_plugin_peers {
            self.peers.retain(|alias, _| selected.contains(alias));
        }
        crate::plugin_sync::Synchronizer::new(self.peers, identity, connector, Duration::from_millis(self.connect_timeout_ms))
    }

    /// Validation/building never calls the connector or starts network activity.
    pub fn build(self, identity: Identity, connector: Connector) -> Result<Agent, String> {
        let root = self
            .download_root
            .canonicalize()
            .map_err(|e| format!("download_root: {e}"))?;
        if !root.is_dir() {
            return Err("download_root must be a directory".into());
        }
        let local = self.local.map(|settings| settings.build(identity.public_key())).transpose()?;
        let mut hub = FleetHub::new(crate::mcp::CONCURRENCY);
        let mut peers = BTreeMap::new();
        for (alias, peer) in self.peers {
            let remote = Arc::new(Remote {
                key: parse_public_key(&peer.public_key)?,
                route: Route::Native {
                    peer,
                    connector: connector.clone(),
                },
                identity: identity.clone(),
                connect_timeout: Duration::from_millis(self.connect_timeout_ms),
                session: Mutex::new(None),
                control: Mutex::new(None),
            });
            hub.add_peer(alias.clone(), remote.clone());
            peers.insert(alias, remote);
        }
        let release = self.release.map(crate::ReleaseTools::resolve).transpose()?;
        let managed_hosts = crate::managed_hosts::Manager::new(self.managed_hosts);
        Ok(Agent::new(hub).with_tools(Arc::new(tools::FileTools::new(
            peers,
            root,
            self.collections,
            release,
            release::new_session(),
        )?.with_local(local).with_managed_hosts(managed_hosts))))
    }
}

/// A short-lived authenticated link for comparing and transferring complete signed releases.
pub struct HostUpdatePeer(Remote);

impl Controller {
    pub fn host_update_peer(&self, alias: &str, identity: &Identity, connector: Connector) -> Result<HostUpdatePeer, String> {
        let peer = self.peers.get(alias).ok_or("unknown update peer")?;
        Ok(HostUpdatePeer(Remote {
            key: parse_public_key(&peer.public_key)?,
            route: Route::Native { peer: peer.clone(), connector },
            identity: identity.clone(),
            connect_timeout: Duration::from_millis(self.connect_timeout_ms),
            session: Mutex::new(None),
            control: Mutex::new(None),
        }))
    }
}

impl HostUpdatePeer {
    pub fn state(&self) -> Result<serde_json::Value, String> {
        crate::plugin_sync::state(&self.0)
    }

    pub fn push(&self, directory: &Path) -> Result<(), String> {
        let (name, files) = crate::transfer::release_files(directory)?;
        self.0.upload(&name, &files, Duration::from_secs(300))?;
        Ok(())
    }
}

struct PreparedHost {
    port: u16,
    contact_system_info: bool,
    policies: BTreeMap<[u8; 32], Arc<Grants>>,
    development: Arc<development::Development>,
    state_directory: PathBuf,
}

fn prepare(path: &Path, activity: Option<OperationGuardFactory>) -> Result<PreparedHost, String> {
    let config: Host = serde_json::from_value(load(path)?).map_err(|e| e.to_string())?;
    let _ = &config.transport;
    if config.listen_port == 0 {
        return Err("native listen_port must not be zero".into());
    }
    let directory = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let development = development::Development::from_grants(
        &config.controllers,
        config.development,
        &directory,
        activity,
    )?;
    let mut policies = BTreeMap::new();
    for (key, policy) in config.controllers {
        let roots = policy
            .fs
            .as_ref()
            .map(|fs| {
                fs.roots
                    .iter()
                    .map(|root| root.canonicalize().map_err(|e| e.to_string()))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        if policies
            .insert(
                parse_public_key(&key)?,
                Arc::new(Grants {
                    backends: Backends::from_policy(&policy)?,
                    roots,
                }),
            )
            .is_some()
        {
            return Err("duplicate controller key".into());
        }
    }
    Ok(PreparedHost {
        port: config.listen_port,
        contact_system_info: config.contact_system_info,
        policies,
        development,
        state_directory: directory,
    })
}

pub fn check_host(path: &Path) -> Result<serde_json::Value, String> {
    let host = prepare(path, None)?;
    Ok(
        serde_json::json!({"valid":true,"transport":"native","controllers":host.policies.len(),
        "listen_port":host.port,"contact_system_info":host.contact_system_info,"network_started":false}),
    )
}

/// Only a logged-in user process calls this. It never binds an external interface,
/// changes the firewall, or receives an implicit execution grant from native login.
pub fn run_host(
    path: &Path,
    identity: Identity,
    update_base: &Path,
    update_store: &Path,
    activity: Option<OperationGuardFactory>,
    stop: &AtomicBool,
) -> Result<(), String> {
    run_host_with_maintenance(path, identity, update_base, update_store, activity, stop, || false)
}

/// An installed host may release cached, idle controller links before an update.
pub fn run_host_with_maintenance(
    path: &Path,
    identity: Identity,
    update_base: &Path,
    update_store: &Path,
    activity: Option<OperationGuardFactory>,
    stop: &AtomicBool,
    maintenance: impl Fn() -> bool + Sync,
) -> Result<(), String> {
    run_host_with_contacts(path, identity, update_base, update_store, activity, stop, maintenance, None)
}

pub fn run_host_with_contacts(
    path: &Path, identity: Identity, update_base: &Path, update_store: &Path,
    activity: Option<OperationGuardFactory>, stop: &AtomicBool, maintenance: impl Fn() -> bool + Sync,
    contact_access: Option<contact_info::ContactInfoAccess>,
) -> Result<(), String> {
    let host = prepare(path, activity.clone())?;
    let contact_access = contact_access.filter(|_| host.contact_system_info);
    let _lock = lock::acquire(&host.state_directory.join("agent-native-host.lock"))?;
    let update_base = update_base.canonicalize().map_err(|e| e.to_string())?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, host.port))
        .map_err(|e| format!("Agent loopback listener: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let active = AtomicUsize::new(0);
    let shutdown = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let mut sessions = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            // Reap completed threads so a long-lived user client has bounded bookkeeping.
            let mut i = 0;
            while i < sessions.len() {
                if std::thread::ScopedJoinHandle::is_finished(&sessions[i]) {
                    if sessions.swap_remove(i).join().is_err() {
                        log::warn!("native Agent session panicked");
                    }
                } else {
                    i += 1;
                }
            }
            match listener.accept() {
                Ok((socket, _)) => {
                    if active.load(Ordering::Acquire) >= MAX_SESSIONS {
                        continue;
                    }
                    active.fetch_add(1, Ordering::AcqRel);
                    let maintenance = &maintenance;
                    let contact_access = contact_access.as_ref();
                    let (host, active, identity, update_base, activity, shutdown) = (
                        &host,
                        &active,
                        &identity,
                        &update_base,
                        &activity,
                        &shutdown,
                    );
                    sessions.push(scope.spawn(move || {
                        struct Slot<'a>(&'a AtomicUsize);
                        impl Drop for Slot<'_> {
                            fn drop(&mut self) {
                                self.0.fetch_sub(1, Ordering::AcqRel);
                            }
                        }
                        let _slot = Slot(active);
                        let result = (|| {
                            let runtime = crate::runtime()?;
                            runtime.block_on(async {
                                let (mut stream, peer) = tokio::time::timeout(
                                    Duration::from_secs(10),
                                    crate::native_channel::accept(socket, identity, &host.policies, contact_access),
                                )
                                .await
                                .map_err(|_| "native Agent authentication timed out")??;
                                if !host.policies.contains_key(&peer) {
                                    return contact_info::serve(&mut stream, peer,
                                        contact_access.ok_or("contact information unavailable")?).await;
                                }
                                crate::serve_channel(
                                    &mut stream,
                                    peer,
                                    host.policies.get(&peer).cloned(),
                                    host.development.clone(),
                                    update_base.clone(),
                                    update_store.to_owned(),
                                    activity.clone(),
                                    || {
                                        !stop.load(Ordering::Relaxed)
                                            && !shutdown.load(Ordering::Relaxed)
                                    },
                                    maintenance,
                                )
                                .await
                            })
                        })();
                        if let Err(error) = result {
                            log::debug!("native Agent session ended: {error}");
                        }
                    }));
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(25))
                }
                Err(error) => {
                    shutdown.store(true, Ordering::Relaxed);
                    return Err(error.to_string());
                }
            }
        }
        Ok(())
    })
}
