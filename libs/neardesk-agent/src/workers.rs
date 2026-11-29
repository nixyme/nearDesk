//! Adapters for installed AI CLIs. Configuration and credentials stay on the executing machine.
//! The remote request supplies task text only, never a launcher, model flag or sandbox option.
#[path = "../../../../nearLink/crates/nearlink-fleet/src/backends/process_tree.rs"]
mod process_tree;

use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_PROFILE: u64 = 64 * 1024;
const MAX_REQUEST: usize = 16 * 1024;
const MAX_REPLY: u64 = 24 * 1024;
const MAX_LOG: u64 = 4 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Provider {
    Codex,
    Dsh,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    provider: Provider,
    program: PathBuf,
    workspace: PathBuf,
    state_directory: PathBuf,
    /// Optional local Codex profile name. No arbitrary command-line overrides are accepted.
    profile: Option<String>,
    /// Electron's desktop-host CLI entry, supplied explicitly for a packaged DSH installation.
    dsh_cli: Option<PathBuf>,
    #[serde(default = "timeout")]
    timeout_ms: u64,
}
fn timeout() -> u64 {
    540_000
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    request_id: String,
    inputs: Inputs,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inputs {
    task: String,
}

fn bounded(path: &Path, cap: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|e| e.to_string())?
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > cap {
        return Err(format!("{} exceeds the size limit", path.display()));
    }
    Ok(bytes)
}

fn validate(profile: &Profile) -> Result<(), String> {
    if !profile.program.is_absolute() || !profile.program.is_file() {
        return Err("worker program must be an existing absolute executable path".into());
    }
    for directory in [&profile.workspace, &profile.state_directory] {
        if !directory.is_absolute() || !directory.is_dir() {
            return Err(
                "worker workspace and state_directory must be existing absolute directories".into(),
            );
        }
    }
    if !(100..=540_000).contains(&profile.timeout_ms) {
        return Err(
            "worker timeout_ms must be 100..540000; the enclosing workflow needs a larger deadline"
                .into(),
        );
    }
    if profile.profile.as_ref().is_some_and(|name| {
        name.is_empty()
            || name.len() > 128
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    }) {
        return Err("invalid local Codex profile name".into());
    }
    if let Some(cli) = &profile.dsh_cli {
        if !installed_dsh_cli(cli) {
            return Err("dsh_cli must be an absolute file or an entry in an existing .asar archive".into());
        }
    }
    match profile.provider {
        Provider::Codex if profile.dsh_cli.is_some() => Err("dsh_cli is not a Codex option".into()),
        Provider::Dsh if profile.profile.is_some() => Err("profile is not a DSH option".into()),
        _ => Ok(()),
    }
}

fn installed_dsh_cli(path: &Path) -> bool {
    if !path.is_absolute()
        || path.components().any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return false;
    }
    // Electron resolves archive entries itself; the OS can only stat the containing archive.
    // Missing members are reported by the worker process, before any task can run.
    path.is_file()
        || path.ancestors().skip(1).any(|parent| {
            parent.extension().is_some_and(|extension| extension == "asar") && parent.is_file()
        })
}

pub(super) fn check(path: &Path) -> Result<Value, String> {
    let profile: Profile =
        serde_json::from_slice(&bounded(path, MAX_PROFILE)?).map_err(|e| e.to_string())?;
    validate(&profile)?;
    Ok(
        json!({"valid":true,"worker":provider_name(&profile.provider),"workspace":profile.workspace,
        "state_directory":profile.state_directory,"network_started":false}),
    )
}

fn provider_name(provider: &Provider) -> &'static str {
    match provider {
        Provider::Codex => "codex",
        Provider::Dsh => "dsh",
    }
}

