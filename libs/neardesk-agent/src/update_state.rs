//! Read-only view of the update files this machine's update worker publishes.
//!
//! The store and the worker belong to the desktop crate; the agent only reads the directories
//! in the update base supplied by the client (or beside the identity for a standalone host),
//! the same directory the push receiver writes `updates-incoming` into. Nothing here writes, verifies a signature, or guesses:
//! an absent or unreadable file becomes an explicit status (`not_configured`/`unknown`/
//! `null`), never a fabricated release identity.

use nearlink_fleet::{protocol::code, Request, Response};
use serde_json::{json, Value};
use std::{
    fs,
    io::Read,
    path::Path,
};

/// The inbox the push receiver writes and the update worker scans.
const INCOMING: &str = "updates-incoming";
/// The per-user store the client opens (`Config::path("updates")`).
#[cfg(test)]
const STORE: &str = "updates";
/// Where a follower process records the generation it is running.
const RUNTIME: &str = "updates-runtime";
const ACCEPTED: &str = "accepted";
const REJECTED: &str = "rejected";
const VERDICT: &str = "verdict.txt";
const MAX_POINTER_BYTES: u64 = 4096;
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_RECEIPT_BYTES: u64 = 4096;
const MAX_VERDICT_BYTES: u64 = 4096;
const MAX_VERDICT_CHARS: usize = 200;

/// Answers the read-only `update.state` request. Only this operation exists in the domain;
/// the update subsystem is not a fleet capability a policy could grant or deny.
pub(super) fn respond(base: &Path, store_directory: &Path, request: &Request) -> Response {
    if request.op != "state" {
        return Response::error(
            code::UNSUPPORTED_OP,
            format!("update does not implement {:?} (known: state)", request.op),
        );
    }
    Response::success(read_at(base, store_directory))
}

/// Reads what is on disk under `base`. The result is always a JSON object: an
/// unreadable file is reported inside a status, not by failing the whole request, because the
/// controller needs the rest of the machine's state to explain the failed gate.
#[cfg(test)]
fn read(base: &Path) -> Value {
    read_at(base, &base.join(STORE))
}

fn read_at(base: &Path, store_directory: &Path) -> Value {
    json!({
        "base": display(base),
        "capabilities": {"plugin_delta": 1, "max_plugin_object_bytes": crate::plugin_transfer::MAX_OBJECT_BYTES},
        "store": store(store_directory),
        "runtime": runtime(base, store_directory),
        "inbox": inbox(base),
    })
}

fn store(directory: &Path) -> Value {
    let mut row = json!({
        "path": display(&directory),
        "status": "not_configured",
        "active": Value::Null,
        "staged": Value::Null,
        "rejected": Value::Null,
        "automatic_hold": 0,
    });
    match existing_directory(&directory) {
        Ok(false) => return row,
        Err(error) => {
            row["status"] = json!("unknown");
            row["error"] = json!(error);
            return row;
        }
        Ok(true) => {}
    }
    let active = pointer(&directory, "active.json");
    let staged = pointer(&directory, "staged.json");
    let mut error = None;
    match active {
        Ok(pointer) => row["active"] = pointer.unwrap_or(Value::Null),
        Err(message) => error = Some(message),
    }
    match staged {
        Ok(pointer) => row["staged"] = pointer.unwrap_or(Value::Null),
        Err(message) => error = Some(message),
    }
    match pointer(directory, "rejected.json") {
        Ok(pointer) => row["rejected"] = pointer.unwrap_or(Value::Null),
        Err(message) => error = Some(message),
    }
    match read_bounded(&directory.join("automatic-hold.json"), MAX_POINTER_BYTES) {
        Ok(Some(bytes)) => match serde_json::from_slice::<u64>(&bytes) {
            Ok(held) => row["automatic_hold"] = json!(held),
            Err(problem) => error = Some(format!("automatic update hold: {problem}")),
        },
        Ok(None) => (),
        Err(problem) => error = Some(problem),
    }
    match error {
        Some(error) => {
            row["status"] = json!("unknown");
            row["error"] = json!(error);
        }
        None => row["status"] = json!("present"),
    }
    row
}

