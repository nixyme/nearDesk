//! Host-side release actions and their audit trail.
//!
//! The agent never reads signing keys and never builds a shell command line. Each action starts
//! one explicit local program with an argument vector and returns that program's JSON verdict.

use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The MCP call cap; a complete host build normally exceeds it.
pub(crate) const MAX_TIMEOUT_MS: u64 = 600_000;
const MAX_STATUS_LIMIT: usize = 200;
const DEFAULT_STATUS_LIMIT: usize = 20;
/// Output kept for diagnostics; anything beyond it is drained so the program cannot block.
const MAX_CAPTURE: usize = 64 * 1024;
const TAIL_CHARS: usize = 2_000;
const AUDIT_WINDOW_INITIAL: u64 = 64 * 1024;
const AUDIT_WINDOW_MAX: u64 = 32 * 1024 * 1024;
/// The program exited but a process it started may still hold the output pipes.
const PIPE_DRAIN_GRACE: Duration = Duration::from_secs(5);

/// Optional host-side release tooling. Absent from the controller configuration, the release
/// tools stay listed and honestly report not_configured.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseTools {
    /// Absolute path of the local build program; it receives build_args as its whole argv.
    #[serde(default)]
    pub build_program: Option<String>,
    /// Absolute path of the local signing service. Key material stays inside that program.
    #[serde(default)]
    pub publish_program: Option<String>,
    /// Arguments for build_program; empty runs it without arguments.
    #[serde(default)]
    pub build_args: Vec<String>,
    /// Launcher arguments placed before the publisher contract arguments, such as a script path
    /// when publish_program is an interpreter.
    #[serde(default)]
    pub publish_args: Vec<String>,
    /// Existing publication root, handed to the publisher with --root.
    pub release_root: PathBuf,
    /// Append-only JSONL audit log; the default is <config file dir>/release-audit.jsonl.
    #[serde(default)]
    pub audit_file: Option<PathBuf>,
}

/// Validated release configuration. Paths are checked once, when the Agent is built.
pub(crate) struct ReleaseRuntime {
    pub(crate) publish_program: Option<PathBuf>,
    pub(crate) build_program: Option<PathBuf>,
    pub(crate) publish_args: Vec<String>,
    pub(crate) build_args: Vec<String>,
    pub(crate) release_root: PathBuf,
    pub(crate) audit_file: PathBuf,
}

impl ReleaseTools {
    pub(crate) fn resolve(self) -> Result<ReleaseRuntime, String> {
        if !self.release_root.is_dir() {
            return Err(format!(
                "release_root must be an existing directory: {}",
                self.release_root.display()
            ));
        }
        let audit_file = self.audit_file.ok_or_else(|| {
            "release.audit_file is not configured; the default is <config dir>/release-audit.jsonl"
                .to_owned()
        })?;
        Ok(ReleaseRuntime {
            publish_program: program(self.publish_program, "publish_program")?,
            build_program: program(self.build_program, "build_program")?,
            publish_args: self.publish_args,
            build_args: self.build_args,
            release_root: self.release_root,
            audit_file,
        })
    }
}

fn program(value: Option<String>, field: &str) -> Result<Option<PathBuf>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let path = PathBuf::from(&value);
    if !path.is_absolute() {
        return Err(format!(
            "release.{field} must be an absolute path: {value:?}"
        ));
    }
    if !path.is_file() {
        return Err(format!("release.{field} is not an existing file: {value}"));
    }
    Ok(Some(path))
}

