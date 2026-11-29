//! Reconcile each paired host with the controller's confirmed plugin generation.
//! Polling the peers again after every restart is deliberate: a saved success is not proof
//! that a host still runs that generation after a rollback, reinstallation or outage.
use crate::{native, plugin_transfer, rollout, transfer, Remote, Route};
use nearlink_fleet::{access::parse_public_key, FleetLink, Request};
use nearlink_sdk::Identity;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Debug, Serialize)]
pub struct PeerStatus {
    pub peer: String,
    pub status: String,
    pub error: Option<String>,
    pub bytes_sent: u64,
    pub bytes_reused: u64,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub sequence: u64,
    pub version: String,
    pub digest: String,
    pub peers: Vec<PeerStatus>,
}

struct Bundle {
    name: String,
    version: String,
    sequence: u64,
    digest: String,
    files: Vec<transfer::UploadFile>,
}

impl Bundle {
    fn open(directory: &Path) -> Result<Self, String> {
        let mut bytes = Vec::new();
        fs::File::open(directory.join("manifest.json"))
            .map_err(|e| e.to_string())?
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() > 1024 * 1024 {
            return Err("plugin manifest exceeds size limit".into());
        }
        let envelope: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let manifest: Value = serde_json::from_str(
            envelope["payload"]
                .as_str()
                .ok_or("missing signed plugin payload")?,
        )
        .map_err(|e| e.to_string())?;
        let components = manifest["components"]
            .as_array()
            .filter(|v| !v.is_empty())
            .ok_or("empty plugin release")?;
        let mut wanted = BTreeMap::new();
        for component in components {
            if !matches!(component["kind"].as_str(), Some("strategy" | "wasm-plugin")) {
                return Err("automatic plugin synchronization cannot distribute host code".into());
            }
            for entry in component["files"]
                .as_array()
                .ok_or("missing plugin files")?
            {
                let hash = entry["sha256"]
                    .as_str()
                    .ok_or("missing plugin object hash")?
                    .to_owned();
                let size = entry["size"]
                    .as_u64()
                    .filter(|v| *v <= plugin_transfer::MAX_OBJECT_BYTES)
                    .ok_or("plugin object exceeds size limit")?;
                if wanted
                    .insert(hash.clone(), size)
                    .is_some_and(|old| old != size)
                {
                    return Err("conflicting plugin object sizes".into());
                }
            }
        }
        let (version, sequence, digest) = rollout::release_identity(directory)?;
        let (name, files) = transfer::release_files(directory)?;
        let mut found = BTreeSet::new();
        let mut required = Vec::new();
        for file in files {
            if file.relative == "manifest.json" {
                required.push(file);
                continue;
            }
            if let Some(hash) = file.relative.strip_prefix("objects/") {
                if let Some(size) = wanted.get(hash) {
                    if hash != file.sha256 || *size != file.size {
                        return Err("plugin object differs from its signed inventory".into());
                    }
                    found.insert(hash.to_owned());
                    required.push(file);
                }
            }
        }
        if found.len() != wanted.len() {
            return Err("plugin bundle is missing objects".into());
        }
        Ok(Self {
            name,
            version,
            sequence,
            digest,
            files: required,
        })
    }
}

pub struct Synchronizer {
    peers: BTreeMap<String, Arc<Remote>>,
}

impl Synchronizer {
    pub(crate) fn new(
        peers: BTreeMap<String, native::Peer>,
        identity: Identity,
        connector: native::Connector,
        timeout: Duration,
    ) -> Result<Self, String> {
        let mut selected = BTreeMap::new();
        for (alias, peer) in peers {
            let remote = Remote {
                key: parse_public_key(&peer.public_key)?,
                route: Route::Native {
                    peer,
                    connector: connector.clone(),
                },
                identity: identity.clone(),
                connect_timeout: timeout,
                session: Mutex::new(None),
                control: Mutex::new(None),
            };
            selected.insert(alias, Arc::new(remote));
        }
        Ok(Self { peers: selected })
    }

