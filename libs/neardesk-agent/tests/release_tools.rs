//! Tests for the host-side release tools. The configured publisher and builder are the local
//! PowerShell, so the tests observe the exact argv and JSON contract without a signing key.
#![cfg(windows)]

use neardesk_agent::{ControllerSettings, ReleaseTools};
use nearlink_fleet::{agent::Agent, runtime::ControllerConfig};
use nearlink_sdk::Identity;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const PUBLISHER_ECHO: &str = r#"& { $o = [ordered]@{ action = 'publish'; args = @($args) }; Write-Output ($o | ConvertTo-Json -Compress -Depth 5) }"#;
const BUILDER_ECHO: &str = r#"& { $o = [ordered]@{ action = 'build'; args = @($args) }; Write-Output ($o | ConvertTo-Json -Compress -Depth 5) }"#;

struct Scratch(PathBuf);
impl Scratch {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "neardesk-release-tools-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn powershell() -> PathBuf {
    let root = std::env::var("SystemRoot").expect("Windows sets SystemRoot");
    let path = Path::new(&root)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    assert!(path.is_file(), "missing {}", path.display());
    path
}

fn powershell_arguments(script: &str) -> Vec<String> {
    vec![
        "-NoProfile".to_owned(),
        "-NonInteractive".to_owned(),
        "-Command".to_owned(),
        script.to_owned(),
    ]
}

fn release_config(scratch: &Scratch) -> ReleaseTools {
    let root = scratch.0.join("releases");
    std::fs::create_dir_all(&root).unwrap();
    ReleaseTools {
        build_program: None,
        publish_program: None,
        build_args: Vec::new(),
        publish_args: Vec::new(),
        release_root: root,
        audit_file: Some(scratch.0.join("release-audit.jsonl")),
    }
}

fn settings(scratch: &Scratch, release: Option<ReleaseTools>) -> ControllerSettings {
    let identity_path = scratch.0.join("identity.pk8");
    std::fs::write(&identity_path, Identity::generate().to_pkcs8()).unwrap();
    let downloads = scratch.0.join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    ControllerSettings {
        connection: ControllerConfig {
            local_id: "release-desktop".into(),
            identity_file: identity_path,
            signaling_server: "127.0.0.1:1".parse().unwrap(),
            peers: BTreeMap::new(),
            connect_timeout_ms: 30000,
        },
        download_root: downloads.canonicalize().unwrap(),
        collections: BTreeMap::new(),
        release,
    }
}

fn call(agent: &Agent, tool: &str, arguments: Value) -> (bool, Value) {
    let reply = agent
        .handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":tool,"arguments":arguments}}))
        .unwrap();
    let result = &reply["result"];
    (
        result["isError"].as_bool().unwrap(),
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap(),
    )
}

fn sign(agent: &Agent, source: &Path, version: &str, sequence: u64, kind: &str) -> (bool, Value) {
    call(
        agent,
        "fleet_release_sign",
        json!({
            "source": source.display().to_string(),
            "version": version,
            "sequence": sequence,
            "kind": kind,
            "timeout_ms": 120000,
        }),
    )
}

