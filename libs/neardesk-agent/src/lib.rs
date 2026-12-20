//! NearDesk's optional Agent mode. It is embedded in the normal client, runs as the signed-in
//! user, and reuses the exact reliable stream source used by desktop/file-transfer sessions.
//! No GUI, codec, background service or AI installation is required by this library.

pub type ResultType<T> = anyhow::Result<T>;
// The desktop transport exposes more API than this headless adapter needs.
#[allow(dead_code)]
#[path = "../../hbb_common/src/bytes_codec.rs"]
mod bytes_codec;
#[path = "../../hbb_common/src/traffic_lane.rs"]
mod traffic_lane;
pub mod cli;
mod mcp;
mod realtime;
mod surface;
mod protocol;
mod tool_contract;
#[cfg(test)]
mod interop_tests;
mod embedded;
mod managed_hosts;
mod distributed_pc;
mod host_tools;
mod endpoints;
mod diagnostics;
pub use surface::{self_check as mcp_self_check, self_check_with_events as mcp_self_check_with_events};
#[path = "../../../../nearLink/crates/nearlink-fleet/src/backends/process_tree.rs"]
mod process_tree;
pub use mcp::serve as serve_mcp;
pub use mcp::serve_with_client as serve_mcp_with_client;
pub use mcp::serve_with_client_events as serve_mcp_with_client_events;
pub use realtime::{inbox_uri, InboxSource};
pub use nearlink_fleet::agent::{Agent, AgentTools as ClientTools};
mod files;
mod upload;
mod development;
mod workers;
pub mod native;
mod native_channel;
mod lock;
mod release;
#[allow(dead_code)]
#[path = "../../hbb_common/src/nearlink_stream.rs"]
mod reliable;
mod rollout;
pub mod plugin_sync;
mod plugin_transfer;
mod tools;
mod transfer;
mod update_state;
pub mod process_identity;

use nearlink_fleet::{
    access::parse_public_key,
    runtime::{ControllerConfig, HostConfig},
    Backends, CallError, FleetHub, FleetLink, Request, Response,
};
use nearlink_sdk::{ConnectOptions, Connection, Identity, LinkState, ReconnectPolicy, Session};
use reliable::{NearlinkStream, PacketLink};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

pub use release::ReleaseTools;
pub use tools::Collection;
/// Product-owned admission guard. Dropping it ends one command/task's activity lease.
pub type OperationGuardFactory = Arc<dyn Fn() -> Result<Box<dyn Send>, String> + Send + Sync>;

fn enter_operation(factory: &Option<OperationGuardFactory>) -> Result<Option<Box<dyn Send>>, String> {
    factory.as_ref().map(|enter| enter()).transpose()
}
use native_channel::Stream;

/// How long a freshly established link may take to be answered by the peer's agent.
const SESSION_READY_TIMEOUT: Duration = Duration::from_secs(2);

