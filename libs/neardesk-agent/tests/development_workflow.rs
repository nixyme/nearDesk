//! Real direct-link delivery, readback and retry protection, using a local device fixture.
//! No board, firmware service, remote AI or Tailscale participates in this test.
use neardesk_agent::ControllerSettings;
use nearlink_fleet::{
    access::public_key_hex,
    runtime::{ControllerConfig, PeerConfig},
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
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "neardesk-development-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        // PowerShell 5.1 cannot resolve verbatim (\\?\) paths in its filesystem provider.
        assert!(path.is_absolute());
        Self(path)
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
fn call(agent: &nearlink_fleet::agent::Agent, tool: &str, args: Value) -> (bool, Value) {
    let reply=agent.handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":args}})).unwrap();
    let result = &reply["result"];
    (
        result["isError"].as_bool().unwrap(),
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap(),
    )
}
fn ok(agent: &nearlink_fleet::agent::Agent, tool: &str, args: Value) -> Value {
    let (failed, result) = call(agent, tool, args);
    assert!(!failed, "{tool}: {result}");
    result
}
fn completed(agent: &nearlink_fleet::agent::Agent, id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(if cfg!(windows) { 15 } else { 10 });
    loop {
        let result = ok(
            agent,
            "fleet_task_status",
            json!({"peer":"laptop","request_id":id}),
        );
        if !matches!(
            result["state"].as_str(),
            Some("accepted" | "running" | "verifying")
        ) {
            return result;
        }
        assert!(Instant::now() < deadline, "task did not finish: {result}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
fn device_command(laptop: &std::path::Path) -> impl Fn(&str) -> Value {
    let fixture = laptop.join("device.py");
    std::fs::write(&fixture, r#"import sys,json,pathlib,hashlib
mode=sys.argv[1]
request=json.loads(bytes.fromhex(sys.argv[2]).decode("utf-8") if not sys.argv[2].startswith("{") else sys.argv[2])
root=pathlib.Path(__file__).parent
state=root/'device.json'
if mode=='set':
    state.write_text(json.dumps(request['inputs']))
    with (root/'executions.txt').open('a') as f: f.write(request['request_id']+'\n')
    print(json.dumps({'accepted':True}))
elif mode=='flash':
    artifact=pathlib.Path(request['inputs']['artifact']).read_bytes()
    state.write_text(json.dumps({'firmware_sha256':hashlib.sha256(artifact).hexdigest()}))
    with (root/'executions.txt').open('a') as f: f.write(request['request_id']+'\n')
    print(json.dumps({'written':len(artifact)}))
elif mode=='read': print(state.read_text())
elif mode=='agent': print(json.dumps({'reply':request['inputs']['task'],'worker':'fixture'}))
else: raise SystemExit(9)
"#).unwrap();
    move |mode| json!({"program":"/usr/bin/python3","args":[fixture,mode,"{request_hex}"],"timeout_ms":2000})
}

#[cfg(windows)]
fn device_command(laptop: &std::path::Path) -> impl Fn(&str) -> Value {
    let fixture = laptop.join("device.ps1");
    std::fs::write(&fixture, r#"param([string]$Operation, [string]$RequestHex)
$ErrorActionPreference = 'Stop'
[byte[]]$bytes = for ($i = 0; $i -lt $RequestHex.Length; $i += 2) {
    [Convert]::ToByte($RequestHex.Substring($i, 2), 16)
}
$request = [Text.Encoding]::UTF8.GetString($bytes) | ConvertFrom-Json
$state = Join-Path $PSScriptRoot 'device.json'
$executions = Join-Path $PSScriptRoot 'executions.txt'
$utf8 = New-Object Text.UTF8Encoding($false)
switch ($Operation) {
    'set' {
        [IO.File]::WriteAllText($state, ($request.inputs | ConvertTo-Json -Compress), $utf8)
        [IO.File]::AppendAllText($executions, ($request.request_id + [Environment]::NewLine), $utf8)
        '{"accepted":true}'
    }
    'flash' {
        $artifact = [IO.File]::ReadAllBytes($request.inputs.artifact)
        $hash = [Security.Cryptography.SHA256]::Create()
        try { $sha = [BitConverter]::ToString($hash.ComputeHash($artifact)).Replace('-', '').ToLowerInvariant() }
        finally { $hash.Dispose() }
        [IO.File]::WriteAllText($state, (@{firmware_sha256=$sha} | ConvertTo-Json -Compress), $utf8)
        [IO.File]::AppendAllText($executions, ($request.request_id + [Environment]::NewLine), $utf8)
        @{written=$artifact.Length} | ConvertTo-Json -Compress
    }
    'read' { [IO.File]::ReadAllText($state, $utf8) }
    'agent' { @{reply=$request.inputs.task;worker='fixture'} | ConvertTo-Json -Compress }
    default { throw 'Unknown fixture operation' }
}
"#).unwrap();
    let program = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    move |mode| json!({"program":program,"args":["-NoProfile","-NonInteractive","-ExecutionPolicy","Bypass","-File",fixture,"-Operation",mode,"-RequestHex","{request_hex}"],"timeout_ms":5000})
}

#[test]
fn artifacts_and_device_tasks_are_verified_and_retries_do_not_repeat_side_effects() {
    exercise_workflow(false);
}

#[test]
fn native_carrier_preserves_artifacts_readback_and_durable_task_semantics() {
    exercise_workflow(true);
}

fn exercise_workflow(native: bool) {
    let scratch = Scratch::new();
    if !native { std::env::set_var("NEARLINK_DATA_DIR", scratch.0.join("network-state")); }
    let laptop = scratch.0.join("laptop");
    let desktop = scratch.0.join("desktop");
    let uploads = laptop.join("artifacts");
    std::fs::create_dir_all(&uploads).unwrap();
    std::fs::create_dir_all(&desktop).unwrap();
    let host_id = Identity::generate();
    let controller = Identity::generate();
    let key = public_key_hex(&controller.public_key());
    std::fs::write(laptop.join("identity.pk8"), host_id.to_pkcs8()).unwrap();
    std::fs::write(desktop.join("identity.pk8"), controller.to_pkcs8()).unwrap();
    let command = device_command(&laptop);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let native_address = listener.local_addr().unwrap();
    drop(listener);
    let server = if native { native_address } else { signaling() };
    let mut config = json!({"local_id":"development-laptop","identity_file":"identity.pk8","signaling_server":server,
    "controllers":{key.clone():{"sys":{},"fs":{"roots":[uploads]}}},
    "development":{"controllers":{key.clone():{"upload_roots":[uploads],"workflows":{
        "parameters":{"resource":"board","mutating":true,"run":command("set"),"verify":command("read")},
        "firmware":{"resource":"board","mutating":true,"run":command("flash"),"verify":command("read")},
        "delegate":{"resource":"optional-ai","run":command("agent")}
    }}}}});
    if native {
        for key in ["local_id", "identity_file", "signaling_server"] { config.as_object_mut().unwrap().remove(key); }
        config["transport"] = json!("native");
        config["listen_port"] = json!(native_address.port());
    }
    let config_path = laptop.join("agent-host.json");
    std::fs::write(&config_path, config.to_string()).unwrap();
    if native {
        neardesk_agent::native::check_host(&config_path).unwrap();
    } else {
        neardesk_agent::cli::run(&["check-host".into(),config_path.to_string_lossy().into_owned()]).unwrap();
    }
    assert!(
        !laptop.join("agent-tasks").exists(),
        "validation is read-only"
    );
    let stop = Arc::new(AtomicBool::new(false));
    let host = {
        let stop = stop.clone();
        let path = config_path.clone();
        let identity = host_id.clone();
        let base = laptop.clone();
        std::thread::spawn(move || {
            if native { neardesk_agent::native::run_host(&path, identity, &base, &base.join("updates"), None, &stop) }
            else { neardesk_agent::run_configured_host(&path, &stop) }
        })
    };
    std::thread::sleep(Duration::from_millis(300));
    let agent = if native {
        let path = desktop.join("native-controller.json");
        std::fs::write(&path, json!({"transport":"native","download_root":desktop,
            "peers":{"laptop":{"id":"native-laptop","public_key":public_key_hex(&host_id.public_key()),"agent_port":native_address.port()}}}).to_string()).unwrap();
        neardesk_agent::native::Controller::from_file(&path).unwrap().build(controller.clone(), Arc::new(move |peer, timeout| {
            assert_eq!(peer.id, "native-laptop");
            TcpStream::connect_timeout(&native_address, timeout).map_err(|e| e.to_string())
        })).unwrap()
    } else { ControllerSettings {
        connection: ControllerConfig {
            local_id: "development-desktop".into(),
            identity_file: desktop.join("identity.pk8"),
            signaling_server: server,
            peers: BTreeMap::from([(
                "laptop".into(),
                PeerConfig {
                    peer_id: "development-laptop".into(),
                    public_key: public_key_hex(&host_id.public_key()),
                },
            )]),
            connect_timeout_ms: 30000,
        },
        download_root: desktop.clone(),
        collections: BTreeMap::new(),
        release: None,
    }
    .build()
    .unwrap() };
    let workflows = ok(&agent, "fleet_workflows", json!({"peer":"laptop"}));
    assert_eq!(workflows["workflows"].as_array().unwrap().len(), 3);
    let payload: Vec<u8> = (0..3 * 1024 * 1024 + 73)
        .map(|i| ((i * 79 + i / 251) % 256) as u8)
        .collect();
    let sha = hex::encode(Sha256::digest(&payload));
    let source = desktop.join("firmware.bin");
    let destination = uploads.join("firmware.bin");
    std::fs::write(&source, &payload).unwrap();
    let prefix = 256 * 1024;
    std::fs::write(
        uploads.join(".firmware.bin.neardesk-part"),
        &payload[..prefix],
    )
    .unwrap();
    std::fs::write(
        uploads.join(".firmware.bin.neardesk-part.json"),
        json!({"version":1,"source":format!("upload:{key}:{}:{sha}",payload.len())}).to_string(),
    )
    .unwrap();
    let receipt = ok(
        &agent,
        "fleet_upload_file",
        json!({"peer":"laptop","source":source,"destination":destination}),
    );
    assert_eq!(receipt["resumed_bytes"], prefix);
    assert_eq!(receipt["sha256"], sha);
    assert_eq!(std::fs::read(&destination).unwrap(), payload);
    let (failed, _) = call(
        &agent,
        "fleet_upload_file",
        json!({"peer":"laptop","source":source,"destination":destination,"operation_id":"existing-file"}),
    );
    assert!(failed, "existing files cannot be replaced");
    let rejected = ok(&agent, "fleet_operation_status", json!({"peer":"laptop","operation_id":"existing-file"}));
    assert_eq!(rejected["state"], "failed");
    assert_eq!(rejected["operation_id"], "existing-file");
    assert_eq!(rejected["verified"], false);
    let (failed, _) = call(
        &agent,
        "fleet_upload_file",
        json!({"peer":"laptop","source":source,"destination":laptop.join("escape.bin")}),
    );
    assert!(
        failed,
        "upload grant does not include the rest of the laptop"
    );
    assert!(!laptop.join("escape.bin").exists());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&desktop, uploads.join("escape-link")).unwrap();
        let (failed, _) = call(
            &agent,
            "fleet_upload_file",
            json!({"peer":"laptop","source":source,"destination":uploads.join("escape-link/pwn.bin")}),
        );
        assert!(failed, "symlinks cannot widen upload roots");
    }

    let task = json!({"peer":"laptop","request_id":"set-gain-1","workflow":"parameters","inputs":{"gain":1.25},"expected":{"/gain":1.25}});
    ok(&agent, "fleet_submit_task", task.clone());
    let result = completed(&agent, "set-gain-1");
    assert_eq!(result["state"], "completed", "{result}");
    assert_eq!(result["verified"], true);
    assert_eq!(result["readback"]["gain"], 1.25);
    let replay = ok(&agent, "fleet_submit_task", task.clone());
    assert_eq!(replay["state"], "completed");
    assert_eq!(
        std::fs::read_to_string(laptop.join("executions.txt"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    let mut changed = task;
    changed["inputs"]["gain"] = json!(2.0);
    assert!(
        call(&agent, "fleet_submit_task", changed).0,
        "same request ID cannot change its meaning"
    );
    assert!(call(&agent,"fleet_submit_task",json!({"peer":"laptop","request_id":"missing-readback","workflow":"parameters","inputs":{"gain":3}})).0);
    ok(
        &agent,
        "fleet_submit_task",
        json!({"peer":"laptop","request_id":"mismatch","workflow":"parameters","inputs":{"gain":2},"expected":{"/gain":3}}),
    );
    let mismatch = completed(&agent, "mismatch");
    assert_eq!(mismatch["state"], "verification_failed");
    assert_eq!(mismatch["verified"], false);
    ok(
        &agent,
        "fleet_submit_task",
        json!({"peer":"laptop","request_id":"firmware-1","workflow":"firmware","inputs":{"artifact":destination},"expected":{"/firmware_sha256":sha}}),
    );
    let deployed = completed(&agent, "firmware-1");
    assert_eq!(deployed["verified"], true, "{deployed}");
    // Optional worker uses the same task/result contract; it cannot prevent direct device work.
    ok(
        &agent,
        "fleet_submit_task",
        json!({"peer":"laptop","request_id":"agent-1","workflow":"delegate","inputs":{"task":"inspect \"flight 42\" logs"}}),
    );
    let delegated = completed(&agent, "agent-1");
    assert_eq!(delegated["result"]["reply"], "inspect \"flight 42\" logs");
    assert_eq!(
        delegated["verified"], false,
        "a worker reply is not independent verification"
    );
    drop(agent);
    stop.store(true, Ordering::Relaxed);
    host.join().unwrap().unwrap();
}