fn audit_records(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn sign_runs_the_configured_publisher_with_the_documented_argv_and_returns_its_json() {
    let scratch = Scratch::new("sign");
    let mut release = release_config(&scratch);
    release.publish_program = Some(powershell().display().to_string());
    release.publish_args = powershell_arguments(PUBLISHER_ECHO);
    let root = release.release_root.clone();
    let audit = scratch.0.join("release-audit.jsonl");
    let agent = settings(&scratch, Some(release)).build().unwrap();
    let source = scratch.0.join("component");

    let (failed, result) = sign(&agent, &source, "1.5.34", 9, "host");
    assert!(!failed, "sign: {result}");
    assert_eq!(result["action"], "publish");
    let args = result["args"]
        .as_array()
        .expect("the fake publisher echoes argv");
    let expected = [
        json!(source.display().to_string()),
        json!("1.5.34"),
        json!("--sequence"),
        json!(9),
        json!("--kind"),
        json!("host"),
        json!("--root"),
        json!(root.display().to_string()),
    ];
    assert_eq!(args.len(), expected.len(), "{result}");
    for (index, argument) in expected.iter().enumerate() {
        assert_eq!(&args[index], argument, "argument {index}: {result}");
    }

    let records = audit_records(&audit);
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    assert_eq!(record["action"], "sign");
    assert_eq!(record["outcome"]["ok"], true);
    assert_eq!(record["release"]["version"], "1.5.34");
    assert_eq!(record["release"]["sequence"], 9);
    assert_eq!(record["release"]["kind"], "host");
    assert_eq!(record["args"]["source"], "component");
    assert_eq!(record["args"]["kind"], "host");
    assert!(
        record["session"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{}-", std::process::id())),
        "{record}"
    );
    assert!(record["at_unix_ms"].as_u64().unwrap() > 0);
    assert!(result.get("audit_error").is_none(), "{result}");
}

#[test]
fn build_runs_the_configured_builder_with_its_configured_arguments() {
    let scratch = Scratch::new("build");
    let mut release = release_config(&scratch);
    release.build_program = Some(powershell().display().to_string());
    release.build_args = powershell_arguments(BUILDER_ECHO);
    release.build_args.push("--profile".to_owned());
    release.build_args.push("host".to_owned());
    let audit = scratch.0.join("release-audit.jsonl");
    let agent = settings(&scratch, Some(release)).build().unwrap();

    let (failed, result) = call(&agent, "fleet_release_build", json!({"timeout_ms": 120000}));
    assert!(!failed, "build: {result}");
    assert_eq!(result["action"], "build");
    assert_eq!(result["args"], json!(["--profile", "host"]));

    let records = audit_records(&audit);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["action"], "build");
    assert_eq!(records[0]["outcome"]["ok"], true);
    assert!(result.get("audit_error").is_none(), "{result}");
}

#[test]
fn publisher_stdout_that_is_not_one_json_object_fails_with_the_stderr_tail() {
    let scratch = Scratch::new("not-json");
    let mut release = release_config(&scratch);
    release.publish_program = Some(powershell().display().to_string());
    release.publish_args = powershell_arguments(
        r#"& { [Console]::Error.WriteLine('malformed-publisher'); Write-Output 'not a json object' }"#,
    );
    let agent = settings(&scratch, Some(release)).build().unwrap();
    let audit = scratch.0.join("release-audit.jsonl");

    let (failed, result) = sign(
        &agent,
        &scratch.0.join("component"),
        "1.5.34",
        3,
        "strategy",
    );
    assert!(failed, "a non-JSON publisher must fail: {result}");
    let message = result["message"].as_str().expect("error message");
    assert!(message.contains("not one JSON object"), "{message}");
    assert!(message.contains("malformed-publisher"), "{message}");

    let records = audit_records(&audit);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["action"], "sign");
    assert_eq!(records[0]["outcome"]["ok"], false);
    assert!(
        records[0]["outcome"]["error"]
            .as_str()
            .unwrap()
            .contains("not one JSON object"),
        "{records:?}"
    );
}

#[test]
fn a_publisher_exit_failure_reports_the_stderr_tail() {
    let scratch = Scratch::new("exit");
    let mut release = release_config(&scratch);
    release.publish_program = Some(powershell().display().to_string());
    release.publish_args = powershell_arguments(
        r#"& { [Console]::Error.WriteLine('boundary gate failed'); Write-Output '{"ok":false}'; exit 1 }"#,
    );
    let agent = settings(&scratch, Some(release)).build().unwrap();

    let (failed, result) = sign(&agent, &scratch.0.join("component"), "1.5.34", 4, "host");
    assert!(failed, "a failed publisher must fail the tool: {result}");
    let message = result["message"].as_str().unwrap();
    assert!(message.contains("exited with"), "{message}");
    assert!(message.contains("boundary gate failed"), "{message}");
}

