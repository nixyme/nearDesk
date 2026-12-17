use super::{config_bytes, Connector, Peer};
use crate::{receive, send, Message, Remote, Route, Stream};
use nearlink_fleet::{access::parse_public_key, backends::sys::SysBackend, Backend, FleetLink, Policy, Request, Response};
use nearlink_sdk::Identity;
use serde_json::Value;
use std::{path::PathBuf, sync::{Arc, Mutex}, time::Duration};

#[derive(Clone)]
pub struct ContactInfoAccess {
    policy_file: PathBuf,
    allowed: Arc<dyn Fn([u8; 32]) -> bool + Send + Sync>,
}

impl ContactInfoAccess {
    pub fn new(policy_file: PathBuf, allowed: impl Fn([u8; 32]) -> bool + Send + Sync + 'static) -> Self {
        Self {policy_file, allowed: Arc::new(allowed)}
    }

    pub(in crate) async fn permits(&self, key: [u8; 32]) -> bool {
        let access = self.clone();
        tokio::task::spawn_blocking(move || {
            let policy = config_bytes(&access.policy_file).ok()
                .and_then(|raw| serde_json::from_slice::<Policy>(&raw).ok());
            policy.is_some_and(|p| p.sys.is_some()) && (access.allowed)(key)
        }).await.unwrap_or(false)
    }
}

/// UI contacts use a short-lived read-only connection. The file and release handlers
/// are reachable only on the separately configured controller path.
pub(super) async fn serve(stream: &mut Stream, peer: [u8; 32], access: &ContactInfoAccess) -> Result<(), String> {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut message = receive(stream).await?;
        if matches!(message, Message::Ping) {
            send(stream, &Message::Pong).await?;
            message = receive(stream).await?;
        }
        let response = match message {
            Message::Call { request } if request.domain == "sys" && request.op == "info"
                && access.permits(peer).await => {
                SysBackend::new().handle("info", &Value::Null).map(Response::success).unwrap_or_else(Response::failure)
            }
            Message::Call { .. } => Response::error("denied", "contact has no grant for this operation"),
            _ => return send(stream, &Message::Error {message:"read-only contact connection".into()}).await,
        };
        send(stream, &Message::Reply {response}).await
    }).await.map_err(|_| "contact information request timed out".to_owned())?
}

pub fn query(peer: Peer, identity: Identity, connector: Connector) -> Result<Value, String> {
    let timeout = Duration::from_secs(10);
    let remote = Remote {key:parse_public_key(&peer.public_key)?, route:Route::Native {peer, connector},
        identity, connect_timeout:timeout, session:Mutex::new(None), control:Mutex::new(None)};
    let reply = remote.call(&Request::new("sys", "info", Value::Null), timeout).map_err(|e| e.to_string())?;
    if let Some(error) = reply.error { return Err(error.message); }
    reply.data.filter(|_| reply.ok).ok_or_else(|| "missing system information".into())
}
