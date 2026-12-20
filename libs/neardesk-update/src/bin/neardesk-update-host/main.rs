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
mod startup_health;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
fn main() {
    if let Err(error) = run() {
        eprintln!("host update: {error}");
        let code = if error.is::<install_update::StillPending>() {
            neardesk_update::INSTALL_UPDATE_PENDING
        } else if error.is::<neardesk_update::InstallUpdateBusy>() {
            neardesk_update::InstallUpdateBusy::EXIT_CODE
        } else {
            1
        };
        std::process::exit(code);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("the independent host updater currently supports Windows only");
    std::process::exit(1);
}

#[cfg(windows)]
use neardesk_update::{
    atomic_write, checked_path, sha256, ActivityGate, HostHealthChallenge,
    HostInstallation, HostPhase, HostRequest, Lease, ManagedHost, QuiescenceGuard, Result, Store, VerifiedRelease,
};
#[cfg(windows)]
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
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

// All callers hold request.lock. Receipts are diagnostic only and cannot authorize any operation.
#[cfg(windows)]
fn first_failure(state: &Path, digest: &str, failure: Option<&str>) -> Result<Option<String>> {
    if digest.len() != 64 || !digest.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid signed release digest for failure receipt".into());
    }
    let path = checked_path(state, &format!("first-error-{digest}.json"))?;
    match read(&path, 8192) {
        Ok(bytes) => {
            let record: serde_json::Value = serde_json::from_slice(&bytes)?;
            if record["digest"] != digest { return Err("first failure receipt has a different digest".into()); }
            return Ok(Some(record["error"].as_str().ok_or("missing first failure detail")?.to_owned()));
        }
        Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => (),
        Err(e) => return Err(e),
    }
    if let Some(message) = failure {
        let message: String = message.chars().take(320).collect();
        let record = serde_json::json!({"digest": digest, "error": message, "completed_unix": now()?});
        atomic_write(&path, &serde_json::to_vec(&record)?)?;
        return Ok(Some(message));
    }
    Ok(None)
}

#[cfg(windows)]
fn failure_message(first: Option<&str>, current: Option<&str>, recovery: Option<&str>, diagnostic: Option<&str>) -> Option<String> {
    let mut details = Vec::new();
    if let Some(cause) = first.or(current) {
        details.push(cause.chars().take(320).collect::<String>());
    }
    if let Some(latest) = current.filter(|c| first.is_some_and(|f| !c.starts_with(f))) {
        details.push(format!("latest attempt: {}", latest.chars().take(320).collect::<String>()));
    }
    if let Some(recovery) = recovery {
        details.push(format!("recovery: {}", recovery.chars().take(320).collect::<String>()));
    }
    if let Some(diagnostic) = diagnostic {
        details.push(diagnostic.chars().take(320).collect::<String>());
    }
    (!details.is_empty()).then(|| details.join("; "))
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
        expires_unix: now()? + 100,
    };
    atomic_write(
        &checked_path(state, "health-request.json")?,
        &serde_json::to_vec(&challenge)?,
    )?;
    Ok(challenge)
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
    let challenge = challenge(host.activity_directory(), release.digest())
        .map_err(|e| format!("write startup health challenge: {e}"))?;
    service.start().map_err(|e| format!("start Windows service: {e}"))?;
    startup_health::wait(
        root,
        host.activity_directory(),
        config,
        service,
        &challenge,
        &release.manifest().components[0].version,
    ).map_err(|e| format!("verify running server and library: {e}"))?;
    let sessions = if sessions.is_empty() {
        match windows::processes(&root.join(&config.executable)) {
            Ok(processes) => processes.iter()
                .filter_map(|p| (p.session != 0).then_some(p.session)).collect(),
            Err(e) => {
                // The service already passed its health check. Tray discovery is best effort.
                eprintln!("discover tray sessions: {e}");
                BTreeSet::new()
            }
        }
    } else {
        sessions.clone()
    };
    for session in &sessions {
        windows::start_tray(&root.join(&config.executable), &root.join(&config.library), *session)
            .map_err(|error| format!("verify tray session {session}: {error}"))?;
    }
    Ok(())
}

