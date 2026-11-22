//! Pins the listener-side liveness window against the file channel: with reconnection enabled the
//! listener watches an accepted session, and a media transfer must not be killed by a watchdog that
//! belongs to a link the listener already lost a race for. The user-visible failure this reproduces
//! is the one measured in the field: a transfer larger than the watchdog window (or one started
//! after it) hangs until the file-transfer deadline.
//!
//! The wait before the transfer is deliberate. The production trigger is any transfer that runs
//! longer than the listener's dead_after window (5 s by default), so its duration would depend on
//! the machine and the path. Waiting past the window first makes the same trigger deterministic:
//! on the faulty listener the session was already gone, so this test always failed.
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
    path::PathBuf,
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
            "neardesk-agent-stall-{tag}-{}-{}",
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

#[test]
fn a_transfer_after_the_listener_liveness_window_still_completes() {
    let scratch = Scratch::new("window");
    std::env::set_var("NEARLINK_DATA_DIR", scratch.0.join("network-state"));
    let laptop = scratch.0.join("laptop");
    let desktop = scratch.0.join("desktop");
    std::fs::create_dir_all(&laptop).unwrap();
    std::fs::create_dir_all(desktop.join("downloads")).unwrap();
    let laptop = laptop.canonicalize().unwrap();
    let downloads = desktop.join("downloads").canonicalize().unwrap();
    let receiver = Identity::generate();
    let controller = Identity::generate();
    let receiver_path = laptop.join("identity.pk8");
    let controller_path = desktop.join("identity.pk8");
    std::fs::write(&receiver_path, receiver.to_pkcs8()).unwrap();
    std::fs::write(&controller_path, controller.to_pkcs8()).unwrap();

    let data: Vec<u8> = (0..3 * 1024 * 1024 + 19)
        .map(|i| ((i * 73 + i / 251) % 256) as u8)
        .collect();
    std::fs::write(laptop.join("flight.bin"), &data).unwrap();
    let policy = Policy::from_json_str(
        &json!({"sys":{},"fs":{"roots":[laptop]}}).to_string(),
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
            local_id: "stall-laptop".into(),
            identity_file: receiver_path,
            signaling_server: server,
            controllers: BTreeMap::from([(
                public_key_hex(&controller.public_key()),
                policy,
            )]),
            local_port: host_port,
        };
        std::thread::spawn(move || neardesk_agent::serve_host(config, &stop))
    };
    std::thread::sleep(Duration::from_millis(300));

    let settings = ControllerSettings {
        connection: ControllerConfig {
            local_id: "stall-desktop".into(),
            identity_file: controller_path,
            signaling_server: server,
            peers: BTreeMap::from([(
                "laptop".into(),
                PeerConfig {
                    peer_id: "stall-laptop".into(),
                    public_key: public_key_hex(&receiver.public_key()),
                },
            )]),
            connect_timeout_ms: 30000,
        },
        download_root: downloads.clone(),
        collections: BTreeMap::new(),
        release: None,
    };
    let agent = settings.build().unwrap();

    // Establish the session first: that is when the listener's supervisor starts watching it.
    let (failed, report) = call(
        &agent,
        "fleet_snapshot",
        json!({"peers":["laptop"],"timeout_ms":30000}),
    );
    assert!(!failed, "snapshot: {report}");

    // Past the listener's reconnect watchdog window (ReconnectPolicy::default().dead_after).
    std::thread::sleep(Duration::from_secs(6));

    let destination = downloads.join("flight.bin");
    let (failed, receipt) = call(
        &agent,
        "fleet_download_file",
        json!({"peer":"laptop","path":laptop.join("flight.bin"),
        "destination":destination,"timeout_ms":20000}),
    );
    assert!(!failed, "download after the liveness window: {receipt}");
    assert_eq!(receipt["bytes"], data.len(), "{receipt}");
    assert_eq!(
        receipt["sha256"],
        hex::encode(Sha256::digest(&data)),
        "{receipt}"
    );
    assert_eq!(std::fs::read(&destination).unwrap(), data);

    drop(agent);
    stop.store(true, Ordering::Relaxed);
    host.join().unwrap().unwrap();
}
