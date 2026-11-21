#[cfg(windows)]
mod bootstrap;
#[cfg(windows)]
mod fresh_install;
#[cfg(windows)]
mod lifecycle;
#[cfg(windows)]
mod installation;
#[cfg(windows)]
mod install_update;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
fn main() {
    if let Err(error) = run() {
        eprintln!("host update: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("the independent host updater currently supports Windows only");
    std::process::exit(1);
}

#[cfg(windows)]
use neardesk_update::{
    atomic_write, checked_path, sha256, ActivityGate, HostHealthChallenge, HostHealthReceipt,
    HostInstallation, HostPhase, HostRequest, Lease, ManagedHost, Result, Store, VerifiedRelease,
};
#[cfg(windows)]
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    thread::sleep,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(windows)]
fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

#[cfg(windows)]
fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err("update control record exceeds size limit".into());
    }
    Ok(bytes)
}

#[cfg(windows)]
fn challenge(state: &Path, digest: &str) -> Result<HostHealthChallenge> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut entropy = [0u8; 32];
    SystemRandom::new()
        .fill(&mut entropy)
        .map_err(|_| "cannot generate startup challenge")?;
    let challenge = HostHealthChallenge {
        nonce: sha256(&entropy),
        release_digest: digest.to_owned(),
        expires_unix: now()? + 60,
    };
    atomic_write(
        &checked_path(state, "health-request.json")?,
        &serde_json::to_vec(&challenge)?,
    )?;
    Ok(challenge)
}

