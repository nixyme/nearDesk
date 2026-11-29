use super::*;
use std::{
    fs,
    time::{Duration, Instant},
};
struct Fixture {
    root: PathBuf,
    state: Arc<Embedded>,
    grant: Grant,
    peer: [u8; 32],
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "neardesk-embedded-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        fs::create_dir(root.join("workspace")).unwrap();
        #[cfg(windows)]
        let (program, args) = {
            let script = root.join("echo.ps1");
            fs::write(
                &script,
                r#"[Console]::OutputEncoding=New-Object Text.UTF8Encoding($false)
[Console]::WriteLine('ready')
while($null -ne ($line=[Console]::ReadLine())) { [Console]::WriteLine('got:'+$line) }
"#,
            )
            .unwrap();
            (
                PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                    .join("System32/WindowsPowerShell/v1.0/powershell.exe"),
                vec![
                    "-NoProfile".to_owned(),
                    "-NonInteractive".into(),
                    "-ExecutionPolicy".into(),
                    "Bypass".into(),
                    "-File".into(),
                    script.to_string_lossy().into_owned(),
                ],
            )
        };
        #[cfg(unix)]
        let (program, args) = (
            PathBuf::from("/bin/sh"),
            vec![
                "-c".to_owned(),
                "printf 'ready\\n'; while IFS= read -r line; do printf 'got:%s\\n' \"$line\"; done"
                    .into(),
            ],
        );
        let mut grant:Grant=serde_json::from_value(json!({"projects":{"p":{"workspace":root.join("workspace"),"files":true,
            "tools":{"echo":{"program":program,"args":args,"stdin":true,"resources":["board"],"max_duration_ms":3600000},
            "query":{"program":program,"args":args,"stdin":true,"resources":[],"max_duration_ms":3600000}}}}})).unwrap();
        grant.validate().unwrap();
        let state = Arc::new(Embedded::new(&root.join("agent-tasks"), None));
        Self {
            root,
            state,
            grant,
            peer: [9; 32],
        }
    }
    fn call(&self, op: &str, args: Value) -> Result<Value, String> {
        self.state.respond(self.peer, &self.grant, op, &args)
    }
    fn start(&self, id: &str, target: &str) -> Value {
        self.call(
            "command_start",
            json!({"request_id":id,"project":"p","target":target,"duration_ms":900000}),
        )
        .unwrap()
    }
    fn poll(&self, id: &str) -> Value {
        self.call("session_poll", json!({"request_id":id})).unwrap()
    }
    fn wait(&self, id: &str, ready: impl Fn(&Value) -> bool) -> Value {
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            let v = self.poll(id);
            if ready(&v) {
                return v;
            }
            assert!(Instant::now() < until, "session did not progress: {v}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn stop(&self, id: &str) -> Value {
        self.call("session_stop", json!({"request_id":id})).unwrap();
        self.wait(id, |v| {
            !matches!(v["state"].as_str(), Some("running" | "accepted"))
        })
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
#[test]
fn command_input_is_retry_safe_and_resource_locks_do_not_block_other_tools() {
    let f = Fixture::new();
    f.start("debug", "echo");
    f.wait("debug", |v| {
        v["stdout"]["text"].as_str().unwrap().contains("ready")
    });
    assert!(f
        .call(
            "command_start",
            json!({"request_id":"conflict","project":"p","target":"echo"})
        )
        .is_err());
    f.start("query", "query");
    f.wait("query", |v| v["state"] == "running");
    let input = json!({"request_id":"debug","sequence":0,"data_hex":hex::encode(b"ping\n")});
    f.call("session_input", input.clone()).unwrap();
    f.call("session_input", input).unwrap();
    let out = f.wait("debug", |v| {
        v["stdout"]["text"].as_str().unwrap().contains("got:ping")
    });
    assert_eq!(
        out["stdout"]["text"]
            .as_str()
            .unwrap()
            .matches("got:ping")
            .count(),
        1
    );
    assert!(f
        .call(
            "session_input",
            json!({"request_id":"debug","sequence":0,"data_hex":"00"})
        )
        .is_err());
    assert!(f
        .state
        .respond(
            [8; 32],
            &f.grant,
            "session_poll",
            &json!({"request_id":"debug"})
        )
        .is_err());
    f.call(
        "session_input",
        json!({"request_id":"debug","sequence":1,"eof":true}),
    )
    .unwrap();
    let done = f.wait("debug", |v| v["state"] == "completed");
    assert_eq!(done["exit_code"], 0);
    assert_eq!(done["verified"], false);
    assert_eq!(f.start("debug", "echo")["state"], "completed");
    assert_eq!(f.stop("query")["state"], "cancelled");
    let restarted = Arc::new(Embedded::new(&f.root.join("agent-tasks"), None));
    assert_eq!(
        restarted
            .respond(
                f.peer,
                &f.grant,
                "session_poll",
                &json!({"request_id":"debug"})
            )
            .unwrap()["state"],
        "completed"
    );
    f.start("after-release", "echo");
    f.stop("after-release");
}
#[test]
fn file_edits_require_hashes_and_stay_inside_the_project() {
    let f = Fixture::new();
    let op = |action: &str, path: &str, extra: Value| {
        let mut a = json!({"project":"p","action":action,"path":path});
        a.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        f.call("project_file", a)
    };
    op("mkdir", "artifacts", json!({})).unwrap();
    let created = op(
        "write",
        "artifacts/a.bin",
        json!({"data_hex":"0001ff00","expected_sha256":"absent"}),
    )
    .unwrap();
    assert!(op(
        "write",
        "artifacts/a.bin",
        json!({"data_hex":"02","expected_sha256":"absent"})
    )
    .is_err());
    assert!(op(
        "remove",
        "artifacts/a.bin",
        json!({"expected_sha256":"0".repeat(64)})
    )
    .is_err());
    let read = op("read", "artifacts/a.bin", json!({"offset":1,"max_bytes":2})).unwrap();
    assert_eq!(read["data_hex"], "01ff");
    op("copy", "artifacts/a.bin", json!({"destination":"b.bin"})).unwrap();
    assert!(op("copy", "artifacts/a.bin", json!({"destination":"b.bin"})).is_err());
    op(
        "move",
        "b.bin",
        json!({"destination":"c.bin","expected_sha256":created["sha256"]}),
    )
    .unwrap();
    op(
        "remove",
        "c.bin",
        json!({"expected_sha256":created["sha256"]}),
    )
    .unwrap();
    assert!(op("read", "../echo.ps1", json!({})).is_err());
    let external = f.root.join("outside");
    fs::create_dir(&external).unwrap();
    fs::write(external.join("secret"), b"private").unwrap();
    let link = f.root.join("workspace/link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&external, &link).unwrap();
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd.exe")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(&link)
        .arg(&external)
        .output()
        .unwrap()
        .status
        .success());
    assert!(op("read", "link/secret", json!({})).is_err());
    assert!(op(
        "write",
        "link/new",
        json!({"data_hex":"01","expected_sha256":"absent"})
    )
    .is_err());
    assert!(!external.join("new").exists());
}
#[test]
fn unfinished_records_after_host_restart_are_unknown_not_replayed() {
    let f = Fixture::new();
    f.start("crash-fixture", "query");
    f.wait("crash-fixture", |v| v["state"] == "running");
    let restarted = Arc::new(Embedded::new(&f.root.join("agent-tasks"), None));
    let result=restarted.respond(f.peer,&f.grant,"command_start",&json!({"request_id":"crash-fixture","project":"p","target":"query","duration_ms":900000})).unwrap();
    assert_eq!(result["state"], "completion_unknown");
    assert_eq!(result["operation_id"], "crash-fixture");
    assert_eq!(result["reason_code"], "executor_restarted");
    assert_ne!(result["runtime_instance_id"], result["current_runtime_instance_id"]);
    let before = f.call("capabilities", json!({})).unwrap();
    assert!(before["runtime"]["caller_sessions"].as_array().unwrap().iter().any(|v|v["operation_id"]=="crash-fixture"));
    let other = f.state.respond([99;32], &f.grant, "capabilities", &json!({}));
    assert!(other.unwrap()["runtime"]["caller_sessions"].as_array().unwrap().is_empty());
    f.stop("crash-fixture");
}
#[test]
#[cfg(target_os = "linux")]
fn serial_binary_io_uses_one_persistent_handle_and_releases_the_device() {
    use std::{
        ffi::CStr,
        io::{Read, Write},
        os::fd::{AsRawFd, FromRawFd},
    };
    let raw = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK) };
    assert!(raw >= 0);
    let mut master = unsafe { fs::File::from_raw_fd(raw) };
    assert_eq!(unsafe { libc::grantpt(raw) }, 0);
    assert_eq!(unsafe { libc::unlockpt(raw) }, 0);
    let mut name = [0i8; 256];
    assert_eq!(
        unsafe { libc::ptsname_r(raw, name.as_mut_ptr(), name.len()) },
        0
    );
    let name = unsafe { CStr::from_ptr(name.as_ptr()) }.to_str().unwrap();
    let mut f = Fixture::new();
    f.grant.projects.get_mut("p").unwrap().serial.insert(
        "fc".into(),
        serde_json::from_value(json!({"port":name,"resource":"board","write":true})).unwrap(),
    );
    f.grant.validate().unwrap();
    let open = |f: &Fixture, id: &str| {
        f.call(
            "serial_open",
            json!({"request_id":id,"project":"p","target":"fc"}),
        )
    };
    open(&f, "port").unwrap();
    f.wait("port", |v| v["state"] == "running");
    master.write_all(&[0, 255, 13, 10, 128]).unwrap();
    let got = f.wait("port", |v| v["stdout"]["data_hex"] == "00ff0d0a80");
    assert_eq!(got["stdout"]["next_offset"], 5);
    assert!(f
        .call(
            "command_start",
            json!({"request_id":"flash","project":"p","target":"echo"})
        )
        .is_err());
    f.call(
        "session_input",
        json!({"request_id":"port","sequence":0,"data_hex":"fe00017f"}),
    )
    .unwrap();
    let mut poll = libc::pollfd {
        fd: master.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    assert_eq!(unsafe { libc::poll(&mut poll, 1, 3000) }, 1);
    let mut bytes = [0u8; 4];
    master.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, [254, 0, 1, 127]);
    f.stop("port");
    open(&f, "reopen").unwrap();
    f.wait("reopen", |v| v["state"] == "running");
    f.stop("reopen");
}

