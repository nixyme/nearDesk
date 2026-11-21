//! Real encrypted direct links and local signalling; no hardware or production service.
use neardesk_agent::{Collection, ControllerSettings};
use nearlink_fleet::{
    access::public_key_hex,
    agent::Agent,
    runtime::{ControllerConfig, HostConfig, PeerConfig},
    Policy,
};
use nearlink_sdk::Identity;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    net::{SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

struct Scratch(PathBuf);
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

#[test]
fn collect_binary_logs_verify_resume_and_enforce_both_machines_roots() {
    let root = Scratch(std::env::temp_dir().join(
        format!("neardesk-agent-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()),
    ));
    let logs = root.0.join("laptop");
    let downloads = root.0.join("desktop");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::create_dir_all(&downloads).unwrap();
    std::env::set_var("NEARLINK_DATA_DIR", root.0.join("network-state"));
    let logs = logs.canonicalize().unwrap();
    let downloads = downloads.canonicalize().unwrap();
    let controller = Identity::generate();
    let laptop = Identity::generate();
    let controller_path = root.0.join("controller.pk8");
    let laptop_path = root.0.join("laptop.pk8");
    std::fs::write(&controller_path, controller.to_pkcs8()).unwrap();
    std::fs::write(&laptop_path, laptop.to_pkcs8()).unwrap();
    let data: Vec<u8> = (0..3 * 1024 * 1024 + 19)
        .map(|i| ((i * 73 + i / 251) % 256) as u8)
        .collect();
    std::fs::write(logs.join("flight.bin"), &data).unwrap();
    let program = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
    let collect_args = if cfg!(windows) {
        vec!["/D", "/C", "copy /b flight.bin collected.bin >nul"]
    } else {
        vec!["-c", "cp flight.bin collected.bin"]
    };
    let policy = Policy::from_json_str(
        &json!({"sys":{},"fs":{"roots":[logs]},
        "term":{"allow_programs":[program],"cwd_roots":[logs]}})
        .to_string(),
    )
    .unwrap();
    let server = signaling();
    let stop = Arc::new(AtomicBool::new(false));
    let bind = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let host_port = bind.local_addr().unwrap().port();
    drop(bind);
    let host = {
        let stop = stop.clone();
        let config = HostConfig {
            local_id: "field-laptop".into(),
            identity_file: laptop_path,
            signaling_server: server,
            controllers: BTreeMap::from([(public_key_hex(&controller.public_key()), policy)]),
            local_port: host_port,
        };
        std::thread::spawn(move || neardesk_agent::serve_host(config, &stop))
    };
    // Listener registration is asynchronous. The controller still exercises the actual dial.
    std::thread::sleep(Duration::from_millis(300));
    let settings = || ControllerSettings {
        connection: ControllerConfig {
            local_id: "desktop".into(),
            identity_file: controller_path.clone(),
            signaling_server: server,
            peers: BTreeMap::from([(
                "laptop".into(),
                PeerConfig {
                    peer_id: "field-laptop".into(),
                    public_key: public_key_hex(&laptop.public_key()),
                },
            )]),
            connect_timeout_ms: 30000,
        },
        download_root: downloads.clone(),
        collections: BTreeMap::from([(
            "flight".into(),
            Collection {
                program: program.into(),
                args: collect_args.iter().map(|s| s.to_string()).collect(),
                cwd: Some(logs.to_string_lossy().into()),
                result_path: logs.join("collected.bin").to_string_lossy().into(),
                timeout_ms: 5000,
            },
        )]),
        release: None,
    };
    let agent = settings().build().unwrap();
    let destination = downloads.join("flight.bin");
    let (failed, receipt) = call(
        &agent,
        "fleet_collect_logs",
        json!({"peer":"laptop","collection":"flight","destination":destination,"timeout_ms":60000}),
    );
    assert!(!failed, "collection: {receipt}");
    assert_eq!(receipt["bytes"], data.len());
    assert_eq!(receipt["sha256"], hex::encode(Sha256::digest(&data)));
    assert_eq!(std::fs::read(&destination).unwrap(), data);

    // Existing user content is never replaced, including when a collector would otherwise run.
    let (failed, _) = call(
        &agent,
        "fleet_download_file",
        json!({"peer":"laptop","path":logs.join("flight.bin"),"destination":destination}),
    );
    assert!(failed);
    assert_eq!(std::fs::read(&destination).unwrap(), data);

    // A durable prefix from an interrupted process is sufficient; no in-memory server token.
    let prefix_len = 173_091;
    let resume_path = downloads.join("resumed.bin");
    let source = format!(
        "{}:{}",
        public_key_hex(&laptop.public_key()),
        logs.join("flight.bin").display()
    );
    std::fs::write(
        downloads.join(".resumed.bin.neardesk-part"),
        &data[..prefix_len],
    )
    .unwrap();
    std::fs::write(
        downloads.join(".resumed.bin.neardesk-part.json"),
        json!({"version":1,"source":source}).to_string(),
    )
    .unwrap();
    let (failed, receipt) = call(
        &agent,
        "fleet_download_file",
        json!({"peer":"laptop","path":logs.join("flight.bin"),"destination":resume_path,"timeout_ms":60000}),
    );
    assert!(!failed, "resume: {receipt}");
    assert_eq!(receipt["resumed_bytes"], prefix_len);
    assert_eq!(std::fs::read(&resume_path).unwrap(), data);

    let (failed, _) = call(
        &agent,
        "fleet_download_file",
        json!({"peer":"laptop","path":controller_path,"destination":downloads.join("forbidden.bin")}),
    );
    assert!(failed);
    assert!(!downloads.join("forbidden.bin").exists());
    let (failed, _) = call(
        &agent,
        "fleet_download_file",
        json!({"peer":"laptop","path":logs.join("flight.bin"),"destination":root.0.join("outside.bin")}),
    );
    assert!(failed);
    assert!(!root.0.join("outside.bin").exists());

    // A correct address is insufficient: the controller pins the independently paired key.
    drop(agent);
    let reconnected = settings().build().unwrap();
    let (failed, report) = call(
        &reconnected,
        "fleet_snapshot",
        json!({"peers":["laptop"],"timeout_ms":30000}),
    );
    assert!(!failed, "fixed-port listener did not re-arm: {report}");
    drop(reconnected);
    let mut wrong_settings = settings();
    wrong_settings
        .connection
        .peers
        .get_mut("laptop")
        .unwrap()
        .public_key = public_key_hex(&Identity::generate().public_key());
    let wrong = wrong_settings.build().unwrap();
    let (failed, report) = call(
        &wrong,
        "fleet_snapshot",
        json!({"peers":["laptop"],"timeout_ms":30000}),
    );
    assert!(failed, "wrong key unexpectedly accepted: {report}");
    assert!(
        report.to_string().contains("key mismatch"),
        "wrong-key result: {report}"
    );
    drop(wrong);
    stop.store(true, Ordering::Relaxed);
    host.join().unwrap().unwrap();
}
