//! Tool-level rollout tests: plan validation, the orchestration report returned as the tool
//! result, and the append-only audit record. No link is established: every peer named here is
//! unknown to the controller, which is a per-peer report row by design.
use neardesk_agent::{ControllerSettings, ReleaseTools};
use nearlink_fleet::{agent::Agent, runtime::ControllerConfig};
use nearlink_sdk::Identity;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

struct Scratch(PathBuf);
impl Scratch {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "neardesk-rollout-{tag}-{}-{}",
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

/// A release directory in the shipped layout. The transport never parses the signature; the
/// receiver decides whether it is a release.
fn release(tree: &Path) -> PathBuf {
    let directory = tree.join("releases").join("release-1.5.34");
    std::fs::create_dir_all(directory.join("objects")).unwrap();
    let payload = json!({
        "schema": 1,
        "sequence": 11,
        "version": "1.5.34",
        "platform": "windows-x86_64",
        "expires_unix": 0,
        "components": [],
    })
    .to_string();
    std::fs::write(
        directory.join("manifest.json"),
        json!({"payload": payload, "signature": "00"}).to_string(),
    )
    .unwrap();
    let object = b"signed host payload";
    std::fs::write(
        directory
            .join("objects")
            .join(hex::encode(Sha256::digest(object))),
        object,
    )
    .unwrap();
    directory
}

fn release_tools(scratch: &Scratch, audit: &Path) -> ReleaseTools {
    let root = scratch.0.join("update-root");
    std::fs::create_dir_all(&root).unwrap();
    ReleaseTools {
        build_program: None,
        publish_program: None,
        build_args: Vec::new(),
        publish_args: Vec::new(),
        release_root: root,
        audit_file: Some(audit.to_path_buf()),
    }
}

fn settings(scratch: &Scratch, release: Option<ReleaseTools>) -> ControllerSettings {
    let identity_path = scratch.0.join("identity.pk8");
    std::fs::write(&identity_path, Identity::generate().to_pkcs8()).unwrap();
    let downloads = scratch.0.join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    ControllerSettings {
        connection: ControllerConfig {
            local_id: "rollout-desktop".into(),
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

fn audit_records(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn rollout_parameter_errors_are_tool_errors_before_any_peer_is_contacted() {
    let scratch = Scratch::new("params");
    let agent = settings(&scratch, None).build().unwrap();
    let release = release(&scratch.0);
    let path = release.to_string_lossy().to_string();

    let cases = [
        json!({"peers": [], "release": path.clone()}),
        json!({"peers": ["a", "a"], "release": path.clone()}),
        json!({"peers": ["a", "b"], "release": path.clone(), "canary": "ghost"}),
        json!({"peers": ["a", "b", "c"], "release": path.clone(), "waves": [["b"]]}),
        json!({"peers": ["a", "b"], "release": path.clone(), "waves": [["b"], ["b"]]}),
        json!({"peers": ["a", "b"], "release": "relative/release-1.5.34"}),
        json!({"peers": ["a"], "release": scratch.0.join("absent").to_string_lossy()}),
    ];
    for arguments in cases {
        let (failed, result) = call(&agent, "fleet_rollout", arguments.clone());
        assert!(failed, "arguments must be refused: {arguments}: {result}");
        assert!(
            result["message"]
                .as_str()
                .map_or(false, |message| !message.is_empty()),
            "{result}"
        );
    }

    // A release directory without a manifest is a local release error, not a per-peer row.
    let broken = scratch.0.join("releases").join("broken-release");
    std::fs::create_dir_all(broken.join("objects")).unwrap();
    std::fs::write(broken.join("objects").join("x"), b"x").unwrap();
    let (failed, result) = call(
        &agent,
        "fleet_rollout",
        json!({"peers": ["a"], "release": broken.to_string_lossy()}),
    );
    assert!(failed, "{result}");
    assert!(
        result["message"].as_str().unwrap().contains("release"),
        "{result}"
    );
}

#[test]
fn a_failed_canary_is_a_report_row_and_the_whole_action_is_audited() {
    let scratch = Scratch::new("canary");
    let audit = scratch.0.join("release-audit.jsonl");
    let agent = settings(&scratch, Some(release_tools(&scratch, &audit)))
        .build()
        .unwrap();
    let release = release(&scratch.0);

    let (failed, report) = call(
        &agent,
        "fleet_rollout",
        json!({"peers": ["ghost-canary", "ghost-wave"],
            "release": release.to_string_lossy(), "timeout_ms": 500}),
    );
    assert!(
        !failed,
        "peer failures are report rows, not a tool error: {report}"
    );
    assert_eq!(report["completed"], false, "{report}");
    assert_eq!(report["stopped_at"], "canary", "{report}");
    assert_eq!(report["attempted"], 1, "{report}");
    assert_eq!(report["succeeded"], 0, "{report}");
    assert_eq!(report["failed"], 1, "{report}");
    assert_eq!(report["not_attempted"], json!(["ghost-wave"]), "{report}");
    assert_eq!(report["stages"][0]["stage"], "canary");
    assert_eq!(report["stages"][0]["passed"], false);
    let row = &report["stages"][0]["rows"][0];
    assert_eq!(row["peer"], "ghost-canary");
    assert_eq!(row["status"], "failed");
    assert_eq!(row["deploy_error"], "not_registered");
    assert!(report.get("audit_error").is_none(), "{report}");

    let records = audit_records(&audit);
    let record = records.last().expect("the rollout must be audited");
    assert_eq!(record["action"], "rollout");
    assert_eq!(record["args"]["peers"], json!(["ghost-canary", "ghost-wave"]));
    assert_eq!(record["args"]["canary"], json!(["ghost-canary"]));
    assert_eq!(record["args"]["waves"], json!([["ghost-wave"]]));
    assert_eq!(record["args"]["timeout_ms"], 500);
    assert_eq!(record["release"]["name"], "release-1.5.34");
    assert_eq!(record["release"]["version"], "1.5.34");
    assert_eq!(record["release"]["sequence"], 11);
    assert_eq!(record["outcome"]["ok"], false);
    assert!(record["outcome"]["error"]
        .as_str()
        .unwrap()
        .contains("stopped at canary"));
    assert_eq!(record["peers_outcomes"][0]["peer"], "ghost-canary");
    assert_eq!(record["peers_outcomes"][0]["deploy_error"], "not_registered");
}

#[test]
fn an_explicit_canary_and_waves_shape_the_returned_report() {
    let scratch = Scratch::new("plan");
    let agent = settings(&scratch, None).build().unwrap();
    let release = release(&scratch.0);

    let (failed, report) = call(
        &agent,
        "fleet_rollout",
        json!({"peers": ["a", "b", "c"], "release": release.to_string_lossy(),
            "canary": "b", "waves": [["c"], ["a"]], "timeout_ms": 500}),
    );
    assert!(!failed, "{report}");
    assert_eq!(report["stopped_at"], "canary");
    assert_eq!(report["stages"][0]["rows"][0]["peer"], "b");
    assert_eq!(
        report["not_attempted"],
        json!(["c", "a"]),
        "the uncontacted peers keep the wave order"
    );
}

#[test]
fn update_state_reports_an_unknown_peer_as_a_row() {
    let scratch = Scratch::new("state");
    let agent = settings(&scratch, None).build().unwrap();

    let (failed, result) = call(
        &agent,
        "fleet_update_state",
        json!({"peers": ["ghost-a", "ghost-b"]}),
    );
    assert!(!failed, "{result}");
    assert_eq!(result["succeeded"], 0);
    assert_eq!(result["failed"], 2);
    assert_eq!(result["outcomes"][0]["peer"], "ghost-a");
    assert_eq!(result["outcomes"][0]["status"], "not_registered");
    assert_eq!(result["outcomes"][1]["status"], "not_registered");

    let (failed, result) = call(&agent, "fleet_update_state", json!({"peers": []}));
    assert!(failed, "an empty peer list is a tool error: {result}");
}
