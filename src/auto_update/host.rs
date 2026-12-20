use neardesk_update::{
    atomic_write, checked_path, ComponentKind, HostInstallation, HostPhase, HostRequest, Lease, ManagedHost,
    Result, Store, VerifiedRelease,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

pub struct InstalledHost {
    pub sequence: u64,
    pub digest: String,
    pub version: String,
    pub previous_version: Option<String>,
    pub can_rollback: bool,
}

pub(super) fn installation() -> Result<Option<(HostInstallation, ManagedHost, PathBuf)>> {
    let Some(state) = super::activity::managed_directory().map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    let root = state
        .parent()
        .ok_or("missing managed install root")?
        .to_owned();
    let config = ManagedHost::read(&state)?;
    let host = HostInstallation::open(&root, &super::platform())?;
    Ok(Some((host, config, root)))
}

pub fn installed() -> Result<Option<InstalledHost>> {
    let Some((host, _, _)) = installation()? else {
        return Ok(None);
    };
    let Some(release) = host.installed_release()? else {
        return Ok(None);
    };
    let can_rollback = host.can_rollback()?;
    Ok(Some(InstalledHost {
        sequence: release.manifest().sequence,
        digest: release.digest().to_owned(),
        version: release.manifest().components[0].version.clone(),
        previous_version: if can_rollback {
            host.previous_version()?
        } else {
            None
        },
        can_rollback,
    }))
}

/// Capture the managed release this process actually started from. The install directory
/// can be replaced while an older user process is still exiting; rereading it later must
/// never relabel that process as the new version.
pub(super) fn running_release() -> Result<Option<serde_json::Value>> {
    static RUNNING: std::sync::OnceLock<Option<serde_json::Value>> = std::sync::OnceLock::new();
    if let Some(release) = RUNNING.get() {
        return Ok(release.clone());
    }
    let release = match installation()? {
        Some((host, _, _)) => host.installed_release()?.and_then(|release| {
            let manifest = release.manifest();
            let component = manifest.components.first()?;
            (component.version == super::HOST_VERSION).then(|| serde_json::json!({
                "sequence": manifest.sequence,
                "version": manifest.version,
                "component_version": component.version,
                "digest": release.digest(),
            }))
        }),
        None => None,
    };
    // Startup may precede the helper's health commit. Retry an absent/mismatched
    // release on the next cadence, but never relabel a successfully captured one.
    if release.is_none() {
        return Ok(None);
    }
    Ok(RUNNING.get_or_init(|| release).clone())
}

pub(super) fn quarantined(release: &VerifiedRelease) -> Result<bool> {
    let Some((host, _, _)) = installation()? else { return Ok(false) };
    host.quarantines_candidate(release)
}

pub fn supports(release: &VerifiedRelease) -> Result<bool> {
    let components = &release.manifest().components;
    if components.len() != 1
        || components[0].id != "host"
        || components[0].kind != ComponentKind::Host
    {
        return Ok(false);
    }
    let Some((host, config, _)) = installation()? else {
        return Ok(false);
    };
    Ok(host.phase()?.is_some()
        && checked_path(host.activity_directory(), "host-helper.exe")?.is_file()
        && components[0]
            .files
            .iter()
            .any(|file| file.path == config.executable)
        && components[0]
            .files
            .iter()
            .any(|file| file.path == config.library))
}

pub fn requested() -> Result<bool> {
    Ok(installation()?
        .is_some_and(|(host, _, _)| host.activity_directory().join("request.json").exists()))
}

pub(super) fn action_result() -> Result<Option<serde_json::Value>> {
    let Some((host, _, _)) = installation()? else {
        return Ok(None);
    };
    read_record(&checked_path(host.activity_directory(), "result.json")?)
}

pub(super) fn pending_request() -> Result<Option<HostRequest>> {
    let Some((host, _, _)) = installation()? else { return Ok(None) };
    read_record(&checked_path(host.activity_directory(), "request.json")?)
}

pub(super) fn switching_files() -> Result<bool> {
    let Some((host, _, _)) = installation()? else { return Ok(false) };
    Ok(matches!(host.phase()?, Some(HostPhase::Prepared | HostPhase::Applying | HostPhase::AwaitingHealth)))
}

fn read_record<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    use std::io::Read;
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(8193).read_to_end(&mut bytes)?;
    if bytes.len() > 8192 {
        return Err("host update record exceeds size limit".into());
    }
    Ok(Some(serde_json::from_slice(&bytes)?))
}

pub fn action_error() -> Result<Option<String>> {
    Ok(action_result()?.and_then(|receipt| {
        receipt.get("error").and_then(|value| value.as_str()).map(str::to_owned)
    }))
}

pub fn failed_digest() -> Result<Option<String>> {
    Ok(action_result()?.and_then(|receipt| {
        if receipt["state"] != "cancelled" && receipt["error"].as_str().is_none() { return None }
        receipt.get("digest").and_then(|value| value.as_str()).map(str::to_owned)
    }))
}

