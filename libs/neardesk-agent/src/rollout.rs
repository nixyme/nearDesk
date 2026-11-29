//! The product half of a staged rollout: push one release, then ask each machine what it reports
//! running.
//!
//! The policy (canary first, waves in order, stop at the first bad gate) lives in
//! `nearlink_fleet::rollout`; this module supplies only the two operations that layer
//! needs. `deploy` reuses the push channel into `updates-incoming`; `verify` reuses the
//! read-only update state request. A machine that has not swapped yet is not healthy: the client
//! switches over asynchronously, so verification waits for a running receipt within the peer's
//! budget and then fails honestly instead of counting "installed, still on the old version" as
//! success.

use crate::{transfer::UploadFile, Remote};
use nearlink_fleet::{
    rollout::{DeployOutcome, Deployer, HealthOutcome, Plan, Rollout, RolloutReport},
    FleetLink, Request,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// One peer group is contacted at most this many machines at once.
pub(super) const ROLLOUT_CONCURRENCY: usize = 4;
const STATE_POLL: Duration = Duration::from_millis(500);
const MAX_STATE_QUERY: Duration = Duration::from_secs(10);
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// Pushes one release and verifies the machines that report running it.
pub(super) struct FleetDeployer {
    peers: BTreeMap<String, Arc<Remote>>,
    release: String,
    files: Vec<UploadFile>,
    version: String,
    sequence: u64,
    digest: String,
    /// End-to-end budget for one machine: the push and the wait for the swap start together.
    budget: Duration,
    started: Mutex<BTreeMap<String, Instant>>,
}

impl FleetDeployer {
    pub(super) fn new(
        peers: BTreeMap<String, Arc<Remote>>,
        release: String,
        files: Vec<UploadFile>,
        version: String,
        sequence: u64,
        digest: String,
        budget: Duration,
    ) -> Self {
        Self {
            peers,
            release,
            files,
            version,
            sequence,
            digest,
            budget,
            started: Mutex::new(BTreeMap::new()),
        }
    }

    /// Reads one peer's update state. The request is read-only and only crosses an already
    /// authenticated link; a refusal is reported as the reason verification cannot proceed.
    fn state(&self, peer: &str, timeout: Duration) -> Result<Value, String> {
        let remote = self
            .peers
            .get(peer)
            .ok_or_else(|| "not_registered".to_owned())?;
        let response = remote
            .call(&Request::new("update", "state", Value::Null), timeout)
            .map_err(|error| error.to_string())?;
        if !response.ok {
            let error = response
                .error
                .map(|error| format!("{}: {}", error.code, error.message))
                .unwrap_or_else(|| "the peer reported failure without a code".to_owned());
            return Err(format!("update state request refused: {error}"));
        }
        Ok(response.data.unwrap_or(Value::Null))
    }

    fn remaining(&self, peer: &str) -> Duration {
        let started = self
            .started
            .lock()
            .ok()
            .and_then(|started| started.get(peer).copied())
            .unwrap_or_else(Instant::now);
        started
            .checked_add(self.budget)
            .and_then(|deadline| deadline.checked_duration_since(Instant::now()))
            .unwrap_or_default()
    }

    fn wait_for_running(&self, peer: &str) -> HealthOutcome {
        let mut last_state: Option<Value> = None;
        let mut last_error: Option<String> = None;
        loop {
            let remaining = self.remaining(peer);
            if remaining.is_zero() {
                break;
            }
            match self.state(peer, remaining.min(MAX_STATE_QUERY)) {
                Ok(state) => {
                    if let Some(running) = running_version(&state, self.sequence, &self.version, &self.digest) {
                        return HealthOutcome::Healthy { version: running };
                    }
                    if let Some(verdict) = rejected_verdict(&state, &self.release) {
                        return HealthOutcome::Unhealthy {
                            reason: format!("the peer rejected the arrival: {verdict}"),
                        };
                    }
                    last_state = Some(state);
                    last_error = None;
                }
                Err(error) => last_error = Some(error),
            }
            let left = self.remaining(peer);
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(STATE_POLL));
        }
        let detail = match (&last_state, &last_error) {
            (Some(state), _) => format!("; last reported state: {}", summarise(state)),
            (None, Some(error)) => format!("; the update state request failed: {error}"),
            (None, None) => String::new(),
        };
        HealthOutcome::Unhealthy {
            reason: format!(
                "running {} (sequence {}) was not confirmed within {} ms of the deploy start{detail}",
                self.version,
                self.sequence,
                self.budget.as_millis()
            ),
        }
    }
}

