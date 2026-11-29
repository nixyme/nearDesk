//! Bounded, read-only queries across local and paired hosts. No task is started or replayed.
use super::FileTools;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_SOURCES: usize = 32;
const WORKERS: usize = 8;
const MAX_OUTPUT: usize = 256 * 1024;

fn timeout() -> u64 {
    2000
}
fn probe() -> bool {
    true
}
fn block_size() -> usize {
    4096
}

pub(super) fn definitions() -> Vec<Value> {
    let timeout = json!({"type":"integer","minimum":100,"maximum":60000,"default":2000,
        "description":"Shared query budget, including queue and connection time; does not change task lifetime."});
    let cursor = json!({"type":"object","additionalProperties":false,
        "properties":{"version":{"type":"integer","const":1},"host_identity":{"type":"string"},
        "request_id":{"type":"string"},"fingerprint":{"type":"string"},
        "stdout_offset":{"type":"integer","minimum":0},"stderr_offset":{"type":"integer","minimum":0}},
        "required":["version","host_identity","request_id","fingerprint","stdout_offset","stderr_offset"]});
    vec![
        json!({"name":"fleet_preflight","description":"Read-only diagnosis of one explicitly configured host. Separates configuration, authenticated identity, Agent API reachability and caller grants. Returns a specific failure phase and next step; no devices are opened, grants changed or actions retried. GUI online status is independent.",
            "inputSchema":{"type":"object","additionalProperties":false,"properties":{"peer":{"type":"string"},"timeout_ms":timeout},"required":["peer"]}}),
        json!({"name":"fleet_hosts","description":"List configured hosts, including explicitly configured local execution. By default query granted resources concurrently within a shared deadline. Each host has its own result: a refusal proves reachability; a transport failure means connectivity is unknown, never proof that the host or its tasks stopped. probe=false only lists configuration. Resource snapshots do not open hardware or reserve a lock.",
            "inputSchema":{"type":"object","additionalProperties":false,"properties":{
                "peers":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":MAX_SOURCES},
                "probe":{"type":"boolean","default":true},"timeout_ms":timeout}}}),
        json!({"name":"fleet_observe","description":"Read a bounded batch of existing command, serial or device sessions across hosts. Returns one row and next cursor per source. Supply each returned cursor unchanged on the next poll. Cursor identity binds the host and immutable request fingerprint. On failure its cursor is unchanged and task_state is unknown; query the original task after reconnecting. Empty successful output differs from a failed query. Output is retained by host sessions; this tool starts no capture or subscription and never retries actions. truncated=true means output was lost at the host limit.",
            "inputSchema":{"type":"object","additionalProperties":false,"properties":{
                "sources":{"type":"array","minItems":1,"maxItems":MAX_SOURCES,"items":{"type":"object","additionalProperties":false,
                    "properties":{"peer":{"type":"string"},"request_id":{"type":"string"},"cursor":cursor},"required":["peer","request_id"]}},
                "max_bytes":{"type":"integer","minimum":1,"maximum":32768,"default":4096,
                    "description":"Per-stream limit. Two streams times source count times this value must not exceed 256 KiB."},
                "timeout_ms":timeout},"required":["sources"]}}),
    ]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hosts {
    peers: Option<Vec<String>>,
    #[serde(default = "probe")]
    probe: bool,
    #[serde(default = "timeout")]
    timeout_ms: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    version: u8,
    host_identity: String,
    request_id: String,
    fingerprint: String,
    stdout_offset: u64,
    stderr_offset: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    peer: String,
    request_id: String,
    cursor: Option<Cursor>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observe {
    sources: Vec<Source>,
    #[serde(default = "block_size")]
    max_bytes: usize,
    #[serde(default = "timeout")]
    timeout_ms: u64,
}

fn now() -> Result<u64, String> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_millis() as u64)
}
fn validate_budget(timeout_ms: u64) -> Result<(), String> {
    if !(100..=60_000).contains(&timeout_ms) {
        return Err("timeout_ms must be 100..60000".into());
    }
    Ok(())
}
fn valid_peer(peer: &str) -> Result<(), String> {
    if peer.is_empty() || peer.len() > 128 || peer.chars().any(char::is_control) {
        return Err("peer name must contain 1..128 bytes without control characters".into());
    }
    Ok(())
}
fn failure(status: &str, connectivity: &str, message: impl ToString) -> Value {
    json!({"status":status,"connectivity":connectivity,"error":{"code":status,"message":message.to_string()}})
}

