//! Loopback test for the publish half of task 31 S5: a signed release directory is copied into a
//! peer's updates-incoming inbox over the same authenticated direct stream file transfer uses.
use neardesk_agent::ControllerSettings;
use nearlink_fleet::{
    access::public_key_hex,
    runtime::{ControllerConfig, HostConfig, PeerConfig},
    Policy,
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

struct Scratch(PathBuf);
impl Scratch {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "neardesk-agent-push-{tag}-{}-{}",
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

fn assert_same_tree(source: &Path, arrived: &Path) {
    let expected = relative_files(source);
    let actual = relative_files(arrived);
    assert_eq!(
        actual, expected,
        "the arrived release must hold the same paths"
    );
    for relative in expected {
        assert_eq!(
            std::fs::read(arrived.join(&relative)).unwrap(),
            std::fs::read(source.join(&relative)).unwrap(),
            "{} must arrive byte for byte",
            relative.display()
        );
    }
}

fn relative_files(root: &Path) -> Vec<PathBuf> {
    fn walk(root: &Path, directory: &Path, into: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                walk(root, &path, into);
            } else {
                into.push(path.strip_prefix(root).unwrap().to_path_buf());
            }
        }
    }
    let mut files = Vec::new();
    walk(root, root, &mut files);
    files.sort();
    files
}

#[test]
fn a_pushed_release_arrives_byte_identical_and_is_never_replaced() {
    let scratch = Scratch::new("release");
    std::env::set_var("NEARLINK_DATA_DIR", scratch.0.join("network-state"));
    let laptop = scratch.0.join("laptop");
    let desktop = scratch.0.join("desktop");
    std::fs::create_dir_all(&laptop).unwrap();
    std::fs::create_dir_all(desktop.join("downloads")).unwrap();
    let receiver = Identity::generate();
    let controller = Identity::generate();
    let receiver_path = laptop.join("identity.pk8");
    let controller_path = desktop.join("identity.pk8");
    std::fs::write(&receiver_path, receiver.to_pkcs8()).unwrap();
    std::fs::write(&controller_path, controller.to_pkcs8()).unwrap();

    // A release directory in the shipped layout. The transport never parses it: the signature
    // would be checked by an arrival scan on the receiver, which this test does not run.
    let release_name = "release-1.5.33";
    let release = scratch.0.join("releases").join(release_name);
    std::fs::create_dir_all(release.join("objects")).unwrap();
    std::fs::write(
        release.join("manifest.json"),
        br#"{"payload":"{\"schema\":1}","signature":"00"}"#,
    )
    .unwrap();
    let payloads: [&[u8]; 1] = [b"signed host payload"];
    for payload in payloads {
        let name = hex::encode(Sha256::digest(payload));
        std::fs::write(release.join("objects").join(name), payload).unwrap();
    }

    let server = signaling();
    let stop = Arc::new(AtomicBool::new(false));
    let bind = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let host_port = bind.local_addr().unwrap().port();
    drop(bind);
    let host = {
        let stop = stop.clone();
        let config = HostConfig {
            local_id: "push-laptop".into(),
            identity_file: receiver_path,
            signaling_server: server,
            // Pairing is what allows a controller to drop a candidate here; the pinned signature,
            // not the grant, decides whether it later becomes a release.
            controllers: BTreeMap::from([(
                public_key_hex(&controller.public_key()),
                Policy::default(),
            )]),
            local_port: host_port,
        };
        std::thread::spawn(move || neardesk_agent::serve_host(config, &stop))
    };
    std::thread::sleep(Duration::from_millis(300));

    let settings = ControllerSettings {
        connection: ControllerConfig {
            local_id: "push-desktop".into(),
            identity_file: controller_path,
            signaling_server: server,
            peers: BTreeMap::from([(
                "laptop".into(),
                PeerConfig {
                    peer_id: "push-laptop".into(),
                    public_key: public_key_hex(&receiver.public_key()),
                },
            )]),
            connect_timeout_ms: 30000,
        },
        download_root: desktop.join("downloads").canonicalize().unwrap(),
        collections: BTreeMap::new(),
        release: None,
    };
    let agent = settings.build().unwrap();
    let inbox = laptop.join("updates-incoming");
    let arrived = inbox.join(release_name);
    let staging_root = laptop.join(".neardesk-push-staging");

    let (failed, receipt) = call(
        &agent,
        "fleet_push_release",
        json!({"peers":["laptop"], "release": release.to_string_lossy(), "timeout_ms": 60000}),
    );
    assert!(!failed, "push: {receipt}");
    assert_eq!(receipt["release"], release_name);
    assert_eq!(receipt["files"], 2);
    assert_eq!(receipt["succeeded"], 1, "{receipt}");
    assert_eq!(receipt["failed"], 0, "{receipt}");
    assert_eq!(receipt["outcomes"][0]["peer"], "laptop", "{receipt}");
    assert_eq!(receipt["outcomes"][0]["arrived"], true, "{receipt}");
    assert_eq!(receipt["outcomes"][0]["files"], 2, "{receipt}");
    assert!(
        arrived.is_dir(),
        "the release must arrive under its own directory"
    );
    assert_same_tree(&release, &arrived);
    assert!(
        std::fs::read_dir(&staging_root)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "a published push must not leave a staging directory behind"
    );

    // The same release must not replace the bytes that already arrived.
    let (failed, receipt) = call(
        &agent,
        "fleet_push_release",
        json!({"peers":["laptop"], "release": release.to_string_lossy(), "timeout_ms": 60000}),
    );
    assert!(
        !failed,
        "a per-peer refusal is a row, not a tool error: {receipt}"
    );
    assert_eq!(receipt["succeeded"], 0, "{receipt}");
    assert_eq!(receipt["failed"], 1, "{receipt}");
    assert_eq!(receipt["outcomes"][0]["arrived"], false, "{receipt}");
    let error = receipt["outcomes"][0]["error"].as_str().unwrap();
    assert!(
        error.contains("already arrived"),
        "unexpected refusal: {error}"
    );
    assert_same_tree(&release, &arrived);

    // An unknown peer is a row too, so one bad name cannot hide the others.
    let (failed, receipt) = call(
        &agent,
        "fleet_push_release",
        json!({"peers":["ghost"], "release": release.to_string_lossy()}),
    );
    assert!(!failed, "{receipt}");
    assert_eq!(receipt["outcomes"][0]["error"], "not_registered");

    drop(agent);
    stop.store(true, Ordering::Relaxed);
    host.join().unwrap().unwrap();
}
