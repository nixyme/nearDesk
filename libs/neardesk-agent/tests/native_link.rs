//! Two native Agent endpoints, concurrent controllers and repeated connections.
//! Loopback substitutes only the product's existing authenticated port-forward carrier.
use neardesk_agent::native::{self, Controller, Identity};
use serde_json::{json, Value};
use std::{
    net::{SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

struct Host {
    root: PathBuf,
    identity: Identity,
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    maintenance: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<Result<(), String>>>,
}
impl Host {
    fn start(controller: &Identity, name: &str) -> Self {
        Self::with_contact(controller, name, None)
    }

    fn with_contact(controller: &Identity, name: &str, contact: Option<([u8; 32], Arc<AtomicBool>)>) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "native-agent-{}-{name}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let identity = Identity::generate();
        let path = root.join("host.json");
        std::fs::write(
            &path,
            json!({"transport":"native","listen_port":address.port(),
            "contact_system_info":contact.is_some(),
            "controllers":{hex::encode(controller.public_key()):{"sys":{},"fs":{"roots":[root]}}}})
            .to_string(),
        )
        .unwrap();
        std::fs::write(root.join("identity.txt"), name).unwrap();
        std::fs::write(root.join("fleet-policy.json"), r#"{"sys":{}}"#).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let maintenance = Arc::new(AtomicBool::new(false));
        let thread = {
            let (identity, stop, root) = (identity.clone(), stop.clone(), root.clone());
            let pending = maintenance.clone();
            std::thread::spawn(move || {
                let access = contact.map(|(key, enabled)| native::contact_info::ContactInfoAccess::new(
                    root.join("fleet-policy.json"), move |caller| caller == key && enabled.load(Ordering::Acquire)));
                native::run_host_with_contacts(&path, identity, &root, &root.join("updates"),
                    None, &stop, || pending.load(Ordering::Acquire), access)
            })
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        while TcpStream::connect_timeout(&address, Duration::from_millis(50)).is_err() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        Self {
            root,
            identity,
            address,
            stop,
            maintenance,
            thread: Some(thread),
        }
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            assert!(thread.join().unwrap().is_ok());
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn call(agent: &nearlink_fleet::agent::Agent, tool: &str, args: Value) -> (bool, Value) {
    let response = agent.handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":args}})).unwrap();
    (
        response["result"]["isError"].as_bool().unwrap(),
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap(),
    )
}

#[test]
fn ui_contact_reads_only_system_facts_and_revocation_applies_on_the_next_request() {
    let controller = Identity::generate();
    let contact = Identity::generate();
    let enabled = Arc::new(AtomicBool::new(true));
    let host = Host::with_contact(&controller, "contact", Some((contact.public_key(), enabled.clone())));
    let address = host.address;
    let dial: native::Connector = Arc::new(move |_, timeout|
        TcpStream::connect_timeout(&address, timeout).map_err(|e| e.to_string()));
    let peer = native::Peer {id:"host".into(), public_key:hex::encode(host.identity.public_key()), agent_port:address.port()};
    let query = |id: &Identity| native::contact_info::query(peer.clone(), id.clone(), dial.clone());
    assert_eq!(query(&contact).unwrap()["os"], std::env::consts::OS);
    assert!(query(&Identity::generate()).is_err());
    let path = host.root.join("controller.json");
    std::fs::write(&path, json!({"transport":"native","download_root":host.root,"peers":{"host":{
        "id":"host","public_key":peer.public_key,"agent_port":address.port()
    }}}).to_string()).unwrap();
    let app = Controller::from_file(&path).unwrap();
    assert!(app.host_update_peer("host",&contact,dial.clone()).unwrap().state().is_err());
    std::fs::write(host.root.join("fleet-policy.json"), "{}").unwrap();
    assert!(query(&contact).is_err());
    std::fs::write(host.root.join("fleet-policy.json"), r#"{"sys":{}}"#).unwrap();
    enabled.store(false, Ordering::Release);
    assert!(query(&contact).is_err());
    assert_eq!(query(&controller).unwrap()["os"], std::env::consts::OS);
}

#[test]
fn maintenance_closes_an_idle_paired_link_held_in_the_controller_cache() {
    let identity = Identity::generate();
    let host = Host::start(&identity, "idle");
    let path = host.root.join("controller.json");
    std::fs::write(&path, json!({"transport":"native","download_root":host.root,"peers":{"idle":{
        "id":"idle","public_key":hex::encode(host.identity.public_key()),"agent_port":host.address.port()
    }}}).to_string()).unwrap();
    let address = host.address;
    let (opened, socket) = std::sync::mpsc::channel();
    let dial: native::Connector = Arc::new(move |_, timeout| {
        let socket = TcpStream::connect_timeout(&address, timeout).map_err(|e| e.to_string())?;
        opened.send(socket.try_clone().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        Ok(socket)
    });
    let link = Controller::from_file(&path).unwrap().host_update_peer("idle", &identity, dial).unwrap();
    link.state().unwrap();
    let socket = socket.recv().unwrap();
    socket.set_nonblocking(true).unwrap();
    assert_eq!(socket.peek(&mut [0]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    host.maintenance.store(true, Ordering::Release);
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        match socket.peek(&mut [0]) {
            Ok(0) => break,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(25));
            }
            other => panic!("idle native link did not drain: {other:?}"),
        }
    }
}

#[test]
fn one_controller_separates_hosts_and_hosts_accept_concurrent_and_repeated_sessions() {
    let identity = Identity::generate();
    let a = Host::start(&identity, "a");
    let b = Host::start(&identity, "b");
    let path = a.root.join("controller.json");
    std::fs::write(&path, json!({"transport":"native","download_root":a.root,"peers":{
        "a":{"id":"a","public_key":hex::encode(a.identity.public_key()),"agent_port":a.address.port()},
        "b":{"id":"b","public_key":hex::encode(b.identity.public_key()),"agent_port":b.address.port()}
    }}).to_string()).unwrap();
    let connect: native::Connector = Arc::new(|peer, timeout| {
        TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], peer.agent_port)),
            timeout,
        )
        .map_err(|e| e.to_string())
    });
    let exercise = || {
        for _ in 0..3 {
            let agent = Controller::from_file(&path)
                .unwrap()
                .build(identity.clone(), connect.clone())
                .unwrap();
            for _ in 0..2 {
                let (failed, reply) = call(
                    &agent,
                    "fleet_snapshot",
                    json!({"peers":["a","b"],"timeout_ms":3000}),
                );
                assert!(!failed, "{reply}");
                assert_eq!(reply["succeeded"], 2, "{reply}");
            }
            for (alias, root) in [("a", &a.root), ("b", &b.root)] {
                let (failed, reply) = call(
                    &agent,
                    "fleet_read_file",
                    json!({"peers":[alias],"path":root.join("identity.txt"),"timeout_ms":3000}),
                );
                assert!(!failed, "{reply}");
                assert_eq!(reply["outcomes"][0]["peer"], alias);
                assert_eq!(reply["outcomes"][0]["data"]["text"], alias);
            }
        }
    };
    std::thread::scope(|scope| {
        scope.spawn(&exercise);
        scope.spawn(&exercise);
    });

    let attacker = Controller::from_file(&path)
        .unwrap()
        .build(Identity::generate(), connect)
        .unwrap();
    let (failed, reply) = call(
        &attacker,
        "fleet_snapshot",
        json!({"peers":["a"],"timeout_ms":1000}),
    );
    assert!(failed, "an unpaired local caller gained access: {reply}");
}
