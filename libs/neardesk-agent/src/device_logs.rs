//! One bounded read-only capture and verified download, using the existing durable session.
use super::FileTools;
use crate::host_tools::Download;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{path::PathBuf, time::{Duration, Instant}};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    peer: String,
    project: String,
    device: String,
    request_id: String,
    destination: PathBuf,
    #[serde(default = "duration")]
    duration_ms: u64,
    #[serde(default = "timeout")]
    timeout_ms: u64,
}
fn duration() -> u64 { 30_000 }
fn timeout() -> u64 { 60_000 }

pub(super) fn definition() -> Value {
    json!({"name":"fleet_device_logs","description":"Capture AIFPV logs from an explicitly granted device profile, wait within one bounded budget, then download and verify the archive into download_root. Supply a stable request_id; the host deduplicates the same device request. Returns completed only after SHA-256 verification. A running receipt includes the next query; connection loss retains the original request_id and never starts a replacement capture. Uses the existing device/serial grants and locks; no SSH fallback, flashing, parameter writes or permission changes.",
        "inputSchema":{"type":"object","additionalProperties":false,"properties":{
            "peer":{"type":"string"},"project":{"type":"string"},"device":{"type":"string"},
            "request_id":{"type":"string","description":"Caller-selected durable capture ID; reuse it to query the same capture."},
            "destination":{"type":"string","description":"Absolute archive filename under this controller's download_root; existing files are never overwritten."},
            "duration_ms":{"type":"integer","minimum":100,"maximum":120000,"default":30000},
            "timeout_ms":{"type":"integer","minimum":100,"maximum":60000,"default":60000}},
            "required":["peer","project","device","request_id","destination"]}})
}

fn receipt(args: &Args, state: &str, phase: &str) -> Value {
    let next = if phase == "archive_download" {
        json!({"tool":"fleet_session_download","arguments":{"peer":args.peer,"request_id":args.request_id,"destination":args.destination}})
    } else {
        json!({"tool":"fleet_session_poll","arguments":{"peer":args.peer,"request_id":args.request_id}})
    };
    json!({"kind":"device_logs","peer":args.peer,"project":args.project,"device":args.device,
        "request_id":args.request_id,"state":state,"phase":phase,"transfer_verified":false,
        "automatic_action_retry":false,"next":next})
}

fn failure(args: &Args, state: &str, phase: &str, error: Value) -> String {
    let mut result = receipt(args, state, phase);
    result["error"] = error;
    if phase == "archive_download" { result["session_state"] = json!("completed"); }
    result.to_string()
}

pub(super) fn collect(tools: &FileTools, value: &Value) -> Result<Value, String> {
    let args: Args = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
    validate(&args)?;
    let host = tools.hosts().resolve(&args.peer)
        .map_err(|e| failure(&args, "failed", "host_configuration", e.row()))?;
    run(&args, |operation, fields, budget| host.call(operation, fields, budget).map_err(|e| e.row()),
        |download| tools.session_download(download))
}

fn validate(args: &Args) -> Result<(), String> {
    for (name, value) in [("peer", &args.peer), ("project", &args.project), ("device", &args.device), ("request_id", &args.request_id)] {
        if value.is_empty() || value.len() > 128 || value.chars().any(char::is_control) { return Err(format!("invalid {name}")); }
    }
    if !args.destination.is_absolute() { return Err("destination must be an absolute archive filename".into()); }
    if !(100..=120_000).contains(&args.duration_ms) || !(100..=60_000).contains(&args.timeout_ms) {
        return Err("duration_ms must be 100..120000 and timeout_ms must be 100..60000".into());
    }
    Ok(())
}

