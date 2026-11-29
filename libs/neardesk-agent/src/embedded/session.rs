use super::{Serial, Tool};
use crate::{
    development::{read_record, safe_directory, valid_name, write_record},
    lock,
    process_tree::ProcessTree,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
const LOG_LIMIT: u64 = 16 * 1024 * 1024;
const MAX_READ: usize = 32 * 1024;
const MAX_ACTIVE: usize = 16;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Start {
    pub request_id: String,
    pub project: String,
    pub target: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "super::duration")]
    pub duration_ms: u64,
}
pub(super) enum Launch {
    Command { tool: Tool, workspace: PathBuf },
    Serial(Serial),
    Board(Serial, super::board::Operation),
}

pub(super) struct Sessions(Arc<Registry>);
struct Registry {
    directory: PathBuf,
    active: Mutex<BTreeMap<String, Arc<Session>>>,
    activity: Option<crate::OperationGuardFactory>,
    instance: String,
}
struct Session {
    record: Mutex<Value>,
    path: PathBuf,
    stop: AtomicBool,
    finished: AtomicBool,
    fatal: Mutex<Option<String>>,
    input: Mutex<InputState>,
    sender: SyncSender<Input>,
    writable: bool,
    stdout: Arc<Mutex<Log>>,
    stderr: Arc<Mutex<Log>>,
}
struct InputState {
    next: u64,
    eof: bool,
    receipts: VecDeque<Value>,
}
struct Input {
    sequence: u64,
    bytes: Vec<u8>,
    eof: bool,
}
struct Log {
    file: File,
    stored: u64,
    total: u64,
}
impl Log {
    fn create(path: &Path) -> Result<Self, String> {
        let file = OpenOptions::new()
            .write(true)
            .read(true)
            .create_new(true)
            .open(path)
            .map_err(|e| e.to_string())?;
        Ok(Self {
            file,
            stored: 0,
            total: 0,
        })
    }
    fn append(&mut self, bytes: &[u8]) -> Result<(), String> {
        let count = bytes.len().min((LOG_LIMIT - self.stored) as usize);
        self.file
            .write_all(&bytes[..count])
            .map_err(|e| e.to_string())?;
        self.stored += count as u64;
        self.total = self.total.saturating_add(bytes.len() as u64);
        Ok(())
    }
}
fn key(peer: &[u8; 32], id: &str) -> String {
    hex::encode(Sha256::digest(format!("{}:{id}", hex::encode(peer))))
}
fn resource(directory: &Path, name: &str) -> Result<File, String> {
    lock::acquire(&directory.join(format!(
        "resource-{}.lock",
        hex::encode(Sha256::digest(name.as_bytes()))
    )))
}