#[test]
fn a_timed_out_publisher_is_reported_as_a_timeout() {
    let scratch = Scratch::new("timeout");
    let mut release = release_config(&scratch);
    release.publish_program = Some(powershell().display().to_string());
    release.publish_args =
        powershell_arguments(r#"& { Start-Sleep -Milliseconds 5000; Write-Output '{"ok":true}' }"#);
    let agent = settings(&scratch, Some(release)).build().unwrap();

    let (failed, result) = call(
        &agent,
        "fleet_release_sign",
        json!({"source":"component","version":"1.5.34","sequence":5,"kind":"strategy","timeout_ms":500}),
    );
    assert!(failed, "a timed-out publisher must fail the tool: {result}");
    let message = result["message"].as_str().unwrap();
    assert!(message.contains("timed out"), "{message}");
}

#[test]
fn only_the_three_release_kinds_are_accepted() {
    let scratch = Scratch::new("kind");
    let mut release = release_config(&scratch);
    release.publish_program = Some(powershell().display().to_string());
    release.publish_args = powershell_arguments(PUBLISHER_ECHO);
    let agent = settings(&scratch, Some(release)).build().unwrap();

    let (failed, result) = sign(&agent, &scratch.0.join("component"), "1.5.34", 6, "router");
    assert!(failed, "an unknown kind must fail: {result}");
    let message = result["message"].as_str().unwrap();
    assert!(message.contains("router"), "{message}");
    assert!(message.contains("wasm-plugin"), "{message}");
}

#[test]
fn missing_release_configuration_reports_not_configured() {
    let scratch = Scratch::new("unconfigured");
    let agent = settings(&scratch, None).build().unwrap();

    let (failed, result) = sign(&agent, &scratch.0.join("component"), "1.5.34", 7, "host");
    assert!(failed, "{result}");
    assert!(
        result["message"]
            .as_str()
            .unwrap()
            .contains("not_configured"),
        "{result}"
    );

    let (failed, result) = call(&agent, "fleet_release_build", json!({}));
    assert!(failed, "{result}");
    assert!(
        result["message"]
            .as_str()
            .unwrap()
            .contains("not_configured"),
        "{result}"
    );

    let (failed, result) = call(&agent, "fleet_release_status", json!({}));
    assert!(failed, "{result}");
    assert!(
        result["message"]
            .as_str()
            .unwrap()
            .contains("not_configured"),
        "{result}"
    );
}

#[test]
fn status_returns_the_audit_tail_newest_first() {
    let scratch = Scratch::new("status");
    let mut release = release_config(&scratch);
    release.publish_program = Some(powershell().display().to_string());
    release.publish_args = powershell_arguments(PUBLISHER_ECHO);
    let audit = scratch.0.join("release-audit.jsonl");
    let agent = settings(&scratch, Some(release)).build().unwrap();
    let source = scratch.0.join("component");

    assert!(!sign(&agent, &source, "1.5.34", 1, "strategy").0);
    assert!(!sign(&agent, &source, "1.5.35", 2, "strategy").0);

    let (failed, status) = call(&agent, "fleet_release_status", json!({"limit": 10}));
    assert!(!failed, "status: {status}");
    assert_eq!(status["file"], json!(audit.display().to_string()));
    assert_eq!(status["exists"], true);
    let records = status["records"].as_array().unwrap();
    assert_eq!(records.len(), 2, "{status}");
    assert_eq!(records[0]["release"]["sequence"], 2);
    assert_eq!(records[0]["release"]["version"], "1.5.35");
    assert_eq!(records[1]["release"]["sequence"], 1);
    assert_eq!(
        records[0]["session"].as_str().unwrap(),
        records[1]["session"].as_str().unwrap(),
        "one Agent uses one session"
    );

    let (failed, status) = call(&agent, "fleet_release_status", json!({"limit": 1}));
    assert!(!failed, "status: {status}");
    assert_eq!(status["records"].as_array().map(Vec::len), Some(1));
    assert_eq!(status["records"][0]["release"]["sequence"], 2);
}

#[test]
fn audit_history_is_only_appended_never_rewritten() {
    let scratch = Scratch::new("append");
    let mut release = release_config(&scratch);
    release.publish_program = Some(powershell().display().to_string());
    release.publish_args = powershell_arguments(PUBLISHER_ECHO);
    let audit = scratch.0.join("release-audit.jsonl");
    let agent = settings(&scratch, Some(release)).build().unwrap();
    let source = scratch.0.join("component");

    assert!(!sign(&agent, &source, "1.5.34", 1, "host").0);
    let before = std::fs::read(&audit).unwrap();
    assert!(!sign(&agent, &source, "1.5.34", 2, "host").0);
    let after = std::fs::read(&audit).unwrap();
    assert!(
        after.starts_with(&before),
        "an audit append must preserve the earlier bytes"
    );
    assert_eq!(
        String::from_utf8(after).unwrap().lines().count(),
        2,
        "one line per audited action"
    );
}

#[test]
fn an_audit_append_failure_is_reported_without_hiding_the_action_result() {
    let scratch = Scratch::new("audit-failure");
    let mut release = release_config(&scratch);
    release.publish_program = Some(powershell().display().to_string());
    release.publish_args = powershell_arguments(PUBLISHER_ECHO);
    release.audit_file = Some(
        scratch
            .0
            .join("absent-directory")
            .join("release-audit.jsonl"),
    );
    let agent = settings(&scratch, Some(release)).build().unwrap();

    let (failed, result) = sign(&agent, &scratch.0.join("component"), "1.5.34", 8, "host");
    assert!(!failed, "the action itself succeeded: {result}");
    assert_eq!(result["action"], "publish");
    assert!(
        result["audit_error"].as_str().unwrap().contains("audit"),
        "{result}"
    );
}

#[test]
fn a_push_is_audited_with_the_per_peer_matrix() {
    let scratch = Scratch::new("push-audit");
    let release = release_config(&scratch);
    let audit = scratch.0.join("release-audit.jsonl");
    let agent = settings(&scratch, Some(release)).build().unwrap();
    let release_dir = scratch.0.join("releases").join("release-1.5.34");
    std::fs::create_dir_all(&release_dir).unwrap();
    std::fs::write(release_dir.join("manifest.json"), b"{}").unwrap();

    let (failed, result) = call(
        &agent,
        "fleet_push_release",
        json!({"peers": ["ghost"], "release": release_dir.display().to_string()}),
    );
    assert!(!failed, "a per-peer refusal is a row: {result}");
    assert_eq!(result["outcomes"][0]["error"], "not_registered");

    let records = audit_records(&audit);
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    assert_eq!(record["action"], "push");
    assert_eq!(record["args"]["peers"], json!(["ghost"]));
    assert_eq!(record["release"]["name"], "release-1.5.34");
    assert_eq!(record["outcome"]["ok"], false);
    assert_eq!(record["peers_outcomes"][0]["peer"], "ghost");
    assert_eq!(record["peers_outcomes"][0]["error"], "not_registered");
}

#[test]
fn controller_file_resolves_relative_release_paths_and_defaults_the_audit_log() {
    let scratch = Scratch::new("config");
    std::fs::write(
        scratch.0.join("identity.pk8"),
        Identity::generate().to_pkcs8(),
    )
    .unwrap();
    std::fs::create_dir_all(scratch.0.join("downloads")).unwrap();
    std::fs::create_dir_all(scratch.0.join("releases")).unwrap();
    let config = json!({
        "connection": {
            "local_id": "release-desktop",
            "identity_file": "identity.pk8",
            "signaling_server": "127.0.0.1:1",
            "connect_timeout_ms": 30000,
            "peers": {},
        },
        "download_root": "downloads",
        "release": {
            "publish_program": powershell().display().to_string(),
            "publish_args": powershell_arguments(PUBLISHER_ECHO),
            "release_root": "releases",
        },
    });
    let config_path = scratch.0.join("agent-controller.json");
    std::fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();

    let settings = ControllerSettings::from_file(&config_path).unwrap();
    let release = settings.release.as_ref().expect("release configuration");
    assert_eq!(release.release_root, scratch.0.join("releases"));
    assert_eq!(
        release.audit_file.as_deref(),
        Some(scratch.0.join("release-audit.jsonl").as_path())
    );
    let agent = settings.build().unwrap();

    let (failed, result) = sign(&agent, &scratch.0.join("component"), "1.5.34", 11, "host");
    assert!(!failed, "sign: {result}");
    let (failed, status) = call(&agent, "fleet_release_status", json!({}));
    assert!(!failed, "{status}");
    assert_eq!(status["records"][0]["release"]["sequence"], 11);
    assert!(scratch.0.join("release-audit.jsonl").is_file());
}
