//! Controller-owned upload receipts. Querying or repeating an ID never replays a transfer.
use super::{FileTools, Upload};
use crate::development::{read_record, safe_directory, valid_name, write_record};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{path::{Path, PathBuf}, time::Duration};

pub(super) fn definitions() -> Vec<Value> {
    vec![json!({"name":"fleet_operation_status","description":"Read a local durable file-operation receipt by the original operation_id and explicit peer. Does not resend anything. completed requires a verified destination, size and SHA-256; a dead executor or lost reply is completion_unknown. Remote commands use fleet_session_poll with their original request_id.",
        "inputSchema":{"type":"object","additionalProperties":false,"properties":{"peer":{"type":"string"},"operation_id":{"type":"string"}},"required":["peer","operation_id"]}})]
}
fn path(tools: &FileTools, peer: &str, id: &str) -> Result<PathBuf, String> {
    valid_name(id)?;
    let remote = tools.peers.get(peer).ok_or("host is not configured")?;
    let key = hex::encode(Sha256::digest(format!("{}:{}:{id}", hex::encode(remote.identity.public_key()), hex::encode(remote.key))));
    Ok(tools.root.join(".operation-receipts").join(format!("{key}.json")))
}
fn observe(path: &Path) -> Result<Value, String> {
    let parent = path.parent().ok_or("receipt has no parent")?;
    let meta = std::fs::symlink_metadata(parent).map_err(|e| e.to_string())?;
    if !meta.is_dir() || meta.file_type().is_symlink() { return Err("receipt directory is redirected".into()); }
    let canonical = parent.canonicalize().map_err(|e| e.to_string())?.join(path.file_name().ok_or("receipt has no filename")?);
    let record = read_record(&canonical)?;
    observe_record(&canonical, record)
}

