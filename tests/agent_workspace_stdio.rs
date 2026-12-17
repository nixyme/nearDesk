//! Exercise the Windows stdio client and the permission service as distinct processes.
//! Both use temporary profiles. The fake contact has no route to a real computer.
#[cfg(windows)]
use {
    hbb_common::config::{Config, PeerConfig, APP_NAME},
    neardesk::{flutter_ffi as ui, ipc},
    serde_json::{json, Value},
    std::{env, fs, io::{BufRead, BufReader, Write}, path::Path, process::{Child, Command, Stdio},
        sync::mpsc, thread, time::{Duration, Instant}},
};

#[cfg(windows)]
const PEER: &str = "234567891";
#[cfg(windows)]
const LOCAL: &str = "345678912";

#[cfg(windows)]
struct Process(Child);

#[cfg(windows)]
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(windows)]
fn start(root: &Path, profile: &str, name: &str, args: &[&str]) -> Process {
    Process(Command::new(env::current_exe().unwrap()).args(args)
        .current_dir(root).env("STDIO_TEST_PROFILE", root.join(profile))
        .env("RUSTDESK_APP_NAME", name).env("NEARLINK_DATA_DIR", root.join("strategy"))
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap())
}

#[cfg(windows)]
struct Mcp {
    process: Process,
    replies: mpsc::Receiver<Value>,
    id: u64,
}

#[cfg(windows)]
impl Mcp {
    fn new(mut process: Process) -> Self {
        let reader = BufReader::new(process.0.stdout.take().unwrap());
        let (send, replies) = mpsc::channel();
        thread::spawn(move || {
            for line in reader.lines().map_while(Result::ok) {
                let value = serde_json::from_str(&line).expect("stdio must contain JSON messages");
                if send.send(value).is_err() { break; }
            }
        });
        Self {process, replies, id: 0}
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let input = self.process.0.stdin.as_mut().unwrap();
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params})).unwrap();
        input.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let msg = self.replies.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("MCP response");
            if msg["id"] == self.id {
                assert!(msg.get("error").is_none(), "{msg}");
                return msg["result"].clone();
            }
        }
    }

    fn tool(&mut self, name: &str, args: Value, success: bool) -> Value {
        let reply = self.rpc("tools/call", json!({"name":name,"arguments":args}));
        assert_eq!(reply["isError"] == true, !success, "{name}: {reply}");
        serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}

#[cfg(windows)]
fn service(request: Value) -> Value {
    let reply = ipc::get_config(&format!("contact-access:{request}")).unwrap().unwrap();
    let reply: Value = serde_json::from_str(&reply).unwrap();
    assert!(reply.get("error").is_none(), "{reply}");
    reply
}

#[cfg(windows)]
fn set_permission(key: &str, allowed: bool, file: bool) {
    let state = service(json!({"op":"load","peer":PEER}));
    let permissions: serde_json::Map<_, _> = state["capabilities"].as_array().unwrap().iter()
        .map(|c| (c.as_str().unwrap().to_owned(), json!(c != "file" || file))).collect();
    service(json!({"op":"save","peer":PEER,"revision":state["revision"],"verified_key":key,
        "rule":{"key":key,"allowed":allowed,"permissions":permissions}}));
}