impl Deployer for FleetDeployer {
    fn deploy(&self, peer: &str) -> DeployOutcome {
        match self.started.lock() {
            Ok(mut started) => {
                started.insert(peer.to_owned(), Instant::now());
            }
            Err(_) => {
                return DeployOutcome::Failed {
                    reason: "rollout bookkeeping lock is poisoned".into(),
                }
            }
        }
        let Some(remote) = self.peers.get(peer) else {
            return DeployOutcome::Failed {
                reason: "not_registered".into(),
            };
        };
        // Ask first whether the release is already there. A retried rollout must not report a
        // failed deploy for an artifact the machine already holds, and reading the state is also
        // what avoids a refused push (the receiver never replaces an arrival): a refusal ends the
        // file session, so reconnecting immediately can run into the listener retiring its
        // previous session. A machine whose state cannot be read is not skipped — it still gets
        // the push, because the push is what matters there.
        let arrived = self
            .state(peer, self.budget)
            .map(|state| arrival_present(&state, &self.release));
        if arrived == Ok(true) {
            return DeployOutcome::Installed {
                version: self.version.clone(),
            };
        }
        let remaining = self.remaining(peer);
        if remaining.is_zero() {
            return DeployOutcome::Failed {
                reason: format!(
                    "the peer budget of {} ms elapsed before the push",
                    self.budget.as_millis()
                ),
            };
        }
        // Arrival is what deploy claims; verification below still decides whether the machine
        // runs the release, and never treats an arrival alone as success.
        match remote.upload(&self.release, &self.files, remaining) {
            Ok(_) => DeployOutcome::Installed {
                version: self.version.clone(),
            },
            Err(error) => match arrived {
                Ok(_) => DeployOutcome::Failed { reason: error },
                Err(state_error) => DeployOutcome::Failed {
                    reason: format!(
                        "{error}; the peer's update state could not be read beforehand: {state_error}"
                    ),
                },
            },
        }
    }

    fn verify(&self, peer: &str) -> HealthOutcome {
        self.wait_for_running(peer)
    }
}

/// Runs a plan through the fleet orchestration layer.
pub(super) fn run(
    plan: &Plan,
    deployer: Arc<dyn Deployer>,
    concurrency: usize,
) -> RolloutReport {
    Rollout::new(deployer)
        .with_concurrency(concurrency)
        .run(plan)
}