/// One identifier per built Agent, written on every audit line it appends.
pub(crate) fn new_session() -> String {
    format!("{}-{}", std::process::id(), unix_ms())
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ReleaseKind {
    Host,
    Strategy,
    WasmPlugin,
}

impl ReleaseKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Strategy => "strategy",
            Self::WasmPlugin => "wasm-plugin",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SignRequest {
    pub(crate) source: String,
    pub(crate) version: String,
    pub(crate) sequence: u64,
    pub(crate) kind: ReleaseKind,
    #[serde(default = "default_timeout_ms")]
    pub(crate) timeout_ms: u64,
}

impl SignRequest {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.source.trim().is_empty() {
            return Err("source must not be empty".into());
        }
        if self.version.trim().is_empty() {
            return Err("version must not be empty".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuildRequest {
    #[serde(default = "default_timeout_ms")]
    pub(crate) timeout_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StatusRequest {
    #[serde(default = "default_status_limit")]
    pub(crate) limit: usize,
}

impl StatusRequest {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_STATUS_LIMIT).contains(&self.limit) {
            return Err(format!("limit must be between 1 and {MAX_STATUS_LIMIT}"));
        }
        Ok(())
    }
}

fn default_timeout_ms() -> u64 {
    MAX_TIMEOUT_MS
}

fn default_status_limit() -> usize {
    DEFAULT_STATUS_LIMIT
}

pub(crate) fn timeout(timeout_ms: u64) -> Result<Duration, String> {
    if !(100..=MAX_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(format!(
            "timeout_ms must be between 100 and {MAX_TIMEOUT_MS}"
        ));
    }
    Ok(Duration::from_millis(timeout_ms))
}

/// The publisher contract: [source, version, --sequence, N, --kind, KIND, --root, ROOT].
pub(crate) fn sign_argv(tools: &ReleaseRuntime, request: &SignRequest) -> Vec<OsString> {
    let mut argv: Vec<OsString> = tools.publish_args.iter().map(OsString::from).collect();
    argv.push(OsString::from(&request.source));
    argv.push(OsString::from(&request.version));
    argv.push(OsString::from("--sequence"));
    argv.push(OsString::from(request.sequence.to_string()));
    argv.push(OsString::from("--kind"));
    argv.push(OsString::from(request.kind.as_str()));
    argv.push(OsString::from("--root"));
    argv.push(tools.release_root.clone().into_os_string());
    argv
}

pub(crate) fn build_argv(tools: &ReleaseRuntime) -> Vec<OsString> {
    tools.build_args.iter().map(OsString::from).collect()
}

/// Sanitized account of what was asked of the publisher; paths are reduced to their last name.
pub(crate) fn sign_audit_args(tools: &ReleaseRuntime, request: &SignRequest) -> Value {
    json!({
        "program": tools.publish_program.as_deref().map(file_label),
        "source": file_label(Path::new(&request.source)),
        "version": request.version,
        "sequence": request.sequence,
        "kind": request.kind.as_str(),
        "timeout_ms": request.timeout_ms,
        "launcher_args": tools.publish_args.len(),
    })
}

pub(crate) fn build_audit_args(tools: &ReleaseRuntime, timeout_ms: u64) -> Value {
    json!({
        "program": tools.build_program.as_deref().map(file_label),
        "argument_count": tools.build_args.len(),
        "timeout_ms": timeout_ms,
    })
}

pub(crate) fn sign_release(request: &SignRequest) -> Value {
    json!({
        "version": request.version,
        "sequence": request.sequence,
        "kind": request.kind.as_str(),
    })
}

/// Adds the digest a program reported, when it reported one under that exact key.
pub(crate) fn with_digest(mut release: Value, output: &Value) -> Value {
    if let Some(digest) = output.get("digest").and_then(Value::as_str) {
        release["digest"] = json!(digest);
    }
    release
}

/// Runs one local program with an argv array and returns its single JSON object.
///
/// Parsing the whole stdout is deliberate: a program that mixes a warning into stdout has no
/// machine-readable verdict, and reading only the last line would accept a partial answer.
pub(crate) fn run_json_program(
    program: &Path,
    argv: &[OsString],
    timeout: Duration,
) -> Result<Value, String> {
    let label = file_label(program);
    let mut child = Command::new(program)
        .args(argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("{label} could not start: {error}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("{label}: stdout pipe is unavailable"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| format!("{label}: stderr pipe is unavailable"))?;
    let stdout = drain(stdout);
    let stderr = drain(stderr);
    match wait_with_deadline(&mut child, Instant::now() + timeout)? {
        None => Err(format!(
            "{label} timed out after {} ms; the program may still be running",
            timeout.as_millis()
        )),
        Some(status) => {
            let drain_deadline = Instant::now() + PIPE_DRAIN_GRACE;
            let stdout = capture(
                &label,
                stdout,
                drain_deadline.saturating_duration_since(Instant::now()),
            )?
            .unwrap_or_default();
            let stderr = capture(
                &label,
                stderr,
                drain_deadline.saturating_duration_since(Instant::now()),
            )?
            .unwrap_or_default();
            if !status.success() {
                return Err(format!(
                    "{label} exited with {status}{}",
                    failure_detail(&stdout, &stderr)
                ));
            }
            parse_json_object(&label, &stdout, &stderr)
        }
    }
}

fn wait_with_deadline(child: &mut Child, deadline: Instant) -> Result<Option<ExitStatus>, String> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Some(status)),
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("could not wait for the program: {error}"));
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn drain(mut pipe: impl Read + Send + 'static) -> Receiver<String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    let room = MAX_CAPTURE.saturating_sub(kept.len());
                    if room > 0 {
                        kept.extend_from_slice(&buffer[..read.min(room)]);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = sender.send(String::from_utf8_lossy(&kept).into_owned());
    });
    receiver
}

/// A missing capture means the program exited before its reader could deliver output.
fn capture(
    label: &str,
    receiver: Receiver<String>,
    wait: Duration,
) -> Result<Option<String>, String> {
    match receiver.recv_timeout(wait) {
        Ok(captured) => Ok(Some(captured)),
        Err(RecvTimeoutError::Disconnected) => Ok(None),
        Err(RecvTimeoutError::Timeout) => Err(format!(
            "{label} exited but a process it started still holds an output pipe; completion is unknown"
        )),
    }
}

fn parse_json_object(label: &str, stdout: &str, stderr: &str) -> Result<Value, String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "{label} wrote no JSON to stdout{}",
            failure_detail(stdout, stderr)
        ));
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(value) if value.is_object() => Ok(value),
        Ok(_) => Err(format!(
            "{label} stdout must be one JSON object; got {}",
            tail(trimmed)
        )),
        Err(error) => Err(format!(
            "{label} stdout is not one JSON object: {error}{}",
            failure_detail(stdout, stderr)
        )),
    }
}

