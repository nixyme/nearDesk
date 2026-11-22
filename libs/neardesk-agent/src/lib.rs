//! NearDesk's optional Agent mode. It is embedded in the normal client, runs as the signed-in
//! user, and reuses the exact reliable stream source used by desktop/file-transfer sessions.
//! No GUI, codec, background service or AI installation is required by this library.

pub type ResultType<T> = anyhow::Result<T>;
// The desktop transport exposes more API than this headless adapter needs.
#[allow(dead_code)]
#[path = "../../hbb_common/src/bytes_codec.rs"]
mod bytes_codec;
pub mod cli;
mod files;
mod lock;
mod release;
#[allow(dead_code)]
#[path = "../../hbb_common/src/nearlink_stream.rs"]
mod reliable;
mod rollout;
mod tools;
mod transfer;
mod update_state;

use nearlink_fleet::{
    access::parse_public_key,
    agent::Agent,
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
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

pub use release::ReleaseTools;
pub use tools::Collection;
type Stream = NearlinkStream<SessionLink>;

/// How long a freshly established link may take to be answered by the peer's agent.
const SESSION_READY_TIMEOUT: Duration = Duration::from_secs(2);

struct SessionLink(Session);
impl PacketLink for SessionLink {
    fn send(&self, bytes: &[u8]) -> Result<(), String> {
        self.0.send(bytes)
    }
    fn recv(&self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        self.0.recv(timeout)
    }
    fn local_addr(&self) -> SocketAddr {
        self.0.local_addr()
    }
    fn metrics(&self) -> nearlink_engine::LinkMetrics {
        let m = self.0.metrics();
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
        let mut hub = FleetHub::new(4);
        let mut peers = BTreeMap::new();
        for (name, config) in self.connection.peers {
            let peer = Arc::new(Remote {
                local_id: self.connection.local_id.clone(),
                peer_id: config.peer_id,
                key: parse_public_key(&config.public_key)?,
                identity: identity.clone(),
                server: self.connection.signaling_server,
                connect_timeout: Duration::from_millis(self.connection.connect_timeout_ms),
                session: Mutex::new(None),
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
    connection: Connection,
    runtime: tokio::runtime::Runtime,
}
impl Drop for PeerSession {
    fn drop(&mut self) {
        self.connection.stop();
    }
}

struct Remote {
    local_id: String,
    peer_id: String,
    key: [u8; 32],
    identity: Identity,
    server: SocketAddr,
    connect_timeout: Duration,
    session: Mutex<Option<PeerSession>>,
}

impl Remote {
    fn connect(&self, timeout: Duration) -> Result<PeerSession, String> {
        let deadline = Instant::now() + timeout.min(self.connect_timeout);
        let mut last_error = "direct connection timed out".to_owned();
        while Instant::now() < deadline {
            // The listener may still be retiring the previous socket. Re-resolve between
            // bounded dial attempts; no application command has been sent at this point.
            let budget = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(4));
            let connection = match Connection::connect_by_id(
                self.local_id.as_str(),
                self.peer_id.as_str(),
                self.server,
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
                NearlinkStream::open(SessionLink(session)).map_err(|e| e.to_string())?;
            stream.set_send_timeout(30_000);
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
                connection,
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
        let started = Instant::now();
        let mut guard = self
            .session
            .lock()
            .map_err(|_| "peer session lock poisoned")?;
        if guard
            .as_ref()
            .map_or(false, |s| s.connection.state() != LinkState::Direct)
        {
            *guard = None;
        }
        if guard.is_none() {
            *guard = Some(self.connect(timeout)?);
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
        self.with_session(timeout, |session, left| {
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
    // A push lands beside this host's identity, which for the client is the same configuration
    // directory the update worker scans for updates-incoming.
    let identity_dir = config
        .identity_file
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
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
            NearlinkStream::open(SessionLink(session.clone())).map_err(|e| e.to_string())?;
        stream.set_send_timeout(10_000);
        // An unfinished push from a dead session is discarded when this value is dropped: the
        // release is only published by PutDone.
        let mut upload: Option<transfer::Upload> = None;
        // A disconnected peer cannot hold a file sender indefinitely: admission and the
        // session both have deadlines. All replies remain on this exact Session object.
        let result = runtime.block_on(async {
            while !stop.load(Ordering::Relaxed) && connection.is_current_session(&session) {
                let message = match tokio::time::timeout(Duration::from_millis(100), receive(&mut stream)).await {
                    Err(_) => continue,
                    Ok(message) => message?,
                };
                match message {
                    Message::Ping => send(&mut stream, &Message::Pong).await?,
                    Message::Call { request } => {
                        let response = if let Some(grants) = grants.clone() {
                            if request.domain == "update" {
                                // Reading this machine's update state is not a grantable fleet
                                // capability: like a push, it is available to any controller paired
                                // with this host, and it only reads local files.
                                let base = identity_dir.clone();
                                tokio::task::spawn_blocking(move || update_state::respond(&base, &request))
                                    .await.map_err(|e| e.to_string())?
                            } else {
                                tokio::task::spawn_blocking(move || match grants.backends.dispatch(&request.domain, &request.op, &request.args) {
                                    Ok(data) => Response::success(data), Err(e) => Response::failure(e),
                                }).await.map_err(|e| e.to_string())?
                            }
                        } else { Response::error("unauthorized_peer", "controller has no grant on this host") };
                        send(&mut stream, &Message::Reply { response }).await?;
                    }
                    Message::Get { path, offset, prefix_sha256, max_bytes } => {
                        let roots = grants.as_ref().and_then(|g| g.roots.clone());
                        let result = tokio::select! {
                            _ = async {
                                while !stop.load(Ordering::Relaxed) && connection.is_current_session(&session) {
                                    tokio::time::sleep(Duration::from_millis(100)).await;
                                }
                            } => return Err("file session closed or replaced".to_owned()),
                            result = tokio::time::timeout(Duration::from_secs(600),
                                transfer::send_file(&mut stream, roots, path, offset, prefix_sha256, max_bytes)) =>
                                result.map_err(|_| "file transfer deadline elapsed".to_owned()).and_then(|r| r),
                        };
                        if let Err(message) = result { send(&mut stream, &Message::Error { message }).await?; }
                    }
                    Message::Put { release, path, size, sha256 } => {
                        // A paired controller may hand this machine a candidate release. It gains
                        // no authority to make it a release: the arrival is adopted only after the
                        // pinned signature verifies, so the channel carries bytes, not trust.
                        if grants.is_none() {
                            send(&mut stream, &Message::Error { message: "push is only accepted from a paired controller".into() }).await?;
                            continue;
                        }
                        let result = tokio::select! {
                            _ = async {
                                while !stop.load(Ordering::Relaxed) && connection.is_current_session(&session) {
                                    tokio::time::sleep(Duration::from_millis(100)).await;
                                }
                            } => Err("push session closed or replaced".to_owned()),
                            result = tokio::time::timeout(Duration::from_secs(600),
                                transfer::receive_file(&mut stream, &identity_dir, &mut upload, release, path, size, sha256)) =>
                                result.map_err(|_| "push deadline elapsed".to_owned()).and_then(|r| r),
                        };
                        // Keep the session after a refusal: the stream queues frames and transmits
                        // them asynchronously, so ending the session here would drop the Error the
                        // peer is waiting for and turn a clean refusal into a timeout.
                        if let Err(message) = result {
                            send(&mut stream, &Message::Error { message }).await?;
                        }
                    }
                    Message::PutDone { release } => {
                        let result = match upload.take() {
                            Some(active) if active.release() == release => active.finish(),
                            _ => Err("push completion does not match an open release".to_owned()),
                        };
                        match result {
                            Ok(()) => send(&mut stream, &Message::Received).await?,
                            Err(message) => send(&mut stream, &Message::Error { message }).await?,
                        }
                    }
                    _ => return Err("unexpected client frame".to_owned()),
                }
            }
            Ok::<_, String>(())
        });
        if let Err(error) = result {
            eprintln!("NearDesk Agent session ended: {error}");
        }
    }
    connection.stop();
    Ok(())
}

/// Uses a kernel lock shared by CLI and client startup; crashes cannot leave a stale lock.
pub fn run_configured_host(path: &Path, stop: &AtomicBool) -> Result<(), String> {
    let config = HostConfig::from_file(path)?;
    let identity = config
        .identity_file
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let _lock = lock::acquire(&identity.with_extension("agent-host.lock"))?;
    serve_host(config, stop)
}