/// Builds the plan the tool's arguments describe: canary first (defaulting to the first peer),
/// then the waves in the order given, or one wave with every remaining peer.
pub(super) fn plan(
    peers: Vec<String>,
    canary: Option<String>,
    waves: Option<Vec<Vec<String>>>,
) -> Result<Plan, String> {
    for (index, peer) in peers.iter().enumerate() {
        if peers[..index].contains(peer) {
            return Err(format!("peer {peer:?} is listed more than once"));
        }
    }
    let canary = match canary {
        Some(canary) => {
            if !peers.contains(&canary) {
                return Err(format!("canary {canary:?} is not one of peers"));
            }
            canary
        }
        None => peers
            .first()
            .cloned()
            .ok_or("peers must contain at least one device")?,
    };
    let remaining: Vec<String> = peers
        .iter()
        .filter(|peer| **peer != canary)
        .cloned()
        .collect();
    let waves = match waves {
        None => {
            if remaining.is_empty() {
                Vec::new()
            } else {
                vec![remaining]
            }
        }
        Some(waves) => {
            let mut covered: Vec<&String> = Vec::new();
            for wave in &waves {
                for peer in wave {
                    if peer == &canary {
                        return Err(format!(
                            "wave peer {peer:?} is the canary and must not appear again"
                        ));
                    }
                    if !remaining.contains(peer) {
                        return Err(format!(
                            "wave peer {peer:?} is not a peer left after the canary"
                        ));
                    }
                    if covered.contains(&peer) {
                        return Err(format!("wave peer {peer:?} appears more than once"));
                    }
                    covered.push(peer);
                }
            }
            if covered.len() != remaining.len() {
                let missing: Vec<&str> = remaining
                    .iter()
                    .filter(|peer| !covered.contains(peer))
                    .map(String::as_str)
                    .collect();
                return Err(format!(
                    "waves must cover every peer left after the canary; missing {missing:?}"
                ));
            }
            waves
        }
    };
    let mut plan = Plan::new().canary(vec![canary]);
    for wave in waves {
        plan = plan.wave(wave);
    }
    Ok(plan)
}

/// The version and sequence the local release directory names in its signed manifest payload.
///
/// The transport copies `manifest.json` byte for byte and never verifies it; rollout needs the
/// identity it expects a machine to report so it can tell a finished swap from a pending one. Trust
/// is still decided by the receiver's pinned signature check — this only reads what was shipped.
pub(super) fn release_identity(directory: &Path) -> Result<(String, u64, String), String> {
    let path = directory.join("manifest.json");
    let bytes = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(format!(
            "{} exceeds {MAX_MANIFEST_BYTES} bytes",
            path.display()
        ));
    }
    let envelope: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let payload = envelope
        .get("payload")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{}: not a signed release envelope", path.display()))?;
    let manifest: Value = serde_json::from_str(payload)
        .map_err(|error| format!("{}: signed payload: {error}", path.display()))?;
    let version = manifest
        .get("version")
        .and_then(Value::as_str)
        .filter(|version| !version.is_empty())
        .ok_or_else(|| format!("{}: signed payload has no version", path.display()))?
        .to_owned();
    let sequence = manifest
        .get("sequence")
        .and_then(Value::as_u64)
        .filter(|sequence| *sequence > 0)
        .ok_or_else(|| format!("{}: signed payload has no sequence", path.display()))?;
    Ok((version, sequence, hex::encode(Sha256::digest(payload.as_bytes()))))
}

/// The version a peer says it is running, when a runtime receipt names the exact release.
pub(super) fn running_version(state: &Value, sequence: u64, version: &str, digest: &str) -> Option<String> {
    let receipts = state.get("runtime")?.get("receipts")?.as_array()?;
    receipts.iter().find_map(|receipt| {
        if receipt.get("live").and_then(Value::as_bool) != Some(true)
            || receipt.get("fresh").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        // Whole-host updates have an independent managed installation, whereas the
        // per-user store below tracks hot components. Both must name a live process.
        let host = &receipt["host_release"];
        if host["sequence"].as_u64() == Some(sequence)
            && host["version"].as_str() == Some(version)
            && host["component_version"].as_str().is_some_and(|component|
                receipt["host_version"].as_str() == Some(component))
            && host["digest"].as_str() == Some(digest)
        {
            return Some(version.to_owned());
        }
        let active = &state["store"]["active"];
        if active["sequence"].as_u64() != Some(sequence)
            || active["version"].as_str() != Some(version)
            || active["digest"].as_str() != Some(digest)
            || receipt["generation_digest"].as_str() != Some(digest)
        {
            return None;
        }
        if receipt.get("sequence").and_then(Value::as_u64) != Some(sequence) {
            return None;
        }
        match receipt.get("release_version").and_then(Value::as_str) {
            Some(running) if running == version => Some(running.to_owned()),
            _ => None,
        }
    })
}