// A receipt alone must never authorize a disconnect. Only the authenticated
// service holds the short-lived consent for this exact launch in memory.
struct Consent {
    digest: String,
    attempt: String,
    started: std::time::Instant,
}

static CONSENT: std::sync::Mutex<Option<Consent>> = std::sync::Mutex::new(None);

impl Consent {
    fn matches(&self, pending: Option<&HostRequest>, result: Option<&serde_json::Value>) -> bool {
        self.started.elapsed() < std::time::Duration::from_secs(10)
            && matches!(pending, Some(HostRequest::Apply { digest }) if *digest == self.digest)
            && result.is_some_and(|r| r["state"] == "queued" && r["digest"] == self.digest
                && r["attempt"] == self.attempt && r["manual"] == true)
    }
}

pub(super) fn disconnect_attempt() -> Option<String> {
    let mut consent = CONSENT.lock().unwrap();
    let current = consent.as_ref()?;
    if current.matches(pending_request().ok()?.as_ref(), action_result().ok()?.as_ref()) {
        return Some(current.attempt.clone());
    }
    *consent = None;
    None
}

pub(super) fn queue(request: HostRequest, mode: super::InstallMode) -> Result<()> {
    use super::InstallMode;
    if !crate::is_server() {
        return Err("only the managed service can request host replacement".into());
    }
    let (host, config, root) = installation()?.ok_or("host update support is not installed")?;
    let state = host.activity_directory();
    if !checked_path(state, "host-helper.exe")?.is_file() {
        return Err("independent host recovery program is missing".into());
    }
    let request_path = checked_path(state, "request.json")?;
    let Some(owner) = host.try_request_lease()? else {
        if mode != InstallMode::Confirmed && matches!(request, HostRequest::Apply { .. })
            && read_record::<HostRequest>(&request_path)?.as_ref() == Some(&request) {
            return Ok(());
        }
        return Err("installation worker is active; retry shortly".into());
    };
    #[cfg(windows)]
    if config.service == "NearDesk" { neardesk_update::check_recovery_task()?; }
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let pending = read_record::<HostRequest>(&request_path)?;
    if let Some(previous) = &pending {
        if !matches!((previous, &request), (HostRequest::Apply { .. }, HostRequest::Apply { .. })) {
            return Err("a different host update request is already pending".into());
        }
        if previous != &request {
            host.retarget_waiting_apply(&owner, Some(request.digest()), now)?
                .ok_or("the pending installation cannot switch to this download")?;
        }
    }
    // Pin the reviewed candidate again under both leases before admitting a
    // manual restart. Verify the files before asking any session to close.
    let downloads = Store::open(&checked_path(state, "downloads")?)?;
    if let HostRequest::Apply { digest } = &request {
        let staged = downloads.staged()?.filter(|item| item.digest == *digest)
            .ok_or("downloaded version changed; review the new update before applying")?;
        let release = neardesk_update::host_download::read_signed(&downloads, &staged, &neardesk_update::PUBLIC_KEY, now)?;
        let installed = host.installed_release()?.ok_or("host update has no installed baseline")?;
        if !neardesk_update::host_download::strictly_newer(&installed, &release)? || host.quarantines_candidate(&release)? {
            return Err("a newer signed publication is required".into());
        }
        release.compatible_with(&installed.manifest().components[0].version, 1)?;
        if mode == InstallMode::Confirmed {
            HostInstallation::validate_payload(&release)?;
            downloads.verify_staged(&release)?;
        }
    }
    if pending.is_none() {
        atomic_write(&checked_path(state, "result.json")?,
            &serde_json::to_vec(&serde_json::json!({"state":"queued","error":null,"digest":request.digest()}))?)?;
        atomic_write(&request_path, &serde_json::to_vec(&request)?)?;
    }
    drop(downloads);
    if mode == InstallMode::Automatic {
        return host.launch_request(owner, &request, || start_worker(&root, state, &config));
    }
    host.launch_manual_apply(owner, &request, |attempt| {
        start_worker(&root, state, &config)?;
        if mode == InstallMode::Confirmed {
            *CONSENT.lock().unwrap() = Some(Consent {
                digest: request.digest().into(), attempt: attempt.into(), started: std::time::Instant::now(),
            });
            if let Some(id) = disconnect_attempt() { super::activity::close_sessions(&id); }
        }
        Ok(())
    })
}