#[cfg(windows)]
fn wait_healthy(
    root: &Path,
    state: &Path,
    config: &ManagedHost,
    service: &windows::Service,
    challenge: &HostHealthChallenge,
    expected_version: &str,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(45);
    let mut seen: Option<(u32, u64, Instant)> = None;
    while Instant::now() < deadline {
        if service.running()? {
            for process in windows::processes(&root.join(&config.executable))? {
                let path = checked_path(state, &format!("health-{}.json", process.pid))?;
                let bytes = match read(&path, 4096) {
                    Ok(bytes) => bytes,
                    Err(error) if !path.exists() => {
                        let _ = error;
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                let receipt: HostHealthReceipt = serde_json::from_slice(&bytes)?;
                if receipt.nonce != challenge.nonce
                    || receipt.release_digest != challenge.release_digest
                    || receipt.host_version != expected_version
                    || receipt.pid != process.pid
                    || !process.alive()
                    || !process.loaded(&root.join(&config.library))?
                {
                    continue;
                }
                let time = now()?;
                if receipt.ready_unix > time || time.saturating_sub(receipt.ready_unix) > 10 {
                    continue;
                }
                match seen {
                    Some((pid, first, since))
                        if pid == process.pid
                            && receipt.ready_unix > first
                            && since.elapsed() >= Duration::from_secs(5) =>
                    {
                        return Ok(())
                    }
                    Some((pid, _, _)) if pid == process.pid => (),
                    _ => seen = Some((process.pid, receipt.ready_unix, Instant::now())),
                }
            }
        }
        sleep(Duration::from_millis(200));
    }
    Err("new host did not provide a sustained startup heartbeat with the expected library".into())
}

#[cfg(windows)]
fn restart(
    root: &Path,
    host: &HostInstallation,
    config: &ManagedHost,
    service: &windows::Service,
    release: &VerifiedRelease,
    sessions: &BTreeSet<u32>,
) -> Result<()> {
    let challenge = challenge(host.activity_directory(), release.digest())?;
    service.start()?;
    wait_healthy(
        root,
        host.activity_directory(),
        config,
        service,
        &challenge,
        &release.manifest().components[0].version,
    )?;
    let sessions = if sessions.is_empty() {
        windows::processes(&root.join(&config.executable))?
            .iter()
            .filter_map(|process| (process.session != 0).then_some(process.session))
            .collect()
    } else {
        sessions.clone()
    };
    for session in &sessions {
        // A user can log out during the update. The running service remains available even
        // when that session can no longer host a tray process.
        if let Err(error) = windows::start_tray(&root.join(&config.executable), *session) {
            eprintln!("tray session {session}: {error}");
        }
    }
    Ok(())
}

#[cfg(windows)]
fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let action = args
        .next()
        .ok_or("usage: neardesk-update-host --run|--inspect INSTALL_ROOT")?;
    let root = PathBuf::from(args.next().ok_or("missing installation root")?).canonicalize()?;
    if action == "--install-update" {
        let source = PathBuf::from(args.next().ok_or("missing installer bundle")?).canonicalize()?;
        if args.next().is_some() { return Err("unexpected installer argument".into()); }
        return install_update::install(&root, &source);
    }
    if action == "--reconcile-installation" {
        if args.next().is_some() { return Err("unexpected reconciliation argument".into()); }
        let host = HostInstallation::open(&root, "windows-x86_64")?;
        let _owner = Lease::acquire(&checked_path(host.activity_directory(), "request.lock")?)?;
        return installation::reconcile(&root);
    }
    if action == "--verify-bundle" || action == "--verify-target" || action == "--enroll" || action == "--bootstrap-install" {
        let manifest = PathBuf::from(args.next().ok_or("missing signed baseline manifest")?);
        let service = args
            .next()
            .ok_or("missing service name")?
            .into_string()
            .map_err(|_| "service name is not Unicode")?;
        if args.next().is_some() {
            return Err("unexpected bootstrap argument".into());
        }
        let (release, config) =
            bootstrap::verify(&root, &manifest, &service, action != "--verify-target")?;
        if action == "--enroll" {
            bootstrap::enroll(&root, &release, &config)?;
        }
        if action == "--bootstrap-install" {
            fresh_install::complete(&root, &service)?;
            let host = HostInstallation::open(&root, "windows-x86_64")?;
            let _owner = Lease::acquire(&checked_path(host.activity_directory(), "request.lock")?)?;
            return installation::reconcile(&root);
        }
        println!(
            "{}",
            serde_json::json!({"digest": release.digest(), "sequence": release.manifest().sequence,
            "version": release.manifest().components[0].version, "enrolled": action == "--enroll"})
        );
        return Ok(());
    }
    if args.next().is_some() {
        return Err("unexpected host updater argument".into());
    }
    if action != "--run" && action != "--inspect" && action != "--verify-startup" {
        return Err("unsupported host updater command".into());
    }
    let directory = checked_path(&root, ".neardesk-update")?;
    let config = ManagedHost::read(&directory)?;
    let host = HostInstallation::open(&root, "windows-x86_64")?;
    let state = host.activity_directory();
    if action == "--run" {
        lifecycle::maintain(&root, &host, &config)?;
    }
    let service = windows::Service::open(&root, &config)?;
    if action == "--verify-startup"
        || (action == "--run" && checked_path(state, "bootstrap-pending")?.exists())
    {
        let _owner = Lease::acquire(&checked_path(state, "request.lock")?)?;
        let _guard = ActivityGate::open(state)?.quiesce()?;
        let installed = host
            .installed_release()?
            .ok_or("host has no enrolled baseline")?;
        let pending = checked_path(state, "bootstrap-pending")?;
        if read(&pending, 64)? != installed.digest().as_bytes() {
            return Err("bootstrap startup belongs to another baseline".into());
        }
        let sessions = windows::stop_processes(&service, &root.join(&config.executable))?;
        restart(&root, &host, &config, &service, &installed, &sessions)?;
        let receipt = serde_json::json!({"state":"bootstrap-ready", "digest":installed.digest(), "completed_unix":now()?});
        atomic_write(
            &checked_path(state, "bootstrap-result.json")?,
            &serde_json::to_vec(&receipt)?,
        )?;
        fs::remove_file(pending)?;
        println!("{receipt}");
        return Ok(());
    }
    if action == "--inspect" {
        let processes: Vec<_> = windows::processes(&root.join(&config.executable))?
            .iter()
            .map(|process| serde_json::json!({"pid": process.pid, "session": process.session}))
            .collect();
        println!(
            "{}",
            serde_json::json!({"service_running": service.running()?, "phase": host.phase()?, "processes": processes})
        );
        return Ok(());
    }
    if action != "--run" {
        return Err("unsupported host updater command".into());
    }
    let _owner = Lease::acquire(&checked_path(state, "request.lock")?)?;
    let request_path = checked_path(state, "request.json")?;
    let request_bytes = if request_path.exists() {
        Some(read(&request_path, 4096)?)
    } else {
        None
    };
    let phase = host.phase()?;
    let recovering = matches!(phase, Some(HostPhase::Applying | HostPhase::AwaitingHealth));
    if request_bytes.is_none() && !recovering && phase != Some(HostPhase::Prepared) {
        return Ok(());
    }
    let pending_request: Option<HostRequest> = request_bytes
        .as_ref()
        .map(|bytes| serde_json::from_slice(bytes))
        .transpose()?;
    let request_digest = pending_request.as_ref().map(|request| match request {
        HostRequest::Apply { digest } | HostRequest::Rollback { digest } => digest.clone(),
    });
    // A concurrent download or another user's operation is a deferral, not a failed release.
    // Acquire these leases before entering the consuming transaction below so the request is
    // retained for the independently registered recovery task to retry.
    let mut prepared_store =
        if matches!(pending_request, Some(HostRequest::Apply { .. })) && !recovering {
            Some(Store::open(&checked_path(state, "downloads")?)?)
        } else {
            None
        };
    let guard = ActivityGate::open(state)?.quiesce()?;
    let executable = root.join(&config.executable);
    let result: Result<&str> = (|| {
        if recovering {
            let sessions = windows::stop_processes(&service, &executable)?;
            host.recover(&guard)?;
            let restored = host
                .installed_release()?
                .ok_or("recovered host has no verified baseline")?;
            restart(&root, &host, &config, &service, &restored, &sessions)?;
            return Ok("recovered");
        }
        let Some(request) = pending_request else {
            host.cancel_prepared(&guard)?;
            service.start()?;
            return Ok("cancelled");
        };
        match request {
            HostRequest::Apply { digest } => {
                if host
                    .installed_release()?
                    .as_ref()
                    .is_some_and(|installed| installed.digest() == digest)
                {
                    return Ok("applied");
                }
                let store = prepared_store
                    .take()
                    .ok_or("download store was not acquired")?;
                let staged = store
                    .staged()?
                    .ok_or("requested host release is not downloaded")?;
                if staged.digest != digest {
                    return Err(
                        "requested host version is no longer the downloaded candidate".into(),
                    );
                }
                let release = VerifiedRelease::verify(
                    &store.read_manifest(&staged)?,
                    "windows-x86_64",
                    now()?,
                )?;
                let root_staged = store.verify_staged(&release)?;
                let files = &release.manifest().components;
                if files.len() != 1
                    || !files[0]
                        .files
                        .iter()
                        .any(|file| file.path == config.executable)
                    || !files[0]
                        .files
                        .iter()
                        .any(|file| file.path == config.library)
                {
                    return Err(
                        "host release does not contain the managed executable and library".into(),
                    );
                }
                host.prepare(
                    &guard,
                    &release,
                    &root_staged,
                    &host.installed_version()?,
                    now()?,
                )?;
                drop(store);
                let sessions = windows::stop_processes(&service, &executable)?;
                host.apply(&guard).map_err(|error| format!("replace host files: {error}"))?;
                restart(&root, &host, &config, &service, &release, &sessions)
                    .map_err(|error| format!("confirm host startup: {error}"))?;
                host.confirm_started(&guard, release.digest())
                    .map_err(|error| format!("commit healthy host: {error}"))?;
                Ok("applied")
            }
            HostRequest::Rollback { digest } => {
                if !host.can_rollback()? {
                    return Err("no previous host version is eligible for rollback".into());
                }
                let current = host
                    .installed_release()?
                    .ok_or("no installed host release")?;
                if current.digest() != digest {
                    return Err("host version changed before rollback".into());
                }
                let sessions = windows::stop_processes(&service, &executable)?;
                host.rollback_committed(&guard, &digest)?;
                let restored = host
                    .installed_release()?
                    .ok_or("rollback has no verified host baseline")?;
                restart(&root, &host, &config, &service, &restored, &sessions)?;
                Ok("rolled-back")
            }
        }
    })();
    if result.is_err()
        && matches!(
            host.phase()?,
            Some(HostPhase::Applying | HostPhase::AwaitingHealth)
        )
    {
        let sessions = windows::stop_processes(&service, &executable)?;
        host.recover(&guard)?;
        let restored = host
            .installed_release()?
            .ok_or("recovery has no verified host baseline")?;
        restart(&root, &host, &config, &service, &restored, &sessions)?;
    } else if result.is_err() && host.phase()? == Some(HostPhase::Prepared) {
        host.cancel_prepared(&guard)?;
        service.start()?;
    }
    let receipt = serde_json::json!({"state": result.as_ref().copied().unwrap_or("failed"),
        "error": result.as_ref().err().map(|error| error.to_string()),
        "digest": request_digest, "completed_unix": now()?});
    atomic_write(
        &checked_path(state, "result.json")?,
        &serde_json::to_vec(&receipt)?,
    )?;
    if request_bytes.is_some() {
        fs::remove_file(request_path)?;
    }
    println!("{receipt}");
    if result.is_ok() {
        if let Err(error) = installation::maintain(&root, &host, &config) {
            eprintln!("installation maintenance deferred: {error}");
        }
    }
    result.map(|_| ())
}