struct SessionLink {
    session: Session,
    waiting_senders: AtomicUsize,
}
impl SessionLink {
    fn new(session: Session) -> Self {
        Self { session, waiting_senders: AtomicUsize::new(0) }
    }
}
impl PacketLink for SessionLink {
    fn send(&self, bytes: &[u8]) -> Result<(), String> {
        self.waiting_senders.fetch_add(1, Ordering::AcqRel);
        let result = self.session.send(bytes);
        self.waiting_senders.fetch_sub(1, Ordering::AcqRel);
        result
    }
    fn recv(&self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        let result = self.session.recv(timeout);
        // The SDK serializes send/recv on an unfair mutex. A continuous reader can
        // reacquire it for seconds before the sender wakes, stalling even tiny RPCs.
        // Release the mutex, then give an already waiting sender one scheduler tick.
        if self.waiting_senders.load(Ordering::Acquire) != 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        result
    }
    fn local_addr(&self) -> SocketAddr {
        self.session.local_addr()
    }
    fn metrics(&self) -> nearlink_engine::LinkMetrics {
        self.waiting_senders.fetch_add(1, Ordering::AcqRel);
        let m = self.session.metrics();
        self.waiting_senders.fetch_sub(1, Ordering::AcqRel);
        nearlink_engine::LinkMetrics {
            rtt_ms: m.rtt_ms,
            is_ipv6: m.is_ipv6,
            sent: m.sent,
            received: m.received,
            rejected: m.rejected,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControllerSettings {
    pub connection: ControllerConfig,
    /// A local, existing directory. Tools may land files only beneath it.
    pub download_root: PathBuf,
    #[serde(default)]
    pub collections: BTreeMap<String, Collection>,
    /// Optional host-side release tooling; absent means the release tools report not_configured.
    #[serde(default)]
    pub release: Option<ReleaseTools>,
}

impl ControllerSettings {
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let mut config: Self =
            serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        if config.connection.identity_file.is_relative() {
            config.connection.identity_file = parent.join(&config.connection.identity_file);
        }
        if config.download_root.is_relative() {
            config.download_root = parent.join(&config.download_root);
        }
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
        Ok(config)
    }

    pub fn build(self) -> Result<Agent, String> {
        // Reuse the fleet config validator without establishing a network connection.
        let _validated = self.connection.build()?;
        let root = self
            .download_root
            .canonicalize()
            .map_err(|e| format!("download_root: {e}"))?;
        if !root.is_dir() {
            return Err("download_root must be a directory".into());
        }
        let identity = load_identity(&self.connection.identity_file)?;
        let mut hub = FleetHub::new(crate::mcp::CONCURRENCY);
        let mut peers = BTreeMap::new();
        for (name, config) in self.connection.peers {
            let peer = Arc::new(Remote {
                route: Route::Sdk {
                    local_id: self.connection.local_id.clone(),
                    peer_id: config.peer_id,
                    server: self.connection.signaling_server,
                },
                key: parse_public_key(&config.public_key)?,
                identity: identity.clone(),
                connect_timeout: Duration::from_millis(self.connection.connect_timeout_ms),
                session: Mutex::new(None),
                control: Mutex::new(None),
            });
            hub.add_peer(name.clone(), peer.clone());
            peers.insert(name, peer);
        }
        let session = release::new_session();
        let release = self.release.map(ReleaseTools::resolve).transpose()?;
        let tools = tools::FileTools::new(peers, root, self.collections, release, session)?;
        Ok(Agent::new(hub).with_tools(Arc::new(tools)))
    }
}

pub fn load_identity(path: &Path) -> Result<Identity, String> {
    Identity::from_pkcs8(&std::fs::read(path).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Message {
    Call {
        request: Request,
    },
    Reply {
        response: Response,
    },
    Get {
        path: String,
        offset: u64,
        prefix_sha256: String,
        max_bytes: u64,
    },
    Put {
        release: String,
        path: String,
        size: u64,
        sha256: String,
    },
    PutDone {
        release: String,
    },
    /// Negotiated by update.state capabilities; old peers keep the legacy Put path.
    PutObject { release: String, size: u64, sha256: String },
    Upload { destination: String, size: u64, sha256: String },
    UploadReady { offset: u64, prefix_sha256: String },
    Uploaded { path: String, size: u64, sha256: String, resumed_bytes: u64 },
    /// Liveness of the file channel itself: answered by the peer's agent when it is serving
    /// this session, so a caller can tell a usable session from a link that was handshaked and
    /// dropped before it was installed.
    Ping,
    Pong,
    Ready {
        size: u64,
        offset: u64,
    },
    End {
        size: u64,
        sha256: String,
    },
    Received,
    Error {
        message: String,
    },
}

async fn send(stream: &mut Stream, message: &Message) -> Result<(), String> {
    let mut bytes = vec![0]; // Control frame. Binary data uses tag 1 and never enters JSON.
    bytes.extend(serde_json::to_vec(message).map_err(|e| e.to_string())?);
    stream
        .send_bytes(bytes.into())
        .await
        .map_err(|e| e.to_string())
}

async fn receive(stream: &mut Stream) -> Result<Message, String> {
    let bytes = stream
        .next()
        .await
        .ok_or("peer closed the stream")?
        .map_err(|e| e.to_string())?;
    decode(&bytes)
}

fn decode(bytes: &[u8]) -> Result<Message, String> {
    if bytes.first() != Some(&0) || bytes.len() > 1024 * 1024 {
        return Err("unexpected or oversized control frame".into());
    }
    serde_json::from_slice(&bytes[1..]).map_err(|e| format!("invalid Agent frame: {e}"))
}

struct PeerSession {
    // Drop the reliable stream before stopping the SDK connection.
    stream: Stream,
    connection: PeerConnection,
    runtime: tokio::runtime::Runtime,
}
impl Drop for PeerSession {
    fn drop(&mut self) {
        if let PeerConnection::Sdk(connection) = &self.connection { connection.stop(); }
    }
}

enum PeerConnection {
    Sdk(Connection),
    Native,
}
impl PeerConnection {
    fn is_live(&self) -> bool {
        match self { Self::Sdk(connection) => connection.state() == LinkState::Direct, Self::Native => true }
    }
}

enum Route {
    Sdk { local_id: String, peer_id: String, server: SocketAddr },
    Native { peer: native::Peer, connector: native::Connector },
}

struct Remote {
    route: Route,
    key: [u8; 32],
    identity: Identity,
    connect_timeout: Duration,
    session: Mutex<Option<PeerSession>>,
    control: Mutex<Option<PeerSession>>,
}

impl Remote {
    fn connect(&self, timeout: Duration) -> Result<PeerSession, String> {
        let deadline = Instant::now() + timeout.min(self.connect_timeout);
        let (local_id, peer_id, server) = match &self.route {
            Route::Sdk { local_id, peer_id, server } => (local_id, peer_id, server),
            Route::Native { peer, connector } => {
                let socket = connector(peer, deadline.saturating_duration_since(Instant::now()))
                    .map_err(|error| format!("NearDesk native tunnel: {error}"))?;
                let runtime = runtime()?;
                let stream = runtime.block_on(async {
                    tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), async {
                        let mut stream = native_channel::connect(socket, &self.identity, &self.key).await
                            .map_err(|error| format!("Agent pairing handshake: {error}"))?;
                        send(&mut stream, &Message::Ping).await?;
                        match receive(&mut stream).await? {
                            Message::Pong => Ok(stream),
                            _ => Err("native Agent did not answer its readiness probe".to_owned()),
                        }
                    }).await.map_err(|_| "native Agent connection deadline elapsed".to_owned())?
                })?;
                return Ok(PeerSession { stream, connection: PeerConnection::Native, runtime });
            }
        };
        let mut last_error = "direct connection timed out".to_owned();
        while Instant::now() < deadline {
            // The listener may still be retiring the previous socket. Re-resolve between
            // bounded dial attempts; no application command has been sent at this point.
            let budget = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(4));
            let connection = match Connection::connect_by_id(
                local_id.as_str(),
                peer_id.as_str(),
                *server,
                &self.identity,
                0,
                ConnectOptions {
                    direct_timeout: budget,
                    ..Default::default()
                },
            ) {
                Ok(connection) => connection,
                Err(error) => {
                    last_error = error.to_string();
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
            };
            let attempt = Instant::now();
            while connection.state() != LinkState::Direct
                && attempt.elapsed() < budget
                && Instant::now() < deadline
            {
                if connection.state() == LinkState::Disconnected {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if connection.state() != LinkState::Direct {
                last_error = connection
                    .last_error()
                    .unwrap_or_else(|| "direct connection timed out".into());
                connection.stop();
                continue;
            }
            let session = connection.session().map_err(|e| e.to_string())?;
            if session.peer_identity() != self.key {
                connection.stop();
                return Err("paired device key mismatch".into());
            }
            let mut stream =
                NearlinkStream::open(SessionLink::new(session)).map_err(|e| e.to_string())?;
            stream.set_send_timeout(30_000);
            let mut stream = Stream::Sdk(stream);
            let runtime = runtime()?;
            // A completed handshake says the peer's SDK accepted a link, not that the peer's agent
            // installed it as the session to serve: a listener releases a link it cannot own, and a
            // caller reconnecting before the old session's watchdog has retired it is exactly that.
            // A command sent into such a link is answered by nobody and waits out the whole
            // deadline, so the link only counts once the other agent answers on it.
            let ready = runtime.block_on(async {
                tokio::time::timeout(SESSION_READY_TIMEOUT, async {
                    send(&mut stream, &Message::Ping).await?;
                    match receive(&mut stream).await? {
                        Message::Pong => Ok(()),
                        Message::Error { message } => Err(message),
                        _ => Err("unexpected reply to the session handshake".to_owned()),
                    }
                })
                .await
                .map_err(|_| "peer accepted the link but its agent did not answer".to_owned())?
            });
            if let Err(error) = ready {
                last_error = error;
                connection.stop();
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            return Ok(PeerSession {
                stream,
                connection: PeerConnection::Sdk(connection),
                runtime,
            });
        }
        Err(last_error)
    }

    fn with_session<T>(
        &self,
        timeout: Duration,
        work: impl FnOnce(&mut PeerSession, Duration) -> Result<T, String>,
    ) -> Result<T, String> {
        self.with_slot(&self.session, timeout, work)
    }

    fn with_slot<T>(
        &self,
        slot: &Mutex<Option<PeerSession>>,
        timeout: Duration,
        work: impl FnOnce(&mut PeerSession, Duration) -> Result<T, String>,
    ) -> Result<T, String> {
        let started = Instant::now();
        // Waiting for another operation is part of this call's deadline.
        let mut guard = loop {
            match slot.try_lock() {
                Ok(guard) => break guard,
                Err(std::sync::TryLockError::Poisoned(_)) => return Err("peer session lock poisoned".into()),
                Err(std::sync::TryLockError::WouldBlock) => {
                    if started.elapsed() >= timeout { return Err("peer channel is busy; deadline elapsed before dispatch".into()); }
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        };
        if guard
            .as_ref()
            .map_or(false, |s| !s.connection.is_live())
        {
            *guard = None;
        }
        if guard.is_none() {
            *guard = Some(self.connect(timeout.saturating_sub(started.elapsed()))?);
        }
        let left = timeout.saturating_sub(started.elapsed());
        let result = match guard.as_mut() {
            Some(session) if !left.is_zero() => work(session, left),
            _ => Err("operation deadline elapsed".into()),
        };
        // Never replay a command after a lost reply. A download can be explicitly retried;
        // its partial file and prefix hash make that a different, read-only operation.
        if result.is_err() {
            *guard = None;
        }
        result
    }
}

impl FleetLink for Remote {
    fn call(&self, request: &Request, timeout: Duration) -> Result<Response, CallError> {
        // A blocking legacy exec owns a separate connection. Short control requests
        // and artifact transfers retain independent reusable sessions.
        let command = Mutex::new(None);
        let slot = match &self.route {
            Route::Sdk { .. } => &self.session,
            Route::Native { .. } if (request.domain == "term" && request.op == "exec")
                || (request.domain == "development" && matches!(request.op.as_str(), "inventory" | "project_file")) => &command,
            Route::Native { .. } => &self.control,
        };
        self.with_slot(slot, timeout, |session, left| {
            session.runtime.block_on(async {
                tokio::time::timeout(left, async {
                    send(
                        &mut session.stream,
                        &Message::Call {
                            request: request.clone(),
                        },
                    )
                    .await?;
                    match receive(&mut session.stream).await? {
                        Message::Reply { response } => Ok(response),
                        Message::Error { message } => Err(message),
                        _ => Err("unexpected response to command".into()),
                    }
                })
                .await
                .map_err(|_| {
                    "operation deadline elapsed; command completion is unknown".to_owned()
                })?
            })
        })
        .map_err(CallError::Link)
    }
}

struct Grants {
    backends: Backends,
    roots: Option<Vec<PathBuf>>,
}

/// Runs on the caller's dedicated thread. The normal client starts this only in an explicitly
/// enabled user process; the system service never implicitly acquires a shell grant.
pub fn serve_host(config: HostConfig, stop: &AtomicBool) -> Result<(), String> {
    serve_development_host(config, development::Settings::default(), None, None, stop)
}

fn serve_development_host(config: HostConfig, settings: development::Settings, update_paths: Option<(&Path, &Path)>, activity: Option<OperationGuardFactory>, stop: &AtomicBool) -> Result<(), String> {
    let development = development::Development::with_activity(&config, settings, activity.clone())?;
    let mut policies = BTreeMap::new();
    for (key, policy) in &config.controllers {
        let roots = policy
            .fs
            .as_ref()
            .map(|fs| {
                fs.roots
                    .iter()
                    .map(|p| p.canonicalize().map_err(|e| e.to_string()))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        if policies
            .insert(
                parse_public_key(key)?,
                Arc::new(Grants {
                    backends: Backends::from_policy(policy)?,
                    roots,
                }),
            )
            .is_some()
        {
            return Err("duplicate controller key".into());
        }
    }
    // The client supplies its actual update directory; a standalone host uses its identity
    // directory. Custom key locations must not redirect the installed client's update inbox.
    let identity_dir = update_paths.map(|paths| paths.0).unwrap_or_else(|| config.identity_file.parent().unwrap_or_else(|| Path::new(".")))
        .canonicalize().map_err(|e| e.to_string())?;
    let update_store = update_paths.map(|paths| paths.1.to_path_buf()).unwrap_or_else(|| identity_dir.join("updates"));
    let (connection, _validated) = config.listen_with_options(ConnectOptions {
        reconnect: ReconnectPolicy::forever(),
        ..Default::default()
    })?;
    let runtime = runtime()?;
    let mut previous: Option<Session> = None;
    while !stop.load(Ordering::Relaxed) {
        if previous
            .as_ref()
            .map_or(false, |old| !connection.is_current_session(old))
        {
            // Releasing the old Session also releases its UDP socket. Keeping it here would
            // prevent the listener from rebinding a configured fixed port forever.
            previous = None;
        }
        let session = match connection.session() {
            Ok(session)
                if previous
                    .as_ref()
                    .map_or(true, |old| !connection.is_current_session(old)) =>
            {
                session
            }
            _ => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        previous = Some(session.clone());
        let grants = policies.get(&session.peer_identity()).cloned();
        let mut stream =
            NearlinkStream::open(SessionLink::new(session.clone())).map_err(|e| e.to_string())?;
        stream.set_send_timeout(10_000);
        let mut stream = Stream::Sdk(stream);
        let result = runtime.block_on(serve_channel(
            &mut stream, session.peer_identity(), grants, development.clone(),
            identity_dir.clone(), update_store.clone(), activity.clone(),
            || !stop.load(Ordering::Relaxed) && connection.is_current_session(&session),
            || false,
        ));
        if let Err(error) = result {
            eprintln!("NearDesk Agent session ended: {error}");
        }
    }
    connection.stop();
    Ok(())
}

/// Uses a kernel lock shared by CLI and client startup; crashes cannot leave a stale lock.
pub fn run_configured_host(path: &Path, stop: &AtomicBool) -> Result<(), String> {
    run_host_at(path, None, None, stop)
}

/// The desktop client owns its update directory even when Agent configuration or
/// identity keys live elsewhere. Do not infer the product's update store from a key path.
pub fn run_client_host(path: &Path, update_base: &Path, update_store: &Path, activity: Option<OperationGuardFactory>, stop: &AtomicBool) -> Result<(), String> {
    run_host_at(path, Some((update_base, update_store)), activity, stop)
}

fn run_host_at(path: &Path, update_paths: Option<(&Path, &Path)>, activity: Option<OperationGuardFactory>, stop: &AtomicBool) -> Result<(), String> {
    let (config, settings) = development::load(path)?;
    let identity = config
        .identity_file
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let _lock = lock::acquire(&identity.with_extension("agent-host.lock"))?;
    serve_development_host(config, settings, update_paths, activity, stop)
}

// Both Agent carriers share application semantics. Desktop/video/port-forward paths do not.
async fn serve_channel(
    stream: &mut Stream,
    peer: [u8; 32],
    grants: Option<Arc<Grants>>,
    development: Arc<development::Development>,
    identity_dir: PathBuf,
    update_store: PathBuf,
    activity: Option<OperationGuardFactory>,
    active: impl Fn() -> bool,
    maintenance: impl Fn() -> bool,
) -> Result<(), String> {
    let mut upload: Option<transfer::Upload> = None;
    let mut check_idle = Instant::now();
    while active() {
        // Between requests a cached Agent channel has no user operation to protect.
        // A multi-file release stays one transfer until its final receipt is sent.
        if upload.is_none() && Instant::now() >= check_idle {
            if maintenance() { return Ok(()); }
            check_idle = Instant::now() + Duration::from_secs(1);
        }
        let message = match tokio::time::timeout(Duration::from_millis(100), receive(stream)).await {
            Err(_) => continue,
            Ok(message) => message?,
        };
        match message {
            Message::Ping => send(stream, &Message::Pong).await?,
            Message::Call { request } => {
                let response = if let Some(grants) = grants.clone() {
                    if request.domain == "development" {
                        let development = development.clone();
                        tokio::task::spawn_blocking(move || development.respond(peer, &request))
                            .await.map_err(|e| e.to_string())?
                    } else if request.domain == "update" {
                        // Reading this machine's update state is not a grantable fleet
                        // capability: like a push, it is available to any controller paired
                        // with this host, and it only reads local files.
                        let base = identity_dir.clone();
                        let store = update_store.clone();
                        tokio::task::spawn_blocking(move || update_state::respond(&base, &store, &request))
                            .await.map_err(|e| e.to_string())?
                    } else {
                        let activity = activity.clone();
                        tokio::task::spawn_blocking(move || {
                            let _operation = if request.domain == "term" {
                                match enter_operation(&activity) {
                                    Ok(guard) => guard,
                                    Err(error) => return Response::error("host_busy", error),
                                }
                            } else { None };
                            match grants.backends.dispatch(&request.domain, &request.op, &request.args) {
                                Ok(data) => Response::success(data), Err(e) => Response::failure(e),
                            }
                        }).await.map_err(|e| e.to_string())?
                    }
                } else { Response::error("unauthorized_peer", "controller has no grant on this host") };
                send(stream, &Message::Reply { response }).await?;
            }
            Message::Get { path, offset, prefix_sha256, max_bytes } => {
                let roots = grants.as_ref().and_then(|g| g.roots.clone());
                let result = tokio::select! {
                    _ = async {
                        while active() {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    } => return Err("file session closed or replaced".to_owned()),
                    result = tokio::time::timeout(Duration::from_secs(600),
                        transfer::send_file(stream, roots, path, offset, prefix_sha256, max_bytes)) =>
                        result.map_err(|_| "file transfer deadline elapsed".to_owned()).and_then(|r| r),
                };
                if let Err(message) = result { send(stream, &Message::Error { message }).await?; }
            }
            Message::Upload { destination, size, sha256 } => {
                let roots = development.roots(&peer);
                if roots.is_empty() {
                    send(stream, &Message::Error { message: "file upload is not granted to this controller".into() }).await?;
                    continue;
                }
                let result = tokio::select! {
                    _ = async {
                        while active() {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    } => return Err("artifact session closed or replaced".into()),
                    result = tokio::time::timeout(Duration::from_secs(600),
                        upload::accept(stream, roots, peer, destination, size, sha256)) =>
                        result.map_err(|_| "artifact transfer deadline elapsed".to_owned()).and_then(|r| r),
                };
                if let Err(message) = result {
                    send(stream, &Message::Error { message }).await?;
                }
            }
            Message::PutObject { release, size, sha256 } => {
                if grants.is_none() {
                    send(stream, &Message::Error { message: "plugin push requires a paired controller".into() }).await?;
                    continue;
                }
                let result = tokio::select! {
                    _ = async {
                        while active() { tokio::time::sleep(Duration::from_millis(100)).await; }
                    } => Err("plugin session closed or replaced".to_owned()),
                    result = tokio::time::timeout(Duration::from_secs(120),
                        plugin_transfer::receive_object(stream, &identity_dir, update_store.clone(), &mut upload, release, size, sha256)) =>
                        result.map_err(|_| "plugin push deadline elapsed".to_owned()).and_then(|r| r),
                };
                if let Err(message) = result { send(stream, &Message::Error { message }).await?; }
            }
            Message::Put { release, path, size, sha256 } => {
                // A paired controller may hand this machine a candidate release. It gains
                // no authority to make it a release: the arrival is adopted only after the
                // pinned signature verifies, so the channel carries bytes, not trust.
                if grants.is_none() {
                    send(stream, &Message::Error { message: "push is only accepted from a paired controller".into() }).await?;
                    continue;
                }
                let result = tokio::select! {
                    _ = async {
                        while active() {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    } => Err("push session closed or replaced".to_owned()),
                    result = tokio::time::timeout(Duration::from_secs(600),
                        transfer::receive_file(stream, &identity_dir, &mut upload, release, path, size, sha256)) =>
                        result.map_err(|_| "push deadline elapsed".to_owned()).and_then(|r| r),
                };
                // Keep the session after a refusal: the stream queues frames and transmits
                // them asynchronously, so ending the session here would drop the Error the
                // peer is waiting for and turn a clean refusal into a timeout.
                if let Err(message) = result {
                    send(stream, &Message::Error { message }).await?;
                }
            }
            Message::PutDone { release } => {
                let result = match upload.take() {
                    Some(active) if active.release() == release => active.finish(),
                    _ => Err("push completion does not match an open release".to_owned()),
                };
                match result {
                    Ok(()) => send(stream, &Message::Received).await?,
                    Err(message) => send(stream, &Message::Error { message }).await?,
                }
            }
            _ => return Err("unexpected client frame".to_owned()),
        }
    }
    Ok(())
}