#[cfg(windows)]
fn manual_launch(state: &Path, request: Option<&HostRequest>) -> bool {
    let Some(HostRequest::Apply { digest }) = request else { return false };
    checked_path(state, "result.json").and_then(|path| read(&path, 8192)).ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|r| r["state"] == "queued" && r["manual"] == true && r["digest"] == *digest)
}

#[cfg(windows)]
fn admit_host_update(gate: &ActivityGate, state: &Path, digest: Option<&str>, manual: bool) -> Result<Option<QuiescenceGuard>> {
    // Let cooperative closes and in-flight writes finish in this worker, without
    // waiting for another scheduled run. Never stop processes under a shared guard.
    let admission = if manual {
        install_update::wait_for_lease("host activity", Duration::from_secs(10), || gate.quiesce())
    } else {
        gate.quiesce()
    };
    match admission {
        Ok(guard) => Ok(Some(guard)),
        Err(error) if install_update::share_conflict(&error) || error.is::<neardesk_update::InstallUpdateBusy>() => {
            if let Some(digest) = digest {
                let receipt = serde_json::json!({"state":"waiting-idle","digest":digest,"error":null});
                atomic_write(&checked_path(state, "result.json")?, &serde_json::to_vec(&receipt)?)?;
            }
            Ok(None)
        }
        Err(error) => Err(error),
    }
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
        return installation::repair(&root, &host);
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
    if action == "--run" && config.service.eq_ignore_ascii_case("NearDesk")
        && !windows::current_process_is_system()? {
        // Older installed clients may still spawn this helper with an interactive token.
        // The registered SYSTEM task owns all production transactions, including recovery.
        return neardesk_update::start_recovery_task();
    }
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
    let applying = matches!(pending_request, Some(HostRequest::Apply { .. })) && !recovering;
    let gate = ActivityGate::open(state)?;
    let manual = applying && manual_launch(state, pending_request.as_ref());
    let Some(guard) = admit_host_update(&gate, state, request_digest.as_deref(), manual)? else {
        return Ok(());
    };
    let mut prepared_store =
        if applying {
            let downloads = checked_path(state, "downloads")?;
            Some(install_update::wait_for_lease("download store", Duration::from_secs(5), || Store::open(&downloads))?)
        } else {
            None
        };
    let executable = root.join(&config.executable);
    let stop = || windows::stop_processes(&service, &executable)
        .map_err(|e| format!("stop managed service and processes: {e}"));
    let restore = |guard: &QuiescenceGuard| -> Result<()> {
        let sessions = stop()?;
        host.recover(guard).map_err(|e| format!("restore signed baseline files: {e}"))?;
        let restored = host.installed_release()?.ok_or("recovered host has no verified baseline")?;
        restart(&root, &host, &config, &service, &restored, &sessions)
            .map_err(|e| format!("restart restored baseline: {e}").into())
    };
    let mut verified_digest = if recovering {
        host.release_state()?.map(|(_, r)| r.digest().to_owned())
    } else {
        None
    };
    let result: Result<&str> = (|| {
        if recovering {
            restore(&guard)?;
            return Ok("recovered");
        }
        let Some(request) = pending_request else {
            host.cancel_prepared(&guard)?;
            service.start()?;
            return Ok("cancelled");
        };
        match request {
            HostRequest::Apply { digest } => {
                let store = prepared_store
                    .take()
                    .ok_or("download store was not acquired")?;
                let installed = host.installed_release()?.ok_or("host update has no installed baseline")?;
                if installed.digest() == digest && store.automatic_candidate(true, installed.manifest().sequence)?.is_none() {
                    return Ok("applied");
                }
                let installed_version = &installed.manifest().components[0].version;
                let release = neardesk_update::host_download::select_downloaded_host(&store, &digest, &neardesk_update::PUBLIC_KEY,
                    now()?, !manual && matches!(phase, Some(HostPhase::Committed | HostPhase::RolledBack)), installed_version)?;
                if installed.digest() == release.digest() { return Ok("applied"); }
                verified_digest = Some(release.digest().to_owned());
                let root_staged = store.verify_release_files(&release)
                    .map_err(|e| format!("verify downloaded host files: {e}"))?;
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
                if release.digest() != digest {
                    if host.quarantines_candidate(&release)? {
                        return Err("newer download was quarantined on this installation".into());
                    }
                    atomic_write(&request_path, &serde_json::to_vec(&HostRequest::Apply { digest: release.digest().into() })?)?;
                }
                host.prepare(
                    &guard,
                    &release,
                    &root_staged,
                    installed_version,
                    now()?,
                ).map_err(|e| format!("prepare signed host transaction: {e}"))?;
                drop(store);
                let receipt = serde_json::json!({"state":"installing","digest":release.digest(),"error":null});
                atomic_write(&checked_path(state, "result.json")?, &serde_json::to_vec(&receipt)?)?;
                let sessions = stop()?;
                host.apply(&guard).map_err(|error| format!("replace host files: {error}"))?;
                if let Err(first) = restart(&root, &host, &config, &service, &release, &sessions) {
                    // Transient AV scans and desktop startup races should get a fresh challenge
                    // and a second boot before the transaction quarantines this release.
                    stop().map_err(|e| format!("confirm host startup: {first}; stop before retry: {e}"))?;
                    restart(&root, &host, &config, &service, &release, &sessions)
                        .map_err(|second| format!("confirm host startup: {first}; second attempt: {second}"))?;
                }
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
                verified_digest = Some(digest.clone());
                let sessions = stop()?;
                host.rollback_committed(&guard, &digest)
                    .map_err(|e| format!("restore manually selected baseline: {e}"))?;
                let restored = host
                    .installed_release()?
                    .ok_or("rollback has no verified host baseline")?;
                restart(&root, &host, &config, &service, &restored, &sessions)?;
                Ok("rolled-back")
            }
        }
    })();
    drop(prepared_store);
    let digest = verified_digest.as_deref().or(request_digest.as_deref());
    let mut first = None;
    let mut recovery_error = None;
    let mut retain_request = false;
    let mut diagnostic_error = None;
    if let Some(digest) = verified_digest.as_deref() {
        // This write precedes rollback. A crash or a rejected retry cannot erase the first cause.
        let failure = result.as_ref().err().map(ToString::to_string);
        match first_failure(state, digest, failure.as_deref()) {
            Ok(reason) => first = reason,
            Err(e) => diagnostic_error = Some(format!("save first failure: {e}")),
        }
    }
    if result.is_err() {
        let repair = (|| -> Result<()> {
            match host.phase()? {
                Some(HostPhase::Applying | HostPhase::AwaitingHealth) if !recovering => {
                    restore(&guard)?;
                }
                Some(HostPhase::Prepared) => {
                    // A failed stop (or a remaining external lock) leaves the baseline intact.
                    // Bring its service back even if cancellation has to be retried.
                    let cancel = host.cancel_prepared(&guard);
                    let start = service.start();
                    cancel.map_err(|e| format!("cancel prepared host: {e}"))?;
                    start.map_err(|e| format!("restart unchanged service: {e}"))?;
                }
                _ => (),
            }
            Ok(())
        })();
        if let Err(e) = repair {
            retain_request = true;
            recovery_error = Some(e.to_string());
        } else if recovering {
            // An interrupted transaction's recovery failed. Preserve its request for the task.
            retain_request = true;
        }
    }
    if let Some(digest) = verified_digest.as_deref() {
        // The restored application may predate journal-aware quarantine. Its durable
        // download policy must also recognize the release that automatically rolled back.
        let hold = (|| -> Result<()> {
            if let Some((HostPhase::RolledBack, candidate)) = host.release_state()? {
                if candidate.digest() == digest && host.quarantines_candidate(&candidate)? {
                    Store::open(&checked_path(state, "downloads")?)?
                        .hold_automatic_updates_through(candidate.manifest().sequence)?;
                }
            }
            Ok(())
        })();
        if let Err(e) = hold {
            retain_request = true;
            recovery_error.get_or_insert_with(|| format!("record automatic-update quarantine: {e}"));
        }
    }
    let current_error = result.as_ref().err().map(ToString::to_string);
    let error = failure_message(first.as_deref(), current_error.as_deref(), recovery_error.as_deref(), diagnostic_error.as_deref());
    let outcome = if recovery_error.is_some() { "failed" } else { result.as_ref().copied().unwrap_or("failed") };
    let receipt = serde_json::json!({"state": outcome,
        "error": if matches!(outcome, "failed" | "recovered") { error.as_deref() } else { None },
        "digest": digest, "completed_unix": now()?});
    let publish = (|| -> Result<()> {
        atomic_write(&checked_path(state, "result.json")?, &serde_json::to_vec(&receipt)?)?;
        if request_bytes.is_some() && !retain_request { fs::remove_file(request_path)?; }
        Ok(())
    })();
    if let Err(e) = publish {
        return Err(format!("{}publish update outcome: {e}", error.as_ref().map(|s| format!("{s}; ")).unwrap_or_default()).into());
    }
    println!("{receipt}");
    if result.is_ok() {
        if let Err(error) = installation::maintain(&root, &host, &config) {
            eprintln!("installation maintenance deferred: {error}");
        }
    }
    if result.is_err() || recovery_error.is_some() {
        return Err(error.unwrap_or_else(|| "host update failed".to_string()).into());
    }
    Ok(())
}


