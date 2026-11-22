use crate::{
    files::Landing,
    release::{self, BuildRequest, ReleaseRuntime, SignRequest, StatusRequest},
    rollout::{self, FleetDeployer},
    transfer, Remote,
};
use nearlink_fleet::{agent::AgentTools, CallError, FleetLink, Request};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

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
fn state_timeout() -> u64 {
    30_000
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateStateQuery {
    peers: Vec<String>,
    #[serde(default = "state_timeout")]
    timeout_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RolloutRequest {
    peers: Vec<String>,
    /// Absolute path of a locally signed release directory (manifest.json + objects/<sha256>).
    release: PathBuf,
    /// The machine that goes first; defaults to the first entry of peers.
    canary: Option<String>,
    /// Groups after the canary, in order; defaults to one wave with every remaining peer.
    waves: Option<Vec<Vec<String>>>,
    #[serde(default = "transfer_timeout")]
    timeout_ms: u64,
}

pub(super) struct FileTools {
    peers: BTreeMap<String, Arc<Remote>>,
    root: PathBuf,
    collections: BTreeMap<String, Collection>,
    release: Option<ReleaseRuntime>,
    session: String,
}

impl FileTools {
    pub(super) fn new(
        peers: BTreeMap<String, Arc<Remote>>,
        root: PathBuf,
        collections: BTreeMap<String, Collection>,
        release: Option<ReleaseRuntime>,
        session: String,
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
            release,
            session,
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
        let total = outcomes.len();
        let audited_args = json!({
            "peers": &args.peers,
            "release": &release,
            "timeout_ms": args.timeout_ms,
        });
        let release_identity = json!({"name": &release});
        let mut result = json!({
            "release": release,
            "source": args.release.display().to_string(),
            "files": files.len(),
            "bytes": bytes,
            "outcomes": outcomes,
            "succeeded": succeeded,
            "failed": failed,
        });
        let outcome = if failed == 0 {
            json!({"ok": true})
        } else {
            json!({"ok": false, "error": format!("{failed} of {total} peers did not receive the release")})
        };
        let peers_outcomes = result["outcomes"].clone();
        if let Some(audit_error) = self.audit(
            "push",
            audited_args,
            outcome,
            release_identity,
            Some(peers_outcomes),
        ) {
            result["audit_error"] = json!(audit_error);
        }
        Ok(result)
    }

    /// Reads each named peer's update state and reports one row per peer.
    ///
    /// This is a read-only matrix: a peer that is down, refuses the request, or has no update
    /// store is a row, not a tool error that would hide the other peers.
    fn update_state(&self, args: UpdateStateQuery) -> Result<Value, String> {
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
        let timeout = Duration::from_millis(args.timeout_ms);
        let mut requested: Vec<&String> = Vec::new();
        let mut outcomes = Vec::new();
        let mut succeeded = 0usize;
        for peer in &args.peers {
            if requested.contains(&peer) {
                continue;
            }
            requested.push(peer);
            let row = match self.peers.get(peer) {
                None => json!({"peer": peer, "status": "not_registered", "elapsed_ms": 0}),
                Some(remote) => {
                    let started = Instant::now();
                    let mut row = match remote
                        .call(&Request::new("update", "state", Value::Null), timeout)
                    {
                        Ok(response) if response.ok => {
                            succeeded += 1;
                            json!({"peer": peer, "status": "ok",
                                "state": response.data.unwrap_or(Value::Null)})
                        }
                        Ok(response) => json!({"peer": peer, "status": "remote_error",
                            "error": response.error.map(|error| json!({
                                "code": error.code, "message": error.message,
                            })).unwrap_or_else(|| json!({
                                "code": "internal",
                                "message": "the peer reported failure without a code",
                            }))}),
                        Err(CallError::Timeout) => json!({"peer": peer, "status": "timeout"}),
                        Err(CallError::Link(detail)) => {
                            json!({"peer": peer, "status": "unreachable", "detail": detail})
                        }
                        Err(CallError::Protocol(detail)) => json!({"peer": peer,
                            "status": "unreachable", "detail": format!("protocol: {detail}")}),
                    };
                    row["elapsed_ms"] = json!(started.elapsed().as_millis() as u64);
                    row
                }
            };
            outcomes.push(row);
        }
        let failed = outcomes.len() - succeeded;
        Ok(json!({"outcomes": outcomes, "succeeded": succeeded, "failed": failed}))
    }

    /// Deploys one release with the fleet's canary/wave policy and returns its report verbatim.
    ///
    /// Only parameter and local release-directory errors are tool errors. A machine that cannot
    /// take the release or does not run it afterwards is a report row, so one bad gate cannot hide
    /// whether the other machines were reached (they are recorded as not attempted).
    fn rollout(&self, request: RolloutRequest) -> Result<Value, String> {
        if request.peers.is_empty()
            || request.peers.len() > MAX_PEERS
            || request.peers.iter().any(String::is_empty)
        {
            return Err(format!(
                "peers must contain 1..{MAX_PEERS} explicit device names"
            ));
        }
        if !(100..=600_000).contains(&request.timeout_ms) {
            return Err("timeout_ms must be between 100 and 600000".into());
        }
        let plan = rollout::plan(
            request.peers.clone(),
            request.canary.clone(),
            request.waves.clone(),
        )?;
        let (release, files) = transfer::release_files(&request.release)
            .map_err(|error| format!("release: {error}"))?;
        let (version, sequence) = rollout::release_identity(&request.release)?;
        let deployer = Arc::new(FleetDeployer::new(
            self.peers.clone(),
            release.clone(),
            files,
            version.clone(),
            sequence,
            Duration::from_millis(request.timeout_ms),
        ));
        let report = rollout::run(&plan, deployer, rollout::ROLLOUT_CONCURRENCY);
        let mut result = report.to_json();
        let audited_args = json!({
            "peers": &request.peers,
            "release": &release,
            "canary": &plan.canary,
            "waves": &plan.waves,
            "timeout_ms": request.timeout_ms,
        });
        let outcome = match report.stopped_at {
            None => json!({"ok": true}),
            Some(stage) => json!({
                "ok": false,
                "error": format!(
                    "rollout stopped at {}: {} of {} attempted peer(s) failed",
                    stage.label(),
                    report.failed().len(),
                    report.attempts().len(),
                ),
            }),
        };
        let peers_outcomes: Vec<Value> = report
            .attempts()
            .iter()
            .map(|attempt| attempt.to_json())
            .collect();
        let release_identity = json!({
            "name": &release,
            "version": &version,
            "sequence": sequence,
        });
        if let Some(audit_error) = self.audit(
            "rollout",
            audited_args,
            outcome,
            release_identity,
            Some(json!(peers_outcomes)),
        ) {
            result["audit_error"] = json!(audit_error);
        }
        Ok(result)
    }

    fn release_tools(&self) -> Result<&ReleaseRuntime, String> {
        self.release.as_ref().ok_or_else(|| {
            "not_configured: release tooling is not configured in this controller".to_owned()
        })
    }

    /// Appends one audit line. `None` means the action is not audited because the controller has
    /// no release tooling at all; a failed append is returned so the caller can surface it.
    fn audit(
        &self,
        action: &str,
        audited_args: Value,
        outcome: Value,
        release_identity: Value,
        peers_outcomes: Option<Value>,
    ) -> Option<String> {
        let tools = self.release.as_ref()?;
        let record = release::audit_record(
            &self.session,
            action,
            audited_args,
            outcome,
            release_identity,
            peers_outcomes,
        );
        release::append_audit(&tools.audit_file, &record).err()
    }

    fn release_sign(&self, request: SignRequest) -> Result<Value, String> {
        request.validate()?;
        let tools = self.release_tools()?;
        let Some(program) = tools.publish_program.as_deref() else {
            return Err("not_configured: release.publish_program is not configured".into());
        };
        let timeout = release::timeout(request.timeout_ms)?;
        let argv = release::sign_argv(tools, &request);
        let audited_args = release::sign_audit_args(tools, &request);
        let release_identity = release::sign_release(&request);
        match release::run_json_program(program, &argv, timeout) {
            Ok(mut output) => {
                let audit_error = self.audit(
                    "sign",
                    audited_args,
                    json!({"ok": true}),
                    release::with_digest(release_identity, &output),
                    None,
                );
                if let Some(audit_error) = audit_error {
                    output["audit_error"] = json!(audit_error);
                }
                Ok(output)
            }
            Err(error) => {
                let audit_error = self.audit(
                    "sign",
                    audited_args,
                    json!({"ok": false, "error": &error}),
                    release_identity,
                    None,
                );
                Err(release::with_audit_error(error, audit_error))
            }
        }
    }

    fn release_build(&self, request: BuildRequest) -> Result<Value, String> {
        let tools = self.release_tools()?;
        let Some(program) = tools.build_program.as_deref() else {
            return Err("not_configured: release.build_program is not configured".into());
        };
        let timeout = release::timeout(request.timeout_ms)?;
        let argv = release::build_argv(tools);
        let audited_args = release::build_audit_args(tools, request.timeout_ms);
        match release::run_json_program(program, &argv, timeout) {
            Ok(mut output) => {
                let audit_error = self.audit(
                    "build",
                    audited_args,
                    json!({"ok": true}),
                    release::with_digest(json!({}), &output),
                    None,
                );
                if let Some(audit_error) = audit_error {
                    output["audit_error"] = json!(audit_error);
                }
                Ok(output)
            }
            Err(error) => {
                let audit_error = self.audit(
                    "build",
                    audited_args,
                    json!({"ok": false, "error": &error}),
                    json!({}),
                    None,
                );
                Err(release::with_audit_error(error, audit_error))
            }
        }
    }

    fn release_status(&self, request: StatusRequest) -> Result<Value, String> {
        let tools = self.release_tools()?;
        release::status(&tools.audit_file, &request)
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
        let update_state = json!({
            "peers":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":MAX_PEERS},
            "timeout_ms":{"type":"integer","minimum":100,"maximum":600000,"default":30000},
        });
        let rollout = json!({
            "peers":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":MAX_PEERS},
            "release":{"type":"string","description":"Absolute path of a local signed release directory; manifest.json and objects/<sha256> are pushed byte for byte."},
            "canary":{"type":"string","description":"Peer that goes first; defaults to the first entry of peers."},
            "waves":{"type":"array","items":{"type":"array","items":{"type":"string"}},"description":"Groups after the canary, in order. Defaults to one wave with every remaining peer; explicit waves must cover each remaining peer exactly once."},
            "timeout_ms":{"type":"integer","minimum":100,"maximum":600000,"default":300000,"description":"Per-peer budget for the push and the wait for that machine to report running the release."},
        });
        let sign = json!({
            "source":{"type":"string","description":"Local path handed to the publisher unchanged."},
            "version":{"type":"string"},
            "sequence":{"type":"integer","minimum":1},
            "kind":{"type":"string","enum":["host","strategy","wasm-plugin"]},
            "timeout_ms":{"type":"integer","minimum":100,"maximum":600000,"default":600000},
        });
        let build = json!({
            "timeout_ms":{"type":"integer","minimum":100,"maximum":600000,"default":600000},
        });
        let status = json!({
            "limit":{"type":"integer","minimum":1,"maximum":200,"default":20},
        });
        vec![
            json!({"name":"fleet_download_file","description":"Download a complete binary file/log archive over the authenticated direct stream. Verify SHA-256 and size; interrupted downloads resume from the same destination. Returns the local path for analysis, not file bytes.",
                "inputSchema":{"type":"object","properties":properties,"required":["peer","path","destination"],"additionalProperties":false}}),
            json!({"name":"fleet_collect_logs","description":"Run one explicitly configured collection command on the laptop, then download and verify its resulting log/archive. If interrupted after collection, resume with fleet_download_file instead of rerunning the command.",
                "inputSchema":{"type":"object","properties":collection,"required":["peer","collection","destination"],"additionalProperties":false}}),
            json!({"name":"fleet_push_release","description":"Copy a locally signed release directory (manifest.json + objects/<sha256>) into the updates-incoming inbox of each selected peer over the authenticated direct stream. The receiver verifies every file's SHA-256, refuses a release that is already there, and renames the release into place only after every file arrived. This tool neither signs nor verifies: trust comes from the publisher signature the receiver checks, not from the transfer channel. Returns one row per peer; inspect arrived on each row instead of assuming the whole call succeeded. When release tooling is configured, every push is also appended to the local release audit log with the peer matrix; an append failure is reported as audit_error and does not change the push result.",
                "inputSchema":{"type":"object","properties":push,"required":["peers","release"],"additionalProperties":false}}),
            json!({"name":"fleet_update_state","description":"Read each selected peer's local update state: whether its update store is present, the active and staged release identity (sequence/digest, plus version when the stored signed manifest can be read), the runtime receipts that name a running release, and the directories waiting in updates-incoming or retired into accepted/rejected. The paths come from files next to that peer's agent identity; a missing store is not_configured and an unreadable file is unknown/null, never a guess. Every peer is a row, including an unknown name; this tool installs and changes nothing.",
                "inputSchema":{"type":"object","properties":update_state,"required":["peers"],"additionalProperties":false}}),
            json!({"name":"fleet_rollout","description":"Deploy one local signed release directory with the fleet's staged policy: the canary peer first, then waves in order, stopping at the first machine that does not end up running the release. deploy is the same push into updates-incoming as fleet_push_release; verify asks the machine for its update state and waits within the per-peer budget for a runtime receipt naming the release, because the client switches over asynchronously. Installed-but-not-running is a failure, never a success. Returns the orchestration report JSON directly: completed, stopped_at, attempted/succeeded/failed, not_attempted, and one stage row per group with each peer's installed and running versions or error. Peer failures stay in the report; only argument or local release-directory errors fail the tool. When release tooling is configured, the whole action is appended to the local release audit log (action=rollout) with every peer row.",
                "inputSchema":{"type":"object","properties":rollout,"required":["peers","release"],"additionalProperties":false}}),
            json!({"name":"fleet_release_sign","description":"Sign and publish one release component by running the configured local publisher with an argument vector; the agent never reads key material and never builds a shell command line. For kind=host the publisher itself runs the host boundary gate before signing: this tool neither performs nor skips that gate. The publisher's stdout must be exactly one JSON object, which becomes the tool result; a publisher refusal is an error with its stderr tail. A timeout means completion is unknown, so inspect the publication root before retrying. Reports not_configured without release.publish_program.",
                "inputSchema":{"type":"object","properties":sign,"required":["source","version","sequence","kind"],"additionalProperties":false}}),
            json!({"name":"fleet_release_build","description":"Build a release with the configured local build program and return its JSON result. timeout_ms is capped at 600000 because that is the MCP call limit, while a full host build normally takes longer: a timeout is reported honestly and the processes the build started may keep running, so inspect before retrying. Reports not_configured without release.build_program.",
                "inputSchema":{"type":"object","properties":build,"required":[],"additionalProperties":false}}),
            json!({"name":"fleet_release_status","description":"Read the append-only release audit log, newest record first: session, action, sanitized arguments, outcome, release identity and, for pushes, each peer's result. History is only appended; no tool can rewrite or delete it. Reports not_configured without release tooling.",
                "inputSchema":{"type":"object","properties":status,"required":[],"additionalProperties":false}}),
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
            "fleet_update_state" => Some(
                serde_json::from_value(args.clone())
                    .map_err(|e| e.to_string())
                    .and_then(|args| self.update_state(args)),
            ),
            "fleet_rollout" => Some(
                serde_json::from_value(args.clone())
                    .map_err(|e| e.to_string())
                    .and_then(|args| self.rollout(args)),
            ),
            "fleet_release_sign" => Some(
                serde_json::from_value(args.clone())
                    .map_err(|e| e.to_string())
                    .and_then(|request| self.release_sign(request)),
            ),
            "fleet_release_build" => Some(
                serde_json::from_value(args.clone())
                    .map_err(|e| e.to_string())
                    .and_then(|request| self.release_build(request)),
            ),
            "fleet_release_status" => Some(
                serde_json::from_value(args.clone())
                    .map_err(|e| e.to_string())
                    .and_then(|request| self.release_status(request)),
            ),
            _ => None,
        }
    }
}
