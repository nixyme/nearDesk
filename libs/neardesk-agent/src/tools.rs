use crate::{files::Landing, transfer, Remote};
use nearlink_fleet::{agent::AgentTools, FleetLink, Request};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

const MAX_PEERS: usize = 32;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Collection {
    /// Exact program already granted on the laptop; args are passed individually.
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub cwd: Option<String>,
    /// The command must create/refresh this closed archive or log before it exits successfully.
    pub result_path: String,
    #[serde(default = "command_timeout")]
    pub timeout_ms: u64,
}
fn command_timeout() -> u64 {
    60_000
}
fn transfer_timeout() -> u64 {
    300_000
}
fn max_bytes() -> u64 {
    4 * 1024 * 1024 * 1024
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Download {
    peer: String,
    path: String,
    destination: PathBuf,
    #[serde(default = "transfer_timeout")]
    timeout_ms: u64,
    #[serde(default = "max_bytes")]
    max_bytes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Collect {
    peer: String,
    collection: String,
    destination: PathBuf,
    #[serde(default = "transfer_timeout")]
    timeout_ms: u64,
    #[serde(default = "max_bytes")]
    max_bytes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PushRelease {
    peers: Vec<String>,
    /// Absolute path of a locally signed release directory (manifest.json + objects/<sha256>).
    release: PathBuf,
    #[serde(default = "transfer_timeout")]
    timeout_ms: u64,
}

pub(super) struct FileTools {
    peers: BTreeMap<String, Arc<Remote>>,
    root: PathBuf,
    collections: BTreeMap<String, Collection>,
}

impl FileTools {
    pub(super) fn new(
        peers: BTreeMap<String, Arc<Remote>>,
        root: PathBuf,
        collections: BTreeMap<String, Collection>,
    ) -> Result<Self, String> {
        for collection in collections.values() {
            if collection.program.is_empty()
                || collection.result_path.is_empty()
                || !(100..=600_000).contains(&collection.timeout_ms)
            {
                return Err("collection program, result_path or timeout is invalid".into());
            }
        }
        Ok(Self {
            peers,
            root,
            collections,
        })
    }

    fn download(&self, args: Download) -> Result<Value, String> {
        if !(100..=600_000).contains(&args.timeout_ms) || args.max_bytes == 0 {
            return Err("timeout_ms must be 100..600000 and max_bytes must be positive".into());
        }
        let peer = self.peers.get(&args.peer).ok_or("unknown peer")?;
        let source = format!("{}:{}", hex::encode(peer.key), args.path);
        let landing = Landing::open(&self.root, &args.destination, &source)?;
        peer.download(
            &args.path,
            landing,
            args.max_bytes,
            Duration::from_millis(args.timeout_ms),
        )
    }

    fn collect(&self, args: Collect) -> Result<Value, String> {
        let peer = self.peers.get(&args.peer).ok_or("unknown peer")?;
        let collection = self
            .collections
            .get(&args.collection)
            .ok_or("unknown collection profile")?;
        // Validate and reserve the local destination before invoking the remote command.
        let source = format!("{}:{}", hex::encode(peer.key), collection.result_path);
        let landing = Landing::open(&self.root, &args.destination, &source)?;
        if landing.offset != 0 {
            return Err("partial collection exists: use fleet_download_file to resume without rerunning collection".into());
        }
        if !(100..=600_000).contains(&args.timeout_ms) || args.max_bytes == 0 {
            return Err("invalid transfer timeout or size limit".into());
        }
        let result = peer
            .call(
                &Request::new(
                    "term",
                    "exec",
                    json!({"program":collection.program,
            "args":collection.args, "cwd":collection.cwd, "timeout_ms":collection.timeout_ms}),
                ),
                Duration::from_millis(collection.timeout_ms + 10_000),
            )
            .map_err(|e| e.to_string())?;
        if !result.ok {
            return Err(format!("collection was refused: {:?}", result.error));
        }
        let command = result.data.unwrap_or(Value::Null);
        if command["timed_out"] != false || command["exit_code"] != 0 {
            return Err(format!(
                "collection command failed; no old artifact downloaded: {command}"
            ));
        }
        let mut delivered = peer.download(
            &collection.result_path,
            landing,
            args.max_bytes,
            Duration::from_millis(args.timeout_ms),
        )?;
        delivered["collection"] = json!(args.collection);
        delivered["peer"] = json!(args.peer);
        delivered["command"] = command;
        Ok(delivered)
    }

    /// Copies one release to every named peer and reports one row per peer.
    ///
    /// The matrix is returned whole: an unreachable peer is a row with arrived=false, not a tool
    /// error that hides whether the other peers received the release.
    fn push(&self, args: PushRelease) -> Result<Value, String> {
        if args.peers.is_empty()
            || args.peers.len() > MAX_PEERS
            || args.peers.iter().any(String::is_empty)
        {
            return Err(format!(
                "peers must contain 1..{MAX_PEERS} explicit device names"
            ));
        }
        if !(100..=600_000).contains(&args.timeout_ms) {
            return Err("timeout_ms must be between 100 and 600000".into());
        }
        let (release, files) =
            transfer::release_files(&args.release).map_err(|error| format!("release: {error}"))?;
        let bytes: u64 = files.iter().map(|file| file.size).sum();
        let mut requested: Vec<&String> = Vec::new();
        let mut outcomes = Vec::new();
        let mut succeeded = 0usize;
        for peer in &args.peers {
            if requested.contains(&peer) {
                continue;
            }
            requested.push(peer);
            let row = match self.peers.get(peer) {
                None => json!({"peer": peer, "arrived": false, "files": 0, "bytes": 0,
                    "error": "not_registered"}),
                Some(remote) => {
                    match remote.upload(&release, &files, Duration::from_millis(args.timeout_ms)) {
                        Ok(receipt) => {
                            succeeded += 1;
                            let mut row = receipt;
                            row["peer"] = json!(peer);
                            row
                        }
                        Err(error) => json!({"peer": peer, "arrived": false, "files": 0,
                            "bytes": 0, "error": error}),
                    }
                }
            };
            outcomes.push(row);
        }
        let failed = outcomes.len() - succeeded;
        Ok(json!({
            "release": release,
            "source": args.release.display().to_string(),
            "files": files.len(),
            "bytes": bytes,
            "outcomes": outcomes,
            "succeeded": succeeded,
            "failed": failed,
        }))
    }
}

impl AgentTools for FileTools {
    fn definitions(&self) -> Vec<Value> {
        let properties = json!({"peer":{"type":"string"}, "path":{"type":"string"},
            "destination":{"type":"string","description":"Absolute desktop path under configured download_root; never overwrites an existing file."},
            "timeout_ms":{"type":"integer","minimum":100,"maximum":600000},
            "max_bytes":{"type":"integer","minimum":1}});
        let mut collection = properties.clone();
        if let Some(map) = collection.as_object_mut() {
            map.remove("path");
            map.insert(
                "collection".into(),
                json!({"type":"string","enum":self.collections.keys().collect::<Vec<_>>() }),
            );
        }
        let push = json!({
            "peers":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":MAX_PEERS},
            "release":{"type":"string","description":"Absolute path of a local signed release directory; manifest.json and objects/<sha256> are copied byte for byte."},
            "timeout_ms":{"type":"integer","minimum":100,"maximum":600000},
        });
        vec![
            json!({"name":"fleet_download_file","description":"Download a complete binary file/log archive over the authenticated direct stream. Verify SHA-256 and size; interrupted downloads resume from the same destination. Returns the local path for analysis, not file bytes.",
                "inputSchema":{"type":"object","properties":properties,"required":["peer","path","destination"],"additionalProperties":false}}),
            json!({"name":"fleet_collect_logs","description":"Run one explicitly configured collection command on the laptop, then download and verify its resulting log/archive. If interrupted after collection, resume with fleet_download_file instead of rerunning the command.",
                "inputSchema":{"type":"object","properties":collection,"required":["peer","collection","destination"],"additionalProperties":false}}),
            json!({"name":"fleet_push_release","description":"Copy a locally signed release directory (manifest.json + objects/<sha256>) into the updates-incoming inbox of each selected peer over the authenticated direct stream. The receiver verifies every file's SHA-256, refuses a release that is already there, and renames the release into place only after every file arrived. This tool neither signs nor verifies: trust comes from the publisher signature the receiver checks, not from the transfer channel. Returns one row per peer; inspect arrived on each row instead of assuming the whole call succeeded.",
                "inputSchema":{"type":"object","properties":push,"required":["peers","release"],"additionalProperties":false}}),
        ]
    }

    fn call(&self, name: &str, args: &Value) -> Option<Result<Value, String>> {
        match name {
            "fleet_download_file" => Some(
                serde_json::from_value(args.clone())
                    .map_err(|e| e.to_string())
                    .and_then(|args| self.download(args)),
            ),
            "fleet_collect_logs" => Some(
                serde_json::from_value(args.clone())
                    .map_err(|e| e.to_string())
                    .and_then(|args| self.collect(args)),
            ),
            "fleet_push_release" => Some(
                serde_json::from_value(args.clone())
                    .map_err(|e| e.to_string())
                    .and_then(|args| self.push(args)),
            ),
            _ => None,
        }
    }
}