impl Sessions {
    pub fn new(directory: PathBuf, activity: Option<crate::OperationGuardFactory>) -> Self {
        Self(Arc::new(Registry {
            directory,
            active: Mutex::new(BTreeMap::new()),
            instance: crate::diagnostics::instance(),
            activity,
        }))
    }
    pub fn snapshot(&self, peer: [u8; 32]) -> Value {
        let active = self.0.active.lock().unwrap();
        let sessions: Vec<_> = active.values().filter_map(|s| {
            let record = s.record.lock().unwrap();
            if record["caller_identity"] != hex::encode(peer) { return None; }
            Some(json!({"operation_id":record["operation_id"],"request_id":record["request_id"],
                "project":record["project"],"target":record["target"],
                "state":record["state"],"resources":record["resources"],"kind":record["kind"]}))
        }).collect();
        json!({"instance_id":self.0.instance,"process_id":std::process::id(),"caller_sessions":sessions,
            "active_count":active.len(),"automatic_action_retry":false})
    }
    pub fn start(
        &self,
        peer: [u8; 32],
        request: Start,
        launch: Launch,
        resources: &[String],
        writable: bool,
        lock_dir: &Path,
    ) -> Result<Value, String> {
        valid_name(&request.request_id)?;
        let key = key(&peer, &request.request_id);
        let kind = match &launch { Launch::Command { .. } => "command", Launch::Serial(_) => "serial", Launch::Board(..) => "device_read" };
        let fingerprint = hex::encode(Sha256::digest(json!({"project":request.project,"target":request.target,
            "args":request.args,"duration_ms":request.duration_ms,"serial":matches!(&launch,Launch::Serial(_))}).to_string()));
        let fingerprint = if kind == "device_read" {
            hex::encode(Sha256::digest(format!("device_read:{fingerprint}")))
        } else { fingerprint };
        let mut active = self.0.active.lock().unwrap();
        safe_directory(&self.0.directory)?;
        let path = self.0.directory.join(format!("{key}.json"));
        if path.exists() {
            let record = self.record(&key, &active)?;
            if record["fingerprint"] != fingerprint {
                return Err("request_id already belongs to a different session".into());
            }
            return Ok(record);
        }
        if active.len() >= MAX_ACTIVE {
            return Err("host already has 16 active sessions".into());
        }
        if fs::read_dir(&self.0.directory)
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "json"))
            .count()
            >= 1024
        {
            return Err("session history full; archive completed sessions locally".into());
        }
        let mut names = resources.to_vec();
        names.sort();
        names.dedup();
        let leases = names
            .iter()
            .map(|name| resource(lock_dir, name))
            .collect::<Result<Vec<_>, _>>()?;
        let operation = crate::enter_operation(&self.0.activity)?;
        let stdout = Arc::new(Mutex::new(Log::create(&path.with_extension("stdout"))?));
        let stderr = Arc::new(Mutex::new(Log::create(&path.with_extension("stderr"))?));
        let record = json!({"request_id":request.request_id,"operation_id":request.request_id,
            "runtime_instance_id":self.0.instance,"caller_identity":hex::encode(peer),"accepted_at_ms":crate::diagnostics::now(),
            "project":request.project,"target":request.target,
            "fingerprint":fingerprint,"state":"accepted","kind":kind,
            "verified":false,"resources":names,"duration_ms":request.duration_ms,"stdin":writable,
            "output_limit_bytes":LOG_LIMIT,"stdout_path":path.with_extension("stdout"),"stderr_path":path.with_extension("stderr")});
        write_record(&path, &record, true)?;
        let (sender, receiver) = mpsc::sync_channel(16);
        let session = Arc::new(Session {
            record: Mutex::new(record.clone()),
            path,
            stop: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            fatal: Mutex::new(None),
            input: Mutex::new(InputState {
                next: 0,
                eof: false,
                receipts: VecDeque::new(),
            }),
            sender,
            writable,
            stdout,
            stderr,
        });
        active.insert(key.clone(), session.clone());
        let registry = self.0.clone();
        let worker = session.clone();
        let worker_key = key.clone();
        let spawned = std::thread::Builder::new()
            .name("neardesk-session".into())
            .spawn(move || {
                let _operation = operation;
                let result = match launch {
                    Launch::Command { tool, workspace } => {
                        run_command(&worker, receiver, &tool, &workspace, &request)
                    }
                    Launch::Serial(port) => {
                        run_serial(&worker, receiver, &port, request.duration_ms)
                    }
                    Launch::Board(port, operation) => run_board(&worker, &port, operation, request.duration_ms),
                };
                drop(leases);
                worker.finished.store(true, Ordering::Release);
                let mut record = worker.record.lock().unwrap();
                match result {
                    Ok((state, exit)) => {
                        record["state"] = json!(state);
                        record["exit_code"] = json!(exit);
                    }
                    Err(error) => {
                        record["state"] = json!("completion_unknown");
                        record["error"] = json!(error);
                    }
                }
                {
                    let mut input = worker.input.lock().unwrap();
                    for receipt in &mut input.receipts {
                        if receipt["state"] == "queued" {
                            receipt["state"] = json!("not_written");
                        }
                    }
                }
                record["finished_at_ms"] = json!(crate::diagnostics::now());
                record["input"] = worker.input_snapshot();
                for (name, output) in [("stdout", &worker.stdout), ("stderr", &worker.stderr)] {
                    let log = output.lock().unwrap();
                    record[format!("{name}_total_bytes")] = json!(log.total);
                    record[format!("{name}_truncated")] = json!(log.total > log.stored);
                    if let Err(e) = log.file.sync_all() {
                        record["state"] = json!("completion_unknown");
                        record["error"] = json!(e.to_string());
                    }
                }
                if let Err(error) = write_record(&worker.path, &record, false) {
                    eprintln!("NearDesk session persistence: {error}");
                }
                drop(record);
                registry.active.lock().unwrap().remove(&worker_key);
            });
        if let Err(error) = spawned {
            active.remove(&key);
            let mut record = session.record.lock().unwrap();
            record["state"] = json!("failed");
            record["error"] = json!(error.to_string());
            write_record(&session.path, &record, false)?;
            return Ok(record.clone());
        }
        Ok(record)
    }
    fn record(&self, key: &str, active: &BTreeMap<String, Arc<Session>>) -> Result<Value, String> {
        if let Some(session) = active.get(key) {
            let mut record = session.record.lock().unwrap().clone();
            record["input"] = session.input_snapshot();
            for (name, output) in [("stdout", &session.stdout), ("stderr", &session.stderr)] {
                let log = output.lock().unwrap();
                record[format!("{name}_total_bytes")] = json!(log.total);
                record[format!("{name}_truncated")] = json!(log.total > log.stored);
            }
            record["current_runtime_instance_id"] = json!(self.0.instance);
            return Ok(record);
        }
        let mut record = read_record(&self.0.directory.join(format!("{key}.json")))?;
        if matches!(record["state"].as_str(), Some("accepted" | "running")) {
            record["state"] = json!("completion_unknown");
            let changed = record["runtime_instance_id"].as_str() != Some(self.0.instance.as_str());
            record["reason_code"] = json!(if changed {"executor_restarted"} else {"execution_state_lost"});
            record["error"] = json!(
                "session is no longer tracked by its executor; never replay this session or its input automatically"
            );
        }
        record["current_runtime_instance_id"] = json!(self.0.instance);
        Ok(record)
    }
    pub fn poll(&self, peer: [u8; 32], args: &Value) -> Result<Value, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Poll {
            request_id: String,
            #[serde(default)]
            stdout_offset: u64,
            #[serde(default)]
            stderr_offset: u64,
            #[serde(default = "read_size")]
            max_bytes: usize,
        }
        fn read_size() -> usize {
            8192
        }
        let args: Poll = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
        valid_name(&args.request_id)?;
        if args.max_bytes == 0 || args.max_bytes > MAX_READ {
            return Err("max_bytes must be 1..32768 per stream".into());
        }
        let key = key(&peer, &args.request_id);
        let mut record = self.record(&key, &self.0.active.lock().unwrap())?;
        for (name, offset) in [
            ("stdout", args.stdout_offset),
            ("stderr", args.stderr_offset),
        ] {
            let path = self.0.directory.join(format!("{key}.{name}"));
            let mut file =
                crate::files::open_granted(&path, std::slice::from_ref(&self.0.directory))?;
            let len = file.metadata().map_err(|e| e.to_string())?.len();
            if offset > len {
                return Err(format!("{name} offset exceeds available bytes"));
            }
            file.seek(SeekFrom::Start(offset))
                .map_err(|e| e.to_string())?;
            let mut bytes = Vec::new();
            file.take(args.max_bytes as u64)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            record[name] = json!({"offset":offset,"next_offset":offset+bytes.len() as u64,"available_bytes":len,"data_hex":hex::encode(&bytes),"text":String::from_utf8_lossy(&bytes)});
        }
        Ok(record)
    }
    pub fn input(&self, peer: [u8; 32], args: &Value) -> Result<Value, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct WriteInput {
            request_id: String,
            sequence: u64,
            #[serde(default)]
            data_hex: String,
            #[serde(default)]
            eof: bool,
        }
        let args: WriteInput = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
        valid_name(&args.request_id)?;
        if args.data_hex.len() > 8192 || (args.eof && !args.data_hex.is_empty()) {
            return Err("input is at most 4096 bytes; EOF must have no bytes".into());
        }
        let bytes = hex::decode(&args.data_hex).map_err(|e| e.to_string())?;
        let active = self.0.active.lock().unwrap();
        let session = active
            .get(&key(&peer, &args.request_id))
            .ok_or("session is not active; inspect status, do not replay input")?;
        if !session.writable {
            return Err("session input is not granted".into());
        }
        let fingerprint = hex::encode(Sha256::digest(
            json!({"hex":hex::encode(&bytes),"eof":args.eof}).to_string(),
        ));
        let mut input = session.input.lock().unwrap();
        if let Some(receipt) = input
            .receipts
            .iter()
            .find(|r| r["sequence"] == args.sequence)
        {
            if receipt["fingerprint"] != fingerprint {
                return Err("input sequence already used with different bytes".into());
            }
            return Ok(receipt.clone());
        }
        if args.sequence != input.next {
            return Err(format!(
                "expected input sequence {}; old input is never replayed",
                input.next
            ));
        }
        if input.eof
            || session.finished.load(Ordering::Acquire)
            || session.stop.load(Ordering::Acquire)
        {
            return Err("session input is closed".into());
        }
        session
            .sender
            .try_send(Input {
                sequence: args.sequence,
                bytes,
                eof: args.eof,
            })
            .map_err(|e| format!("input queue unavailable: {e}"))?;
        let receipt = json!({"sequence":args.sequence,"fingerprint":fingerprint,"state":"queued"});
        input.next += 1;
        input.eof = args.eof;
        input.receipts.push_back(receipt.clone());
        if input.receipts.len() > 128 {
            input.receipts.pop_front();
        }
        Ok(receipt)
    }
    pub fn stop(&self, peer: [u8; 32], args: &Value) -> Result<Value, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Stop {
            request_id: String,
        }
        let args: Stop = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
        valid_name(&args.request_id)?;
        let key = key(&peer, &args.request_id);
        let active = self.0.active.lock().unwrap();
        if let Some(session) = active.get(&key) {
            session.stop.store(true, Ordering::Release);
        }
        let mut record = self.record(&key, &active)?;
        record["stop_requested"] = json!(active.contains_key(&key));
        Ok(record)
    }
}
impl Session {
    fn input_snapshot(&self) -> Value {
        let input = self.input.lock().unwrap();
        json!({"next_sequence":input.next,"eof":input.eof,"receipts":input.receipts})
    }
    fn acknowledge(&self, input: &Input, result: Result<(), String>) {
        let mut state = self.input.lock().unwrap();
        if let Some(receipt) = state
            .receipts
            .iter_mut()
            .find(|r| r["sequence"] == input.sequence)
        {
            match result {
                Ok(()) => {
                    receipt["state"] = json!("written");
                    receipt["bytes"] = json!(input.bytes.len());
                }
                Err(error) => {
                    receipt["state"] = json!("completion_unknown");
                    receipt["error"] = json!(error);
                }
            }
        }
    }
    fn running(&self, pid: Option<u32>) -> Result<(), String> {
        let mut record = self.record.lock().unwrap();
        record["state"] = json!("running");
        record["pid"] = json!(pid);
        write_record(&self.path, &record, false)
    }
    fn abort_reason(&self, deadline: Instant) -> Option<&'static str> {
        if self.stop.load(Ordering::Acquire) {
            Some("cancelled")
        } else if Instant::now() >= deadline {
            Some("timed_out")
        } else if self.fatal.lock().unwrap().is_some() {
            Some("completion_unknown")
        } else {
            None
        }
    }
}
fn read_output(mut reader: impl Read, output: &Arc<Mutex<Log>>) -> Result<(), String> {
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(n) => output.lock().unwrap().append(&buffer[..n])?,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
}
fn run_command(
    session: &Arc<Session>,
    receiver: Receiver<Input>,
    tool: &Tool,
    workspace: &Path,
    request: &Start,
) -> Result<(&'static str, Option<i32>), String> {
    let mut command = Command::new(&tool.program);
    command
        .args(&tool.args)
        .args(&request.args)
        .envs(&tool.env)
        .current_dir(workspace)
        .stdin(if tool.stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut tree = ProcessTree::prepare(&mut command).map_err(|e| e.to_string())?;
    let mut child = command
        .spawn()
        .map_err(|e| format!("command did not start: {e}"))?;
    if let Err(error) = tree.attach(&child) {
        if let Err(e) = child.kill() {
            eprintln!("NearDesk failed command cleanup: {e}");
        }
        if let Err(e) = child.wait() {
            eprintln!("NearDesk failed command wait: {e}");
        }
        return Err(error.to_string());
    }
    let stdout = child.stdout.take().ok_or("missing stdout")?;
    let stderr = child.stderr.take().ok_or("missing stderr")?;
    let input = child.stdin.take();
    let deadline = Instant::now() + Duration::from_millis(request.duration_ms);
    std::thread::scope(|scope| {
        // Scope joins only after the owned process tree has closed all pipe handles.
        let out = scope.spawn(|| {
            let result = read_output(stdout, &session.stdout);
            if let Err(error) = &result {
                *session.fatal.lock().unwrap() = Some(error.clone());
            }
            result
        });
        let err = scope.spawn(|| {
            let result = read_output(stderr, &session.stderr);
            if let Err(error) = &result {
                *session.fatal.lock().unwrap() = Some(error.clone());
            }
            result
        });
        let writer = scope.spawn(move || {
            let mut writer = input;
            while !session.finished.load(Ordering::Acquire) {
                match receiver.recv_timeout(Duration::from_millis(50)) {
                    Ok(input) => {
                        let result = if input.eof {
                            writer.take();
                            Ok(())
                        } else {
                            writer
                                .as_mut()
                                .ok_or_else(|| "stdin is closed".to_owned())
                                .and_then(|w| {
                                    w.write_all(&input.bytes)
                                        .and_then(|()| w.flush())
                                        .map_err(|e| e.to_string())
                                })
                        };
                        if let Err(error) = &result {
                            *session.fatal.lock().unwrap() = Some(error.clone());
                        }
                        session.acknowledge(&input, result);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
        let outcome = (|| {
            session.running(Some(child.id()))?;
            loop {
                if let Some(reason) = session.abort_reason(deadline) {
                    return Ok((reason, None));
                }
                if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                    return Ok((
                        if status.success() {
                            "completed"
                        } else {
                            "failed"
                        },
                        status.code(),
                    ));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })();
        let terminated = tree.terminate().map_err(|e| e.to_string());
        let waited = child.wait().map_err(|e| e.to_string());
        session.finished.store(true, Ordering::Release);
        writer.join().map_err(|_| "stdin worker panicked")?;
        out.join().map_err(|_| "stdout worker panicked")??;
        err.join().map_err(|_| "stderr worker panicked")??;
        terminated?;
        waited?;
        if let Some(error) = session.fatal.lock().unwrap().clone() {
            return Err(error);
        }
        outcome
    })
}
fn run_serial(
    session: &Arc<Session>,
    receiver: Receiver<Input>,
    config: &Serial,
    duration_ms: u64,
) -> Result<(&'static str, Option<i32>), String> {
    use serial::{BaudRate, CharSize, FlowControl, Parity, PortSettings, SerialPort, StopBits};
    let mut port =
        serial::open(&config.port).map_err(|e| format!("serial port did not open: {e}"))?;
    let settings = PortSettings {
        baud_rate: BaudRate::from_speed(config.baud),
        char_size: match config.data_bits {
            5 => CharSize::Bits5,
            6 => CharSize::Bits6,
            7 => CharSize::Bits7,
            _ => CharSize::Bits8,
        },
        parity: match config.parity.as_str() {
            "odd" => Parity::ParityOdd,
            "even" => Parity::ParityEven,
            _ => Parity::ParityNone,
        },
        stop_bits: if config.stop_bits == 2 {
            StopBits::Stop2
        } else {
            StopBits::Stop1
        },
        flow_control: match config.flow_control.as_str() {
            "hardware" => FlowControl::FlowHardware,
            "software" => FlowControl::FlowSoftware,
            _ => FlowControl::FlowNone,
        },
    };
    port.configure(&settings).map_err(|e| e.to_string())?;
    port.set_timeout(Duration::from_millis(30))
        .map_err(|e| e.to_string())?;
    session.running(None)?;
    let deadline = Instant::now() + Duration::from_millis(duration_ms);
    let mut buffer = [0u8; 4096];
    loop {
        if let Some(reason) = session.abort_reason(deadline) {
            return Ok((reason, None));
        }
        // One bounded write per turn leaves time for incoming serial bytes.
        if let Ok(input) = receiver.try_recv() {
            let result = if input.eof {
                Ok(())
            } else {
                port.write_all(&input.bytes).map_err(|e| e.to_string())
            };
            session.acknowledge(&input, result.clone());
            result?;
            if input.eof {
                return Ok(("closed", None));
            }
        }
        match port.read(&mut buffer) {
            Ok(0) => {}
            Ok(n) => session.stdout.lock().unwrap().append(&buffer[..n])?,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(format!("serial disconnected or I/O failed: {e}")),
        }
    }
}

fn run_board(
    session: &Arc<Session>, config: &Serial, operation: super::board::Operation, duration_ms: u64,
) -> Result<(&'static str, Option<i32>), String> {
    session.running(None)?;
    let deadline = Instant::now() + Duration::from_millis(duration_ms);
    let result = super::board::run(config, operation, Duration::from_millis(duration_ms),
        || session.stop.load(Ordering::Acquire) || session.fatal.lock().unwrap().is_some(),
        |bytes| session.stdout.lock().unwrap().append(bytes));
    match result {
        Ok(result) => {
            session.record.lock().unwrap()["device_result"] = result;
            Ok(("completed", None))
        }
        Err(error) => {
            let mut record = session.record.lock().unwrap();
            record["error"] = json!(error);
            let state = session.abort_reason(deadline).unwrap_or("failed");
            Ok((state, None))
        }
    }
}
