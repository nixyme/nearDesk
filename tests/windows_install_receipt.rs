#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    use hbb_common::config::{Config, APP_NAME};
    use neardesk::{flutter_ffi::main_update_apply, ipc};
    use neardesk_update::{atomic_write, ActivityGate, HostRequest};
    use std::{env, fs, process::Command, time::Duration};

    let exe = env::current_exe().unwrap();
    let root = exe.parent().unwrap();
    let mode = env::args().nth(1);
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
            main_update_apply("invalid".into(), false).unwrap_err().to_string(),
            "invalid requested version identity"
        );
        let digest = "a".repeat(64);
        assert_eq!(
            main_update_apply(digest.clone(), false).unwrap_err().to_string(),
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
        // A stale request alone must never suffice to launch a helper or to
        // accept a disconnect after the staged files disappear.
        let pending = fs::read(state.join("request.json")).unwrap();
        let receipt = fs::read(state.join("result.json")).unwrap();
        for disconnect in [false, true, false] {
            let error = main_update_apply(digest.clone(), disconnect).unwrap_err().to_string();
            assert_eq!(error, "no downloaded update is ready");
            assert_eq!(fs::read(state.join("request.json")).unwrap(), pending);
            assert_eq!(fs::read(state.join("result.json")).unwrap(), receipt);
        }
        println!("Authenticated Flutter update IPC rejected missing and stale downloads without changing the pending transaction.");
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