/// Reads one activation pointer (active.json / staged.json) and the manifest version it names.
///
/// The pointer's identity is validated against the same shape the update store writes; the
/// version is a convenience and stays `null` when the stored manifest cannot be read.
fn pointer(store: &Path, file: &str) -> Result<Option<Value>, String> {
    let path = store.join(file);
    let Some(bytes) = read_bounded(&path, MAX_POINTER_BYTES)? else {
        return Ok(None);
    };
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{}: {error}", display(&path)))?;
    let sequence = value
        .get("sequence")
        .and_then(Value::as_u64)
        .filter(|sequence| *sequence > 0)
        .ok_or_else(|| format!("{}: sequence must be a positive integer", display(&path)))?;
    let digest = value
        .get("digest")
        .and_then(Value::as_str)
        .filter(|digest| valid_hash(digest))
        .ok_or_else(|| {
            format!(
                "{}: digest must be 64 lowercase hexadecimal characters",
                display(&path)
            )
        })?;
    let directory = format!("{sequence}-{digest}");
    if value.get("directory").and_then(Value::as_str) != Some(directory.as_str()) {
        return Err(format!("{}: directory must be {directory}", display(&path)));
    }
    Ok(Some(json!({
        "sequence": sequence,
        "digest": digest,
        "directory": directory,
        "version": json!(version(store, &directory, sequence)),
    })))
}

/// The version a stored manifest envelope names, when it names the pointer's own sequence.
fn version(store: &Path, directory: &str, sequence: u64) -> Option<String> {
    let path = store
        .join("releases")
        .join(directory)
        .join("manifest.json");
    let bytes = read_bounded(&path, MAX_MANIFEST_BYTES).ok()??;
    let envelope: Value = serde_json::from_slice(&bytes).ok()?;
    let payload = envelope.get("payload")?.as_str()?;
    let manifest: Value = serde_json::from_str(payload).ok()?;
    if manifest.get("sequence").and_then(Value::as_u64) != Some(sequence) {
        return None;
    }
    manifest
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn runtime(base: &Path, store_directory: &Path) -> Value {
    let candidates = [store_directory.to_path_buf(), base.join(RUNTIME)];
    let mut receipts = Vec::new();
    let mut errors = Vec::new();
    let mut scanned = false;
    for directory in &candidates {
        match existing_directory(directory) {
            Err(error) => {
                errors.push(error);
                continue;
            }
            Ok(false) => continue,
            Ok(true) => scanned = true,
        }
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) => {
                errors.push(format!("{}: {error}", display(directory)));
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    errors.push(format!("{}: {error}", display(directory)));
                    continue;
                }
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name.starts_with("runtime-") || !name.ends_with(".json") {
                continue;
            }
            let path = entry.path();
            match receipt(&path) {
                Ok(value) => {
                    let mut row = json!({
                        "file": name,
                        "directory": display(directory),
                        "pid": Value::Null,
                        "host_version": Value::Null,
                        "sequence": Value::Null,
                        "release_version": Value::Null,
                        "component_version": Value::Null,
                        "activated_unix": Value::Null,
                    });
                    for field in [
                        "pid",
                        "host_version",
                        "sequence",
                        "release_version",
                        "component_version",
                        "activated_unix",
                    ] {
                        if let Some(value) = value.get(field) {
                            row[field] = value.clone();
                        }
                    }
                    let live = value.get("pid").and_then(Value::as_u64)
                        .and_then(|pid| u32::try_from(pid).ok())
                        .zip(value.get("process_start").and_then(Value::as_str))
                        .is_some_and(|(pid, expected)| crate::process_identity::running(pid)
                            .is_ok_and(|actual| actual == expected));
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                        .map(|time| time.as_secs()).unwrap_or(0);
                    let fresh = value.get("reported_unix").and_then(Value::as_u64)
                        .is_some_and(|reported| reported <= now && now - reported <= 30);
                    row["live"] = json!(live);
                    row["fresh"] = json!(fresh);
                    row["reported_unix"] = value.get("reported_unix").cloned().unwrap_or(Value::Null);
                    row["generation_digest"] = value.get("generation_digest").cloned().unwrap_or(Value::Null);
                    row["process_start"] = value.get("process_start").cloned().unwrap_or(Value::Null);
                    row["host_release"] = value.get("host_release").cloned().unwrap_or(Value::Null);
                    receipts.push(row);
                }
                Err(error) => errors.push(error),
            }
        }
    }
    receipts.sort_by(|left, right| {
        (
            left["directory"].as_str().unwrap_or_default(),
            left["file"].as_str().unwrap_or_default(),
        )
            .cmp(&(
                right["directory"].as_str().unwrap_or_default(),
                right["file"].as_str().unwrap_or_default(),
            ))
    });
    let status = if errors.is_empty() {
        if scanned { "present" } else { "absent" }
    } else if scanned {
        "present"
    } else {
        "unknown"
    };
    let mut row = json!({
        "status": status,
        "paths": candidates.iter().map(|path| display(path)).collect::<Vec<_>>(),
        "receipts": receipts,
    });
    if !errors.is_empty() {
        row["error"] = json!(errors.join("; "));
    }
    row
}

