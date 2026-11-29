//! Optional local execution of the same project/device operations exposed to paired peers.
use crate::{embedded, files::Landing};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalSettings {
    state_directory: PathBuf,
    #[serde(default)]
    embedded: embedded::Grant,
}
impl LocalSettings {
    pub fn resolve(&mut self, parent: &Path) {
        if self.state_directory.is_relative() {
            self.state_directory = parent.join(&self.state_directory);
        }
    }
    pub fn build(mut self, owner: [u8; 32]) -> Result<Local, String> {
        self.embedded.validate()?;
        let root = self
            .state_directory
            .canonicalize()
            .map_err(|e| format!("local.state_directory: {e}"))?;
        if !root.is_dir() {
            return Err("local.state_directory must be an existing directory".into());
        }
        Ok(Local {
            identity: format!("local:{}", hex::encode(Sha256::digest(
                serde_json::to_vec(&json!({"owner":hex::encode(owner),"state_directory":root})).map_err(|e|e.to_string())?
            ))),
            executor: Arc::new(embedded::Embedded::new(
                &root.join("agent-local-tasks"),
                None,
            )),
            grant: self.embedded,
            owner,
        })
    }
}
pub(crate) struct Local {
    identity: String,
    executor: Arc<embedded::Embedded>,
    grant: embedded::Grant,
    owner: [u8; 32],
}
impl Local {
    pub fn identity(&self) -> &str { &self.identity }

    pub fn call(&self, operation: &str, arguments: &Value) -> Result<Value, String> {
        self.executor
            .respond(self.owner, &self.grant, operation, arguments)
    }
}

pub(crate) fn download_definition() -> Value {
    json!({"name":"fleet_session_download","description":"Retrieve the completed AIFPV log archive from the chosen host's durable device session into this controller's download_root. Checks terminal success, source size and SHA-256; resumes an interrupted transfer without rerunning hardware access. An existing destination is never overwritten. Source truncation is reported separately from transfer completion.",
        "inputSchema":{"type":"object","properties":{"peer":{"type":"string"},"request_id":{"type":"string"},"destination":{"type":"string"},"timeout_ms":{"type":"integer","minimum":100,"maximum":600000,"default":60000}},"required":["peer","request_id","destination"],"additionalProperties":false}})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Download {
    pub peer: String,
    pub request_id: String,
    pub destination: PathBuf,
    #[serde(default = "timeout")]
    pub timeout_ms: u64,
}
fn timeout() -> u64 {
    60_000
}

pub(crate) fn download(
    args: Download,
    root: &Path,
    identity: &str,
    mut poll: impl FnMut(u64, u64) -> Result<Value, String>,
) -> Result<Value, String> {
    if !(100..=600_000).contains(&args.timeout_ms) {
        return Err("timeout_ms must be 100..600000".into());
    }
    let started = Instant::now();
    let budget = || {
        args.timeout_ms
            .saturating_sub(started.elapsed().as_millis() as u64)
    };
    let initial = poll(0, budget())?;
    let (size, sha) = archive(&initial)?;
    let source = format!("session:{identity}:{}:{sha}", args.request_id);
    let mut landing = Landing::open(root, &args.destination, &source)?;
    if landing.offset > size {
        return Err("partial archive is longer than the source".into());
    }
    // Verify the retained prefix against immutable host bytes, never merely append to it.
    let mut expected_prefix = Sha256::new();
    let mut checked = 0;
    while checked < landing.offset {
        let response = poll(checked, budget())?;
        if archive(&response)? != (size, sha.clone()) {
            return Err("session archive changed".into());
        }
        let bytes = block(&response, checked, size)?;
        let count = bytes.len().min((landing.offset - checked) as usize);
        expected_prefix.update(&bytes[..count]);
        checked += count as u64;
    }
    if expected_prefix.finalize() != landing.hash.clone().finalize() {
        return Err("partial archive prefix mismatch; retained for inspection".into());
    }
    while landing.offset < size {
        if budget() < 100 {
            return Err(
                "session download timed out; repeat with the same destination to resume".into(),
            );
        }
        let response = poll(landing.offset, budget())?;
        if archive(&response)? != (size, sha.clone()) {
            return Err("session archive changed".into());
        }
        let bytes = block(&response, landing.offset, size)?;
        landing.file.write_all(&bytes).map_err(|e| e.to_string())?;
        landing.hash.update(&bytes);
        landing.offset += bytes.len() as u64;
    }
    landing.finish(&sha, size)?;
    Ok(
        json!({"peer":args.peer,"request_id":args.request_id,"path":landing.destination,"bytes":size,"sha256":sha,
        "transfer_verified":true,"source_truncated":initial["device_result"]["source_truncated"]}),
    )
}
fn archive(response: &Value) -> Result<(u64, String), String> {
    let result = &response["device_result"];
    if response["state"] != "completed"
        || response["kind"] != "device_read"
        || result["operation"] != "aifpv_logs"
        || result["transfer_complete"] != true
        || response["stdout_truncated"] != false
        || result["checksum_verified"] != true
    {
        return Err("session has no completed verified log archive; inspect its status".into());
    }
    let size = result["bytes"]
        .as_u64()
        .filter(|size| *size > 0 && *size <= 8 * 1024 * 1024)
        .ok_or("invalid archive size")?;
    let sha = result["sha256"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("invalid archive SHA-256")?;
    if response["stdout"]["available_bytes"] != size {
        return Err("host archive size does not match its receipt".into());
    }
    Ok((size, sha.to_ascii_lowercase()))
}
fn block(response: &Value, offset: u64, size: u64) -> Result<Vec<u8>, String> {
    let stream = &response["stdout"];
    let bytes = hex::decode(
        stream["data_hex"]
            .as_str()
            .ok_or("missing binary archive block")?,
    )
    .map_err(|_| "invalid binary archive block")?;
    if bytes.is_empty()
        || bytes.len() > 32768
        || stream["offset"] != offset
        || stream["next_offset"] != offset + bytes.len() as u64
        || offset + bytes.len() as u64 > size
    {
        return Err("invalid archive block offset or length".into());
    }
    Ok(bytes)
}

#[cfg(test)]
#[path = "host_tools_tests.rs"]
mod tests;