fn failure_detail(stdout: &str, stderr: &str) -> String {
    let stderr = tail(stderr);
    if !stderr.is_empty() {
        return format!("; stderr tail: {stderr}");
    }
    let stdout = tail(stdout);
    if stdout.is_empty() {
        String::new()
    } else {
        format!("; stdout tail: {stdout}")
    }
}

fn tail(text: &str) -> String {
    let mut chars: Vec<char> = text.trim().chars().rev().take(TAIL_CHARS).collect();
    chars.reverse();
    chars.into_iter().collect()
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| path.display().to_string())
}

/// Appends one record; the log is never truncated or rewritten, so history stays intact.
pub(crate) fn append_audit(path: &Path, record: &Value) -> Result<(), String> {
    let mut line =
        serde_json::to_string(record).map_err(|error| format!("audit record: {error}"))?;
    line.push(char::from(10));
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("audit {}: {error}", path.display()))?;
    file.write_all(line.as_bytes())
        .and_then(|()| file.flush())
        .map_err(|error| format!("audit {}: {error}", path.display()))
}

pub(crate) fn audit_record(
    session: &str,
    action: &str,
    args: Value,
    outcome: Value,
    release: Value,
    peers_outcomes: Option<Value>,
) -> Value {
    let mut record = json!({
        "session": session,
        "action": action,
        "at_unix_ms": unix_ms(),
        "args": args,
        "outcome": outcome,
        "release": release,
    });
    if let Some(peers_outcomes) = peers_outcomes {
        record["peers_outcomes"] = peers_outcomes;
    }
    record
}

/// Keeps an action's own result visible when only the audit append failed.
pub(crate) fn with_audit_error(error: String, audit_error: Option<String>) -> String {
    match audit_error {
        Some(audit_error) => format!("{error}; audit_error: {audit_error}"),
        None => error,
    }
}