#[test]
fn developer_reports_reach_only_the_bound_project_and_replies_survive_restart() {
    let mut f = Fixture::new();
    f.grant.projects.get_mut("p").unwrap().issues = true;
    let config = f.root.join("host.json");
    fs::write(&config,json!({"development":{"controllers":{"owner":{"embedded":{"projects":{"p":{"workspace":f.root.join("workspace"),"issues":true}}}}}}}).to_string()).unwrap();
    let report = f.root.join("report.json");
    fs::write(&report,json!({"request_id":"usb-failure","title":"Board missing","description":"USB disappears after reboot","attachments":["board.log"]}).to_string()).unwrap();
    let first = issues::report(&config, "p", &report).unwrap();
    assert_eq!(issues::report(&config, "p", &report).unwrap(), first);
    assert_eq!(
        f.call("issues", json!({"project":"p","action":"list"}))
            .unwrap()["issues"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(f
        .call(
            "issues",
            json!({"project":"other","action":"read","request_id":"usb-failure"})
        )
        .is_err());
    f.call("issues",json!({"project":"p","action":"reply","request_id":"usb-failure","reply":"Fixture diagnosis recorded","state":"working"})).unwrap();
    let reply = issues::local_status(&config, "p", "usb-failure").unwrap();
    assert_eq!(reply["state"], "working");
    assert_eq!(reply["reply"]["text"], "Fixture diagnosis recorded");
}
