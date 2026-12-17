#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    use hbb_common::config::{Config, APP_NAME};
    use neardesk::{flutter_ffi::main_update_apply, ipc};
    use neardesk_update::{atomic_write, ActivityGate, HostRequest};
    use std::{env, fs, net::UdpSocket, process::Command, time::Duration};

    let exe = env::current_exe().unwrap();
    let root = exe.parent().unwrap();
    let mode = env::args().nth(1);
    if mode.as_deref() == Some("--run") {
        // Only the isolated fixture helper is enrolled at this executable path.
        let gate = ActivityGate::open(root).unwrap();
        let error = gate
            .quiesce()
            .err()
            .expect("the client still holds its session");
        assert!(matches!(
            error
                .downcast_ref::<std::io::Error>()
                .and_then(|e| e.raw_os_error()),
            Some(32 | 33)
        ));
        let request = fs::read(root.join("request.json")).unwrap();
        let port: u16 = fs::read_to_string(root.join("fixture-port"))
            .unwrap()
            .parse()
            .unwrap();
        UdpSocket::bind(("127.0.0.1", 0))
            .unwrap()
            .send_to(&request, ("127.0.0.1", port))
            .unwrap();
        return;
    }
    if matches!(mode.as_deref(), Some("--server" | "--click")) {
        *APP_NAME.write().unwrap() = exe.file_stem().unwrap().to_str().unwrap().to_owned();
        Config::set_test_config_dir(root.join(if mode.as_deref() == Some("--server") {
            "service-profile"
        } else {
            "ui-profile"
        }));
        Config::set_option("enable-auto-update".into(), "N".into());
        if mode.as_deref() == Some("--server") {
            ipc::start("").unwrap();
            return;
        }
        let runtime = hbb_common::tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            hbb_common::tokio::time::timeout(Duration::from_secs(10), async {
                while ipc::connect(300, "").await.is_err() {
                    hbb_common::tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("isolated update service must be listening");
        });
        assert_eq!(
            main_update_apply("invalid".into()).unwrap_err().to_string(),
            "invalid requested version identity"
        );
        let digest = "a".repeat(64);
        assert_eq!(
            main_update_apply(digest.clone()).unwrap_err().to_string(),
            "no downloaded update is ready"
        );

        let state = root.join(".neardesk-update");
        let _session = ActivityGate::open(&state).unwrap().enter().unwrap();
        atomic_write(
            &state.join("request.json"),
            &serde_json::to_vec(&HostRequest::Apply {
                digest: digest.clone(),
            })
            .unwrap(),
        )
        .unwrap();
        atomic_write(
            &state.join("result.json"),
            &serde_json::to_vec(&serde_json::json!({
                "state":"waiting-idle", "digest":digest, "error":null
            }))
            .unwrap(),
        )
        .unwrap();
        let error = main_update_apply(digest.clone()).unwrap_err().to_string();
        assert_eq!(
            error,
            std::io::Error::from_raw_os_error(2).to_string(),
            "a missing recovery executable must reach the caller despite the queued request"
        );
        let started = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        started
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        fs::write(
            state.join("fixture-port"),
            started.local_addr().unwrap().port().to_string(),
        )
        .unwrap();
        let helper = state.join("host-helper.exe");
        if fs::hard_link(&exe, &helper).is_err() {
            fs::copy(&exe, &helper).unwrap();
        }
        assert_eq!(main_update_apply(digest.clone()).unwrap(), "waiting-idle");
        let mut received = [0; 512];
        let (len, _) = started
            .recv_from(&mut received)
            .expect("the queued request must wake the enrolled fixture helper");
        assert_eq!(
            &received[..len],
            fs::read(state.join("request.json")).unwrap()
        );
        let pending: HostRequest = serde_json::from_slice(&received[..len]).unwrap();
        assert!(matches!(pending, HostRequest::Apply { digest: selected } if selected == digest));
        println!("Authenticated update IPC returned the waiting receipt and service errors to the Flutter entry point; the fixture helper received the selected request while the session remained active.");
        return;
    }

    let fixture = tempfile::tempdir().unwrap();
    let name = format!("NearDeskReceipt{}", uuid::Uuid::new_v4().simple());
    let image = fixture.path().join(format!("{name}.exe"));
    if fs::hard_link(&exe, &image).is_err() {
        fs::copy(&exe, &image).unwrap();
    }
    let state = fixture.path().join(".neardesk-update");
    fs::create_dir(&state).unwrap();
    fs::write(state.join("managed.json"), serde_json::to_vec(&serde_json::json!({
        "activity_api":1, "service":name, "executable":format!("{name}.exe"), "library":"neardesk.dll"
    })).unwrap()).unwrap();
    let mut server = Command::new(&image).arg("--server").spawn().unwrap();
    let result = Command::new(&image).arg("--click").status();
    let _ = server.kill();
    server.wait().unwrap();
    assert!(
        result.unwrap().success(),
        "installation receipt integration failed"
    );
}
