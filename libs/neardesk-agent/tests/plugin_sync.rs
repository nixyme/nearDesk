//! Real authenticated Agent streams and actual signed strategy loading on two local hosts.
//! The carrier is loopback; these checks do not claim two physical computers were upgraded.
use neardesk_agent::{
    native::{self, Controller, Identity},
    plugin_sync::{Report, Synchronizer},
    process_identity,
};
use neardesk_update::{
    atomic_write, sha256, DirectorySource, EncoderInput, HotGeneration, Store, VerifiedRelease,
};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::json;
use std::{
    fs,
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

struct Host {
    root: PathBuf,
    identity: Identity,
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    apply: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
    signer: [u8; 32],
}

impl Host {
    fn new(root: PathBuf, controller: &Identity, signer: [u8; 32]) -> Self {
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let reservation = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = reservation.local_addr().unwrap();
        drop(reservation);
        fs::write(
            root.join("host.json"),
            json!({"transport":"native","listen_port":address.port(),
            "controllers":{hex::encode(controller.public_key()):{"sys":{}}}})
            .to_string(),
        )
        .unwrap();
        drop(Store::open(&root.join("updates")).unwrap());
        Self {
            root,
            identity: Identity::generate(),
            address,
            stop: Arc::new(AtomicBool::new(false)),
            apply: Arc::new(AtomicBool::new(false)),
            threads: Vec::new(),
            signer,
        }
    }
    fn start(&mut self) {
        self.stop.store(false, Ordering::SeqCst);
        let (root, identity, stop) = (self.root.clone(), self.identity.clone(), self.stop.clone());
        self.threads.push(std::thread::spawn(move || {
            native::run_host(
                &root.join("host.json"),
                identity,
                &root,
                &root.join("updates"),
                None,
                &stop,
            )
            .unwrap()
        }));
        let (root, stop, apply, key) = (
            self.root.clone(),
            self.stop.clone(),
            self.apply.clone(),
            self.signer,
        );
        self.threads.push(std::thread::spawn(move || {
            let mut generation:Option<HotGeneration>=None;
            while !stop.load(Ordering::SeqCst) {
                if apply.load(Ordering::SeqCst) {
                    let store=match Store::open(&root.join("updates")) {Ok(store)=>store,Err(_)=>{std::thread::sleep(Duration::from_millis(10));continue;}};
                    let inbox=root.join("updates-incoming");
                    if inbox.is_dir() {
                        for entry in fs::read_dir(&inbox).unwrap() {
                            let path=entry.unwrap().path();
                            if !path.join("manifest.json").is_file() {continue;}
                            let bytes=fs::read(path.join("manifest.json")).unwrap();
                            let platform=format!("{}-{}",std::env::consts::OS,std::env::consts::ARCH);
                            let verified=VerifiedRelease::verify_with_key(&bytes,&key,&platform,now()).unwrap();
                            let source=DirectorySource::from_verified(verified,&path).unwrap();
                            let release=source.release();
                            let staged=source.stage_into(&store).unwrap();
                            let next=HotGeneration::prepare(&staged,release,"1.5.32").unwrap();
                            assert!(next.evaluate(EncoderInput::default()).unwrap()<=3);
                            store.begin_activation(release).unwrap();
                            store.confirm_activation(release).unwrap();
                            generation=Some(next);
                            fs::remove_dir_all(path).unwrap();
                        }
                    }
                    if let Some(generation)=&generation {
                        atomic_write(&root.join("updates/runtime-test.json"),&serde_json::to_vec(&json!({
                            "pid":std::process::id(),"process_start":process_identity::running(std::process::id()).unwrap(),
                            "host_version":"1.5.32","sequence":generation.sequence,"release_version":generation.version,
                            "component_version":generation.component_version,"generation_digest":generation.digest,
                            "reported_unix":now(),"activated_unix":now()})).unwrap()).unwrap();
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }));
        let deadline = Instant::now() + Duration::from_secs(3);
        while TcpStream::connect_timeout(&self.address, Duration::from_millis(20)).is_err() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for thread in self.threads.drain(..) {
            thread.join().unwrap();
        }
    }
}

fn bundle(root: &Path, sequence: u64, content: &[u8], signer: &Ed25519KeyPair) -> PathBuf {
    let dir = root.join(format!("plugins-{sequence}"));
    fs::create_dir_all(dir.join("objects")).unwrap();
    let payload=json!({"schema":1,"sequence":sequence,"version":format!("1.0.{sequence}"),
        "platform":format!("{}-{}",std::env::consts::OS,std::env::consts::ARCH),"expires_unix":4_000_000_000u64,
        "components":[{"id":"encoder-policy","version":format!("1.0.{sequence}"),"kind":"strategy","host_api":1,
            "host_version":">=1.0.0","files":[{"path":"policy.json","sha256":sha256(content),"size":content.len()}]}]}).to_string();
    fs::write(dir.join("manifest.json"),json!({"signature":hex::encode(signer.sign(payload.as_bytes()).as_ref()),"payload":payload}).to_string()).unwrap();
    fs::write(dir.join("objects").join(sha256(content)), content).unwrap();
    dir
}

fn wait_synced(sync: &Synchronizer, bundle: &Path) -> Report {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let report = sync.synchronize(bundle).unwrap();
        if report.peers.iter().all(|p| p.status == "up_to_date") {
            return report;
        }
        assert!(Instant::now() < deadline, "{report:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn offline_peer_catches_up_and_unchanged_objects_are_reused_without_an_update_server() {
    let root = std::env::temp_dir().join(format!(
        "neardesk-plugin-sync-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let controller = Identity::generate();
    let signer = Ed25519KeyPair::from_seed_unchecked(&[53; 32]).unwrap();
    let key: [u8; 32] = signer.public_key().as_ref().try_into().unwrap();
    let mut a = Host::new(root.join("a"), &controller, key);
    let mut b = Host::new(root.join("b"), &controller, key);
    a.start();
    let config = root.join("controller.json");
    fs::write(&config,json!({"transport":"native","download_root":root,"connect_timeout_ms":300,
        "peers":{"a":{"id":"a","public_key":hex::encode(a.identity.public_key()),"agent_port":a.address.port()},
            "b":{"id":"b","public_key":hex::encode(b.identity.public_key()),"agent_port":b.address.port()}}}).to_string()).unwrap();
    let connect: native::Connector = Arc::new(|peer, timeout| {
        TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], peer.agent_port)),
            timeout,
        )
        .map_err(|e| e.to_string())
    });
    let sync = Controller::from_file(&config)
        .unwrap()
        .plugin_synchronizer(controller.clone(), connect.clone())
        .unwrap();
    let content = br#"{"schema":1,"remove":[]}"#;
    let first = bundle(&root, 1, content, &signer);
    let report = sync.synchronize(&first).unwrap();
    assert_eq!(report.peers[0].status, "awaiting_activation");
    assert_eq!(report.peers[1].status, "retry_pending");
    assert!(!a.root.join("updates/active.json").exists());
    a.apply.store(true, Ordering::SeqCst);
    b.apply.store(true, Ordering::SeqCst);
    b.start();
    wait_synced(&sync, &first);
    let second = bundle(&root, 2, content, &signer);
    let report = sync.synchronize(&second).unwrap();
    for peer in &report.peers {
        assert_eq!(peer.status, "awaiting_activation");
        assert_eq!(peer.bytes_reused, content.len() as u64);
        assert_eq!(
            peer.bytes_sent,
            fs::metadata(second.join("manifest.json")).unwrap().len()
        );
    }
    wait_synced(&sync, &second);
    drop(sync);
    let sync = Controller::from_file(&config)
        .unwrap()
        .plugin_synchronizer(controller.clone(), connect.clone())
        .unwrap();
    let report = sync.synchronize(&second).unwrap();
    assert!(report
        .peers
        .iter()
        .all(|p| p.status == "up_to_date" && p.bytes_sent == 0));
    // Opt-out and peer selection must keep the ordinary controller configuration valid.
    let mut settings: serde_json::Value =
        serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    settings["sync_plugins"] = json!(false);
    fs::write(&config, settings.to_string()).unwrap();
    let unused: native::Connector = Arc::new(|_, _| panic!("disabled synchronization connected"));
    let disabled = Controller::from_file(&config)
        .unwrap()
        .plugin_synchronizer(Identity::generate(), unused)
        .unwrap();
    assert!(disabled.synchronize(&second).unwrap().peers.is_empty());
    settings["sync_plugins"] = json!(true);
    settings["sync_plugin_peers"] = json!(["b"]);
    fs::write(&config, settings.to_string()).unwrap();
    let selected = Controller::from_file(&config)
        .unwrap()
        .plugin_synchronizer(controller.clone(), connect.clone())
        .unwrap();
    let selected_report = selected.synchronize(&second).unwrap();
    assert_eq!(selected_report.peers.len(), 1);
    assert_eq!(selected_report.peers[0].peer, "b");
    assert_eq!(selected_report.peers[0].status, "up_to_date");
    drop(selected);
    for invalid in [json!(["missing"]), json!(["a", "a"])] {
        settings["sync_plugin_peers"] = invalid;
        fs::write(&config, settings.to_string()).unwrap();
        assert!(Controller::from_file(&config).is_err());
    }
    let receipt = json!({"scope":"two local authenticated endpoints; real signed strategy loading; no HTTP update server",
        "offline_catchup":true,"arrival_not_success":true,"unchanged_object_bytes_reused":content.len(),
        "controller_restart_did_not_resend":true,"final":report});
    println!("{receipt}");
    if let Some(path) = std::env::var_os("NEARDESK_PLUGIN_SYNC_EVIDENCE") {
        fs::write(path, serde_json::to_vec_pretty(&receipt).unwrap()).unwrap();
    }
    drop(sync);
    drop(a);
    drop(b);
    fs::remove_dir_all(root).unwrap();
}