fn receipt(path: &Path) -> Result<Value, String> {
    let bytes = read_bounded(path, MAX_RECEIPT_BYTES)?
        .ok_or_else(|| format!("{}: vanished while scanning", display(path)))?;
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", display(path)))?;
    if !value.is_object() {
        return Err(format!("{}: not a JSON object", display(path)));
    }
    Ok(value)
}

fn inbox(base: &Path) -> Value {
    let directory = base.join(INCOMING);
    let mut row = json!({
        "path": display(&directory),
        "status": "absent",
        "pending": Vec::<String>::new(),
        "accepted": Vec::<Value>::new(),
        "rejected": Vec::<Value>::new(),
    });
    match existing_directory(&directory) {
        Ok(false) => return row,
        Err(error) => {
            row["status"] = json!("unknown");
            row["error"] = json!(error);
            return row;
        }
        Ok(true) => {}
    }
    let pending = pending_directories(&directory);
    let accepted = verdicts(&directory.join(ACCEPTED));
    let rejected = verdicts(&directory.join(REJECTED));
    match (pending, accepted, rejected) {
        (Ok(pending), Ok(accepted), Ok(rejected)) => {
            row["status"] = json!("present");
            row["pending"] = json!(pending);
            row["accepted"] = json!(accepted);
            row["rejected"] = json!(rejected);
        }
        (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => {
            row["status"] = json!("unknown");
            row["error"] = json!(error);
        }
    }
    row
}

/// Directories still waiting for the worker's next scan. The verdict buckets live inside the
/// inbox too but are not arrivals; files are ignored by the worker as well.
fn pending_directories(directory: &Path) -> Result<Vec<String>, String> {
    let mut pending = Vec::new();
    for entry in fs::read_dir(directory).map_err(|error| format!("{}: {error}", display(directory)))? {
        let entry = entry.map_err(|error| format!("{}: {error}", display(directory)))?;
        let is_directory = entry
            .file_type()
            .map_err(|error| format!("{}: {error}", display(directory)))?
            .is_dir();
        if !is_directory {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name == ACCEPTED || name == REJECTED {
            continue;
        }
        pending.push(name.to_owned());
    }
    pending.sort();
    Ok(pending)
}

fn verdicts(bucket: &Path) -> Result<Vec<Value>, String> {
    let mut rows = Vec::new();
    match existing_directory(bucket) {
        Ok(false) => return Ok(rows),
        Err(error) => return Err(error),
        Ok(true) => {}
    }
    for entry in fs::read_dir(bucket).map_err(|error| format!("{}: {error}", display(bucket)))? {
        let entry = entry.map_err(|error| format!("{}: {error}", display(bucket)))?;
        if !entry
            .file_type()
            .map_err(|error| format!("{}: {error}", display(bucket)))?
            .is_dir()
        {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        // A verdict file is written by the retire path; a bucket entry without a readable one is
        // still real, so it is reported with a null verdict rather than dropped or invented.
        let verdict = read_bounded(&bucket.join(name).join(VERDICT), MAX_VERDICT_BYTES)
            .ok()
            .flatten()
            .map(|bytes| {
                String::from_utf8_lossy(&bytes)
                    .trim()
                    .chars()
                    .take(MAX_VERDICT_CHARS)
                    .collect::<String>()
            })
            .filter(|text| !text.is_empty());
        rows.push(json!({"name": name, "verdict": verdict}));
    }
    rows.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
    Ok(rows)
}

fn existing_directory(path: &Path) -> Result<bool, String> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err(format!("{} is not a directory", display(path))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("{}: {error}", display(path))),
    }
}

fn read_bounded(path: &Path, limit: u64) -> Result<Option<Vec<u8>>, String> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", display(path))),
    };
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", display(path)))?;
    if bytes.len() as u64 > limit {
        return Err(format!("{}: exceeds {limit} bytes", display(path)));
    }
    Ok(Some(bytes))
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn display(path: &Path) -> String {
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn scratch(tag: &str) -> std::path::PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "neardesk-update-state-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn envelope(sequence: u64, version: &str) -> String {
        let payload = json!({
            "schema": 1,
            "sequence": sequence,
            "version": version,
            "platform": "windows-x86_64",
            "expires_unix": 0,
            "components": [],
        })
        .to_string();
        json!({"payload": payload, "signature": "00"}).to_string()
    }

    fn write_pointer(store: &Path, name: &str, sequence: u64, version: &str) -> (String, String) {
        let digest = "a".repeat(64);
        let directory = format!("{sequence}-{digest}");
        fs::write(
            store.join(name),
            json!({"sequence": sequence, "digest": digest, "directory": directory}).to_string(),
        )
        .unwrap();
        let release = store.join("releases").join(&directory);
        fs::create_dir_all(&release).unwrap();
        fs::write(release.join("manifest.json"), envelope(sequence, version)).unwrap();
        (digest, directory)
    }

    #[test]
    fn a_missing_store_is_not_configured_and_nothing_is_guessed() {
        let base = scratch("missing");
        let state = read(&base);
        assert_eq!(state["store"]["status"], "not_configured");
        assert_eq!(state["store"]["active"], Value::Null);
        assert_eq!(state["store"]["staged"], Value::Null);
        assert_eq!(state["runtime"]["status"], "absent");
        assert_eq!(state["runtime"]["receipts"].as_array().map(Vec::len), Some(0));
        assert_eq!(state["inbox"]["status"], "absent");
        assert_eq!(state["inbox"]["pending"].as_array().map(Vec::len), Some(0));
        assert_eq!(state["base"], json!(base.display().to_string()));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_present_store_reports_sequence_digest_and_manifest_version() {
        let base = scratch("present");
        let store = base.join(STORE);
        fs::create_dir_all(&store).unwrap();
        let (active_digest, active_directory) = write_pointer(&store, "active.json", 7, "1.5.33");
        let (staged_digest, staged_directory) = write_pointer(&store, "staged.json", 8, "1.5.34");
        let state = read(&base);
        assert_eq!(state["store"]["status"], "present");
        assert_eq!(state["store"]["path"], json!(store.display().to_string()));
        assert_eq!(state["store"]["active"]["sequence"], 7);
        assert_eq!(state["store"]["active"]["version"], "1.5.33");
        assert_eq!(state["store"]["active"]["digest"], active_digest);
        assert_eq!(state["store"]["active"]["directory"], active_directory);
        assert_eq!(state["store"]["staged"]["sequence"], 8);
        assert_eq!(state["store"]["staged"]["digest"], staged_digest);
        assert_eq!(state["store"]["staged"]["directory"], staged_directory);
        assert_eq!(state["store"]["staged"]["version"], "1.5.34");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_missing_manifest_reports_a_null_version_not_a_guess() {
        let base = scratch("version");
        let store = base.join(STORE);
        fs::create_dir_all(&store).unwrap();
        fs::write(
            store.join("active.json"),
            json!({"sequence": 4, "digest": "b".repeat(64), "directory": format!("4-{}", "b".repeat(64))})
                .to_string(),
        )
        .unwrap();
        let state = read(&base);
        assert_eq!(state["store"]["status"], "present");
        assert_eq!(state["store"]["active"]["sequence"], 4);
        assert_eq!(state["store"]["active"]["digest"], "b".repeat(64));
        assert_eq!(state["store"]["active"]["version"], Value::Null);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_corrupt_pointer_is_unknown_not_a_fabricated_release() {
        let base = scratch("corrupt");
        let store = base.join(STORE);
        fs::create_dir_all(&store).unwrap();
        fs::write(store.join("active.json"), b"{not json}").unwrap();
        let state = read(&base);
        assert_eq!(state["store"]["status"], "unknown");
        assert_eq!(state["store"]["active"], Value::Null);
        assert_eq!(state["store"]["staged"], Value::Null);
        let error = state["store"]["error"].as_str().unwrap();
        assert!(error.contains("active.json"), "{error}");

        // A pointer that does not name its own directory is refused too.
        fs::write(
            store.join("active.json"),
            json!({"sequence": 0, "digest": "c".repeat(64), "directory": "0-cc"}).to_string(),
        )
        .unwrap();
        let state = read(&base);
        assert_eq!(state["store"]["status"], "unknown");
        assert!(state["store"]["error"].as_str().unwrap().contains("sequence"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn runtime_receipts_are_read_from_the_store_and_the_runtime_directory() {
        let base = scratch("runtime");
        let store = base.join(STORE);
        let runtime_directory = base.join(RUNTIME);
        fs::create_dir_all(&store).unwrap();
        fs::create_dir_all(&runtime_directory).unwrap();
        fs::write(
            store.join("runtime-10.json"),
            json!({"pid": 10, "host_version": "1.5.0", "sequence": 8, "release_version": "1.5.34",
                "component_version": "1.5.34", "activated_unix": 100}).to_string(),
        )
        .unwrap();
        fs::write(
            runtime_directory.join("runtime-11.json"),
            json!({"pid": 11, "host_version": "1.5.0", "sequence": 9, "release_version": "1.5.35",
                "component_version": "1.5.35", "activated_unix": 200}).to_string(),
        )
        .unwrap();
        let state = read(&base);
        assert_eq!(state["runtime"]["status"], "present");
        let receipts = state["runtime"]["receipts"].as_array().unwrap();
        assert_eq!(receipts.len(), 2, "{receipts:?}");
        assert_eq!(receipts[0]["file"], "runtime-10.json");
        assert_eq!(receipts[0]["directory"], json!(store.display().to_string()));
        assert_eq!(receipts[0]["sequence"], 8);
        assert_eq!(receipts[0]["release_version"], "1.5.34");
        assert_eq!(receipts[1]["file"], "runtime-11.json");
        assert_eq!(receipts[1]["sequence"], 9);
        assert_eq!(receipts[1]["pid"], 11);
        assert!(
            state["runtime"]["paths"].as_array().unwrap().len() == 2,
            "both checked directories are listed"
        );

        // A corrupt receipt is skipped and named; the readable one is still reported.
        fs::write(store.join("runtime-12.json"), b"{oops").unwrap();
        let state = read(&base);
        assert_eq!(state["runtime"]["status"], "present");
        assert_eq!(state["runtime"]["receipts"].as_array().map(Vec::len), Some(2));
        assert!(state["runtime"]["error"].as_str().unwrap().contains("runtime-12.json"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn the_inbox_reports_pending_directories_and_retired_verdicts() {
        let base = scratch("inbox");
        let inbox = base.join(INCOMING);
        fs::create_dir_all(inbox.join("release-1.5.34")).unwrap();
        fs::create_dir_all(inbox.join(ACCEPTED).join("release-old")).unwrap();
        fs::write(
            inbox.join(ACCEPTED).join("release-old").join(VERDICT),
            "staged",
        )
        .unwrap();
        fs::create_dir_all(inbox.join(REJECTED).join("bogus")).unwrap();
        fs::write(
            inbox.join(REJECTED).join("bogus").join(VERDICT),
            "release signature rejected",
        )
        .unwrap();
        // A stray file is not an arrival and is not reported as one.
        fs::write(inbox.join("readme.txt"), b"hello").unwrap();

        let state = read(&base);
        assert_eq!(state["inbox"]["status"], "present");
        assert_eq!(state["inbox"]["pending"], json!(["release-1.5.34"]));
        assert_eq!(
            state["inbox"]["accepted"],
            json!([{"name": "release-old", "verdict": "staged"}])
        );
        assert_eq!(
            state["inbox"]["rejected"],
            json!([{"name": "bogus", "verdict": "release signature rejected"}])
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    #[cfg(any(windows, target_os = "linux"))]
    fn a_receipt_must_match_the_live_process_incarnation() {
        let base = scratch("process-incarnation");
        let runtime = base.join(RUNTIME);
        fs::create_dir_all(&runtime).unwrap();
        let pid = std::process::id();
        let path = runtime.join(format!("runtime-{pid}.json"));
        let mut receipt = json!({"pid":pid,"sequence":11,"release_version":"1.5.34"});
        fs::write(&path, receipt.to_string()).unwrap();
        assert_eq!(read(&base)["runtime"]["receipts"][0]["live"], false);
        receipt["process_start"] = json!(crate::process_identity::running(pid).unwrap());
        fs::write(&path, receipt.to_string()).unwrap();
        assert_eq!(read(&base)["runtime"]["receipts"][0]["live"], true);
        receipt["process_start"] = json!("a previous incarnation of the same PID");
        fs::write(&path, receipt.to_string()).unwrap();
        assert_eq!(read(&base)["runtime"]["receipts"][0]["live"], false);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn the_state_request_only_serves_the_state_operation() {
        let base = scratch("request");
        let refusal = respond(&base, &base.join(STORE), &Request::new("update", "list", Value::Null));
        assert!(!refusal.ok);
        assert_eq!(refusal.error.unwrap().code, code::UNSUPPORTED_OP);

        let answer = respond(&base, &base.join(STORE), &Request::new("update", "state", Value::Null));
        assert!(answer.ok);
        let state = answer.data.unwrap();
        assert_eq!(state["store"]["status"], "not_configured");
        let _ = fs::remove_dir_all(&base);
    }
}