fn observe_record(path: &Path, mut record: Value) -> Result<Value, String> {
    if matches!(record["state"].as_str(), Some("accepted" | "running")) {
        let live = record["process_id"].as_u64().and_then(|v| u32::try_from(v).ok())
            .and_then(|pid| crate::process_identity::running(pid).ok());
        let (reason, error) = if live.is_none() || live.as_deref() != record["process_incarnation"].as_str() {
            ("executor_unavailable", None)
        } else {
            match transfer_busy(&path.with_extension("lock")) {
                Ok(true) => return Ok(record),
                Ok(false) => ("no_active_transfer", None),
                Err(error) => ("transfer_liveness_unavailable", Some(error)),
            }
        };
        // The writer publishes its final receipt before releasing the lease. This ID cannot restart.
        record = read_record(path)?;
        if matches!(record["state"].as_str(), Some("accepted" | "running")) {
            record["state"] = json!("completion_unknown");
            record["reason_code"] = json!(reason);
            if let Some(error) = error {
                record["observation_error"] = json!(error);
            }
        }
    }
    Ok(record)
}
// Inspect the existing kernel lease without creating or rewriting a lock file.
fn transfer_busy(path: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() || meta.file_type().is_symlink() => return Err("redirected transfer lease".into()),
        Ok(_) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.to_string()),
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)] {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)] {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        #[cfg(windows)]
        Err(e) if matches!(e.raw_os_error(), Some(32 | 33)) => return Ok(true),
        Err(e) => return Err(e.to_string()),
    };
    #[cfg(unix)] {
        use std::os::fd::AsRawFd;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = std::io::Error::last_os_error();
            return if error.kind() == std::io::ErrorKind::WouldBlock { Ok(true) } else { Err(error.to_string()) };
        }
    }
    drop(file);
    Ok(false)
}
fn mark_idle(record: &mut Value) {
    if matches!(record["state"].as_str(), Some("accepted" | "running")) {
        record["state"] = json!("completion_unknown");
        record["reason_code"] = json!("no_active_transfer");
    }
}
pub(super) fn status(tools: &FileTools, args: &Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Query { peer: String, operation_id: String }
    let query: Query = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
    observe(&path(tools, &query.peer, &query.operation_id)?)
}
fn run(path: &Path, mut record: Value, execute: impl FnOnce() -> Result<Value, crate::upload::UploadFailure>) -> Result<Value, String> {
    safe_directory(path.parent().ok_or("receipt has no parent")?)?;
    let _lock = match crate::lock::acquire(&path.with_extension("lock")) {
        Ok(lock) => lock,
        Err(_) if path.exists() => {
            let previous = observe(path)?;
            if previous["fingerprint"] != record["fingerprint"] { return Err("operation_id belongs to different upload arguments".into()); }
            return Ok(previous);
        }
        Err(error) => return Err(error),
    };
    if path.exists() {
        let mut previous = observe(path)?;
        if previous["fingerprint"] != record["fingerprint"] { return Err("operation_id belongs to different upload arguments".into()); }
        // We own the lease, so an earlier nonterminal receipt has no active transfer.
        mark_idle(&mut previous);
        return Ok(previous);
    }
    record["state"] = json!("running");
    record["process_id"] = json!(std::process::id());
    record["process_incarnation"] = json!(crate::process_identity::running(std::process::id())?);
    record["started_at_ms"] = json!(crate::diagnostics::now());
    record["automatic_action_retry"] = json!(false);
    record["verified"] = json!(false);
    write_record(path, &record, true)?;
    match execute() {
        Ok(result) => {
            for name in ["path", "bytes", "sha256", "resumed_bytes", "verified"] {
                record[name] = result[name].clone();
            }
            record["state"] = json!(if result["verified"] == true {"completed"} else {"completion_unknown"});
        }
        Err(crate::upload::UploadFailure::Failed(error)) => {
            record["state"] = json!("failed");
            record["code"] = json!("upload_failed");
            record["error"] = json!(error);
        }
        Err(crate::upload::UploadFailure::Unconfirmed(error)) => {
            record["state"] = json!("completion_unknown");
            record["error"] = json!(error);
            record["next_step"] = json!("Inspect this receipt and the exact remote destination before deciding whether to retry with a new operation_id; this ID is never replayed.");
        }
    }
    record["finished_at_ms"] = json!(crate::diagnostics::now());
    write_record(path, &record, false).map_err(|e| format!("receipt_persistence_failed: operation_id={} completion unknown: {e}", record["operation_id"]))?;
    Ok(record)
}
pub(super) fn upload(tools: &FileTools, args: Upload) -> Result<Value, String> {
    if !(100..=600_000).contains(&args.timeout_ms) { return Err("timeout_ms must be 100..600000".into()); }
    let remote = tools.peers.get(&args.peer).ok_or("host is not configured")?;
    let id = args.operation_id.unwrap_or_else(crate::diagnostics::instance);
    let path = path(tools, &args.peer, &id)?;
    let fingerprint = hex::encode(Sha256::digest(json!({"identity":hex::encode(remote.key),"source":args.source,"destination":args.destination}).to_string()));
    let record = json!({"operation_id":id,"kind":"file_upload","peer":args.peer,"host_identity":hex::encode(remote.key),
        "destination":args.destination,"fingerprint":fingerprint});
    let receipt = run(&path, record, || remote.upload_file(&args.source, &args.destination, Duration::from_millis(args.timeout_ms)))?;
    if receipt["state"] == "failed" { Err(receipt.to_string()) } else { Ok(receipt) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn receipts_never_replay_and_success_requires_hash_confirmation() {
        let directory = std::env::temp_dir().join(format!("receipt-{}", crate::diagnostics::instance()));
        let path = directory.join("upload.json");
        let record = json!({"operation_id":"once","fingerprint":"one"});
        let result = run(&path, record.clone(), || Ok(json!({"path":"D:/inbox/a.zip","bytes":12,"sha256":"a".repeat(64),"verified":true,"resumed_bytes":0}))).unwrap();
        assert_eq!(result["state"], "completed");
        assert_eq!(result["path"], "D:/inbox/a.zip");
        assert_eq!(run(&path, record.clone(), || panic!("must not replay")).unwrap(), result);
        assert!(run(&path, json!({"fingerprint":"different"}), || panic!("must not replay")).is_err());
        let failed = directory.join("failed.json");
        let result = run(&failed, record.clone(), || Err(crate::upload::UploadFailure::Unconfirmed("reply lost".into()))).unwrap();
        assert_eq!(result["state"], "completion_unknown");
        assert_eq!(result["verified"], false);
        assert_eq!(run(&failed, record, || panic!("must not replay")).unwrap(), result);
        let rejected = directory.join("rejected.json");
        let record = json!({"operation_id":"refused","fingerprint":"two"});
        let result = run(&rejected, record.clone(), || Err("destination exists".into())).unwrap();
        assert_eq!(result["state"], "failed");
        assert_eq!(result["operation_id"], "refused");
        assert_eq!(run(&rejected, record, || panic!("must not replay")).unwrap(), result);

        let stale = json!({"state":"running","process_id":std::process::id(),
            "process_incarnation":crate::process_identity::running(std::process::id()).unwrap()});
        // observe() canonicalizes the receipt path before checking a stale snapshot.
        let canonical = path.canonicalize().unwrap();
        assert_eq!(observe_record(&canonical, stale).unwrap()["state"], "completed");
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn an_unfinished_receipt_without_a_worker_lease_is_unknown() {
        let directory = std::env::temp_dir().join(format!("receipt-{}", crate::diagnostics::instance()));
        safe_directory(&directory).unwrap();
        let path = directory.join("idle.json");
        write_record(&path, &json!({"state":"running","fingerprint":"same","process_id":std::process::id(),
            "process_incarnation":crate::process_identity::running(std::process::id()).unwrap()}), true).unwrap();
        assert_eq!(observe(&path).unwrap()["reason_code"], "no_active_transfer");
        assert!(!path.with_extension("lock").exists(), "status query must not create a lease");
        assert_eq!(run(&path, json!({"fingerprint":"same"}), || panic!("must not replay")).unwrap()["state"], "completion_unknown");
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn old_running_receipt_is_unknown_even_when_pid_has_been_reused() {
        let directory = std::env::temp_dir().join(format!("receipt-{}", crate::diagnostics::instance()));
        safe_directory(&directory).unwrap();
        let path = directory.join("stale.json");
        write_record(&path, &json!({"state":"running","process_id":std::process::id(),"process_incarnation":"old"}), true).unwrap();
        assert_eq!(observe(&path).unwrap()["state"], "completion_unknown");
        std::fs::remove_dir_all(directory).unwrap();
    }
}