/// Invoked in its own CLI process, normally by a durable development workflow.
pub(super) fn run(path: &Path, encoded: &str) -> Result<Value, String> {
    if encoded.len() > MAX_REQUEST * 2 {
        return Err("worker request exceeds 16 KiB".into());
    }
    let bytes =
        hex::decode(encoded).map_err(|_| "worker request must be UTF-8 JSON encoded as hex")?;
    let request: Request = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if request.request_id.is_empty()
        || request.request_id.len() > 128
        || request.request_id.chars().any(char::is_control)
    {
        return Err("invalid worker request_id".into());
    }
    if request.inputs.task.trim().is_empty() {
        return Err("inputs.task is empty".into());
    }
    let profile: Profile =
        serde_json::from_slice(&bounded(path, MAX_PROFILE)?).map_err(|e| e.to_string())?;
    validate(&profile)?;
    let root = profile
        .state_directory
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let id = hex::encode(Sha256::digest(request.request_id.as_bytes()));
    let directory = root.join(format!("{id}-{}-{stamp}", std::process::id()));
    fs::create_dir(&directory).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
    }
    let task = directory.join("task.txt");
    private_file(&task)?
        .write_all(request.inputs.task.as_bytes())
        .map_err(|e| e.to_string())?;
    let reply = directory.join("reply.txt");
    let stdout = directory.join("stdout.log");
    let stderr = directory.join("stderr.log");
    let prompt=format!("Read the UTF-8 task file at {} and carry out that task in the configured workspace. Preserve the local sandbox, approval policy and project instructions. Return concrete results, evidence and any unfinished work.",task.display());
    let mut command = command(&profile, &prompt, &reply);
    command
        .current_dir(&profile.workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::from(private_file(&stdout)?))
        .stderr(Stdio::from(private_file(&stderr)?));
    let mut tree = process_tree::ProcessTree::prepare(&mut command).map_err(|e| e.to_string())?;
    let mut child = command
        .spawn()
        .map_err(|e| format!("worker failed to start: {e}"))?;
    if let Err(error) = tree.attach(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("worker process isolation failed: {error}"));
    }
    let deadline = Instant::now() + Duration::from_millis(profile.timeout_ms);
    let outcome = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {}
            Err(error) => break Err(error.to_string()),
        }
        if Instant::now() >= deadline {
            break Err("worker timed out; inspect its state before retrying".into());
        }
        if [&stdout, &stderr]
            .iter()
            .any(|p| fs::metadata(p).is_ok_and(|m| m.len() > MAX_LOG))
        {
            break Err("worker diagnostic output exceeded 4 MiB".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    tree.terminate().map_err(|e| e.to_string())?;
    let _ = child.wait();
    let status = outcome.map_err(|e| format!("{e}; evidence: {}", directory.display()))?;
    if !status.success() {
        return Err(format!(
            "{} worker exited with {status}; stderr: {}",
            provider_name(&profile.provider),
            stderr.display()
        ));
    }
    if matches!(profile.provider, Provider::Dsh) {
        let text = bounded(&stdout, MAX_REPLY)?;
        private_file(&reply)?
            .write_all(&text)
            .map_err(|e| e.to_string())?;
    }
    let bytes = bounded(&reply, MAX_REPLY)?;
    let text = String::from_utf8(bytes).map_err(|_| "worker reply is not UTF-8")?;
    if text.trim().is_empty() {
        return Err(format!(
            "worker returned no result; evidence: {}",
            directory.display()
        ));
    }
    Ok(
        json!({"worker":provider_name(&profile.provider),"request_id":request.request_id,
        "reply":text,"evidence_directory":directory,"verified":false}),
    )
}

fn command(profile: &Profile, prompt: &str, reply: &Path) -> Command {
    let mut command = Command::new(&profile.program);
    match profile.provider {
        Provider::Codex => {
            command.args([
                "--no-daemon",
                "--ask-for-approval",
                "on-request",
                "--sandbox",
                "workspace-write",
            ]);
            if let Some(name) = &profile.profile {
                command.args(["--profile", name]);
            }
            command
                .args([
                    "exec",
                    "--color",
                    "never",
                    "--skip-git-repo-check",
                    "--output-last-message",
                ])
                .arg(reply)
                .arg("--cd")
                .arg(&profile.workspace)
                .arg(prompt);
        }
        Provider::Dsh => {
            if let Some(cli) = &profile.dsh_cli {
                command
                    .env("ELECTRON_RUN_AS_NODE", "1")
                    .arg("--expose-internals")
                    .arg(cli);
            }
            command
                .args(["headless", "--permission-mode", "workspace-write", "--approval-policy", "ask"])
                .arg(prompt);
        }
    }
    command
}

fn private_file(path: &Path) -> Result<File, String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codex_launcher_preserves_admission_and_never_accepts_remote_flags() {
        let profile = Profile {
            provider: Provider::Codex,
            program: "/host/codex".into(),
            workspace: "/host/work".into(),
            state_directory: "/host/state".into(),
            profile: Some("worker".into()),
            dsh_cli: None,
            timeout_ms: 1000,
        };
        let command = command(
            &profile,
            "task with \"quotes\" and $()",
            Path::new("/host/result"),
        );
        let args: Vec<_> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args[2], "on-request");
        assert_eq!(args[4], "workspace-write");
        assert_eq!(args.last().unwrap(), "task with \"quotes\" and $()");
        assert!(!args
            .iter()
            .any(|a| a.contains("dangerously")));
        assert!(serde_json::from_value::<Inputs>(json!({"task":"x","program":"evil"})).is_err());
    }
    #[test]
    fn packaged_dsh_cli_uses_the_existing_archive_boundary() {
        let root = std::env::temp_dir().join(format!(
            "neardesk-dsh-layout-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let archive = root.join("app.asar");
        let cli = archive.join("dsh/node_modules/desktop-host/lib/cli.js");
        assert!(!installed_dsh_cli(&cli));
        fs::write(&archive, b"archive fixture").unwrap();
        assert!(!cli.is_file(), "archive members are not OS files");
        assert!(installed_dsh_cli(&cli));
        assert!(!installed_dsh_cli(&archive.join("../untrusted.js")));
        assert!(!installed_dsh_cli(Path::new("app.asar/cli.js")));
        let unpacked = root.join("cli.js");
        fs::write(&unpacked, b"CLI fixture").unwrap();
        assert!(installed_dsh_cli(&unpacked));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dsh_electron_environment_is_scoped_to_its_child() {
        let profile = Profile {
            provider: Provider::Dsh,
            program: "/host/DeepSeek Harness.exe".into(),
            workspace: "/host/work".into(),
            state_directory: "/host/state".into(),
            profile: None,
            dsh_cli: Some("/host/cli.js".into()),
            timeout_ms: 1000,
        };
        let before = std::env::var_os("ELECTRON_RUN_AS_NODE");
        let command = command(&profile, "hello", Path::new("unused"));
        assert!(command
            .get_envs()
            .any(|(k, v)| k == "ELECTRON_RUN_AS_NODE" && v == Some(std::ffi::OsStr::new("1"))));
        assert_eq!(std::env::var_os("ELECTRON_RUN_AS_NODE"), before);
        let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(&args[2..], &["headless", "--permission-mode", "workspace-write", "--approval-policy", "ask", "hello"]);
    }
    #[test]
    #[cfg(unix)]
    fn actual_child_results_and_failures_are_distinguished_without_echoing_the_request() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "neardesk-worker-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let script = root.join("worker.py");
        fs::write(
            &script,
            r#"#!/usr/bin/python3
import sys,os,pathlib
if pathlib.Path('fail').exists():
    print('expected failure',file=sys.stderr)
    raise SystemExit(7)
if '--output-last-message' in sys.argv:
    result=pathlib.Path(sys.argv[sys.argv.index('--output-last-message')+1])
    result.write_text('actual child produced result',encoding='utf-8')
else:
    assert os.environ.get('ELECTRON_RUN_AS_NODE')=='1'
    print('actual DSH child produced result')
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let cli = root.join("cli.js");
        fs::write(&cli, b"fixture").unwrap();
        let path = root.join("worker.json");
        for provider in ["codex", "dsh"] {
            let profile = json!({"provider":provider,"program":script,"workspace":root,"state_directory":root,
                "timeout_ms":2000,"dsh_cli":if provider=="dsh"{Some(&cli)}else{None}});
            fs::write(&path, serde_json::to_vec(&profile).unwrap()).unwrap();
            assert_eq!(check(&path).unwrap()["network_started"], false);
            let input = json!({"request_id":"test-1","inputs":{"task":"a \"quoted\" task\nwith another line"}});
            let encoded = hex::encode(serde_json::to_vec(&input).unwrap());
            let result = run(&path, &encoded).unwrap();
            assert_eq!(result["worker"], provider);
            assert!(result["reply"].as_str().unwrap().contains("actual"));
            assert_eq!(result["verified"], false);
            fs::write(root.join("fail"), b"fail").unwrap();
            assert!(run(&path, &encoded).unwrap_err().contains("exited with"));
            fs::remove_file(root.join("fail")).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }
}