fn identity(tools: &FileTools, peer: &str) -> Option<String> {
    tools.hosts().resolve(peer).ok().map(|host| host.identity())
}
fn connectivity(tools: &FileTools, peer: &str) -> &'static str {
    tools.hosts().resolve(peer).map_or("unknown", |host| host.connectivity_after_reply())
}

fn query(tools: &FileTools, peer: &str, op: &str, args: Value, left: Duration) -> Result<Value, Value> {
    tools.hosts().resolve(peer).and_then(|host| host.call(op, args, left)).map_err(|error| error.row())
}

// The queue, connection and response all consume one budget; an unavailable host cannot
// turn a ten-host query into ten sequential connection timeouts.
fn batch<T: Sync>(
    items: &[T],
    timeout_ms: u64,
    work: impl Fn(&T, Duration) -> Value + Sync,
) -> Vec<Value> {
    let started = Instant::now();
    let budget = Duration::from_millis(timeout_ms);
    let next = AtomicUsize::new(0);
    let rows = Mutex::new(Vec::with_capacity(items.len()));
    std::thread::scope(|scope| {
        for _ in 0..items.len().min(WORKERS) {
            let (work, next, rows) = (&work, &next, &rows);
            scope.spawn(move || loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(index) else { break };
                let row = work(item, budget.saturating_sub(started.elapsed()));
                rows.lock().unwrap().push((index, row));
            });
        }
    });
    let mut rows = rows.into_inner().unwrap();
    rows.sort_by_key(|(index, _)| *index);
    rows.into_iter().map(|(_, row)| row).collect()
}

fn report(field: &str, rows: Vec<Value>, started: u64) -> Value {
    let failed = rows
        .iter()
        .filter(|r| r["status"] != "ok" && r["status"] != "not_probed")
        .count();
    json!({"started_unix_ms":started,"total":rows.len(),"failed":failed,field:rows})
}

