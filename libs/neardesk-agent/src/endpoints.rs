//! One target resolver for commands, observations and resumable session artifacts.
//! Resolving a client never connects; dispatch never replays an action after a lost reply.
use crate::{host_tools::Local, Remote};
use nearlink_fleet::{CallError, FleetLink, Request};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fmt, sync::Arc, time::Duration};

pub(crate) struct Hosts<'a> {
    peers: &'a BTreeMap<String, Arc<Remote>>,
    local: Option<&'a Local>,
}
impl<'a> Hosts<'a> {
    pub fn new(peers: &'a BTreeMap<String, Arc<Remote>>, local: Option<&'a Local>) -> Self {
        Self { peers, local }
    }

    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = self.peers.keys().cloned().collect();
        if self.local.is_some() { names.insert(0, "local".into()); }
        names
    }

    pub fn resolve(&self, name: &str) -> Result<Endpoint<'a>, Failure> {
        if name == "local" {
            if let Some(local) = self.local { return Ok(Endpoint::Local(local)); }
        }
        self.peers.get(name).map(|peer| Endpoint::Remote(peer.as_ref())).ok_or(Failure::NotRegistered)
    }
}

pub(crate) enum Endpoint<'a> {
    Local(&'a Local),
    Remote(&'a Remote),
}
impl Endpoint<'_> {
    pub fn identity(&self) -> String {
        match self {
            Self::Local(local) => local.identity().to_owned(),
            Self::Remote(peer) => hex::encode(peer.key),
        }
    }
    pub fn peer_id(&self) -> Option<&str> {
        match self {
            Self::Local(_) => None,
            Self::Remote(remote) => Some(match &remote.route {
                crate::Route::Native { peer, .. } => &peer.id,
                crate::Route::Sdk { peer_id, .. } => peer_id,
            }),
        }
    }
    pub fn execution(&self) -> &'static str {
        match self { Self::Local(_) => "local", Self::Remote(_) => "remote" }
    }
    pub fn connectivity_after_reply(&self) -> &'static str {
        match self { Self::Local(_) => "local", Self::Remote(_) => "reachable" }
    }

    pub fn call(&self, operation: &str, args: Value, budget: Duration) -> Result<Value, Failure> {
        if budget < Duration::from_millis(1) { return Err(Failure::Deadline); }
        match self {
            Self::Local(local) => local.call(operation, &args).map_err(Failure::Local),
            Self::Remote(peer) => {
                let response = peer.call(&Request::new("development", operation, args), budget)
                    .map_err(Failure::Transport)?;
                if !response.ok {
                    return Err(match response.error {
                        Some(error) => Failure::Refused { code: error.code, message: error.message },
                        None => Failure::Refused { code: "remote_error".into(), message: "peer refused the request".into() },
                    });
                }
                response.data.ok_or(Failure::MissingResult)
            }
        }
    }
}

#[derive(Debug)]
pub(crate) enum Failure {
    NotRegistered,
    Deadline,
    Local(String),
    Transport(CallError),
    Refused { code: String, message: String },
    MissingResult,
}
impl Failure {
    pub fn row(&self) -> Value {
        let (status, connectivity) = match self {
            Self::NotRegistered => ("not_registered", "not_registered"),
            Self::Deadline => ("deadline_exceeded", "unknown"),
            Self::Local(_) => ("local_error", "local"),
            Self::Transport(_) => ("transport_error", "unknown"),
            Self::Refused { .. } => ("remote_error", "reachable"),
            Self::MissingResult => ("invalid_response", "reachable"),
        };
        let code = match self { Self::Refused { code, .. } => code.as_str(), _ => status };
        let message = match self { Self::Refused { message, .. } => message.clone(), _ => self.to_string() };
        json!({"status":status,"connectivity":connectivity,"error":{"code":code,"message":message},"diagnostic":crate::diagnostics::diagnosis(self)})
    }
}
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRegistered => f.write_str("host is not configured"),
            Self::Deadline => f.write_str("query deadline elapsed before dispatch"),
            Self::Local(error) => f.write_str(error),
            Self::Transport(error) => write!(f, "{error}"),
            Self::Refused { code, message } => write!(f, "{code}: {message}"),
            Self::MissingResult => f.write_str("peer returned no query result"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_and_transport_loss_are_different_facts() {
        let refused = Failure::Refused { code: "forbidden".into(), message: "device not granted".into() }.row();
        assert_eq!(refused["connectivity"], "reachable");
        assert_eq!(refused["error"]["code"], "forbidden");
        let lost = Failure::Transport(CallError::Link("reply lost".into())).row();
        assert_eq!(lost["connectivity"], "unknown");
        assert_eq!(lost["status"], "transport_error");
        assert_eq!(Failure::MissingResult.row()["status"], "invalid_response");
    }
}
