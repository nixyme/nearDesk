//! Same project operations with only the host selector changed. No physical hardware is used.
use neardesk_agent::native::{self, Controller, Identity};
use nearlink_fleet::agent::Agent;
use serde_json::{json, Value};
use std::{
    fs,
    net::{SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Fixture {
    root: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<Result<(), String>>>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            assert!(t.join().unwrap().is_ok());
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn call(agent: &Agent, name: &str, args: Value) -> (bool, Value) {
    let r=agent.handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
    (
        r["result"]["isError"].as_bool().unwrap(),
        serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap(),
    )
}
fn ok(agent: &Agent, name: &str, args: Value) -> Value {
    let (bad, value) = call(agent, name, args);
    assert!(!bad, "{name}: {value}");
    value
}
fn connector() -> native::Connector {
    Arc::new(|peer, budget| {
        TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], peer.agent_port)), budget)
            .map_err(|e| e.to_string())
    })
}
#[test]
fn local_and_remote_share_file_command_and_device_grant_semantics() {
    let root = std::env::temp_dir().join(format!(
        "neardesk-host-parity-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let mut fixture = Fixture {
        root: root.clone(),
        stop: Arc::new(AtomicBool::new(false)),
        thread: None,
    };
    for name in ["local", "remote", "downloads", "state"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    let controller = Identity::generate();
    let restricted_controller = Identity::generate();
    let host = Identity::generate();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    #[cfg(windows)]
    let (program, args, port) = (
        PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe"),
        vec![
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::Write('same-command')",
        ],
        "COM999999".to_owned(),
    );
    #[cfg(unix)]
    let (program, args, port) = (
        PathBuf::from("/bin/sh"),
        vec!["-c", "printf same-command"],
        root.join("nonexistent-serial")
            .to_string_lossy()
            .into_owned(),
    );
    let grant = |name: &str| {
        json!({"projects":{"lab":{"workspace":root.join(name),"files":true,
        "tools":{"query":{"program":program,"args":args,"max_duration_ms":5000}},
        "serial":{"board":{"port":port,"resource":"fc","write":false}},
        "devices":{"fc":{"serial":"board","operations":["aifpv_info"]}}}}})
    };
    let owner = hex::encode(controller.public_key());
    let restricted_owner = hex::encode(restricted_controller.public_key());
    let host_config = root.join("remote-host.json");
    fs::write(
        &host_config,
        json!({"transport":"native","listen_port":address.port(),"controllers":{owner.clone():{},restricted_owner:{}},
        "development":{"controllers":{owner:{"embedded":grant("remote")}}}})
        .to_string(),
    )
    .unwrap();
    let host_key = hex::encode(host.public_key());
    let (stop, host_dir) = (fixture.stop.clone(), root.clone());
    fixture.thread = Some(std::thread::spawn(move || {
        native::run_host(
            &host_config,
            host,
            &host_dir,
            &host_dir.join("updates"),
            None,
            &stop,
        )
    }));
    let deadline = Instant::now() + Duration::from_secs(5);
    while TcpStream::connect_timeout(&address, Duration::from_millis(50)).is_err() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let config = root.join("controller.json");
    let settings = json!({"transport":"native","download_root":root.join("downloads"),"sync_plugins":false,
        "local":{"state_directory":root.join("state"),"embedded":grant("local")},
        "peers":{"bench":{"id":"bench","public_key":host_key,"agent_port":address.port()}}});
    fs::write(&config, settings.to_string()).unwrap();
    let agent = Controller::from_file(&config)
        .unwrap()
        .build(controller.clone(), connector())
        .unwrap();
    let hosts = ok(
        &agent,
        "fleet_hosts",
        json!({"peers":["local","bench","unknown-host"],"timeout_ms":5000}),
    );
    assert_eq!(hosts["total"], 3);
    assert_eq!(hosts["failed"], 1);
    assert_eq!(hosts["hosts"][0]["connectivity"], "local");
    assert_eq!(hosts["hosts"][1]["connectivity"], "reachable");
    assert_eq!(hosts["hosts"][2]["status"], "not_registered");
    let listed = ok(&agent, "fleet_hosts", json!({"probe":false}));
    assert_eq!(listed["total"], 2);
    assert!(listed["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .all(|h| h["connectivity"] == "not_probed"));
    let restricted = Controller::from_file(&config)
        .unwrap()
        .build(restricted_controller, connector())
        .unwrap();
    let refused = ok(
        &restricted,
        "fleet_hosts",
        json!({"peers":["bench"],"timeout_ms":5000}),
    );
    assert_eq!(refused["hosts"][0]["status"], "remote_error");
    assert_eq!(refused["hosts"][0]["connectivity"], "reachable");
    assert!(refused["hosts"][0]["data"].is_null());
    assert!(call(&restricted, "fleet_capabilities", json!({"peer":"bench"})).0);
    drop(restricted);
    for (peer, label) in [("local", "local"), ("bench", "remote")] {
        let capabilities = ok(&agent, "fleet_capabilities", json!({"peer":peer,"project":"lab"}));
        assert_eq!(capabilities["api"]["revision"], 1);
        assert_eq!(capabilities["authorization"]["inventory"], false);
        assert_eq!(capabilities["session_contract"]["automatic_action_retry"], false);
        assert_eq!(capabilities["projects"][0]["name"], "lab");
        assert_eq!(capabilities["projects"].as_array().unwrap().len(), 1);
        assert!(call(&agent, "fleet_capabilities", json!({"peer":peer,"project":"ungranted"})).0);
        let resources = ok(
            &agent,
            "fleet_resources",
            json!({"peer":peer,"project":"lab"}),
        );
        assert_eq!(resources["hardware_probed"], false);
        assert_eq!(resources["projects"][0]["serial"][0]["lock_state"], "free");
        let projects = ok(&agent, "fleet_projects", json!({"peer":peer}));
        assert_eq!(
            projects["projects"][0]["devices"][0]["operations"],
            json!(["aifpv_info"])
        );
        ok(
            &agent,
            "fleet_project_file",
            json!({"peer":peer,"project":"lab","action":"write","path":"marker.txt","data_hex":hex::encode(label),"expected_sha256":"absent"}),
        );
        let file = ok(
            &agent,
            "fleet_project_file",
            json!({"peer":peer,"project":"lab","action":"read","path":"marker.txt"}),
        );
        assert_eq!(file["text"], label);
        assert!(
            call(
                &agent,
                "fleet_project_file",
                json!({"peer":peer,"project":"lab","action":"read","path":"../controller.json"})
            )
            .0
        );
        assert!(call(&agent,"fleet_device_read",json!({"peer":peer,"project":"lab","device":"fc","request_id":"denied","operation":"aifpv_logs"})).0);
        assert!(call(&agent,"fleet_device_read",json!({"peer":peer,"project":"lab","device":"fc","request_id":"denied","operation":"flash"})).0);
        let read = json!({"peer":peer,"project":"lab","device":"fc","request_id":"missing-device","operation":"aifpv_info","duration_ms":1000});
        assert_eq!(
            ok(&agent, "fleet_device_read", read.clone())["kind"],
            "device_read"
        );
        assert!(
            call(
                &agent,
                "fleet_session_input",
                json!({"peer":peer,"request_id":"missing-device","sequence":0,"data_hex":"00"})
            )
            .0
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = ok(
                &agent,
                "fleet_session_poll",
                json!({"peer":peer,"request_id":"missing-device"}),
            );
            if status["state"] != "accepted" && status["state"] != "running" {
                assert_eq!(status["state"], "failed", "{status}");
                assert!(status["error"]
                    .as_str()
                    .unwrap()
                    .contains("serial open failed"));
                assert_eq!(status["verified"], false);
                assert!(status["device_result"].is_null());
                break;
            }
            assert!(Instant::now() < deadline, "{status}");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            ok(&agent, "fleet_device_read", read.clone())["state"],
            "failed"
        );
        let mut changed_read = read;
        changed_read["duration_ms"] = json!(2000);
        assert!(call(&agent, "fleet_device_read", changed_read).0);
        let start = json!({"peer":peer,"project":"lab","target":"query","request_id":"query-1","duration_ms":5000});
        ok(&agent, "fleet_command_start", start.clone());
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let status = ok(
                &agent,
                "fleet_session_poll",
                json!({"peer":peer,"request_id":"query-1"}),
            );
            if status["state"] == "completed" {
                assert_eq!(status["stdout"]["text"], "same-command");
                break;
            }
            assert!(Instant::now() < deadline, "{status}");
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(
            ok(&agent, "fleet_command_start", start)["state"],
            "completed"
        );
    }
    let observed = ok(
        &agent,
        "fleet_observe",
        json!({"sources":[{"peer":"local","request_id":"query-1"},{"peer":"bench","request_id":"query-1"}],"max_bytes":4}),
    );
    assert_eq!(observed["failed"], 0);
    let local_cursor = observed["observations"][0]["cursor"].clone();
    let remote_cursor = observed["observations"][1]["cursor"].clone();
    assert_eq!(remote_cursor["stdout_offset"], 4);
    let bad_cursor = ok(
        &agent,
        "fleet_observe",
        json!({"sources":[{"peer":"bench","request_id":"query-1","cursor":local_cursor}]}),
    );
    assert_eq!(bad_cursor["observations"][0]["status"], "cursor_mismatch");
    let missing = ok(
        &agent,
        "fleet_observe",
        json!({"sources":[{"peer":"bench","request_id":"no-such-session"}]}),
    );
    assert_eq!(missing["observations"][0]["status"], "remote_error");
    assert_eq!(missing["observations"][0]["connectivity"], "reachable");
    drop(agent);
    let disconnected: native::Connector = Arc::new(|_, _| Err("simulated link loss".into()));
    let offline = Controller::from_file(&config)
        .unwrap()
        .build(controller.clone(), disconnected)
        .unwrap();
    let sources = json!([{"peer":"local","request_id":"query-1","cursor":local_cursor},
        {"peer":"bench","request_id":"query-1","cursor":remote_cursor}]);
    let partial = ok(&offline, "fleet_observe", json!({"sources":sources}));
    assert_eq!(partial["failed"], 1);
    assert_eq!(
        partial["observations"][0]["data"]["stdout"]["text"],
        "-command"
    );
    assert_eq!(partial["observations"][1]["status"], "transport_error");
    assert_eq!(partial["observations"][1]["connectivity"], "unknown");
    assert_eq!(partial["observations"][1]["task_state"], "unknown");
    assert_eq!(partial["observations"][1]["cursor"], remote_cursor);
    drop(offline);
    let agent = Controller::from_file(&config)
        .unwrap()
        .build(controller, connector())
        .unwrap();
    let recovered = ok(&agent, "fleet_observe", json!({"sources":sources}));
    assert_eq!(recovered["failed"], 0);
    assert_eq!(
        recovered["observations"][1]["data"]["stdout"]["text"],
        "-command"
    );
    assert_eq!(recovered["observations"][1]["task_state"], "completed");
    let cursor = recovered["observations"][1]["cursor"].clone();
    let empty = ok(
        &agent,
        "fleet_observe",
        json!({"sources":[{"peer":"bench","request_id":"query-1","cursor":cursor}]}),
    );
    assert_eq!(empty["observations"][0]["has_output"], false);
    assert_eq!(empty["observations"][0]["status"], "ok");
    assert_eq!(
        ok(
            &agent,
            "fleet_session_poll",
            json!({"peer":"local","request_id":"query-1"})
        )["state"],
        "completed"
    );
    let mut conflicting = settings;
    conflicting["peers"]["local"] = conflicting["peers"]["bench"].clone();
    fs::write(&config, conflicting.to_string()).unwrap();
    assert!(Controller::from_file(&config).is_err());
}
