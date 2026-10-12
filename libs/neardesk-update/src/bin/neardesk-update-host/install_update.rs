use super::{bootstrap, installation, now};
use neardesk_update::{atomic_write, checked_path, ActivityGate, HostInstallation, HostPhase, HostRequest, Lease, ManagedHost, Result, Store};
use std::{fs, os::windows::process::CommandExt, path::Path, process::Command, thread::sleep, time::{Duration, Instant}};

fn check_version(current: &str, current_sequence: u64, current_digest: &str,
    next: &str, next_sequence: u64, next_digest: &str) -> Result<bool> {
    if current_digest == next_digest { return Ok(false); }
    if next_sequence <= current_sequence || semver::Version::parse(next)? <= semver::Version::parse(current)? {
        return Err("installer cannot replace NearDesk with an older or conflicting release".into());
    }
    Ok(true)
}

pub(super) fn install(root: &Path, source: &Path) -> Result<()> {
    if std::env::current_exe()?.starts_with(root) {
        return Err("run the upgrade from the external installer bundle".into());
    }
    let (release, _) = bootstrap::verify(source, &source.join("update-manifest.json"), "NearDesk", true)?;
    let host = HostInstallation::open(root, "windows-x86_64")?;
    let state = host.activity_directory();
    let config = ManagedHost::read(state)?;
    if config.service != "NearDesk" || !matches!(host.phase()?, Some(HostPhase::Committed | HostPhase::RolledBack)) {
        return Err("finish recovery of the existing NearDesk installation before upgrading".into());
    }
    let owner = Lease::acquire(&checked_path(state, "request.lock")?)
        .map_err(|e| format!("acquire installer request lease: {e}"))?;
    if checked_path(state, "request.json")?.exists() { return Err("another installation update is pending".into()); }
    let installed = host.installed_release()?.ok_or("no verified installation baseline")?;
    let replace = check_version(&installed.manifest().components[0].version, installed.manifest().sequence, installed.digest(),
        &release.manifest().components[0].version, release.manifest().sequence, release.digest())?;
    // Check the canonical installation and retire the legacy product before admission.
    installation::reconcile(root).map_err(|e| format!("reconcile existing installation: {e}"))?;
    if !replace { return Ok(()); }
    release.compatible_with(&host.installed_version()?, 1)?;
    let guard = ActivityGate::open(state)?.quiesce()?;
    let store = Store::open(&checked_path(state, "downloads")?)?;
    store.stage(&release, |entry| Ok(Box::new(fs::File::open(checked_path(source, &entry.path)?)?)))?;
    store.verify_staged(&release)?;
    atomic_write(&checked_path(state, "request.json")?,
        &serde_json::to_vec(&HostRequest::Apply { digest: release.digest().to_owned() })?)?;
    drop(store);
    drop(guard);
    drop(owner);
    // Health checks inspect the SYSTEM service's loaded library. An elevated user
    // cannot do that reliably; reuse the protected SYSTEM recovery task.
    start_recovery_task()?;
    let _owner = wait_for_completion(state, Duration::from_secs(120))?;
    if !host.installed_release()?.is_some_and(|current| current.digest() == release.digest()) {
        return Err("installation did not confirm the requested release; see .neardesk-update/result.json".into());
    }
    installation::reconcile(root)?;
    println!("{}", serde_json::json!({"state":"installed", "version":release.manifest().version, "completed_unix":now()?}));
    Ok(())
}

fn wait_for_completion(state: &Path, timeout: Duration) -> Result<Lease> {
    let request = checked_path(state, "request.json")?;
    let lease = checked_path(state, "request.lock")?;
    let deadline = Instant::now() + timeout;
    loop {
        if !request.try_exists()? {
            match Lease::acquire(&lease) {
                Ok(owner) => {
                    if !request.try_exists()? { return Ok(owner); }
                }
                Err(error) if error.downcast_ref::<std::io::Error>()
                    .is_some_and(|error| matches!(error.raw_os_error(), Some(32 | 33))) => (),
                Err(error) => return Err(error),
            }
        }
        if Instant::now() >= deadline {
            return Err("installation is still pending; the recovery task will continue when idle".into());
        }
        sleep(Duration::from_millis(200));
    }
}

fn start_recovery_task() -> Result<()> {
    let mut system = vec![0u16; 32768];
    let length = unsafe {
        windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(
            system.as_mut_ptr(), system.len() as u32)
    } as usize;
    if length == 0 || length >= system.len() {
        return Err(std::io::Error::last_os_error().into());
    }
    let executable = std::path::PathBuf::from(String::from_utf16(&system[..length])?)
        .join("schtasks.exe");
    let output = Command::new(executable)
        .args(["/Run", "/TN", "NearDesk-update-recovery"])
        .creation_flags(0x08000000).output()?;
    if !output.status.success() {
        return Err(format!("could not start installation recovery task: {}",
            String::from_utf8_lossy(&output.stderr)).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn completion_waits_for_request_consumption_and_recovery_lease_release() {
        let state = std::env::temp_dir().join(format!("neardesk-installer-{}-{}",
            std::process::id(), std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&state).unwrap();
        let request = state.join("request.json");
        fs::write(&request, b"pending").unwrap();
        assert!(wait_for_completion(&state, Duration::ZERO).is_err());
        let owner = Lease::acquire(&state.join("request.lock")).unwrap();
        fs::remove_file(&request).unwrap();
        assert!(wait_for_completion(&state, Duration::ZERO).is_err());
        let recovery = std::thread::spawn(move || {
            sleep(Duration::from_millis(30));
            drop(owner);
        });
        let completed = wait_for_completion(&state, Duration::from_secs(2)).unwrap();
        recovery.join().unwrap();
        assert!(Lease::acquire(&state.join("request.lock")).is_err());
        drop(completed);
        fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn installer_preserves_newer_version_and_rejects_equivocation() {
        assert!(check_version("1.5.23",25,"a","1.5.24",26,"b").unwrap());
        assert!(!check_version("1.5.23",25,"a","1.5.23",25,"a").unwrap());
        assert!(check_version("1.5.23",25,"a","1.5.11",26,"b").is_err());
        assert!(check_version("1.5.23",25,"a","1.5.24",24,"b").is_err());
        assert!(check_version("1.5.23",25,"a","1.5.23",26,"b").is_err());
    }
}
