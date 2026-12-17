use super::{read, windows, HostHealthChallenge, ManagedHost};
use neardesk_update::{checked_path, HostHealthReceipt, Result};
use std::{collections::HashMap, fs, path::Path, thread::sleep, time::{Duration, Instant}};

pub(super) fn wait(
    root: &Path,
    state: &Path,
    config: &ManagedHost,
    service: &windows::Service,
    challenge: &HostHealthChallenge,
    expected_version: &str,
) -> Result<()> {
    let executable = root.join(&config.executable);
    let library = root.join(&config.library);
    let window = Window { timeout: Duration::from_secs(90), sustain: Duration::from_secs(5), poll: Duration::from_millis(250) };
    wait_for_receipts(state, challenge, expected_version, window, || service.running(),
        |pid| windows::health_process(pid, &executable, &library))
}

struct Window { timeout: Duration, sustain: Duration, poll: Duration }

fn receipt_pid(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("health-")?.strip_suffix(".json")?;
    let pid = digits.parse::<u32>().ok()?;
    (pid != 0 && digits == pid.to_string()).then_some(pid)
}

fn candidate(state: &Path, pid: u32, challenge: &HostHealthChallenge, version: &str) -> Result<Option<u64>> {
    let path = checked_path(state, &format!("health-{pid}.json"))?;
    let receipt: HostHealthReceipt = serde_json::from_slice(&read(&path, 4096)?)?;
    Ok((receipt.pid == pid && receipt.nonce == challenge.nonce && receipt.release_digest == challenge.release_digest
        && receipt.host_version == version)
        .then_some(receipt.ready_unix))
}

/// Read receipts first, so an inaccessible process with the same executable name cannot hide the
/// healthy server. A failed observation never counts towards confirmation or aborts other PIDs.
fn wait_for_receipts(
    state: &Path, challenge: &HostHealthChallenge, version: &str, window: Window,
    mut service_running: impl FnMut() -> Result<bool>,
    mut verify_process: impl FnMut(u32) -> Result<Option<u64>>,
) -> Result<()> {
    let deadline = Instant::now() + window.timeout;
    let mut seen = HashMap::new();
    let mut last_error = None;
    let mut status = "no matching live startup receipt".to_string();
    while Instant::now() < deadline {
        let sample = (|| -> Result<bool> {
            if !service_running().map_err(|e| format!("QueryServiceStatus: {e}"))? {
                seen.clear();
                status = "service is not running".into();
                return Ok(false);
            }
            let entries = fs::read_dir(state).map_err(|e| format!("enumerate health receipts: {e}"))?;
            for entry in entries {
                let entry = match entry {
                    Ok(value) => value,
                    Err(e) => { last_error.get_or_insert_with(|| format!("enumerate health receipt: {e}")); continue; }
                };
                let Some(pid) = entry.file_name().to_str().and_then(receipt_pid) else { continue; };
                let ready = match candidate(state, pid, challenge, version) {
                    Ok(Some(ready)) => ready,
                    Ok(None) => continue,
                    Err(e) => { last_error.get_or_insert_with(|| format!("read health receipt for PID {pid}: {e}")); continue; }
                };
                let identity = match verify_process(pid) {
                    Ok(Some(identity)) => identity,
                    Ok(None) => { status = format!("PID {pid} exited or does not match the installed executable and library"); continue; }
                    Err(e) => { last_error = Some(format!("verify PID {pid}: {e}")); continue; }
                };
                let (previous, since) = seen.entry((pid, identity)).or_insert_with(|| (ready, Instant::now()));
                // Legacy clients stamp receipts with wall time. A changed stamp from the
                // same live image and fresh nonce is a new heartbeat even after an NTP step.
                if ready != *previous {
                    *previous = ready;
                    if since.elapsed() >= window.sustain { return Ok(true); }
                }
                status = format!("PID {pid} has not supplied two sustained heartbeats");
            }
            Ok(false)
        })();
        match sample {
            Ok(true) if Instant::now() <= deadline => return Ok(()),
            Err(e) => last_error = Some(e.to_string()),
            _ => {}
        }
        sleep(window.poll.min(deadline.saturating_duration_since(Instant::now())));
    }
    let reason = last_error.map(|e| format!("{e}; last observation: {status}")).unwrap_or(status);
    Err(format!("host startup health deadline elapsed: {reason}").into())
}

#[cfg(test)]
#[path = "startup_health_tests.rs"]
mod tests;