fn run(args: &Args,
    mut call: impl FnMut(&str, Value, Duration) -> Result<Value, Value>,
    mut download: impl FnMut(Download) -> Result<Value, String>,
) -> Result<Value, String> {
    let started = Instant::now();
    let left = || args.timeout_ms.saturating_sub(started.elapsed().as_millis() as u64);
    let session = call("device_read", json!({"request_id":args.request_id,"project":args.project,
        "device":args.device,"operation":"aifpv_logs","duration_ms":args.duration_ms}), Duration::from_millis(left()))
        .map_err(|error| {
            let state = if matches!(error["status"].as_str(), Some("transport_error" | "invalid_response")) { "completion_unknown" } else { "failed" };
            failure(args, state, "device_session_start", error)
        })?;
    if session["request_id"] != args.request_id {
        return Err(failure(args, "completion_unknown", "device_session_start", json!("host returned a different session")));
    }
    loop {
        if left() < 100 { return Ok(receipt(args, "running", "device_read")); }
        let status = call("session_poll", json!({"request_id":args.request_id,"stdout_offset":0,"stderr_offset":0,"max_bytes":1}), Duration::from_millis(left()))
            .map_err(|error| failure(args, "completion_unknown", "session_poll", error))?;
        if status["request_id"] != args.request_id || status["kind"] != "device_read" {
            return Err(failure(args, "completion_unknown", "session_poll", json!("host returned a different device session")));
        }
        match status["state"].as_str() {
            Some("accepted" | "running") => std::thread::sleep(Duration::from_millis(left().min(100))),
            Some("completed") => {
                if left() < 100 { return Ok(receipt(args, "pending", "archive_download")); }
                let mut result = download(Download { peer: args.peer.clone(), request_id: args.request_id.clone(), destination: args.destination.clone(), timeout_ms: left() })
                    .map_err(|error| failure(args, "download_failed", "archive_download", json!(error)))?;
                if result["transfer_verified"] != true {
                    return Err(failure(args, "download_failed", "archive_download", json!("archive transfer was not verified")));
                }
                result["kind"] = json!("device_logs");
                result["state"] = json!("completed");
                result["phase"] = json!("complete");
                result["project"] = json!(args.project);
                result["device"] = json!(args.device);
                result["automatic_action_retry"] = json!(false);
                return Ok(result);
            }
            Some(state) => return Err(failure(args, state, "device_read", status.get("error").cloned().unwrap_or_else(|| json!("device session did not complete")))),
            None => return Err(failure(args, "completion_unknown", "session_poll", json!("device session state is missing"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args() -> Args {
        Args { peer:"laptop".into(),project:"aifpv".into(),device:"board".into(),request_id:"capture-1".into(),
            destination: std::env::temp_dir().join("aifpv-logs.tar"), duration_ms:duration(),timeout_ms:timeout() }
    }
    fn status(state: &str) -> Value { json!({"request_id":"capture-1","kind":"device_read","state":state}) }

    #[test]
    fn capture_polls_then_returns_only_the_verified_download() {
        let mut calls = Vec::new(); let mut polls = 0;
        let result = run(&args(), |op, fields, _| {
            calls.push(op.to_owned()); assert_eq!(fields["request_id"], "capture-1");
            if op == "device_read" { assert_eq!(fields["operation"], "aifpv_logs"); return Ok(status("accepted")); }
            polls += 1; Ok(status(if polls == 1 {"running"} else {"completed"}))
        }, |download| { assert_eq!(download.request_id, "capture-1"); Ok(json!({"peer":"laptop","request_id":"capture-1","transfer_verified":true,"sha256":"verified","path":"archive"})) }).unwrap();
        assert_eq!(calls, ["device_read","session_poll","session_poll"]);
        assert_eq!(result["state"], "completed"); assert_eq!(result["transfer_verified"], true);
    }
    #[test]
    fn permission_refusal_does_not_probe_or_fall_back() {
        let mut count = 0;
        let error = run(&args(), |_,_,_| { count += 1; Err(json!({"status":"remote_error","error":{"code":"forbidden"}})) }, |_| panic!("unexpected download")).unwrap_err();
        let result: Value = serde_json::from_str(&error).unwrap();
        assert_eq!(count,1); assert_eq!(result["state"],"failed"); assert_eq!(result["error"]["error"]["code"],"forbidden");
    }
    #[test]
    fn lost_start_reply_preserves_the_original_id_without_replay() {
        let mut count=0;
        let error=run(&args(), |_,_,_| {count+=1;Err(json!({"status":"transport_error"}))}, |_|panic!("unexpected download")).unwrap_err();
        let result:Value=serde_json::from_str(&error).unwrap();
        assert_eq!(count,1);assert_eq!(result["state"],"completion_unknown");assert_eq!(result["next"]["arguments"]["request_id"],"capture-1");
    }
    #[test]
    fn completed_capture_with_failed_download_resumes_only_the_archive() {
        let error=run(&args(), |_,_,_|Ok(status("completed")), |_|Err("connection lost".into())).unwrap_err();
        let result:Value=serde_json::from_str(&error).unwrap();
        assert_eq!(result["session_state"],"completed");assert_eq!(result["next"]["tool"],"fleet_session_download");
    }
    #[test]
    fn failed_device_or_mismatched_session_never_downloads() {
        for response in [status("failed"),json!({"request_id":"other","state":"completed","kind":"device_read"})] {
            assert!(run(&args(), |op,_,_|Ok(if op=="device_read" {status("accepted")} else {response.clone()}), |_|panic!("unexpected download")).is_err());
        }
    }
    #[test]
    fn deadline_after_acknowledgement_returns_a_queryable_session() {
        let mut args=args();args.timeout_ms=100;
        let result=run(&args, |_,_,_| {std::thread::sleep(Duration::from_millis(120));Ok(status("accepted"))}, |_|panic!("unexpected download")).unwrap();
        assert_eq!(result["state"],"running");assert_eq!(result["transfer_verified"],false);assert_eq!(result["next"]["tool"],"fleet_session_poll");
    }
    #[test]
    fn relative_output_and_invalid_budget_are_rejected_before_capture() {
        let mut args=args();args.destination=PathBuf::from("relative.tar");assert!(validate(&args).is_err());
        args.destination=std::env::temp_dir().join("logs.tar");args.timeout_ms=60_001;assert!(validate(&args).is_err());
    }
}
