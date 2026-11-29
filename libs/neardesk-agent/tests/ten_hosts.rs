#![cfg(windows)]
use neardesk_agent::native::{self, Controller, Identity};
use nearlink_fleet::agent::Agent;
use serde_json::{json, Value};
use std::{
    fs,
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

struct Host {
    name: String,
    root: PathBuf,
    key: String,
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<Result<(), String>>>,
}
fn public(identity: &Identity) -> String {
    identity
        .public_key()
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}
fn powershell() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32/WindowsPowerShell/v1.0/powershell.exe")
}
const JOB: &str = r#"param([string]$RequestHex)
$ErrorActionPreference='Stop'
[Console]::OutputEncoding=New-Object Text.UTF8Encoding($false)
[byte[]]$bytes=for($i=0;$i -lt $RequestHex.Length;$i+=2){[Convert]::ToByte($RequestHex.Substring($i,2),16)}
$request=[Text.Encoding]::UTF8.GetString($bytes)|ConvertFrom-Json
$utf8=New-Object Text.UTF8Encoding($false)
$project=[IO.File]::ReadAllText((Join-Path $PSScriptRoot 'project.txt'))
$started=[DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
[IO.File]::AppendAllText((Join-Path $PSScriptRoot 'runs.txt'),($request.request_id+"`n"),$utf8)
[IO.File]::WriteAllText((Join-Path $PSScriptRoot 'started.txt'),[string]$started,$utf8)
$deadline=[DateTime]::UtcNow.AddSeconds(25)
while(-not [IO.File]::Exists((Join-Path $PSScriptRoot 'release.signal'))){
 if([DateTime]::UtcNow -gt $deadline){throw 'Audit barrier deadline exceeded'}
 Start-Sleep -Milliseconds 30
}
$source=Join-Path $PSScriptRoot 'input.bin'
$artifact=Join-Path $PSScriptRoot 'result.bin'
[IO.File]::WriteAllBytes($artifact,[IO.File]::ReadAllBytes($source))
[ordered]@{project=$project;request_id=$request.request_id;input=$request.inputs.marker;started_ms=$started;ended_ms=[DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds();sha256=(Get-FileHash -LiteralPath $artifact -Algorithm SHA256).Hash.ToLowerInvariant()}|ConvertTo-Json -Compress
"#;
impl Host {
    fn start(base: &Path, index: usize, controller: &Identity) -> Self {
        let name = format!("worker-{index:02}");
        let root = base.join(&name);
        fs::create_dir(&root).unwrap();
        fs::write(root.join("project.txt"), format!("project-{index:02}")).unwrap();
        fs::write(root.join("job.ps1"), JOB).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let identity = Identity::generate();
        let key = public(&identity);
        let owner = public(controller);
        let config = root.join("host.json");
        fs::write(&config,json!({"transport":"native","listen_port":address.port(),
            "controllers":{owner.clone():{"sys":{},"fs":{"roots":[root]},
                "term":{"allow_programs":[powershell()],"cwd_roots":[root]}}},
            "development":{"controllers":{owner:{"upload_roots":[root],"workflows":{
                "project-fixture":{"resource":"project","run":{"program":powershell(),
                    "args":["-NoProfile","-NonInteractive","-ExecutionPolicy","Bypass","-File",root.join("job.ps1"),"-RequestHex","{request_hex}"],
                    "timeout_ms":30000}}
            }}}}}).to_string()).unwrap();
        let mut configured: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        configured["development"]["controllers"][public(controller)]["embedded"] = json!({"projects":{"embedded":{"workspace":root,"files":true,
            "tools":{"debug":{"program":powershell(),"args":["-NoProfile","-NonInteractive","-Command","[Console]::WriteLine('ready');while($null -ne ($s=[Console]::ReadLine())){[Console]::WriteLine('echo:'+$s)}"],"stdin":true}}}}});
        fs::write(&config, configured.to_string()).unwrap();
        native::check_host(&config).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (flag, dir) = (stop.clone(), root.clone());
        let thread = std::thread::spawn(move || {
            native::run_host(&config, identity, &dir, &dir.join("updates"), None, &flag)
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while TcpStream::connect_timeout(&address, Duration::from_millis(50)).is_err() {
            assert!(Instant::now() < deadline, "host did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
        Self {
            name,
            root,
            key,
            address,
            stop,
            thread: Some(thread),
        }
    }
    fn shutdown(&mut self) {
        fs::write(self.root.join("release.signal"), b"release").unwrap();
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            assert!(thread.join().unwrap().is_ok());
        }
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        self.shutdown();
    }
}
fn call(agent: &Agent, name: &str, args: Value) -> (bool, Value) {
    let reply=agent.handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
    let result = &reply["result"];
    (
        result["isError"].as_bool().unwrap(),
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap(),
    )
}
fn ok(agent: &Agent, name: &str, args: Value) -> Value {
    let (error, value) = call(agent, name, args);
    assert!(!error, "{name}: {value}");
    value
}
fn connect(config: &Path, identity: &Identity) -> Agent {
    Controller::from_file(config)
        .unwrap()
        .build(
            identity.clone(),
            Arc::new(|peer, budget| {
                TcpStream::connect_timeout(
                    &SocketAddr::from(([127, 0, 0, 1], peer.agent_port)),
                    budget,
                )
                .map_err(|e| e.to_string())
            }),
        )
        .unwrap()
}
fn peak(intervals: &[(i64, i64)]) -> usize {
    let mut events = Vec::new();
    for &(start, end) in intervals {
        events.push((start, 1i32));
        events.push((end, -1));
    }
    events.sort();
    let (mut count, mut maximum) = (0, 0);
    for (_, delta) in events {
        count += delta;
        maximum = maximum.max(count);
    }
    maximum as usize
}
#[test]
fn ten_hosts_keep_projects_commands_and_artifacts_independent() {
    let evidence = std::env::temp_dir().join(format!(
        "neardesk-ten-hosts-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&evidence).unwrap();
    let central = evidence.join("central");
    fs::create_dir(&central).unwrap();
    let identity = Identity::generate();
    let mut hosts: Vec<_> = (0..10)
        .map(|i| Host::start(&evidence, i, &identity))
        .collect();
    let peers: serde_json::Map<String, Value> = hosts
        .iter()
        .map(|h| {
            (
                h.name.clone(),
                json!({"id":h.name,"public_key":h.key,"agent_port":h.address.port()}),
            )
        })
        .collect();
    let config = central.join("controller.json");
    fs::write(&config,json!({"transport":"native","download_root":central,"connect_timeout_ms":3000,"peers":peers}).to_string()).unwrap();
    let agent = connect(&config, &identity);
    let names: Vec<_> = hosts.iter().map(|h| h.name.clone()).collect();
    let snapshot = ok(
        &agent,
        "fleet_snapshot",
        json!({"peers":names,"timeout_ms":5000}),
    );
    assert_eq!(snapshot["succeeded"], 10);
    for (i, h) in hosts.iter().enumerate() {
        let payload =
            format!("project-{i:02}: unique artifact payload\0\u{ff} repeating 123456789\n")
                .repeat(200);
        let source = central.join(format!("input-{i:02}.bin"));
        fs::write(&source, payload).unwrap();
        ok(
            &agent,
            "fleet_upload_file",
            json!({"peer":h.name,"source":source,"destination":h.root.join("input.bin")}),
        );
        let file = ok(
            &agent,
            "fleet_read_file",
            json!({"peers":[h.name],"path":h.root.join("project.txt")}),
        );
        assert_eq!(
            file["outcomes"][0]["data"]["text"],
            format!("project-{i:02}")
        );
        let outside = &hosts[(i + 1) % 10].root;
        assert!(
            call(
                &agent,
                "fleet_read_file",
                json!({"peers":[h.name],"path":outside.join("project.txt")})
            )
            .0
        );
    }
    // Start all ten persistent debugger-like sessions, then reconnect the controller.
    for h in &hosts {
        let projects = ok(&agent, "fleet_projects", json!({"peer":h.name}));
        assert_eq!(projects["projects"][0]["name"], "embedded");
        ok(
            &agent,
            "fleet_command_start",
            json!({"peer":h.name,"project":"embedded","target":"debug","request_id":"interactive","duration_ms":120000}),
        );
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    for h in &hosts {
        loop {
            let v = ok(
                &agent,
                "fleet_session_poll",
                json!({"peer":h.name,"request_id":"interactive"}),
            );
            if v["stdout"]["text"].as_str().unwrap().contains("ready") {
                break;
            }
            assert!(Instant::now() < deadline, "interactive readiness: {v}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    drop(agent);
    let agent = connect(&config, &identity);
    for h in &hosts {
        let input = json!({"peer":h.name,"request_id":"interactive","sequence":0,"data_hex":hex::encode(format!("{}\n",h.name))});
        ok(&agent, "fleet_session_input", input.clone());
        ok(&agent, "fleet_session_input", input);
        ok(
            &agent,
            "fleet_session_input",
            json!({"peer":h.name,"request_id":"interactive","sequence":1,"eof":true}),
        );
    }
    for h in &hosts {
        loop {
            let v = ok(
                &agent,
                "fleet_session_poll",
                json!({"peer":h.name,"request_id":"interactive"}),
            );
            if v["state"] == "completed" {
                assert_eq!(
                    v["stdout"]["text"]
                        .as_str()
                        .unwrap()
                        .matches(&format!("echo:{}", h.name))
                        .count(),
                    1
                );
                break;
            }
            assert!(Instant::now() < deadline, "interactive completion: {v}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    let mut intervals = Vec::new();
    let command = r#"$s=[DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds();Start-Sleep -Milliseconds 700;@{start_ms=$s;end_ms=[DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()}|ConvertTo-Json -Compress"#;
    let started = Instant::now();
    let commands = ok(
        &agent,
        "fleet_exec",
        json!({"peers":names,"program":powershell(),"args":["-NoProfile","-NonInteractive","-Command",command],"timeout_ms":10000}),
    );
    let exec_elapsed = started.elapsed().as_millis();
    for row in commands["outcomes"].as_array().unwrap() {
        let v: Value = serde_json::from_str(row["data"]["stdout"].as_str().unwrap()).unwrap();
        intervals.push((
            v["start_ms"].as_i64().unwrap(),
            v["end_ms"].as_i64().unwrap(),
        ));
    }
    let exec_peak = peak(&intervals);
    assert!(exec_peak > 4 && exec_peak <= 10);
    for (i, h) in hosts.iter().enumerate() {
        ok(
            &agent,
            "fleet_submit_task",
            json!({"peer":h.name,"request_id":"same-id-per-project","workflow":"project-fixture","inputs":{"marker":format!("marker-{i:02}")}}),
        );
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    while !hosts.iter().all(|h| h.root.join("started.txt").is_file()) {
        assert!(
            Instant::now() < deadline,
            "ten workflows did not all run concurrently"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(agent);
    for h in &hosts {
        fs::write(h.root.join("release.signal"), b"release").unwrap();
    }
    let agent = connect(&config, &identity);
    let mut jobs = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(15);
    for (i, h) in hosts.iter().enumerate() {
        let result = loop {
            let value = ok(
                &agent,
                "fleet_task_status",
                json!({"peer":h.name,"request_id":"same-id-per-project"}),
            );
            if !matches!(
                value["state"].as_str(),
                Some("accepted" | "running" | "verifying")
            ) {
                break value;
            }
            assert!(Instant::now() < deadline, "workflow did not finish");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(result["state"], "completed", "{result}");
        assert_eq!(result["result"]["project"], format!("project-{i:02}"));
        assert_eq!(result["result"]["input"], format!("marker-{i:02}"));
        let retry = ok(
            &agent,
            "fleet_submit_task",
            json!({"peer":h.name,"request_id":"same-id-per-project","workflow":"project-fixture","inputs":{"marker":format!("marker-{i:02}")}}),
        );
        assert_eq!(retry["state"], "completed");
        assert_eq!(
            fs::read_to_string(h.root.join("runs.txt"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        let destination = central.join(format!("returned-{i:02}.bin"));
        let download = ok(
            &agent,
            "fleet_download_file",
            json!({"peer":h.name,"path":h.root.join("result.bin"),"destination":destination}),
        );
        assert_eq!(
            fs::read(&destination).unwrap(),
            fs::read(central.join(format!("input-{i:02}.bin"))).unwrap()
        );
        assert_eq!(download["sha256"], result["result"]["sha256"]);
        jobs.push(result["result"].clone());
    }
    let workflow_intervals: Vec<_> = jobs
        .iter()
        .map(|j| {
            (
                j["started_ms"].as_i64().unwrap(),
                j["ended_ms"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(peak(&workflow_intervals), 10);
    hosts[9].shutdown();
    let (failed, partial) = call(
        &agent,
        "fleet_snapshot",
        json!({"peers":names,"timeout_ms":3000}),
    );
    assert!(failed);
    assert_eq!(partial["succeeded"], 9);
    assert_eq!(partial["failed"], 1);
    let result = json!({"passed":true,"scope":"ten independent native Agent endpoints on one Windows host; loopback carrier; no remote AI or hardware",
        "endpoints":10,"interactive_reconnect_and_input_deduplication":10,"snapshot_succeeded":10,"distinct_project_files":10,"cross_root_denials":10,
        "parallel_exec_peak":exec_peak,"parallel_exec_elapsed_ms":exec_elapsed,
        "parallel_workflow_peak":peak(&workflow_intervals),"controller_reconnect_preserved_tasks":true,
        "same_task_id_isolated_by_host":true,"completed_retry_runs_per_host":1,
        "artifact_roundtrips_byte_identical":10,"one_host_offline_other_successes":9,"jobs":jobs});
    fs::write(
        evidence.join("result.json"),
        serde_json::to_vec_pretty(&result).unwrap(),
    )
    .unwrap();
    println!("{result}\nEvidence: {}", evidence.display());
}
