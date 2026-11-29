//! Real encrypted direct links for the rollout half of task 31 S5.
//!
//! The peer runs the real agent host over local signalling: the push really lands in its
//! `updates-incoming`, the read-only update state request really reports those files, and a
//! rollout whose machine has not swapped is reported as a failed gate instead of a success.
//!
//! The desktop update worker is not part of this crate. Where the positive verification path is
//! needed, the test writes exactly the files that worker publishes (store pointer, stored
//! manifest, runtime receipt). That exercises the comparison over the wire; it does not claim a
//! production swap happened.
use neardesk_agent::ControllerSettings;
use nearlink_fleet::{
    access::public_key_hex,
    runtime::{ControllerConfig, PeerConfig},
};
use nearlink_sdk::Identity;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

const OBJECT: &[u8] = b"signed host payload";

struct Scratch(PathBuf);
impl Scratch {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "neardesk-agent-rollout-link-{tag}-{}-{}",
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

fn signaling() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    std::thread::spawn(move || nearlink_signaling::serve(address).unwrap());
    let deadline = Instant::now() + Duration::from_secs(3);
    while TcpStream::connect_timeout(&address, Duration::from_millis(50)).is_err() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    address
}

fn call(agent: &nearlink_fleet::agent::Agent, tool: &str, arguments: Value) -> (bool, Value) {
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

/// A signed-envelope release directory in the shipped layout; returns the directory, the envelope
/// bytes and the payload whose SHA-256 is the stored release digest.
fn release(tree: &Path, name: &str) -> (PathBuf, String, String) {
    let directory = tree.join("releases").join(name);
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
    let envelope = json!({"payload": &payload, "signature": "00"}).to_string();
    std::fs::write(directory.join("manifest.json"), &envelope).unwrap();
    std::fs::write(
        directory
            .join("objects")
            .join(hex::encode(Sha256::digest(OBJECT))),
        OBJECT,
    )
    .unwrap();
    (directory, envelope, payload)
}

#[test]
fn a_rollout_pushes_for_real_and_never_calls_an_unswapped_machine_healthy() {
    let scratch = Scratch::new("mixed");
    std::env::set_var("NEARLINK_DATA_DIR", scratch.0.join("network-state"));
    let laptop = scratch.0.join("laptop");
    let desktop = scratch.0.join("desktop");
    std::fs::create_dir_all(&laptop).unwrap();
    std::fs::create_dir_all(desktop.join("downloads")).unwrap();
    let laptop = laptop.canonicalize().unwrap();
    let downloads = desktop.join("downloads").canonicalize().unwrap();
    let receiver = Identity::generate();
    let controller = Identity::generate();
    std::fs::create_dir(laptop.join("keys")).unwrap();
    let receiver_path = laptop.join("keys/identity.pk8");
    let controller_path = desktop.join("identity.pk8");
    std::fs::write(&receiver_path, receiver.to_pkcs8()).unwrap();
    std::fs::write(&controller_path, controller.to_pkcs8()).unwrap();

    let store_directory = scratch.0.join("protected-install/downloads");
    let release_name = "release-1.5.34";
    let (release, envelope, payload) = release(&scratch.0, release_name);

    let server = signaling();
    let stop = Arc::new(AtomicBool::new(false));
    let bind = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let host_port = bind.local_addr().unwrap().port();
    drop(bind);
    let host = {
        let stop = stop.clone();
        let config_path = laptop.join("agent-host.json");
        std::fs::write(&config_path, json!({
            "local_id":"rollout-laptop", "identity_file":receiver_path,
            "signaling_server":server, "local_port":host_port,
            "controllers":{public_key_hex(&controller.public_key()):{}}
        }).to_string()).unwrap();
        let update_base = laptop.clone();
        let update_store = store_directory.clone();
        std::thread::spawn(move || neardesk_agent::run_client_host(&config_path, &update_base, &update_store, None, &stop))
    };
    std::thread::sleep(Duration::from_millis(300));

    let settings = ControllerSettings {
        connection: ControllerConfig {
            local_id: "rollout-desktop".into(),
            identity_file: controller_path,
            signaling_server: server,
            peers: BTreeMap::from([(
                "laptop".into(),
                PeerConfig {
                    peer_id: "rollout-laptop".into(),
                    public_key: public_key_hex(&receiver.public_key()),
                },
            )]),
            connect_timeout_ms: 30000,
        },
        download_root: downloads,
        collections: BTreeMap::new(),
        release: None,
    };
    let agent = settings.build().unwrap();

    // Nothing has arrived yet: the state request answers with explicit empties, not guesses.
    let (failed, state) = call(
        &agent,
        "fleet_update_state",
        json!({"peers": ["laptop"]}),
    );
    assert!(!failed, "state: {state}");
    assert_eq!(state["succeeded"], 1, "{state}");
    let row = &state["outcomes"][0];
    assert_eq!(row["status"], "ok", "{state}");
    assert_eq!(row["state"]["base"], json!(laptop.display().to_string()));
    assert_eq!(row["state"]["store"]["status"], "not_configured");
    assert_eq!(row["state"]["store"]["active"], Value::Null);
    assert_eq!(row["state"]["runtime"]["status"], "absent");
    assert_eq!(row["state"]["inbox"]["status"], "absent");

    // A real rollout over the real link. The push must land byte for byte; verification must fail
    // because no worker consumed the arrival and nothing reports the new version running.
    let (failed, report) = call(
        &agent,
        "fleet_rollout",
        json!({"peers": ["laptop"], "release": release.to_string_lossy(), "timeout_ms": 4000}),
    );
    assert!(!failed, "rollout: {report}");
    assert_eq!(report["completed"], false, "{report}");
    assert_eq!(report["stopped_at"], "canary", "{report}");
    assert_eq!(report["attempted"], 1, "{report}");
    assert_eq!(report["succeeded"], 0, "{report}");
    assert_eq!(report["failed"], 1, "{report}");
    assert_eq!(report["not_attempted"], json!([]), "{report}");
    let row = &report["stages"][0]["rows"][0];
    assert_eq!(row["peer"], "laptop");
    assert_eq!(row["status"], "failed", "{report}");
    assert_eq!(row["installed"], "1.5.34", "{report}");
    let health_error = row["health_error"].as_str().unwrap();
    assert!(health_error.contains("not confirmed"), "{health_error}");
    assert!(health_error.contains("1.5.34"), "{health_error}");

    let arrived = laptop.join("updates-incoming").join(release_name);
    assert!(
        arrived.is_dir(),
        "the release must really be pushed into updates-incoming"
    );
    assert_eq!(
        std::fs::read(arrived.join("manifest.json")).unwrap(),
        envelope.as_bytes()
    );
    assert_eq!(
        std::fs::read(
            arrived
                .join("objects")
                .join(hex::encode(Sha256::digest(OBJECT)))
        )
        .unwrap(),
        OBJECT
    );

    // The state request now reports the waiting arrival.
    let (failed, state) = call(
        &agent,
        "fleet_update_state",
        json!({"peers": ["laptop"]}),
    );
    assert!(!failed, "state: {state}");
    let inbox = &state["outcomes"][0]["state"]["inbox"];
    assert_eq!(inbox["status"], "present", "{state}");
    assert_eq!(inbox["pending"], json!([release_name]), "{state}");
    assert_eq!(inbox["accepted"], json!([]), "{state}");

    // The positive path: publish exactly the files the desktop update worker writes after a swap.
    let digest = hex::encode(Sha256::digest(payload.as_bytes()));
    let store = store_directory;
    let stored = store.join("releases").join(format!("11-{digest}"));
    std::fs::create_dir_all(&stored).unwrap();
    std::fs::write(stored.join("manifest.json"), envelope.as_bytes()).unwrap();
    std::fs::write(
        store.join("active.json"),
        json!({"sequence": 11, "digest": digest, "directory": format!("11-{digest}")})
            .to_string(),
    )
    .unwrap();
    let runtime = laptop.join("updates-runtime");
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::write(
        runtime.join(format!("runtime-{}.json", std::process::id())),
        json!({"pid": std::process::id(),
            "process_start": neardesk_agent::process_identity::running(std::process::id()).unwrap(),
            "reported_unix": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),
            "generation_digest": digest,
            "host_version": "1.5.0", "sequence": 11,
            "release_version": "1.5.34", "component_version": "1.5.34", "activated_unix": 1})
        .to_string(),
    )
    .unwrap();

    // A retried rollout: deploy asks the state first and sees the release already arrived, so it
    // does not issue the push the receiver would refuse; verification then sees the target running.
    let (failed, report) = call(
        &agent,
        "fleet_rollout",
        json!({"peers": ["laptop"], "release": release.to_string_lossy(), "timeout_ms": 4000}),
    );
    assert!(!failed, "rollout retry: {report}");
    assert_eq!(report["completed"], true, "{report}");
    assert_eq!(report["stopped_at"], Value::Null, "{report}");
    assert_eq!(report["succeeded"], 1, "{report}");
    let row = &report["stages"][0]["rows"][0];
    assert_eq!(row["status"], "ok", "{report}");
    assert_eq!(row["installed"], "1.5.34", "{report}");
    assert_eq!(row["running"], "1.5.34", "{report}");

    // The state request names the active identity and the running receipt from the real files.
    let (failed, state) = call(
        &agent,
        "fleet_update_state",
        json!({"peers": ["laptop"]}),
    );
    assert!(!failed, "state: {state}");
    let stored_state = &state["outcomes"][0]["state"]["store"];
    assert_eq!(stored_state["status"], "present");
    assert_eq!(stored_state["active"]["sequence"], 11);
    assert_eq!(stored_state["active"]["version"], "1.5.34");
    assert_eq!(stored_state["active"]["digest"], digest);
    let receipts = state["outcomes"][0]["state"]["runtime"]["receipts"]
        .as_array()
        .unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["release_version"], "1.5.34");
    assert_eq!(receipts[0]["sequence"], 11);

    drop(agent);
    stop.store(true, Ordering::Relaxed);
    host.join().unwrap().unwrap();
}