#[cfg(all(test, windows))]
mod failure_tests {
    use super::*;

    #[test]
    fn a_busy_apply_keeps_the_request_until_it_can_exclude_new_activity() {
        let state = std::env::temp_dir().join(format!("nd-busy-host-{}", std::process::id()));
        let gate = ActivityGate::open(&state).unwrap();
        let digest = sha256(b"pending host");
        let request = serde_json::to_vec(&HostRequest::Apply { digest: digest.clone() }).unwrap();
        let path = state.join("request.json");
        atomic_write(&path, &request).unwrap();
        let session = gate.enter().unwrap();
        assert!(admit_host_update(&gate, &state, Some(&digest), false).unwrap().is_none());
        let receipt: serde_json::Value = serde_json::from_slice(&fs::read(state.join("result.json")).unwrap()).unwrap();
        assert_eq!(receipt["state"], "waiting-idle");
        assert_eq!(receipt["digest"], digest);
        assert_eq!(fs::read(path).unwrap(), request);
        drop(session);
        let exclusive = admit_host_update(&gate, &state, Some(&digest), false).unwrap().unwrap();
        assert!(gate.enter().is_err());
        drop(exclusive);
        fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn manual_apply_takes_the_gate_as_soon_as_the_last_writer_finishes() {
        let state = std::env::temp_dir().join(format!("nd-manual-host-{}", std::process::id()));
        let gate = ActivityGate::open(&state).unwrap();
        let digest = sha256(b"manual host");
        let receipt = serde_json::json!({"digest":digest,"state":"queued","manual":true});
        atomic_write(&state.join("result.json"), &serde_json::to_vec(&receipt).unwrap()).unwrap();
        assert!(manual_launch(&state, Some(&HostRequest::Apply { digest: digest.clone() })));
        assert!(!manual_launch(&state, Some(&HostRequest::Rollback { digest: digest.clone() })));
        assert!(!manual_launch(&state, Some(&HostRequest::Apply { digest: sha256(b"other") })));
        let writer = gate.enter().unwrap();
        let finish = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            drop(writer);
        });
        let exclusive = admit_host_update(&gate, &state, Some(&digest), true).unwrap().unwrap();
        finish.join().unwrap();
        assert!(gate.enter().is_err());
        drop(exclusive);
        fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn original_failure_is_durable_across_recovery_errors_and_quarantined_retries() {
        let dir = std::env::temp_dir().join(format!("neardesk-first-error-{}-{}",
            std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&dir).unwrap();
        let digest = sha256(b"release with a failed startup");
        let cause = "stop managed service and processes: Access denied (os error 5)";
        assert_eq!(first_failure(&dir, &digest, None).unwrap(), None);
        assert_eq!(first_failure(&dir, &digest, Some(cause)).unwrap().as_deref(), Some(cause));
        let path = dir.join(format!("first-error-{digest}.json"));
        let bytes = fs::read(&path).unwrap();
        let retry = "prepare signed host transaction: quarantined retry";
        let first = first_failure(&dir, &digest, Some(retry)).unwrap().unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let combined = failure_message(Some(&first), Some(retry), Some("service could not restart"), None).unwrap();
        assert!(combined.starts_with(cause));
        assert!(combined.contains(retry));
        assert!(combined.contains("service could not restart"));
        assert_eq!(first_failure(&dir, &sha256(b"next release"), None).unwrap(), None);
        assert!(first_failure(&dir, "../escape", Some("failure")).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
