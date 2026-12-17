use super::*;
use std::{path::PathBuf, time::{SystemTime, UNIX_EPOCH}};

struct Fixture { state: PathBuf, challenge: HostHealthChallenge, stamp: u64 }
impl Fixture {
    fn new() -> Self {
        let stamp = super::super::now().unwrap();
        let state = std::env::temp_dir().join(format!("nd-startup-health-{}-{}", std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&state).unwrap();
        Self { state, challenge: HostHealthChallenge { nonce: "abc".into(), release_digest:"def".into(), expires_unix:stamp+60 }, stamp }
    }
    fn write(&self, pid: u32, stamp: u64) {
        let receipt = HostHealthReceipt { nonce:self.challenge.nonce.clone(), release_digest:self.challenge.release_digest.clone(),
            pid, ready_unix:stamp, host_version:"1.5.129".into() };
        neardesk_update::atomic_write(&self.state.join(format!("health-{pid}.json")), &serde_json::to_vec(&receipt).unwrap()).unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.state); }
}

#[test]
fn intermittent_access_denial_still_requires_a_live_loaded_image_and_two_advancing_heartbeats() {
    let f = Fixture::new();
    let pid = std::process::id();
    f.write(pid + 1, f.stamp);
    f.write(pid, f.stamp - 1);
    let executable = std::env::current_exe().unwrap();
    let library = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("kernel32.dll");
    assert!(windows::health_process(pid, &executable, &executable.with_extension("unrelated")).unwrap().is_none());
    let mut service_calls = 0;
    let mut checks = 0;
    let mut denied_peer = false;
    let window = Window { timeout: Duration::from_secs(3), sustain: Duration::from_millis(50), poll: Duration::from_millis(5) };
    wait_for_receipts(&f.state, &f.challenge, "1.5.129", window, || {
        service_calls += 1;
        if service_calls == 1 { return Err(std::io::Error::from_raw_os_error(5).into()); }
        Ok(true)
    }, |candidate| {
        if candidate != pid {
            denied_peer = true;
            return Err("OpenProcess access denied".into());
        }
        checks += 1;
        if checks == 1 { return Err("CreateToolhelp32Snapshot: access denied".into()); }
        if checks >= 2 { f.write(pid, f.stamp + checks); }
        windows::health_process(pid, &executable, &library)
    }).unwrap();
    assert!(denied_peer && checks >= 3);
}

#[test]
fn permanent_inspection_failure_preserves_pid_and_api_at_the_deadline() {
    let f = Fixture::new();
    let pid = std::process::id();
    f.write(pid, f.stamp);
    let window = Window { timeout: Duration::from_millis(80), sustain: Duration::from_millis(10), poll: Duration::from_millis(4) };
    let mut attempts = 0;
    let error = wait_for_receipts(&f.state, &f.challenge, "1.5.129", window, || Ok(true), |_| {
        attempts += 1;
        Err("Module32FirstW: access denied".into())
    }).unwrap_err().to_string();
    assert!(attempts > 1 && error.contains(&format!("PID {pid}")) && error.contains("Module32FirstW"), "{error}");
}

#[test]
fn frozen_or_mismatched_receipts_cannot_confirm_a_process() {
    let f = Fixture::new();
    let pid = std::process::id();
    f.write(pid, f.stamp - 20);
    let mut checks = 0;
    let window = Window { timeout: Duration::from_millis(40), sustain: Duration::ZERO, poll: Duration::from_millis(5) };
    assert!(wait_for_receipts(&f.state, &f.challenge, "1.5.129", window, || Ok(true), |_| {
        checks += 1;
        Ok(Some(1))
    }).is_err());
    assert!(checks > 0);
    f.write(pid, f.stamp);
    assert!(candidate(&f.state, pid, &f.challenge, "wrong-version").unwrap().is_none());
    let other = HostHealthChallenge { nonce:"other".into(), release_digest:f.challenge.release_digest.clone(), expires_unix:f.challenge.expires_unix };
    assert!(candidate(&f.state, pid, &other, "1.5.129").unwrap().is_none());
}

#[test]
fn legacy_heartbeat_survives_a_one_hour_clock_step_back() {
    let f = Fixture::new();
    let pid = std::process::id();
    f.write(pid, f.stamp);
    let mut observations = 0;
    let window = Window { timeout: Duration::from_secs(3), sustain: Duration::ZERO, poll: Duration::from_millis(2) };
    wait_for_receipts(&f.state, &f.challenge, "1.5.129", window, || Ok(true), |_| {
        observations += 1;
        if observations == 1 { f.write(pid, f.stamp - 3600); }
        Ok(Some(1))
    }).unwrap();
    assert_eq!(observations, 2);
}
