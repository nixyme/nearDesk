use hbb_common::log;
use neardesk_update::{atomic_write, checked_path, HostHealthChallenge, HostHealthReceipt, Result};
use std::{
    fs,
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

static READY: AtomicU8 = AtomicU8::new(0);
static REPORTER_STARTED: AtomicBool = AtomicBool::new(false);

pub fn ipc_ready(postfix: &str) {
    if postfix.is_empty() {
        READY.fetch_or(1, Ordering::Release);
        start_reporter();
    }
}

pub fn services_ready() {
    READY.fetch_or(2, Ordering::Release);
    start_reporter();
}

fn start_reporter() {
    if READY.load(Ordering::Acquire) != 3
        || !crate::is_server()
        || REPORTER_STARTED.swap(true, Ordering::AcqRel)
    {
        return;
    }
    if let Err(error) = std::thread::Builder::new()
        .name("update-startup-health".into())
        .spawn(|| {
            let started = Instant::now();
            let epoch = SystemTime::now();
            report_until_complete(
                || record((epoch + started.elapsed()).duration_since(UNIX_EPOCH)?.as_secs()),
                || std::thread::sleep(Duration::from_secs(5)),
            );
        })
    {
        log::warn!("cannot start update health reporter: {error}");
    }
}

// A file that Windows temporarily cannot replace can yield a heartbeat on the next sample.
fn report_until_complete(mut record: impl FnMut() -> Result<bool>, mut wait: impl FnMut()) {
    let mut warned = false;
    for _ in 0..20 {
        match record() {
            Ok(false) => break,
            Ok(true) => warned = false,
            Err(error) if !warned => {
                log::warn!("host update startup receipt: {error}");
                warned = true;
            }
            Err(_) => {}
        }
        wait();
    }
}

fn record(now: u64) -> Result<bool> {
    let Some(state) = super::activity::managed_directory().map_err(|error| error.to_string())?
    else {
        return Ok(false);
    };
    let request = checked_path(&state, "health-request.json")?;
    let metadata = match fs::metadata(&request) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() || metadata.len() > 4096 {
        return Err("invalid host health request".into());
    }
    let challenge: HostHealthChallenge = serde_json::from_slice(&fs::read(request)?)?;
    if challenge.expires_unix <= now {
        return Ok(false);
    }
    if challenge.nonce.len() != 64 || challenge.release_digest.len() != 64 {
        return Err("invalid host health challenge".into());
    }
    let receipt = HostHealthReceipt {
        nonce: challenge.nonce,
        release_digest: challenge.release_digest,
        pid: std::process::id(),
        ready_unix: now,
        host_version: super::HOST_VERSION.into(),
    };
    atomic_write(
        &checked_path(&state, &format!("health-{}.json", receipt.pid))?,
        &serde_json::to_vec(&receipt)?,
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_write_failure_does_not_end_the_health_challenge() {
        let mut samples = [Ok(true), Err("sharing violation".into()), Ok(true), Ok(false)].into_iter();
        let mut waits = 0;
        report_until_complete(|| samples.next().unwrap(), || waits += 1);
        assert_eq!(waits, 3);
        assert!(samples.next().is_none());
    }
}