/// Why the peer retired this arrival, when it did.
fn rejected_verdict(state: &Value, release: &str) -> Option<String> {
    let rows = state.get("inbox")?.get("rejected")?.as_array()?;
    rows.iter()
        .find(|row| row.get("name").and_then(Value::as_str) == Some(release))
        .map(|row| {
            row.get("verdict")
                .and_then(Value::as_str)
                .unwrap_or("rejected without a recorded verdict")
                .to_owned()
        })
}

/// Whether the release is already in the peer's inbox or in its accepted bucket.
fn arrival_present(state: &Value, release: &str) -> bool {
    let named = |list: Option<&Value>| {
        list.and_then(Value::as_array)
            .map(|rows| {
                rows.iter().any(|row| {
                    row.as_str() == Some(release)
                        || row.get("name").and_then(Value::as_str) == Some(release)
                })
            })
            .unwrap_or(false)
    };
    let inbox = &state["inbox"];
    named(inbox.get("pending")) || named(inbox.get("accepted"))
}

/// One line that explains what the machine reported, for a failed verification.
fn summarise(state: &Value) -> String {
    let store = &state["store"];
    let store_status = store["status"].as_str().unwrap_or("unknown");
    let active = store["active"]["sequence"]
        .as_u64()
        .map(|sequence| sequence.to_string())
        .unwrap_or_else(|| "none".to_owned());
    let staged = store["staged"]["sequence"]
        .as_u64()
        .map(|sequence| sequence.to_string())
        .unwrap_or_else(|| "none".to_owned());
    let receipts = state["runtime"]["receipts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let running: Vec<&str> = receipts
        .iter()
        .filter_map(|receipt| receipt["release_version"].as_str())
        .collect();
    let pending: Vec<&str> = state["inbox"]["pending"]
        .as_array()
        .map(|rows| rows.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    json!({
        "store": store_status,
        "active_sequence": active,
        "staged_sequence": staged,
        "runtime_receipts": receipts.len(),
        "running": running,
        "inbox_pending": pending,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nearlink_fleet::rollout::Stage;
    use std::sync::atomic::{AtomicU64, Ordering};

    type DeployFn = Box<dyn Fn(&str) -> DeployOutcome + Send + Sync>;
    type VerifyFn = Box<dyn Fn(&str) -> HealthOutcome + Send + Sync>;

    struct Scripted {
        deploy: DeployFn,
        verify: VerifyFn,
        contacted: Mutex<Vec<String>>,
    }

    impl Deployer for Scripted {
        fn deploy(&self, peer: &str) -> DeployOutcome {
            self.contacted
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(peer.to_owned());
            (self.deploy)(peer)
        }

        fn verify(&self, peer: &str) -> HealthOutcome {
            (self.verify)(peer)
        }
    }

    fn scripted(
        deploy: impl Fn(&str) -> DeployOutcome + Send + Sync + 'static,
        verify: impl Fn(&str) -> HealthOutcome + Send + Sync + 'static,
    ) -> Arc<Scripted> {
        Arc::new(Scripted {
            deploy: Box::new(deploy),
            verify: Box::new(verify),
            contacted: Mutex::new(Vec::new()),
        })
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    }

    fn installed(peer: &str) -> DeployOutcome {
        DeployOutcome::Installed {
            version: format!("1.5.34+{peer}"),
        }
    }

    fn healthy(peer: &str) -> HealthOutcome {
        HealthOutcome::Healthy {
            version: format!("1.5.34+{peer}"),
        }
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "neardesk-rollout-unit-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn the_first_peer_is_the_default_canary_and_the_rest_forms_one_wave() {
        let plan = plan(names(&["a", "b", "c"]), None, None).unwrap();
        assert_eq!(plan.canary, names(&["a"]));
        assert_eq!(plan.waves, vec![names(&["b", "c"])]);
    }

    #[test]
    fn an_explicit_canary_leaves_the_other_peers_in_order() {
        let plan = plan(names(&["a", "b", "c"]), Some("b".into()), None).unwrap();
        assert_eq!(plan.canary, names(&["b"]));
        assert_eq!(plan.waves, vec![names(&["a", "c"])]);
    }

    #[test]
    fn explicit_waves_keep_their_order_and_cover_every_peer() {
        let plan = plan(
            names(&["a", "b", "c", "d"]),
            None,
            Some(vec![names(&["c"]), names(&["d", "b"])]),
        )
        .unwrap();
        assert_eq!(plan.canary, names(&["a"]));
        assert_eq!(plan.waves, vec![names(&["c"]), names(&["d", "b"])]);
    }

    #[test]
    fn a_plan_that_loses_or_repeats_a_peer_is_a_parameter_error() {
        for (waves, expected) in [
            (vec![names(&["b"])], "cover every peer"),
            (vec![names(&["b"]), names(&["b", "c"])], "more than once"),
            (vec![names(&["b", "c", "d"])], "not a peer left"),
        ] {
            let error = plan(names(&["a", "b", "c"]), None, Some(waves)).unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
        let error = plan(names(&["a", "b"]), None, Some(vec![names(&["a", "b"])])).unwrap_err();
        assert!(error.contains("canary"), "{error}");
        let error = plan(names(&["a"]), Some("ghost".into()), None).unwrap_err();
        assert!(error.contains("canary"), "{error}");
        let error = plan(Vec::new(), None, None).unwrap_err();
        assert!(error.contains("at least one"), "{error}");
        let error = plan(names(&["a", "a"]), None, None).unwrap_err();
        assert!(error.contains("more than once"), "{error}");
        // A single peer is a legal plan: the canary is the whole rollout.
        let plan = plan(names(&["only"]), None, None).unwrap();
        assert_eq!(plan.canary, names(&["only"]));
        assert!(plan.waves.is_empty());
    }

    #[test]
    fn a_failed_canary_stops_before_any_wave() {
        let deployer = scripted(
            |peer| {
                if peer == "canary" {
                    DeployOutcome::Failed {
                        reason: "signature rejected".into(),
                    }
                } else {
                    installed(peer)
                }
            },
            healthy,
        );
        let plan = plan(
            names(&["canary", "w0-a", "w0-b"]),
            None,
            Some(vec![names(&["w0-a", "w0-b"])]),
        )
        .unwrap();
        let report = run(&plan, deployer.clone(), ROLLOUT_CONCURRENCY);
        assert_eq!(report.stopped_at, Some(Stage::Canary));
        assert_eq!(report.not_attempted, names(&["w0-a", "w0-b"]));
        assert_eq!(
            deployer
                .contacted
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone(),
            names(&["canary"]),
            "a failed gate must not contact later machines"
        );
        let json = report.to_json();
        assert_eq!(json["completed"], false);
        assert_eq!(json["stopped_at"], "canary");
        assert_eq!(json["attempted"], 1);
        assert_eq!(json["failed"], 1);
        assert_eq!(json["not_attempted"], json!(["w0-a", "w0-b"]));
        assert_eq!(json["stages"][0]["rows"][0]["deploy_error"], "signature rejected");
        assert!(json["stages"][0]["rows"][0].get("running").is_none());
    }

    #[test]
    fn an_install_that_has_not_swapped_fails_the_gate() {
        let deployer = scripted(installed, |peer| {
            if peer == "canary" {
                HealthOutcome::Unhealthy {
                    reason: "installed but still running 1.5.33".into(),
                }
            } else {
                healthy(peer)
            }
        });
        let plan = plan(names(&["canary", "w0-a"]), None, Some(vec![names(&["w0-a"])])).unwrap();
        let report = run(&plan, deployer, ROLLOUT_CONCURRENCY);
        assert_eq!(report.stopped_at, Some(Stage::Canary));
        let json = report.to_json();
        assert_eq!(json["attempted"], 1, "a failed canary stops before wave 0");
        assert_eq!(
            json["stages"][0]["rows"][0]["installed"],
            "1.5.34+canary"
        );
        assert!(json["stages"][0]["rows"][0]["health_error"]
            .as_str()
            .unwrap()
            .contains("1.5.33"));
        assert_eq!(json["stages"][0]["rows"][0]["status"], "failed");
    }

    #[test]
    fn a_healthy_rollout_reports_every_installed_and_running_version() {
        let plan = plan(names(&["canary", "w0-a"]), None, Some(vec![names(&["w0-a"])])).unwrap();
        let report = run(&plan, scripted(installed, healthy), ROLLOUT_CONCURRENCY);
        assert!(report.completed());
        let json = report.to_json();
        assert_eq!(json["completed"], true);
        assert_eq!(json["stopped_at"], Value::Null);
        assert_eq!(json["succeeded"], 2);
        assert_eq!(json["failed"], 0);
        assert_eq!(json["stages"][0]["rows"][0]["running"], "1.5.34+canary");
        assert_eq!(json["stages"][1]["rows"][0]["running"], "1.5.34+w0-a");
    }

    #[test]
    fn stale_receipts_and_a_rolled_back_generation_never_pass_the_gate() {
        let mut state = json!({
            "store":{"active":{"sequence":11,"version":"1.5.34","digest":"digest-a"}},
            "runtime":{"receipts":[{"sequence":11,"release_version":"1.5.34","live":false,"fresh":true,"generation_digest":"digest-a"}]}
        });
        assert!(running_version(&state, 11, "1.5.34", "digest-a").is_none());
        state["runtime"]["receipts"][0]["live"] = json!(true);
        assert!(running_version(&state, 11, "1.5.34", "different-digest").is_none());
        state["runtime"]["receipts"][0]["fresh"] = json!(false);
        assert!(running_version(&state, 11, "1.5.34", "digest-a").is_none());
        state["runtime"]["receipts"][0]["fresh"] = json!(true);
        assert_eq!(running_version(&state, 11, "1.5.34", "digest-a").as_deref(), Some("1.5.34"));
        state["store"]["active"]["sequence"] = json!(10);
        assert!(running_version(&state, 11, "1.5.34", "digest-a").is_none());
        state["runtime"]["receipts"][0]["host_version"] = json!("1.5.34");
        state["runtime"]["receipts"][0]["host_release"] = json!({
            "sequence":11,"version":"1.5.34","component_version":"1.5.34","digest":"digest-a"});
        assert_eq!(running_version(&state, 11, "1.5.34", "digest-a").as_deref(), Some("1.5.34"));
        state["runtime"]["receipts"][0]["host_version"] = json!("1.5.33");
        assert!(running_version(&state, 11, "1.5.34", "digest-a").is_none());
        state["runtime"]["receipts"][0]["host_version"] = Value::Null;
        state["runtime"]["receipts"][0]["host_release"]["component_version"] = Value::Null;
        assert!(running_version(&state, 11, "1.5.34", "digest-a").is_none());
    }

    #[test]
    fn release_identity_comes_from_the_signed_payload() {
        let root = scratch("identity");
        let payload = json!({"schema": 1, "sequence": 11, "version": "1.5.34"}).to_string();
        std::fs::write(
            root.join("manifest.json"),
            json!({"payload": payload, "signature": "00"}).to_string(),
        )
        .unwrap();
        assert_eq!(
            release_identity(&root).unwrap(),
            ("1.5.34".to_owned(), 11, hex::encode(Sha256::digest(payload.as_bytes())))
        );

        std::fs::write(root.join("manifest.json"), b"{}").unwrap();
        let error = release_identity(&root).unwrap_err();
        assert!(error.contains("envelope"), "{error}");

        std::fs::write(
            root.join("manifest.json"),
            json!({"payload": "{\"sequence\":3}", "signature": "00"}).to_string(),
        )
        .unwrap();
        let error = release_identity(&root).unwrap_err();
        assert!(error.contains("version"), "{error}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
