//! Desktop/file-window lifecycle receipts, independent of OS window handles and MCP processes.
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{atomic::{AtomicUsize, Ordering}, Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

/// Receipts are diagnostic: a query returns at most 100 rows and scans at most 4096 files, so
/// keeping the newest few thousand is enough. Without a cap the directory grows by one file per
/// session start, which is about ten thousand a day on a host that runs folder sync rounds.
const MAX_RECORDS: usize = 5000;
const PRUNE_EVERY: usize = 256;
static WRITES: AtomicUsize = AtomicUsize::new(0);

static RECORDS: OnceLock<Mutex<BTreeMap<String, Value>>> = OnceLock::new();
fn records() -> &'static Mutex<BTreeMap<String, Value>> { RECORDS.get_or_init(Default::default) }
fn directory() -> PathBuf { hbb_common::config::Config::path("agent-ui-operations") }

fn prune(root: &Path, keep: usize) {
    let entries = match fs::read_dir(root) { Ok(entries) => entries, Err(_) => return };
    let mut receipts: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "json"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    if receipts.len() <= keep { return; }
    receipts.sort_by(|left, right| right.0.cmp(&left.0));
    for (_, path) in &receipts[keep..] {
        if let Err(error) = fs::remove_file(path) {
            hbb_common::log::warn!("NearDesk operation receipt retention: {error}");
        }
    }
}
fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|v|v.as_millis() as u64).unwrap_or(0) }
fn instance() -> &'static str {
    static INSTANCE: OnceLock<String> = OnceLock::new();
    INSTANCE.get_or_init(|| uuid::Uuid::new_v4().to_string())
}
fn save(id: &str, record: &Value, first: bool) -> Result<(), String> {
    use std::io::Write;
    let root = directory();
    fs::create_dir_all(&root).map_err(|e|e.to_string())?;
    let meta = fs::symlink_metadata(&root).map_err(|e|e.to_string())?;
    if !meta.is_dir() || meta.file_type().is_symlink() { return Err("operation directory is redirected".into()); }
    let destination = root.join(format!("{id}.json"));
    let temporary = root.join(format!("{id}.{}.pending", instance()));
    let path = if first { &destination } else { &temporary };
    let bytes = serde_json::to_vec(record).map_err(|e|e.to_string())?;
    let mut file = fs::OpenOptions::new().create_new(true).write(true).open(path).map_err(|e|e.to_string())?;
    file.write_all(&bytes).and_then(|_|file.sync_all()).map_err(|e|e.to_string())?;
    drop(file);
    if !first { fs::rename(temporary, destination).map_err(|e|e.to_string())?; }
    Ok(())
}
fn warning(result: Result<(), String>) {
    if let Err(error) = result { hbb_common::log::warn!("NearDesk operation receipt: {error}"); }
}
pub(crate) fn requested(id: &str, peer: &str, kind: &str) {
    if uuid::Uuid::parse_str(id).is_err() { return; }
    let mut rows = records().lock().unwrap();
    if rows.contains_key(id) { return; }
    let record = json!({"operation_id":id,"session_id":id,"peer_id":peer,"kind":kind,
        "state":"requested","verified":false,"runtime_instance_id":instance(),
        "process_id":std::process::id(),"process_incarnation":neardesk_agent::process_identity::running(std::process::id()).ok(),
        "requested_at_ms":now(),"updated_at_ms":now(),"connection_attempt":0,"automatic_action_retry":false});
    warning(save(id, &record, true));
    rows.insert(id.into(), record);
    let writes = WRITES.fetch_add(1, Ordering::Relaxed) + 1;
    drop(rows);
    if writes == 1 || writes % PRUNE_EVERY == 0 {
        prune(&directory(), MAX_RECORDS);
    }
}
#[cfg(windows)]
pub(crate) fn begin_window_launch(peer: &str, command: &str) -> Result<String, String> {
    let id = uuid::Uuid::new_v4().to_string();
    let peer = peer.split(['?', '#']).next().unwrap_or_default();
    let at = now();
    let record = json!({"operation_id":id,"peer_id":peer,"kind":"window_launch","command":command,
        "state":"requested","requested_at_ms":at,"updated_at_ms":at,"verified":false,"automatic_action_retry":false});
    save(&id, &record, true)?;
    Ok(id)
}