#[cfg(test)]
#[test]
fn consent_never_follows_a_retry_retarget_rollback_or_timeout() {
    let mut consent = Consent { digest: "chosen".into(), attempt: "once".into(), started: std::time::Instant::now() };
    let apply = HostRequest::Apply { digest: "chosen".into() };
    let mut result = serde_json::json!({"state":"queued","digest":"chosen","attempt":"once","manual":true});
    assert!(consent.matches(Some(&apply), Some(&result)));
    assert!(!consent.matches(None, Some(&result)));
    assert!(!consent.matches(Some(&HostRequest::Rollback { digest: "chosen".into() }), Some(&result)));
    assert!(!consent.matches(Some(&HostRequest::Apply { digest: "next".into() }), Some(&result)));
    for (field, invalid) in [("state", "waiting-idle"), ("attempt", "retry"), ("digest", "other")] {
        let old = result[field].take();
        result[field] = invalid.into();
        assert!(!consent.matches(Some(&apply), Some(&result)));
        result[field] = old;
    }
    consent.started -= std::time::Duration::from_secs(11);
    assert!(!consent.matches(Some(&apply), Some(&result)));
}

/// A download may complete while a session is holding the activity gate. Keep
/// its queued target current without relaunching the worker on every idle check.
pub(super) fn refresh_pending_target() -> Result<()> {
    if !crate::is_server() { return Ok(()); }
    if let Some((host, _, _)) = installation()? {
        if let Some(owner) = host.try_request_lease()? {
            host.retarget_waiting_apply(&owner, None, SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
        }
    }
    Ok(())
}

pub(super) fn resume_pending() -> Result<()> {
    if let Some((host, config, root)) = installation()? {
        if let Some(owner) = host.try_request_lease()? {
            let state = host.activity_directory();
            if let Some(request) = read_record(&checked_path(state, "request.json")?)? {
                host.launch_request(owner, &request, || start_worker(&root, state, &config))?;
            }
        }
    }
    Ok(())
}

pub(super) fn recover_abandoned() -> Result<bool> {
    match installation()? {
        Some((host, _, _)) => host.recover_abandoned_request(),
        None => Ok(false),
    }
}

pub(super) fn cancel_waiting(digest: &str) -> Result<()> {
    if !crate::is_server() { return Err("only the managed service can cancel installation".into()); }
    let (host, _, _) = installation()?.ok_or("host update support is not installed")?;
    host.cancel_waiting_request(digest)
}

fn start_worker(root: &Path, state: &Path, config: &ManagedHost) -> Result<()> {
    #[cfg(windows)]
    if config.service == "NearDesk" {
        // A session server can run as the interactive account. The installation's
        // registered task owns service restarts and cross-session process handles.
        return neardesk_update::start_recovery_task();
    }
    #[cfg(not(windows))]
    let _ = config;
    let output = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(checked_path(state, "helper.log")?)?;
    // Independently named installations use their own enrolled helper.
    Command::new(checked_path(state, "host-helper.exe")?)
        .arg("--run")
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::from(output.try_clone()?))
        .stderr(Stdio::from(output))
        .spawn()?;
    Ok(())
}

/// A committed signed host release owns its recovery helper too. Refresh only after
/// the previous updater relinquishes its request lease; never replace a running helper.
pub(super) fn refresh_recovery_helper() -> Result<()> {
    use std::{io::Read, sync::Mutex};
    static REFRESHED: Mutex<String> = Mutex::new(String::new());
    if !crate::is_server() || crate::get_app_name() != "NearDesk" {
        return Ok(());
    }
    let Some((host, _, root)) = installation()? else { return Ok(()) };
    let state = host.activity_directory();
    let owner = Lease::acquire(&checked_path(state, "request.lock")?)?;
    // The external installer may already have installed the next signed helper.
    // Keep it in place until the queued transaction commits or rolls back.
    if checked_path(state, "request.json")?.try_exists()?
        || !matches!(host.phase()?, Some(neardesk_update::HostPhase::Committed | neardesk_update::HostPhase::RolledBack))
    {
        return Ok(());
    }
    let release = host.installed_release()?.ok_or("no committed helper baseline")?;
    let entry = release.manifest().components[0].files.iter()
        .find(|entry| entry.path == "neardesk-update-host.exe")
        .ok_or("signed recovery helper is missing from the installed release")?;
    let destination = checked_path(state, "host-helper.exe")?;
    let mut refreshed = REFRESHED.lock().unwrap();
    if *refreshed == entry.sha256 && destination.is_file() {
        return Ok(());
    }
    if entry.size > 16 * 1024 * 1024 { return Err("recovery helper exceeds size limit".into()) }
    let mut bytes = Vec::new();
    fs::File::open(checked_path(&root, &entry.path)?)?.take(entry.size + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != entry.size || neardesk_update::sha256(&bytes) != entry.sha256 {
        return Err("installed recovery helper differs from its signed release".into());
    }
    let existing_matches = fs::metadata(&destination).is_ok_and(|m| m.len() == entry.size)
        && fs::read(&destination).is_ok_and(|b| neardesk_update::sha256(&b) == entry.sha256);
    if !existing_matches {
        atomic_write(&destination, &bytes)?;
    }
    *refreshed = entry.sha256.clone();
    drop(owner);
    Ok(())
}