    /// One bounded pass. The product invokes it automatically at startup and periodically;
    /// an offline peer becomes a row, so it cannot prevent the other peers from progressing.
    pub fn synchronize(&self, directory: &Path) -> Result<Report, String> {
        let bundle = Bundle::open(directory)?;
        let entries: Vec<_> = self.peers.iter().collect();
        let mut rows = Vec::new();
        for wave in entries.chunks(4) {
            std::thread::scope(|scope| {
                let jobs: Vec<_> = wave
                    .iter()
                    .map(|(name, remote)| {
                        let bundle = &bundle;
                        (
                            (*name).clone(),
                            scope.spawn(move || synchronize_peer(remote, bundle)),
                        )
                    })
                    .collect();
                for (peer, job) in jobs {
                    let result = job.join().unwrap_or_else(|_| {
                        Err("plugin synchronization worker stopped unexpectedly".into())
                    });
                    rows.push(match result {
                        Ok((status, bytes_sent, bytes_reused)) => PeerStatus {
                            peer,
                            status,
                            error: None,
                            bytes_sent,
                            bytes_reused,
                        },
                        Err(error) => PeerStatus {
                            peer,
                            status: "retry_pending".into(),
                            error: Some(error),
                            bytes_sent: 0,
                            bytes_reused: 0,
                        },
                    });
                }
            });
        }
        Ok(Report {
            sequence: bundle.sequence,
            version: bundle.version,
            digest: bundle.digest,
            peers: rows,
        })
    }
}

pub(super) fn state(remote: &Remote) -> Result<Value, String> {
    let response = remote
        .call(
            &Request::new("update", "state", Value::Null),
            Duration::from_secs(10),
        )
        .map_err(|e| e.to_string())?;
    if !response.ok {
        return Err(response.error.map_or_else(
            || "peer refused update state".into(),
            |e| format!("{}: {}", e.code, e.message),
        ));
    }
    response
        .data
        .ok_or_else(|| "peer returned no update state".into())
}

fn outcome(state: &Value, bundle: &Bundle) -> Option<&'static str> {
    if rollout::running_version(state, bundle.sequence, &bundle.version, &bundle.digest).is_some() {
        return Some("up_to_date");
    }
    let active = &state["store"]["active"];
    let newer = active["sequence"]
        .as_u64()
        .is_some_and(|n| n > bundle.sequence)
        || state["store"]["staged"]["sequence"]
            .as_u64()
            .is_some_and(|n| n > bundle.sequence);
    if let (Some(sequence), Some(version), Some(digest)) = (
        active["sequence"].as_u64(),
        active["version"].as_str(),
        active["digest"].as_str(),
    ) {
        if sequence > bundle.sequence
            && rollout::running_version(state, sequence, version, digest).is_some()
        {
            return Some("newer_on_peer");
        }
    }
    if state["store"]["rejected"]["sequence"].as_u64() == Some(bundle.sequence) {
        return Some("quarantined");
    }
    if state["store"]["automatic_hold"]
        .as_u64()
        .is_some_and(|n| n >= bundle.sequence)
    {
        return Some("held_after_rollback");
    }
    // Old headless hosts can have a staged package without any loader running.
    // Likewise, a newer disk pointer alone must never count as a running upgrade.
    if state["capabilities"]["plugin_delta"].as_u64() != Some(1) {
        return Some("requires_host_update");
    }
    if newer {
        return Some("newer_awaiting_activation");
    }
    for key in ["active", "staged"] {
        let pointer = &state["store"][key];
        if pointer["sequence"].as_u64() == Some(bundle.sequence) {
            return Some(if pointer["digest"].as_str() == Some(&bundle.digest) {
                "awaiting_activation"
            } else {
                "release_conflict"
            });
        }
    }
    // Archived arrivals are historical evidence. A lost store must be allowed to
    // receive the objects again; a rejected candidate must not be sent every poll.
    if state["inbox"]["pending"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|row| row.as_str() == Some(&bundle.name)))
    {
        return Some("awaiting_activation");
    }
    if state["inbox"]["rejected"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|row| row["name"].as_str() == Some(&bundle.name))
    }) {
        return Some("rejected_by_peer");
    }
    None
}