fn apply_window_result(record: &mut Value, state: &str, window: Option<i64>, reason: Option<&str>) -> Result<(), String> {
    if record["kind"] != "window_launch" || record["state"] != "requested" {
        return Err("window launch already resolved or unrelated".into());
    }
    match state {
        "window_created" | "window_reused" => {
            record["window_id"] = json!(window.filter(|id| *id >= 0).ok_or("missing window ID")?);
        }
        "launch_failed" => record["reason_code"] = json!(reason.ok_or("missing launch failure reason")?),
        _ => return Err("invalid launch result".into()),
    }
    record["state"] = json!(state);
    record["updated_at_ms"] = json!(now());
    Ok(())
}

#[cfg(windows)]
fn update_window_launch(id: &str, update: impl FnOnce(&mut Value) -> Result<(), String>) -> Result<(), String> {
    let id = uuid::Uuid::parse_str(id).map_err(|_| "invalid launch ID")?.to_string();
    let _guard = records().lock().unwrap();
    let mut record = read_raw(&directory().join(format!("{id}.json")))?;
    update(&mut record)?;
    save(&id, &record, false)
}

#[cfg(windows)]
pub(crate) fn window_result(value: &str) {
    warning((|| {
        let event: Value = serde_json::from_str(value).map_err(|e| e.to_string())?;
        let id = event["operation_id"].as_str().ok_or("missing operation_id")?;
        update_window_launch(id, |record| {
            let peer = event["peer"].as_str().ok_or("missing peer")?.split(['?', '#']).next().unwrap_or_default();
            if record["peer_id"] != peer || record["command"] != event["command"] {
                return Err("window launch target mismatch".into());
            }
            apply_window_result(record, event["state"].as_str().unwrap_or_default(),
                event["window_id"].as_i64(), Some("window_open_failed"))
        })
    })());
}

// The runner calls this only when dispatch never happened or its main window could not be created.
#[cfg(windows)]
#[no_mangle]
pub unsafe extern "C" fn neardesk_window_launch_failed(operation_id: *const std::os::raw::c_char) {
    if operation_id.is_null() { return; }
    if let Ok(id) = unsafe { std::ffi::CStr::from_ptr(operation_id) }.to_str() {
        warning(update_window_launch(id, |r| apply_window_result(r, "launch_failed", None, Some("main_window_unavailable"))));
    }
}

fn transition(record: &mut Value, name: &str, event: &Value) -> bool {
    match name {
        "connection_ready" => {
            record["state"] = json!("transport_connected");
            record["connection_attempt"] = json!(record["connection_attempt"].as_u64().unwrap_or(0)+1);
            record["transport"] = json!({"direct":event["direct"],"secure":event["secure"],"stream_type":event["stream_type"]});
            record["disconnect_reason"] = Value::Null;
        }
        "peer_info" => {
            record["state"] = json!("connected");
            record["peer_version"] = event["version"].clone();
            record["disconnect_reason"] = Value::Null;
        }
        "msgbox" => {
            let kind = event["type"].as_str().unwrap_or_default();
            let detail = json!({"type":kind,
                "title":event["title"].as_str().unwrap_or_default().chars().take(256).collect::<String>(),
                "message":event["text"].as_str().unwrap_or_default().chars().take(2048).collect::<String>()});
            if event["title"] == "Connection Error" {
                record["disconnect_reason"] = detail;
            } else if kind.starts_with("wait") || matches!(kind, "input-password" | "re-input-password") {
                if record["state"] == "connected" { return false; }
                record["state"] = json!("waiting_for_remote");
            } else if kind.contains("error") {
                record["last_ui_error"] = detail;
            } else { return false; }
        }
        "disconnected" => {
            record["state"] = json!("disconnected");
        }
        "closed" => {
            record["state"] = json!("closed");
            record["close_reason"] = json!("ui_session_closed");
        }
        _ => return false,
    }
    record["updated_at_ms"] = json!(now());
    true
}
pub(crate) fn event(id: &str, name: &str, event: &Value) {
    if !matches!(name, "connection_ready" | "peer_info" | "msgbox" | "disconnected" | "closed") { return; }
    let mut rows = records().lock().unwrap();
    if let Some(record) = rows.get_mut(id) {
        if transition(record, name, event) { warning(save(id, record, false)); }
    }
    if name == "closed" { rows.remove(id); }
}
fn read_raw(path: &Path) -> Result<Value, String> {
    let meta = fs::symlink_metadata(path).map_err(|e|e.to_string())?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 16384 { return Err("invalid operation receipt".into()); }
    serde_json::from_slice(&fs::read(path).map_err(|e|e.to_string())?).map_err(|e|e.to_string())
}