#[cfg(windows)]
fn main() {
    if let Some(profile) = env::var_os("STDIO_TEST_PROFILE") {
        Config::set_test_config_dir(profile.into());
        *APP_NAME.write().unwrap() = env::var("RUSTDESK_APP_NAME").unwrap();
        if env::args().nth(1).as_deref() == Some("fixture-permissions") {
            ipc::start("").unwrap();
        } else {
            assert_eq!(env::args().nth(1).as_deref(), Some("--agent"));
            neardesk::core_main::core_main();
            panic!("stdio CLI returned to GUI bootstrap");
        }
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let user = root.join("user");
    let name = format!("WorkspaceCheck{}", uuid::Uuid::new_v4().simple());
    Config::set_test_config_dir(user.clone());
    *APP_NAME.write().unwrap() = name.clone();
    fs::create_dir_all(user.join("peers")).unwrap();
    fs::create_dir(root.join("service")).unwrap();
    fs::create_dir(root.join("downloads")).unwrap();
    Config::set_id(LOCAL);
    let key = "ab".repeat(32);
    let profile = PeerConfig::path(PEER);
    let pair = |key: &str| fs::write(&profile,
        format!("[options]\ncontact-verified-key-v1 = '{key}'\n")).unwrap();
    pair(&key);
    fs::write(root.join("controller.json"), json!({"transport":"native","peers":{},
        "download_root":"downloads","sync_plugins":false}).to_string()).unwrap();
    let folders = Config::path("workspace-sync");
    fs::create_dir_all(&folders).unwrap();
    fs::write(folders.join("folders.json"), json!([{"id":"fixture","name":"shared","revision":1,
        "mode":"both","paused":false,"participants":[{"peer":LOCAL},{"peer":PEER}]}]).to_string()).unwrap();

    let permissions = start(root, "service", &name, &["fixture-permissions"]);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ipc::get_config("contact-access:{\"op\":\"load\",\"peer\":\"fixture\"}").is_ok_and(|res| res.is_some()) {
        assert!(Instant::now() < deadline, "permission service did not become ready");
        thread::sleep(Duration::from_millis(50));
    }
    let mut mcp = Mcp::new(start(root, "user", &name, &["--agent","mcp","controller.json"]));
    let init = mcp.rpc("initialize", json!({"protocolVersion":"2025-11-25","capabilities":{},
        "clientInfo":{"name":"workspace-test","version":"1"}}));
    assert!(init["serverInfo"]["name"].is_string(), "{init}");
    writeln!(mcp.process.0.stdin.as_mut().unwrap(), "{}", json!({"jsonrpc":"2.0","method":"notifications/initialized"})).unwrap();

    set_permission(&key, true, true);
    let message = mcp.tool("neardesk_send_message", json!({"peer":PEER,"text":"test message"}), true);
    assert_eq!(message["status"], "queued");
    assert_eq!(message["peer_confirmed"], false);
    let progress = mcp.tool("neardesk_post_progress", json!({"peer":PEER,"text":"test update","kind":"progress"}), true);
    assert_eq!(progress["status"], "queued");
    let inbox = mcp.tool("neardesk_inbox", json!({"peer":PEER}), true);
    assert!(inbox.to_string().contains("test message"), "{inbox}");
    let diagnosis = mcp.tool("neardesk_network_diagnosis", json!({}), true);
    assert!(diagnosis["sampled_at"].is_string() && diagnosis["blockers"].is_array());
    let share = root.join("outbox");
    fs::create_dir(&share).unwrap();
    let source = share.join("share-me.txt");
    fs::write(&source, "initial file").unwrap();
    let file_request = || json!({"peer":PEER,"source":source});
    let denied_id = uuid::Uuid::new_v4().to_string();
    mcp.tool("neardesk_send_file", json!({"peer":PEER,"source":source,"request_id":denied_id}), false);
    assert!(!user.join("peers/agent-workspace").join(format!("{denied_id}.work")).exists());
    let policy = user.join("agent-file-access.json");
    fs::write(&policy, json!({"allowed_roots":[share]}).to_string()).unwrap();
    mcp.tool("neardesk_send_file", json!({"peer":PEER,"source":share.join("../outbox/share-me.txt")}), false);
    fs::write(&policy, json!({"allowed_roots":[share,user]}).to_string()).unwrap();
    mcp.tool("neardesk_send_file", json!({"peer":PEER,"source":policy}), false);
    let alias = share.join("linked-profile");
    let ps = std::path::PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32/WindowsPowerShell/v1.0/powershell.exe");
    assert!(Command::new(ps).args(["-NoProfile", "-NonInteractive", "-Command",
        "New-Item -ErrorAction Stop -ItemType Junction -Path $env:TEST_LINK -Target $env:TEST_TARGET | Out-Null"])
        .env("TEST_LINK", &alias).env("TEST_TARGET", &user).status().unwrap().success());
    mcp.tool("neardesk_send_file", json!({"peer":PEER,"source":alias.join("agent-file-access.json")}), false);
    let queued = mcp.tool("neardesk_send_file", file_request(), true);
    let id = queued["operation_id"].as_str().unwrap();
    set_permission(&key, true, false);
    assert!(ui::main_agent_workspace_claim(id.into(), false).unwrap().is_empty());
    let result = mcp.tool("neardesk_workspace_operation", json!({"operation_id":id}), true);
    assert_eq!(result["state"], "failed");
    assert!(result["result"]["error"].as_str().unwrap().contains("permission_denied"));
    mcp.tool("neardesk_send_file", file_request(), false);
    set_permission(&key, true, true);
    let queued = mcp.tool("neardesk_send_file", file_request(), true);
    let id = queued["operation_id"].as_str().unwrap();
    fs::write(&source, "different file length").unwrap();
    assert!(ui::main_agent_workspace_claim(id.into(), false).unwrap().is_empty());
    let result = mcp.tool("neardesk_workspace_operation", json!({"operation_id":id}), true);
    assert!(result["result"]["error"].as_str().unwrap().contains("source_changed"));
    let queued = mcp.tool("neardesk_send_file", file_request(), true);
    let id = queued["operation_id"].as_str().unwrap();
    assert!(ui::main_agent_workspace_claim(id.into(), true).unwrap().is_empty());
    assert_eq!(mcp.tool("neardesk_workspace_operation", json!({"operation_id":id}), true)["state"], "queued");
    pair(&"cd".repeat(32));
    assert!(ui::main_agent_workspace_claim(id.into(), false).unwrap().is_empty());
    assert_eq!(mcp.tool("neardesk_workspace_operation", json!({"operation_id":id}), true)["result"]["error"], "identity_mismatch");
    mcp.tool("neardesk_send_message", json!({"peer":PEER,"text":"after key change"}), false);
    pair(&key);
    set_permission(&key, false, false);
    mcp.tool("neardesk_send_message", json!({"peer":PEER,"text":"after revocation"}), false);

    let list = mcp.tool("neardesk_sync_status", json!({}), true);
    assert_eq!(list["folders"][0]["folder_id"], "fixture");
    for tool in ["neardesk_sync_status","neardesk_sync_now"] {
        let op = mcp.tool(tool, json!({"folder_id":"fixture"}), true);
        let id = op["operation_id"].as_str().unwrap();
        let work: Value = serde_json::from_str(&ui::main_agent_workspace_claim(id.into(), true).unwrap()).unwrap();
        assert_eq!(work["folder_id"], "fixture");
        let result = json!({"fixture_worker":true});
        ui::main_agent_workspace_finish(id.into(), result.to_string()).unwrap();
        let receipt = mcp.tool("neardesk_workspace_operation", json!({"operation_id":id}), true);
        assert_eq!(receipt["state"], if tool == "neardesk_sync_now" { "accepted" } else { "observed" });
        assert_eq!(receipt["result"], result);
    }
    drop(permissions);
    let denied = mcp.tool("neardesk_send_message", json!({"peer":PEER,"text":"service stopped"}), false);
    assert!(denied.to_string().contains("permission_unavailable"));
    println!("Windows MCP stdio, two profiles, IPC revocation, rekey, changed source, offline queue and sync handoff passed.");
}

#[cfg(not(windows))]
fn main() {}