/// Reads the newest audit records. Records are returned newest first; the log is opened read-only.
pub(crate) fn status(path: &Path, request: &StatusRequest) -> Result<Value, String> {
    request.validate()?;
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(json!({
                "file": path.display().to_string(),
                "exists": false,
                "records": [],
                "note": "no release action has been audited yet",
            }));
        }
        Err(error) => return Err(format!("audit {}: {error}", path.display())),
    };
    let length = file
        .metadata()
        .map_err(|error| format!("audit {}: {error}", path.display()))?
        .len();
    let mut window = AUDIT_WINDOW_INITIAL;
    let (lines, complete) = loop {
        let start = length.saturating_sub(window);
        file.seek(SeekFrom::Start(start))
            .map_err(|error| format!("audit {}: {error}", path.display()))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|error| format!("audit {}: {error}", path.display()))?;
        let text = String::from_utf8_lossy(&bytes);
        let mut lines: Vec<String> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(str::to_owned)
            .collect();
        // A window that starts inside a record drops that partial record's first line.
        if start > 0 && !lines.is_empty() {
            lines.remove(0);
        }
        if lines.len() >= request.limit || start == 0 || window >= AUDIT_WINDOW_MAX {
            break (lines, start == 0);
        }
        window = (window * 4).min(AUDIT_WINDOW_MAX);
    };
    let mut records = Vec::new();
    let mut skipped = 0usize;
    for line in lines.iter().rev().take(request.limit) {
        match serde_json::from_str::<Value>(line) {
            Ok(record) => records.push(record),
            Err(_) => skipped += 1,
        }
    }
    Ok(json!({
        "file": path.display().to_string(),
        "exists": true,
        "records": records,
        "limit": request.limit,
        "skipped": skipped,
        "complete": complete,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime() -> ReleaseRuntime {
        ReleaseRuntime {
            publish_program: Some(PathBuf::from("publish.exe")),
            build_program: Some(PathBuf::from("build.exe")),
            publish_args: vec!["-NoProfile".to_owned()],
            build_args: vec!["--profile".to_owned(), "host".to_owned()],
            release_root: PathBuf::from("releases"),
            audit_file: PathBuf::from("release-audit.jsonl"),
        }
    }

    fn scratch(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "neardesk-release-unit-{tag}-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn sign_request() -> SignRequest {
        serde_json::from_value(json!({
            "source": "C:/src/component",
            "version": "1.5.34",
            "sequence": 9,
            "kind": "wasm-plugin",
        }))
        .unwrap()
    }

    #[test]
    fn publisher_receives_the_contract_argv_after_launcher_arguments() {
        let argv: Vec<String> = sign_argv(&runtime(), &sign_request())
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect();
        assert_eq!(
            argv,
            [
                "-NoProfile",
                "C:/src/component",
                "1.5.34",
                "--sequence",
                "9",
                "--kind",
                "wasm-plugin",
                "--root",
                "releases",
            ]
        );
    }

    #[test]
    fn only_the_three_release_kinds_deserialize() {
        for kind in ["host", "strategy", "wasm-plugin"] {
            let request: SignRequest = serde_json::from_value(
                json!({"source":"s","version":"1.0.0","sequence":1,"kind":kind}),
            )
            .unwrap();
            assert_eq!(request.kind.as_str(), kind);
        }
        let error = match serde_json::from_value::<SignRequest>(
            json!({"source":"s","version":"1.0.0","sequence":1,"kind":"router"}),
        ) {
            Ok(_) => panic!("an unknown kind must be refused"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("router"), "{error}");
        assert!(
            error.contains("host") && error.contains("strategy") && error.contains("wasm-plugin"),
            "{error}"
        );
    }

    #[test]
    fn timeouts_stay_within_the_mcp_call_bound() {
        assert!(timeout(99).is_err());
        assert!(timeout(100).is_ok());
        assert!(timeout(MAX_TIMEOUT_MS).is_ok());
        assert!(timeout(MAX_TIMEOUT_MS + 1).is_err());
    }

    #[test]
    fn status_returns_the_newest_records_first_even_from_a_partial_tail() {
        let root = scratch("status");
        let audit = root.join("release-audit.jsonl");
        append_audit(
            &audit,
            &json!({"sequence": 0, "pad": "x".repeat(80 * 1024)}),
        )
        .unwrap();
        for sequence in 1..=3 {
            append_audit(&audit, &json!({"sequence": sequence})).unwrap();
        }
        let request: StatusRequest = serde_json::from_value(json!({"limit": 2})).unwrap();
        let status = status(&audit, &request).unwrap();
        assert_eq!(status["file"], json!(audit.display().to_string()));
        let records = status["records"].as_array().unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["sequence"], 3);
        assert_eq!(records[1]["sequence"], 2);
        assert_eq!(status["skipped"], 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_missing_audit_log_is_an_empty_status_not_an_error() {
        let root = scratch("missing");
        let audit = root.join("release-audit.jsonl");
        let request: StatusRequest = serde_json::from_value(json!({})).unwrap();
        assert_eq!(request.limit, DEFAULT_STATUS_LIMIT);
        let status = status(&audit, &request).unwrap();
        assert_eq!(status["exists"], false);
        assert_eq!(status["records"].as_array().map(Vec::len), Some(0));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_audit_append_preserves_every_earlier_byte() {
        let root = scratch("append");
        let audit = root.join("release-audit.jsonl");
        let first = audit_record(
            "session",
            "sign",
            json!({}),
            json!({"ok": true}),
            json!({}),
            None,
        );
        append_audit(&audit, &first).unwrap();
        let before = std::fs::read(&audit).unwrap();
        let second = audit_record(
            "session",
            "push",
            json!({}),
            json!({"ok": false, "error": "one peer refused"}),
            json!({}),
            Some(json!([{"peer": "laptop", "arrived": false}])),
        );
        append_audit(&audit, &second).unwrap();
        let after = std::fs::read(&audit).unwrap();
        assert!(after.starts_with(&before), "history must not be rewritten");
        assert_eq!(after.iter().filter(|byte| **byte == 10u8).count(), 2);
        let records: Vec<Value> = String::from_utf8(after)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records[0]["action"], "sign");
        assert_eq!(records[1]["action"], "push");
        assert_eq!(records[1]["peers_outcomes"][0]["peer"], "laptop");
        let _ = std::fs::remove_dir_all(&root);
    }
}