fn synchronize_peer(remote: &Remote, bundle: &Bundle) -> Result<(String, u64, u64), String> {
    let before = state(remote)?;
    if before["store"]["status"].as_str() == Some("unknown") {
        return Err(format!(
            "peer update store is unreadable: {}",
            before["store"]["error"]
        ));
    }
    if let Some(status) = outcome(&before, bundle) {
        return Ok((status.into(), 0, 0));
    }
    let receipt = remote.upload_plugins(&bundle.name, &bundle.files, Duration::from_secs(120))?;
    // Arrival is deliberately not "up_to_date". The next pass must find a fresh
    // receipt from a live process before the automatic rollout is complete.
    Ok((
        "awaiting_activation".into(),
        receipt["bytes_sent"].as_u64().unwrap_or(0),
        receipt["bytes_reused"].as_u64().unwrap_or(0),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn bundle() -> Bundle {
        Bundle {
            name: "plugins".into(),
            version: "1.0.2".into(),
            sequence: 2,
            digest: "a".repeat(64),
            files: Vec::new(),
        }
    }
    #[test]
    fn arrival_and_stale_receipts_never_count_as_running_and_rollbacks_stay_held() {
        let b = bundle();
        let mut s = json!({"capabilities":{"plugin_delta":1},"store":{"active":{"sequence":2,"digest":b.digest,"version":b.version}},
            "runtime":{"receipts":[{"sequence":2,"release_version":b.version,"generation_digest":b.digest,"live":true,"fresh":false}]}});
        assert_eq!(outcome(&s, &b), Some("awaiting_activation"));
        s["runtime"]["receipts"][0]["fresh"] = json!(true);
        assert_eq!(outcome(&s, &b), Some("up_to_date"));
        s["store"]["active"] = Value::Null;
        s["store"]["automatic_hold"] = json!(2);
        assert_eq!(outcome(&s, &b), Some("held_after_rollback"));
        s["store"]["rejected"] = json!({"sequence":2});
        assert_eq!(outcome(&s, &b), Some("quarantined"));
        s["store"]["active"] = json!({"sequence":3});
        assert_eq!(outcome(&s, &b), Some("quarantined"));
        s["store"]["rejected"] = Value::Null;
        s["store"]["automatic_hold"] = json!(0);
        assert_eq!(outcome(&s, &b), Some("newer_awaiting_activation"));
        s["store"]["active"] = json!({"sequence":3,"digest":b.digest,"version":"1.0.3"});
        s["runtime"]["receipts"][0]["sequence"] = json!(3);
        s["runtime"]["receipts"][0]["release_version"] = json!("1.0.3");
        assert_eq!(outcome(&s, &b), Some("newer_on_peer"));
        let old_host = json!({"store":{"staged":{"sequence":2,"digest":b.digest}},"inbox":{"pending":["plugins"]}});
        assert_eq!(outcome(&old_host, &b), Some("requires_host_update"));
        assert_eq!(outcome(&json!({}), &b), Some("requires_host_update"));
        let mut arrival =
            json!({"capabilities":{"plugin_delta":1},"inbox":{"pending":["plugins"]}});
        assert_eq!(outcome(&arrival, &b), Some("awaiting_activation"));
        arrival["inbox"] = json!({"accepted":[{"name":"plugins"}]});
        assert_eq!(
            outcome(&arrival, &b),
            None,
            "old accepted evidence must not prevent recovery of a lost store"
        );
        arrival["inbox"] = json!({"rejected":[{"name":"plugins","verdict":"incompatible host"}]});
        assert_eq!(outcome(&arrival, &b), Some("rejected_by_peer"));
    }
}
