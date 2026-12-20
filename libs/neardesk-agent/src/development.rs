//! Host-owned development grants and durable, retry-safe tasks. A workflow can call a
//! board adapter or an optional local AI worker; neither is required for ordinary exec/files.
use crate::lock;
use nearlink_fleet::{
    access::parse_public_key, backend::Backend, backends::term::TermBackend, grants::TermConfig,
    protocol::code, runtime::HostConfig, Request, Response,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const MAX_TASK_BYTES: u64 = 256 * 1024;
const MAX_INPUT_BYTES: usize = 16 * 1024;
const MAX_TASKS: usize = 1024;
const MAX_RUNNING: usize = 4;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Settings {
    controllers: BTreeMap<String, Grant>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Grant {
    upload_roots: Vec<PathBuf>,
    workflows: BTreeMap<String, Workflow>,
    embedded: crate::embedded::Grant,
    managed_host: Option<crate::managed_hosts::RemoteGrant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Workflow {
    /// Same resource name serializes workflows that access the same board/working tree.
    resource: String,
    #[serde(default)]
    mutating: bool,
    run: Command,
    verify: Option<Command>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    program: String,
    /// One whole argument is {request} (JSON) or {request_hex} (UTF-8 hex for Windows CLI quoting).
    args: Vec<String>,
    cwd: Option<PathBuf>,
    #[serde(default = "timeout")]
    timeout_ms: u64,
}
fn timeout() -> u64 {
    60_000
}

pub(super) fn load(path: &Path) -> Result<(HostConfig, Settings), String> {
    let mut value: Value = serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let object = value
        .as_object_mut()
        .ok_or("host config must be an object")?;
    let settings = object
        .remove("development")
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let mut config: HostConfig = serde_json::from_value(value).map_err(|e| e.to_string())?;
    if config.identity_file.is_relative() {
        config.identity_file = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(&config.identity_file);
    }
    Ok((config, settings))
}

pub(super) struct Development {
    grants: BTreeMap<[u8; 32], Arc<Grant>>,
    directory: PathBuf,
    running: Mutex<BTreeSet<String>>,
    activity: Option<crate::OperationGuardFactory>,
    embedded: Arc<crate::embedded::Embedded>,
}

impl Development {
    /// Validation has no side effects; check-host uses this without opening sockets or creating state.
    pub(super) fn new(config: &HostConfig, settings: Settings) -> Result<Arc<Self>, String> {
        Self::with_activity(config, settings, None)
    }

    pub(super) fn with_activity(
        config: &HostConfig,
        settings: Settings,
        activity: Option<crate::OperationGuardFactory>,
    ) -> Result<Arc<Self>, String> {
        Self::from_grants(&config.controllers, settings,
            config.identity_file.parent().unwrap_or_else(|| Path::new(".")), activity)
    }

    pub(super) fn from_grants(
        controllers: &BTreeMap<String, nearlink_fleet::Policy>,
        settings: Settings,
        directory: &Path,
        activity: Option<crate::OperationGuardFactory>,
    ) -> Result<Arc<Self>, String> {
        let paired = controllers
            .keys()
            .map(|key| parse_public_key(key))
            .collect::<Result<BTreeSet<_>, _>>()?;
        let mut grants = BTreeMap::new();
        for (key, mut grant) in settings.controllers {
            let key = parse_public_key(&key)?;
            if !paired.contains(&key) {
                return Err("development controller is not paired in controllers".into());
            }
            for root in &mut grant.upload_roots {
                if !root.is_absolute() {
                    return Err("upload_roots must be absolute directories".into());
                }
                *root = root.canonicalize().map_err(|e| e.to_string())?;
                if !root.is_dir() {
                    return Err("upload_root is not a directory".into());
                }
            }
            grant.embedded.validate()?;
            for (name, workflow) in &grant.workflows {
                valid_name(name)?;
                valid_name(&workflow.resource)?;
                workflow.run.validate()?;
                if let Some(verify) = &workflow.verify {
                    verify.validate()?;
                }
                if workflow.mutating && workflow.verify.is_none() {
                    return Err(format!(
                        "mutating workflow {name} requires a separate verify command"
                    ));
                }
            }
            if grants.insert(key, Arc::new(grant)).is_some() {
                return Err("duplicate development controller".into());
            }
        }
        let parent = directory.canonicalize()
            .map_err(|e| e.to_string())?;
        Ok(Arc::new(Self {
            grants,
            directory: parent.join("agent-tasks"),
            running: Mutex::new(BTreeSet::new()),
            embedded: Arc::new(crate::embedded::Embedded::new(&parent.join("agent-tasks"), activity.clone())),
            activity,
        }))
    }

    pub(super) fn roots(&self, peer: &[u8; 32]) -> Vec<PathBuf> {
        self.grants
            .get(peer)
            .map(|g| g.upload_roots.clone())
            .unwrap_or_default()
    }

    pub(super) fn respond(self: &Arc<Self>, peer: [u8; 32], request: &Request) -> Response {
        if self.grants.contains_key(&peer)
            && !matches!(request.op.as_str(), "workflows" | "submit" | "status")
            && !crate::embedded::accepts_operation(&request.op)
            && !crate::managed_hosts::accepts_operation(&request.op) {
            return Response::error(code::UNSUPPORTED_OP, "development operation is not supported by this version");
        }
        let result = (|| {
            let grant = self
                .grants
                .get(&peer)
                .ok_or("development is not granted to this controller")?;
            match request.op.as_str() {
                "workflows" => Ok(
                    json!({"workflows": grant.workflows.iter().map(|(name, w)| json!({
                    "name":name,"mutating":w.mutating,"verification":w.verify.is_some(),
                    "resource":w.resource,"timeout_ms":w.run.timeout_ms + w.verify.as_ref().map_or(0, |v| v.timeout_ms)
                })).collect::<Vec<_>>(),"upload_roots":grant.upload_roots}),
                ),
                "submit" => self.submit(
                    peer,
                    grant.clone(),
                    serde_json::from_value(request.args.clone()).map_err(|e| e.to_string())?,
                ),
                "status" => {
                    let args: Status =
                        serde_json::from_value(request.args.clone()).map_err(|e| e.to_string())?;
                    valid_name(&args.request_id)?;
                    let key = task_key(&peer, &args.request_id);
                    let mut record = read_record(&self.directory.join(format!("{key}.json")))?;
                    if record["state"] == "running"
                        || record["state"] == "accepted"
                        || record["state"] == "verifying"
                    {
                        let running = self.running.lock().map_err(|_| "task lock poisoned")?;
                        if !running.contains(&key) {
                            record["state"] = json!("completion_unknown");
                            record["error"] = json!("executor restarted; inspect the device or result before issuing a new task");
                        }
                    }
                    Ok(record)
                }
                op if crate::managed_hosts::accepts_operation(op) => crate::managed_hosts::remote_respond(
                    grant.managed_host.as_ref(), op, &request.args, &self.directory,
                ),
                op => self.embedded.respond(peer, &grant.embedded, op, &request.args),
            }
        })();
        match result {
            Ok(data) => Response::success(data),
            Err(error) => Response::error(code::FORBIDDEN, error),
        }
    }

    fn submit(
        self: &Arc<Self>,
        peer: [u8; 32],
        grant: Arc<Grant>,
        task: Submit,
    ) -> Result<Value, String> {
        valid_name(&task.request_id)?;
        let workflow = grant
            .workflows
            .get(&task.workflow)
            .ok_or("workflow is not granted")?;
        if serde_json::to_vec(&task.inputs)
            .map_err(|e| e.to_string())?
            .len()
            > MAX_INPUT_BYTES
        {
            return Err("task inputs exceed 16 KiB".into());
        }
        if workflow.mutating && task.expected.is_empty() {
            return Err("mutating workflows require expected readback values".into());
        }
        if serde_json::to_vec(&task.expected)
            .map_err(|e| e.to_string())?
            .len()
            > MAX_INPUT_BYTES
        {
            return Err("expected readback values exceed 16 KiB".into());
        }
        if task.expected.len() > 64
            || task
                .expected
                .keys()
                .any(|pointer| !pointer.starts_with('/') || pointer.len() > 256)
        {
            return Err("expected must contain at most 64 JSON pointers".into());
        }
        let fingerprint = hex::encode(Sha256::digest(
            serde_json::to_vec(&json!({
                "workflow":task.workflow,"inputs":task.inputs,"expected":task.expected
            }))
            .map_err(|e| e.to_string())?,
        ));
        let key = task_key(&peer, &task.request_id);
        safe_directory(&self.directory)?;
        let path = self.directory.join(format!("{key}.json"));
        let mut running = self.running.lock().map_err(|_| "task lock poisoned")?;
        if path.exists() {
            let mut record = read_record(&path)?;
            if record["fingerprint"] != fingerprint {
                return Err("request_id was already used for a different task".into());
            }
            if !running.contains(&key)
                && matches!(
                    record["state"].as_str(),
                    Some("running" | "accepted" | "verifying")
                )
            {
                record["state"] = json!("completion_unknown");
                record["error"] = json!("executor restarted; this task will not be executed again");
            }
            return Ok(record);
        }
        if running.len() >= MAX_RUNNING {
            return Err("executor already has four tasks in flight".into());
        }
        if fs::read_dir(&self.directory)
            .map_err(|e| e.to_string())?
            .count()
            >= MAX_TASKS * 2
        {
            return Err(
                "task history is full; archive completed tasks locally before submitting more"
                    .into(),
            );
        }
        // One resource lock spans all controllers, so two paired desktops cannot flash the same board.
        let resource = hex::encode(Sha256::digest(workflow.resource.as_bytes()));
        let lease = lock::acquire(&self.directory.join(format!("resource-{resource}.lock")))?;
        let operation = crate::enter_operation(&self.activity)?;
        let record = json!({"request_id":task.request_id,"workflow":task.workflow,
            "fingerprint":fingerprint,"state":"accepted","verified":false});
        write_record(&path, &record, true)?;
        running.insert(key.clone());
        let state = self.clone();
        let result = record.clone();
        let worker_key = key.clone();
        let spawn = std::thread::Builder::new()
            .name("neardesk-development-task".into())
            .spawn(move || {
                let _lease = lease;
                let _operation = operation;
                let mut record = record;
                let outcome = state.execute(&path, &grant, task, &mut record);
                if let Err(error) = outcome {
                    record["state"] = json!("completion_unknown");
                    record["error"] = json!(error);
                }
                if let Err(error) = write_record(&path, &record, false) {
                    eprintln!("NearDesk task result could not be persisted: {error}");
                }
                if let Ok(mut running) = state.running.lock() {
                    running.remove(&worker_key);
                }
            });
        if let Err(error) = spawn {
            running.remove(&key);
            let mut failed = result;
            failed["state"] = json!("failed");
            failed["error"] = json!(format!("worker did not start: {error}"));
            write_record(&self.directory.join(format!("{key}.json")), &failed, false)?;
            return Ok(failed);
        }
        Ok(result)
    }

    fn execute(
        &self,
        path: &Path,
        grant: &Grant,
        task: Submit,
        record: &mut Value,
    ) -> Result<(), String> {
        let workflow = grant
            .workflows
            .get(&task.workflow)
            .ok_or("workflow disappeared")?;
        let request = json!({"request_id":task.request_id,"inputs":task.inputs}).to_string();
        record["state"] = json!("running");
        write_record(path, record, false)?;
        record["result"] = workflow.run.execute(&request)?;
        if let Some(verify) = &workflow.verify {
            record["state"] = json!("verifying");
            write_record(path, record, false)?;
            let observed = verify.execute(&request)?;
            let mismatches: Vec<_> = task
                .expected
                .iter()
                .filter_map(|(pointer, expected)| {
                    let actual = observed.pointer(pointer);
                    (actual != Some(expected))
                        .then(|| json!({"pointer":pointer,"expected":expected,"actual":actual}))
                })
                .collect();
            record["readback"] = observed;
            record["verified"] = json!(!task.expected.is_empty() && mismatches.is_empty());
            if !mismatches.is_empty() {
                record["state"] = json!("verification_failed");
                record["mismatches"] = json!(mismatches);
                return Ok(());
            }
        }
        record["state"] = json!("completed");
        Ok(())
    }
}

impl Command {
    fn validate(&self) -> Result<(), String> {
        if !Path::new(&self.program).is_absolute() || !Path::new(&self.program).is_file() {
            return Err("workflow program must be an existing absolute file".into());
        }
        if self
            .args
            .iter()
            .filter(|arg| matches!(arg.as_str(), "{request}" | "{request_hex}"))
            .count()
            != 1
        {
            return Err(
                "workflow args need exactly one complete {request} or {request_hex} argument"
                    .into(),
            );
        }
        if !(100..=600_000).contains(&self.timeout_ms) {
            return Err("workflow timeout_ms must be 100..600000".into());
        }
        if let Some(cwd) = &self.cwd {
            if !cwd.is_absolute() || !cwd.is_dir() {
                return Err("workflow cwd must be an existing absolute directory".into());
            }
        }
        Ok(())
    }

    fn execute(&self, request: &str) -> Result<Value, String> {
        let backend = TermBackend::new(TermConfig {
            allow_programs: vec![self.program.clone()],
            cwd_roots: self.cwd.iter().cloned().collect(),
            default_timeout_ms: self.timeout_ms,
            max_output_bytes: 64 * 1024,
            ..TermConfig::default()
        })?;
        let encoded = hex::encode(request.as_bytes());
        let args: Vec<_> = self
            .args
            .iter()
            .map(|arg| match arg.as_str() {
                "{request}" => request,
                "{request_hex}" => encoded.as_str(),
                _ => arg.as_str(),
            })
            .collect();
        let result = backend
            .handle(
                "exec",
                &json!({"program":self.program,"args":args,
            "cwd":self.cwd,"timeout_ms":self.timeout_ms}),
            )
            .map_err(|e| e.to_string())?;
        if result["timed_out"] != false || result["exit_code"] != 0 {
            return Err(format!(
                "workflow completion is unconfirmed: exit={}, timed_out={}, stderr={}",
                result["exit_code"],
                result["timed_out"],
                result["stderr"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(2000)
                    .collect::<String>()
            ));
        }
        if result["stdout_truncated"] != false {
            return Err("workflow result exceeds 64 KiB".into());
        }
        let output: Value =
            serde_json::from_str(result["stdout"].as_str().ok_or("missing workflow output")?)
                .map_err(|e| format!("workflow must return one JSON object: {e}"))?;
        if !output.is_object() {
            return Err("workflow must return a JSON object".into());
        }
        Ok(output)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submit {
    request_id: String,
    workflow: String,
    #[serde(default)]
    inputs: Value,
    #[serde(default)]
    expected: BTreeMap<String, Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Status {
    request_id: String,
}

pub(crate) fn valid_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        Err("names must contain 1..128 ASCII letters, digits, '.', '_' or '-'".into())
    } else {
        Ok(())
    }
}
fn task_key(peer: &[u8; 32], id: &str) -> String {
    hex::encode(Sha256::digest(
        format!("{}:{id}", hex::encode(peer)).as_bytes(),
    ))
}
pub(crate) fn safe_directory(path: &Path) -> Result<(), String> {
    if let Err(error) = fs::create_dir(path) {
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error.to_string());
        }
    }
    let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err("task directory is redirected".into());
    }
    Ok(())
}
pub(crate) fn read_record(path: &Path) -> Result<Value, String> {
    let parent = path.parent().ok_or("missing task directory")?;
    let mut file = crate::files::open_granted(path, &[parent.to_owned()])?;
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(MAX_TASK_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_TASK_BYTES {
        return Err("task record exceeds size limit".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}
pub(crate) fn write_record(path: &Path, value: &Value, create: bool) -> Result<(), String> {
    let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_TASK_BYTES {
        return Err("task result exceeds size limit".into());
    }
    let temporary = path.with_extension("pending");
    let destination = if create { path } else { &temporary };
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(destination).map_err(|e| e.to_string())?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| e.to_string())?;
    drop(file);
    if !create {
        fs::rename(temporary, path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nearlink_fleet::{access::public_key_hex, Policy};
    use nearlink_sdk::Identity;
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "neardesk-task-unit-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&p).unwrap();
            Self(p.canonicalize().unwrap())
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn config(root: &Path, key: &[u8; 32]) -> HostConfig {
        HostConfig {
            local_id: "test".into(),
            identity_file: root.join("identity.pk8"),
            signaling_server: "127.0.0.1:1".parse().unwrap(),
            local_port: 0,
            controllers: BTreeMap::from([(public_key_hex(key), Policy::default())]),
        }
    }
    #[test]
    fn pairing_alone_never_grants_uploads_or_workflows() {
        let tmp = Scratch::new();
        let key = Identity::generate().public_key();
        let state = Development::new(&config(&tmp.0, &key), Settings::default()).unwrap();
        assert!(state.roots(&key).is_empty());
        let reply = state.respond(key, &Request::new("development", "workflows", json!({})));
        assert!(!reply.ok);
        assert!(!tmp.0.join("agent-tasks").exists());
    }
    #[test]
    fn inventory_reaches_its_grant_check_and_unknown_wire_operations_are_rejected() {
        let tmp = Scratch::new();
        let key = Identity::generate().public_key();
        let settings = Settings { controllers: BTreeMap::from([(public_key_hex(&key), Grant::default())]) };
        let state = Development::new(&config(&tmp.0, &key), settings).unwrap();
        let inventory = crate::embedded::operation("fleet_devices").unwrap();
        let denied = state.respond(key, &Request::new("development", inventory, json!({})));
        assert_eq!(denied.error.unwrap().code, code::FORBIDDEN);
        let unknown = state.respond(key, &Request::new("development", "fleet_inventory", json!({})));
        assert_eq!(unknown.error.unwrap().code, code::UNSUPPORTED_OP);
    }
    #[test]
    fn development_cannot_grant_an_unpaired_key() {
        let tmp = Scratch::new();
        let key = Identity::generate().public_key();
        let other = Identity::generate().public_key();
        let settings = Settings {
            controllers: BTreeMap::from([(public_key_hex(&other), Grant::default())]),
        };
        assert!(Development::new(&config(&tmp.0, &key), settings).is_err());
    }
    #[test]
    fn interrupted_task_history_is_unknown_and_private_to_its_controller() {
        let tmp = Scratch::new();
        let key = Identity::generate().public_key();
        let settings = Settings {
            controllers: BTreeMap::from([(public_key_hex(&key), Grant::default())]),
        };
        let state = Development::new(&config(&tmp.0, &key), settings).unwrap();
        safe_directory(&state.directory).unwrap();
        let path = state
            .directory
            .join(format!("{}.json", task_key(&key, "once")));
        write_record(
            &path,
            &json!({"request_id":"once","state":"running","verified":false}),
            true,
        )
        .unwrap();
        let result = state.respond(
            key,
            &Request::new("development", "status", json!({"request_id":"once"})),
        );
        assert!(result.ok);
        assert_eq!(result.data.unwrap()["state"], "completion_unknown");
        assert_eq!(
            read_record(&path).unwrap()["state"],
            "running",
            "reading history must not rewrite it"
        );
        assert!(
            !state
                .respond(
                    Identity::generate().public_key(),
                    &Request::new("development", "status", json!({"request_id":"once"}))
                )
                .ok
        );
    }
    #[test]
    #[cfg(unix)]
    fn a_retry_after_restart_is_not_reexecuted() {
        let tmp = Scratch::new();
        let key = Identity::generate().public_key();
        let workflow = Workflow {
            resource: "board".into(),
            mutating: false,
            verify: None,
            run: Command {
                program: "/bin/echo".into(),
                args: vec!["{request}".into()],
                cwd: None,
                timeout_ms: 1000,
            },
        };
        let grant = Grant {
            embedded: crate::embedded::Grant::default(),
            upload_roots: vec![],
            workflows: BTreeMap::from([("query".into(), workflow)]),
            managed_host: None,
        };
        let state = Development::new(
            &config(&tmp.0, &key),
            Settings {
                controllers: BTreeMap::from([(public_key_hex(&key), grant)]),
            },
        )
        .unwrap();
        let inputs = json!({"device":"fixture"});
        let expected = BTreeMap::<String, Value>::new();
        let fingerprint = hex::encode(Sha256::digest(
            serde_json::to_vec(&json!({"workflow":"query","inputs":inputs,"expected":expected}))
                .unwrap(),
        ));
        safe_directory(&state.directory).unwrap();
        let path = state
            .directory
            .join(format!("{}.json", task_key(&key, "once")));
        write_record(&path,&json!({"request_id":"once","workflow":"query","fingerprint":fingerprint,"state":"verifying","verified":false}),true).unwrap();
        let result = state.respond(
            key,
            &Request::new(
                "development",
                "submit",
                json!({"request_id":"once","workflow":"query","inputs":inputs}),
            ),
        );
        assert!(result.ok);
        assert_eq!(result.data.unwrap()["state"], "completion_unknown");
        assert!(state.running.lock().unwrap().is_empty());
        assert_eq!(read_record(&path).unwrap()["state"], "verifying");
    }

    #[test]
    #[cfg(unix)]
    fn update_admission_spans_execution_and_readback_and_can_refuse_new_work() {
        use std::{
            sync::atomic::{AtomicBool, AtomicUsize, Ordering},
            time::{Duration, Instant},
        };
        struct Operation(Arc<AtomicUsize>);
        impl Drop for Operation {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let wait = |ready: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !ready() {
                assert!(Instant::now() < deadline, "task phase did not arrive");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let tmp = Scratch::new();
        let script = tmp.0.join("adapter.sh");
        fs::write(
            &script,
            r#"set -eu
: > "$1.started"
while [ ! -f "$1.continue" ]; do sleep 0.01; done
printf '{"ok":true}'
"#,
        )
        .unwrap();
        let command = |phase: &str| Command {
            program: "/bin/sh".into(),
            args: vec![
                script.to_str().unwrap().into(),
                phase.into(),
                "{request}".into(),
            ],
            cwd: Some(tmp.0.clone()),
            timeout_ms: 10_000,
        };
        let key = Identity::generate().public_key();
        let grant = Grant {
            embedded: crate::embedded::Grant::default(),
            upload_roots: vec![],
            workflows: BTreeMap::from([(
                "parameters".into(),
                Workflow {
                    resource: "board".into(),
                    mutating: true,
                    run: command("write"),
                    verify: Some(command("readback")),
                },
            )]),
            managed_host: None,
        };
        let allowed = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicUsize::new(0));
        let activity: crate::OperationGuardFactory = {
            let allowed = allowed.clone();
            let active = active.clone();
            Arc::new(move || {
                if !allowed.load(Ordering::SeqCst) {
                    return Err("host update in progress".into());
                }
                active.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(Operation(active.clone())) as Box<dyn Send>)
            })
        };
        let state = Development::with_activity(
            &config(&tmp.0, &key),
            Settings {
                controllers: BTreeMap::from([(public_key_hex(&key), grant)]),
            },
            Some(activity),
        )
        .unwrap();
        let submit = Request::new(
            "development",
            "submit",
            json!({
                "request_id":"change-once", "workflow":"parameters", "expected":{"/ok":true}
            }),
        );
        assert!(!state.respond(key, &submit).ok);
        assert!(!state
            .directory
            .join(format!("{}.json", task_key(&key, "change-once")))
            .exists());
        assert!(!tmp.0.join("write.started").exists());
        assert_eq!(active.load(Ordering::SeqCst), 0);

        allowed.store(true, Ordering::SeqCst);
        assert!(state.respond(key, &submit).ok);
        wait(&|| tmp.0.join("write.started").exists());
        assert_eq!(active.load(Ordering::SeqCst), 1);
        allowed.store(false, Ordering::SeqCst);
        assert!(
            state.respond(key, &submit).ok,
            "a duplicate request reads its existing task during an update"
        );
        assert_eq!(active.load(Ordering::SeqCst), 1);
        fs::write(tmp.0.join("write.continue"), b"").unwrap();
        wait(&|| tmp.0.join("readback.started").exists());
        assert_eq!(
            active.load(Ordering::SeqCst),
            1,
            "readback must retain the operation lease"
        );
        fs::write(tmp.0.join("readback.continue"), b"").unwrap();
        wait(&|| active.load(Ordering::SeqCst) == 0);
        let result = state.respond(
            key,
            &Request::new("development", "status", json!({"request_id":"change-once"})),
        );
        let record = result.data.unwrap();
        assert_eq!(record["state"], "completed");
        assert_eq!(record["verified"], true);
    }
}