pub(super) fn preflight(tools: &FileTools, args: &Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Query { peer: String, #[serde(default = "timeout")] timeout_ms: u64 }
    let args: Query = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
    valid_peer(&args.peer)?;
    validate_budget(args.timeout_ms)?;
    let started = Instant::now();
    let endpoint = tools.hosts().resolve(&args.peer);
    let configured = endpoint.is_ok();
    let identity = endpoint.as_ref().ok().map(|h| h.identity());
    let peer_id = endpoint.as_ref().ok().and_then(|h| h.peer_id());
    let mut row = match &endpoint {
        Err(error) => error.row(),
        Ok(host) => match host.call("capabilities", json!({}), Duration::from_millis(args.timeout_ms)) {
            Ok(data) if data["api"]["namespace"] == "development" && data["api"]["revision"] == 1 =>
                json!({"status":"ok","connectivity":host.connectivity_after_reply(),"data":data}),
            Ok(_) => crate::endpoints::Failure::Refused {code:"unsupported".into(),message:"capabilities response has no supported development API revision".into()}.row(),
            Err(error) => error.row(),
        },
    };
    row["peer"] = json!(args.peer);
    row["peer_id"] = json!(peer_id);
    row["host_identity"] = json!(identity);
    row["configuration"] = json!(if configured {"configured"} else {"not_configured"});
    row["contact_pairing"] = json!("not_observed");
    row["agent_api"] = json!(if row["status"] == "ok" {"reachable"} else {"not_verified"});
    row["authorization"] = if row["status"] == "ok" { row["data"]["authorization"].clone() } else { json!({"state":"not_verified"}) };
    row["observed_at_ms"] = json!(crate::diagnostics::now());
    row["elapsed_ms"] = json!(started.elapsed().as_millis() as u64);
    row["automatic_action_retry"] = json!(false);
    Ok(row)
}

pub(super) fn hosts(tools: &FileTools, args: &Value) -> Result<Value, String> {
    let args: Hosts = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
    validate_budget(args.timeout_ms)?;
    let peers = match args.peers {
        Some(peers) => {
            if peers.is_empty() {
                return Err("peers must not be empty".into());
            }
            peers
        }
        None => tools.hosts().names(),
    };
    if peers.len() > MAX_SOURCES {
        return Err("select at most 32 hosts".into());
    }
    let mut seen = BTreeSet::new();
    for peer in &peers {
        valid_peer(peer)?;
        if !seen.insert(peer) {
            return Err("duplicate peer".into());
        }
    }
    let started = now()?;
    let rows = batch(&peers, args.timeout_ms, |peer, left| {
        let start = Instant::now();
        let host_identity = identity(tools, peer);
        let mut row = if host_identity.is_none() {
            failure("not_registered", "not_registered", "host is not configured")
        } else if !args.probe {
            json!({"status":"not_probed","connectivity":"not_probed"})
        } else {
            match query(tools, peer, "resources", json!({}), left) {
                Ok(data) => {
                    json!({"status":"ok","connectivity":connectivity(tools,peer),"data":data})
                }
                Err(row) => row,
            }
        };
        row["peer"] = json!(peer);
        row["peer_id"] = json!(tools.hosts().resolve(peer).ok().and_then(|host| host.peer_id().map(str::to_owned)));
        row["configuration"] = json!(if host_identity.is_some() {"configured"} else {"not_configured"});
        row["contact_pairing"] = json!("not_observed");
        row["host_identity"] = json!(host_identity);
        row["execution"] = json!(tools.hosts().resolve(peer).map_or("remote", |host| host.execution()));
        row["elapsed_ms"] = json!(start.elapsed().as_millis() as u64);
        row
    });
    Ok(report("hosts", rows, started))
}

pub(super) fn observe(tools: &FileTools, args: &Value) -> Result<Value, String> {
    let args: Observe = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
    validate_budget(args.timeout_ms)?;
    if args.sources.is_empty()
        || args.sources.len() > MAX_SOURCES
        || args.max_bytes == 0
        || args.max_bytes > 32768
        || args.sources.len() * 2 * args.max_bytes > MAX_OUTPUT
    {
        return Err(
            "observe requires 1..32 sources, 1..32768 bytes per stream and at most 256 KiB total"
                .into(),
        );
    }
    let mut seen = BTreeSet::new();
    for source in &args.sources {
        valid_peer(&source.peer)?;
        crate::development::valid_name(&source.request_id)?;
        if !seen.insert((&source.peer, &source.request_id)) {
            return Err("duplicate observation source".into());
        }
    }
    let started = now()?;
    let rows = batch(&args.sources, args.timeout_ms, |source, left| {
        let start = Instant::now();
        let host_identity = identity(tools, &source.peer);
        let result = (|| {
            if let Some(cursor) = &source.cursor {
                if cursor.version != 1
                    || Some(&cursor.host_identity) != host_identity.as_ref()
                    || cursor.request_id != source.request_id
                {
                    return Err(failure(
                        "cursor_mismatch",
                        "not_probed",
                        "cursor belongs to another host, request or cursor version",
                    ));
                }
            }
            let offsets = source
                .cursor
                .as_ref()
                .map_or((0, 0), |c| (c.stdout_offset, c.stderr_offset));
            let data = query(
                tools,
                &source.peer,
                "session_poll",
                json!({"request_id":source.request_id,
                "stdout_offset":offsets.0,"stderr_offset":offsets.1,"max_bytes":args.max_bytes}),
                left,
            )?;
            observation(
                source,
                host_identity.as_deref().unwrap_or(""),
                data,
                args.max_bytes,
            )
            .map_err(|(code, message)| failure(code, connectivity(tools, &source.peer), message))
        })();
        let mut row = match result {
            Ok(mut row) => {
                row["connectivity"] = json!(connectivity(tools, &source.peer));
                row
            }
            Err(mut row) => {
                row["cursor"] = json!(source.cursor);
                row["task_state"] = json!("unknown");
                row
            }
        };
        row["peer"] = json!(source.peer);
        row["request_id"] = json!(source.request_id);
        row["elapsed_ms"] = json!(start.elapsed().as_millis() as u64);
        row
    });
    Ok(report("observations", rows, started))
}

fn observation(
    source: &Source,
    identity: &str,
    data: Value,
    limit: usize,
) -> Result<Value, (&'static str, &'static str)> {
    let invalid = (
        "invalid_response",
        "session response is missing valid identity, state or output offsets",
    );
    let fingerprint = data["fingerprint"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or(invalid)?;
    if data["request_id"] != source.request_id
        || !matches!(
            data["state"].as_str(),
            Some(
                "accepted"
                    | "running"
                    | "completed"
                    | "failed"
                    | "timed_out"
                    | "cancelled"
                    | "completion_unknown"
            )
        )
    {
        return Err(invalid);
    }
    if source
        .cursor
        .as_ref()
        .is_some_and(|c| c.fingerprint != fingerprint)
    {
        return Err((
            "cursor_mismatch",
            "request fingerprint changed; do not reuse this cursor",
        ));
    }
    let (stdout, stderr) = source
        .cursor
        .as_ref()
        .map_or((0, 0), |c| (c.stdout_offset, c.stderr_offset));
    let mut next = [0, 0];
    let (mut changed, mut backlog, mut truncated) = (false, false, false);
    for (index, (name, offset)) in [("stdout", stdout), ("stderr", stderr)]
        .into_iter()
        .enumerate()
    {
        let stream = &data[name];
        let bytes = stream["data_hex"]
            .as_str()
            .filter(|s| s.len() <= limit * 2)
            .ok_or(invalid)?;
        let bytes = hex::decode(bytes).map_err(|_| invalid)?;
        let end = offset.checked_add(bytes.len() as u64).ok_or(invalid)?;
        let available = stream["available_bytes"].as_u64().ok_or(invalid)?;
        if stream["offset"] != offset || stream["next_offset"] != end || end > available {
            return Err(invalid);
        }
        let lost = data[format!("{name}_truncated")].as_bool().ok_or(invalid)?;
        next[index] = end;
        changed |= !bytes.is_empty();
        backlog |= end < available;
        truncated |= lost;
    }
    let cursor = Cursor {
        version: 1,
        host_identity: identity.into(),
        request_id: source.request_id.clone(),
        fingerprint: fingerprint.into(),
        stdout_offset: next[0],
        stderr_offset: next[1],
    };
    // Keep bulky command arguments and internal paths out of every observation poll.
    let mut snapshot = serde_json::Map::new();
    for name in [
        "state",
        "kind",
        "project",
        "target",
        "verified",
        "error",
        "device_result",
        "stdout",
        "stderr",
        "stdout_total_bytes",
        "stderr_total_bytes",
        "stdout_truncated",
        "stderr_truncated",
    ] {
        if let Some(value) = data.get(name) {
            snapshot.insert(name.into(), value.clone());
        }
    }
    Ok(
        json!({"status":"ok","task_state":data["state"],"cursor":cursor,"has_output":changed,
        "more_available":backlog,"truncated":truncated,"data":snapshot}),
    )
}

#[cfg(test)]
#[path = "fleet_view_tests.rs"]
mod tests;