fn read(path: &Path) -> Result<Value, String> {
    let mut record = read_raw(path)?;
    if record["kind"] == "window_launch" {
        if record["state"] == "requested" && now().saturating_sub(record["requested_at_ms"].as_u64().unwrap_or(0)) >= 30_000 {
            record["state"] = json!("completion_unknown");
            record["reason_code"] = json!("ui_acknowledgment_pending");
        }
        return Ok(record);
    }
    let live = record["process_id"].as_u64().and_then(|v|u32::try_from(v).ok()).and_then(|pid|neardesk_agent::process_identity::running(pid).ok());
    let current = live.is_some() && live.as_deref() == record["process_incarnation"].as_str();
    record["runtime_live"] = json!(current);
    if !current && record["state"] != "closed" {
        record["last_observed_state"] = record["state"].clone();
        record["state"] = json!("completion_unknown");
        record["reason_code"] = json!("runtime_unavailable");
    }
    Ok(record)
}
pub(crate) fn query(peer: &str, args: &Value) -> Result<Value, String> {
    let root = directory();
    if let Some(id) = args.get("operation_id") {
        let id = id.as_str().ok_or("invalid operation_id")?;
        uuid::Uuid::parse_str(id).map_err(|_|"invalid operation_id")?;
        let record = read(&root.join(format!("{id}.json")))?;
        if record["peer_id"] != peer { return Err("operation belongs to another peer".into()); }
        return Ok(record);
    }
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(e) if e.kind()==std::io::ErrorKind::NotFound => return Ok(json!({"peer_id":peer,"operations":[],"truncated":false})),
        Err(e) => return Err(e.to_string()),
    };
    let mut rows = Vec::new();
    let mut scanned = 0;
    for entry in entries.take(4097) {
        scanned += 1;
        if scanned > 4096 { break; }
        let path = entry.map_err(|e|e.to_string())?.path();
        if path.extension().is_some_and(|e| e == "json") {
            let record = read(&path)?;
            if record["peer_id"] == peer { rows.push(record); }
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r["updated_at_ms"].as_u64().unwrap_or(0)));
    let truncated = scanned > 4096 || rows.len() > 100;
    rows.truncate(100);
    Ok(json!({"peer_id":peer,"operations":rows,"truncated":truncated,"observed_at_ms":now(),
        "scope":"local window-launch and GUI session receipts; command sessions use fleet_session_poll",
        "automatic_action_retry":false}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opening_a_window_is_recorded_once_and_does_not_claim_login() {
        for state in ["window_created", "window_reused", "launch_failed"] {
            let mut record = json!({"kind":"window_launch","state":"requested","operation_id":"same","verified":false});
            apply_window_result(&mut record, state, Some(12), Some("window_open_failed")).unwrap();
            assert_eq!(record["state"], state);
            assert_eq!(record["operation_id"], "same");
            assert_eq!(record["verified"], false);
            assert!(apply_window_result(&mut record, "launch_failed", None, Some("late")).is_err());
        }
    }
    #[test]
    fn connection_lifecycle_does_not_confuse_transport_with_logged_in_session() {
        let mut r = json!({"state":"requested","operation_id":"same","verified":false});
        assert!(transition(&mut r,"connection_ready",&json!({"direct":"true"})));
        assert_eq!(r["state"],"transport_connected");
        assert!(transition(&mut r,"peer_info",&json!({"version":"1"})));
        assert_eq!(r["state"],"connected");
        transition(&mut r,"msgbox",&json!({"type":"error","title":"Recording","text":"recording failed"}));
        assert_eq!(r["state"],"connected");
        assert!(r["disconnect_reason"].is_null());
        assert_eq!(r["last_ui_error"]["title"],"Recording");
        transition(&mut r,"msgbox",&json!({"type":"error","title":"Connection Error","text":"peer closed connection"}));
        transition(&mut r,"disconnected",&json!({}));
        assert_eq!(r["state"],"disconnected");
        assert_eq!(r["disconnect_reason"]["message"],"peer closed connection");
        transition(&mut r,"connection_ready",&json!({}));
        assert_eq!(r["operation_id"],"same");
        assert_eq!(r["connection_attempt"],2);
        transition(&mut r,"closed",&json!({}));
        assert_eq!(r["state"],"closed");
        assert_eq!(r["verified"],false);
    }
    #[test]
    fn only_the_newest_receipts_survive_retention() {
        let root = std::env::temp_dir().join(format!("neardesk-operation-retention-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        for index in 0..4 {
            fs::write(root.join(format!("{index}.json")), b"{}").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        prune(&root, 2);
        let mut names: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["2.json", "3.json"]);
        let _ = fs::remove_dir_all(&root);
    }
}
