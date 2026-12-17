use super::{bootstrap, installation, now};
use neardesk_update::{atomic_write, checked_path, Activation, HostInstallation, HostPhase, HostRequest, Lease, ManagedHost, Result, Store, VerifiedRelease};
use std::{fs, path::Path, thread::sleep, time::{Duration, Instant}};

const INSTALL_LEASE_WAIT: Duration = Duration::from_secs(5);

pub(super) fn share_conflict(error: &neardesk_update::Error) -> bool {
    error.downcast_ref::<std::io::Error>()
        .is_some_and(|error| matches!(error.raw_os_error(), Some(32 | 33)))
}

pub(super) fn wait_for_lease<T>(
    resource: &'static str,
    timeout: Duration,
    mut acquire: impl FnMut() -> Result<T>,
) -> Result<T> {
    let deadline = Instant::now() + timeout;
    loop {
        match acquire() {
            Ok(lease) => return Ok(lease),
            Err(error) if share_conflict(&error) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(neardesk_update::InstallUpdateBusy(resource).into());
                }
                sleep(remaining.min(Duration::from_millis(50)));
            }
            Err(error) => return Err(format!("{resource}: {error}").into()),
        }
    }
}

fn acquire_request_lease(state: &Path) -> Result<Lease> {
    Lease::acquire(&checked_path(state, "request.lock")?)
}

fn check_version(current: &str, current_sequence: u64, current_digest: &str,
    next: &str, next_sequence: u64, next_digest: &str) -> Result<bool> {
    if current_digest == next_digest { return Ok(false); }
    if next_sequence <= current_sequence || semver::Version::parse(next)? <= semver::Version::parse(current)? {
        return Err("installer cannot replace NearDesk with an older or conflicting release".into());
    }
    Ok(true)
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Replacement {
    installed: String,
    obsolete: String,
    previous_stage: Activation,
    incoming: String,
}

fn read_signed(store: &Store, candidate: &Activation, key: &[u8; 32], now: u64) -> Result<VerifiedRelease> {
    let signed = VerifiedRelease::verify_with_key(&store.read_manifest(candidate)?, key, "windows-x86_64", now)?;
    if signed.digest() != candidate.digest || signed.manifest().sequence != candidate.sequence
        || signed.manifest().components.len() != 1
        || signed.manifest().components[0].kind != neardesk_update::ComponentKind::Host
        || signed.manifest().components[0].id != "host" {
        return Err("stored host candidate disagrees with its signed manifest".into());
    }
    Ok(signed)
}

pub(super) fn requested_release(store: &Store, digest: &str, key: &[u8; 32], now: u64) -> Result<VerifiedRelease> {
    if let Some(current) = store.staged()?.filter(|current| current.digest == digest) {
        return read_signed(store, &current, key, now);
    }
    for entry in fs::read_dir(checked_path(store.root(), "releases")?)? {
        let entry = entry?;
        let directory = entry.file_name().to_string_lossy().into_owned();
        let Some((sequence, found)) = directory.split_once('-') else { continue };
        if found == digest {
            return read_signed(store, &Activation { sequence: sequence.parse()?, digest: digest.into(), directory }, key, now);
        }
    }
    Err("requested signed host release is missing from the download store".into())
}

fn strictly_newer(old: &VerifiedRelease, new: &VerifiedRelease) -> Result<bool> {
    check_version(&old.manifest().components[0].version, old.manifest().sequence, old.digest(),
        &new.manifest().components[0].version, new.manifest().sequence, new.digest())
}

/// A newer download may have finished before the queued request got its turn.
/// Once preparation starts the journal pins that transaction to its original digest.
pub(super) fn select_downloaded_host(
    store: &Store, digest: &str, key: &[u8; 32], now: u64, allow_newer: bool, host_version: &str,
) -> Result<VerifiedRelease> {
    if allow_newer {
        if let Some(staged) = store.staged()?.filter(|staged| staged.digest != digest) {
            let queued = requested_release(store, digest, key, 0)?;
            if store.automatic_candidate(true, queued.manifest().sequence)?.is_some() {
                if let Ok(latest) = read_signed(store, &staged, key, now) {
                    if strictly_newer(&queued, &latest).unwrap_or(false)
                        && latest.compatible_with(host_version, 1).is_ok() {
                        return Ok(latest);
                    }
                }
            }
        }
    }
    requested_release(store, digest, key, now)
}

fn replacement_for(
    state: &Path, store: &Store, pending: &HostRequest, installed: &VerifiedRelease,
    incoming: &VerifiedRelease, key: &[u8; 32],
) -> Result<Replacement> {
    let HostRequest::Apply { digest } = pending else { return Err("a rollback is pending".into()) };
    let staged = store.staged()?.ok_or("another installation update is pending")?;
    if digest == installed.digest() || !strictly_newer(installed, incoming)? {
        return Err("another installation update is pending".into());
    }
    // Historical signatures establish order even after expiry. The worker checks expiry at apply time.
    let obsolete = requested_release(store, digest, key, 0)?;
    let previous_stage = if staged.digest == incoming.digest() {
        // A crash after Store::stage published its pointer but before request.json
        // was replaced can resume only this previously authorized transaction.
        let plan: Replacement = serde_json::from_slice(&super::read(
            &checked_path(state, "installer-supersession.json")?, 4096)?)?;
        if plan.installed != installed.digest() || plan.obsolete != *digest ||
            plan.incoming != incoming.digest() {
            return Err("staged release belongs to another installation request".into());
        }
        plan.previous_stage
    } else { staged };
    let previous = read_signed(store, &previous_stage, key, 0)?;
    if (obsolete.digest() != previous.digest() && !strictly_newer(&obsolete, &previous)?)
        || !strictly_newer(&previous, incoming)? {
        return Err("pending apply is not provably older than the superseding release".into());
    }
    Ok(Replacement { installed: installed.digest().into(), obsolete: digest.clone(), previous_stage, incoming: incoming.digest().into() })
}

#[derive(Debug)]
pub(super) struct StillPending;
impl std::fmt::Display for StillPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("installation is pending; the recovery task will continue automatically")
    }
}
impl std::error::Error for StillPending {}

fn read_request(path: &Path) -> Result<Option<HostRequest>> {
    match super::read(path, 4096) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn install(root: &Path, source: &Path) -> Result<()> {
    if std::env::current_exe()?.starts_with(root) {
        return Err("run the upgrade from the external installer bundle".into());
    }
    let (release, _) = bootstrap::verify(source, &source.join("update-manifest.json"), "NearDesk", true)?;
    let host = HostInstallation::open(root, "windows-x86_64")?;
    let state = host.activity_directory();
    let config = ManagedHost::read(state)?;
    let request_path = checked_path(state, "request.json")?;
    let lease = wait_for_lease("installer request lease", INSTALL_LEASE_WAIT, || {
        acquire_request_lease(state)
    });
    // A second installer can arrive while the recovery task owns the lease.
    // The atomic request identifies the exact signed installation already in progress.
    if lease.is_ok() || lease.as_ref().is_err_and(|e| e.is::<neardesk_update::InstallUpdateBusy>()) {
        if matches!(read_request(&request_path)?, Some(HostRequest::Apply { digest }) if digest == release.digest()) {
            if let Ok(owner) = lease {
                if config.service == "NearDesk" && matches!(host.phase()?, Some(HostPhase::Committed | HostPhase::RolledBack))
                    && installation::recovery_missing(root, true)? {
                    let installed = host.installed_release()?.ok_or("no verified installation baseline")?;
                    installation::refresh_recovery_helper(root, source, &installed, &release)?;
                    host.launch_request(owner, &HostRequest::Apply { digest: release.digest().into() },
                        neardesk_update::start_recovery_task)?;
                }
            }
            return Err(StillPending.into());
        }
    }
    let owner = lease?;
    if config.service != "NearDesk" || !matches!(host.phase()?, Some(HostPhase::Committed | HostPhase::RolledBack)) {
        return Err("finish recovery of the existing NearDesk installation before upgrading".into());
    }
    let installed = host.installed_release()?.ok_or("no verified installation baseline")?;
    let replace = strictly_newer(&installed, &release)?;
    if replace && host.quarantines_candidate(&release)? {
        return Err("this host release was rolled back; a newer signed publication is required".into());
    }
    release.compatible_with(&host.installed_version()?, 1)?;
    let store = wait_for_lease("installer download store", INSTALL_LEASE_WAIT, || {
        Store::open(&checked_path(state, "downloads")?)
    })?;
    let plan_path = checked_path(state, "installer-supersession.json")?;
    let plan = if request_path.try_exists()? {
        if host.phase()? != Some(HostPhase::Committed) { return Err("another installation update is pending".into()); }
        let request = serde_json::from_slice(&super::read(&request_path, 4096)?)?;
        Some(replacement_for(state, &store, &request, &installed, &release, &neardesk_update::PUBLIC_KEY)?)
    } else { None };
    installation::refresh_recovery_helper(root, source, &installed, &release)?;
    installation::reconcile(root).map_err(|e| format!("reconcile existing installation: {e}"))?;
    if !replace { return Ok(()); }
    if let Some(plan) = &plan { atomic_write(&plan_path, &serde_json::to_vec(plan)?)?; }
    // The independent worker prepares rollback and installs the selected verified release.
    store.stage(&release, |entry| Ok(Box::new(fs::File::open(checked_path(source, &entry.path)?)?)))?;
    store.verify_staged(&release)?;
    atomic_write(&checked_path(state, "result.json")?,
        &serde_json::to_vec(&serde_json::json!({"state":"queued","digest":release.digest(),"error":null}))?)?;
    atomic_write(&request_path, &serde_json::to_vec(&HostRequest::Apply { digest: release.digest().into() })?)?;
    if plan_path.exists() {
        // Admission has committed. A stale receipt cannot authorize a new tuple.
        let _ = fs::remove_file(plan_path);
    }
    drop(store);
    // Health checks inspect the SYSTEM service's loaded library. An elevated user
    // cannot do that reliably; reuse the protected SYSTEM recovery task.
    host.launch_request(owner, &HostRequest::Apply { digest: release.digest().into() },
        neardesk_update::start_recovery_task)?;
    let completion = wait_for_completion(state, release.digest(), Duration::from_secs(120))?;
    if matches!(completion, Completion::Pending) {
        println!("{}", serde_json::json!({"state":"pending","version":release.manifest().version,"digest":release.digest()}));
        return Err(StillPending.into());
    }
    if !host.installed_release()?.is_some_and(|current| current.digest() == release.digest()) {
        return Err("installation did not confirm the requested release; see .neardesk-update/result.json".into());
    }
    if let Completion::Finished(_owner) = completion { installation::reconcile(root)?; }
    println!("{}", serde_json::json!({"state":"installed", "version":release.manifest().version, "completed_unix":now()?}));
    Ok(())
}

enum Completion { Finished(Lease), WorkerFinishing, Pending }

fn matching_result(state: &Path, expected: &str) -> Result<Option<String>> {
    let path = checked_path(state, "result.json")?;
    if !path.try_exists()? { return Ok(None); }
    let receipt: serde_json::Value = serde_json::from_slice(&super::read(&path, 8192)?)?;
    if receipt["digest"] != expected { return Ok(None); }
    if receipt["state"] == "failed" {
        return Err(format!("installation failed: {}", receipt["error"].as_str().unwrap_or("recovery task failed")).into());
    }
    Ok(receipt["state"].as_str().map(str::to_owned))
}

fn wait_for_completion(state: &Path, expected: &str, timeout: Duration) -> Result<Completion> {
    let request = checked_path(state, "request.json")?;
    let deadline = Instant::now() + timeout;
    loop {
        if !request.try_exists()? {
            match acquire_request_lease(state) {
                Ok(owner) => {
                    if !request.try_exists()? {
                        matching_result(state, expected)?;
                        return Ok(Completion::Finished(owner));
                    }
                }
                Err(error) if share_conflict(&error) => (),
                Err(error) => return Err(error),
            }
        }
        if Instant::now() >= deadline {
            let queued = read_request(&request)?;
            // The worker publishes its outcome before consuming request.json.
            let receipt = matching_result(state, expected)?;
            if let Some(queued) = queued {
                if matches!(queued, HostRequest::Apply { digest } if digest == expected) {
                    return Ok(Completion::Pending);
                }
                return Err("a different installation request is queued".into());
            }
            if receipt.as_deref() == Some("applied") { return Ok(Completion::WorkerFinishing); }
            return Err("installation request disappeared without a matching completion receipt".into());
        }
        sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_waits_for_the_download_writer_and_preserves_the_request_lease() {
        let state = std::env::temp_dir().join(format!("neardesk-admission-{}-{}",
            std::process::id(), std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&state).unwrap();
        let owner = acquire_request_lease(&state).unwrap();
        let busy = wait_for_lease("installer request lease", Duration::ZERO, || acquire_request_lease(&state))
            .err().unwrap();
        assert_eq!(busy.downcast_ref::<neardesk_update::InstallUpdateBusy>().unwrap().0, "installer request lease");

        let downloads = state.join("downloads");
        let writer = Store::open(&downloads).unwrap();
        let (signal, release) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            release.recv_timeout(Duration::from_secs(5)).unwrap();
            drop(writer);
        });
        let mut release_writer = Some(signal);
        let store = wait_for_lease("installer download store", Duration::from_secs(5), || {
            let result = Store::open(&checked_path(&state, "downloads")?);
            if let Some(signal) = release_writer.take() {
                assert!(result.as_ref().is_err_and(share_conflict));
                signal.send(()).unwrap();
            }
            result
        }).unwrap();
        thread.join().unwrap();
        assert!(store.is_writer());
        assert!(acquire_request_lease(&state).as_ref().is_err_and(share_conflict));
        drop(store);
        drop(owner);
        fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn persistent_contention_and_permanent_errors_are_distinguished() {
        for code in [32, 33, 5] {
            let mut attempts = 0;
            let error = wait_for_lease::<()>("installer download store", Duration::from_millis(75), || {
                attempts += 1;
                Err(std::io::Error::from_raw_os_error(code).into())
            }).unwrap_err();
            assert!(error.to_string().contains("installer download store"));
            if code == 5 {
                assert_eq!(attempts, 1);
                assert!(!error.is::<neardesk_update::InstallUpdateBusy>());
            } else {
                assert!(attempts > 1);
                assert!(error.is::<neardesk_update::InstallUpdateBusy>());
            }
        }
    }

    #[test]
    fn completion_waits_for_request_consumption_and_recovery_lease_release() {
        let state = std::env::temp_dir().join(format!("neardesk-installer-{}-{}",
            std::process::id(), std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&state).unwrap();
        let request = state.join("request.json");
        fs::write(&request, br#"{"action":"apply","digest":"test"}"#).unwrap();
        assert!(matches!(wait_for_completion(&state, "test", Duration::ZERO).unwrap(), Completion::Pending));
        assert!(wait_for_completion(&state, "other", Duration::ZERO).is_err());
        let owner = Lease::acquire(&state.join("request.lock")).unwrap();
        fs::remove_file(&request).unwrap();
        assert!(wait_for_completion(&state, "test", Duration::ZERO).is_err());
        fs::write(state.join("result.json"), br#"{"digest":"test","state":"failed","error":"signature rejected"}"#).unwrap();
        assert!(wait_for_completion(&state, "test", Duration::ZERO).err().unwrap().to_string().contains("signature rejected"));
        fs::write(state.join("result.json"), br#"{"digest":"test","state":"applied"}"#).unwrap();
        assert!(matches!(wait_for_completion(&state, "test", Duration::ZERO).unwrap(), Completion::WorkerFinishing));
        let recovery = std::thread::spawn(move || {
            sleep(Duration::from_millis(30));
            drop(owner);
        });
        let completed = wait_for_completion(&state, "test", Duration::from_secs(2)).unwrap();
        assert!(matches!(completed, Completion::Finished(_)));
        recovery.join().unwrap();
        assert!(Lease::acquire(&state.join("request.lock")).is_err());
        drop(completed);
        fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn stale_signed_apply_can_be_replaced_while_a_session_holds_the_activity_gate() {
        use ring::signature::{Ed25519KeyPair, KeyPair};
        let state = std::env::temp_dir().join(format!("installer-stale-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&state).unwrap();
        let key_pair = Ed25519KeyPair::from_seed_unchecked(&[81;32]).unwrap();
        let key: [u8;32] = key_pair.public_key().as_ref().try_into().unwrap();
        let signed = |version: &str, sequence: u64| {
            let payload = serde_json::json!({"schema":1,"sequence":sequence,"version":version,
                "platform":"windows-x86_64","expires_unix":4_000_000_000u64,
                "components":[{"id":"host","version":version,"kind":"host","host_api":1,"host_version":"*",
                    "files":[{"path":"NearDesk.exe","size":1,"sha256":neardesk_update::sha256(b"x")}]}]}).to_string();
            let signature: String = key_pair.sign(payload.as_bytes()).as_ref().iter().map(|b| format!("{b:02x}")).collect();
            let envelope = serde_json::to_vec(&serde_json::json!({"payload":payload,"signature":signature})).unwrap();
            VerifiedRelease::verify_with_key(&envelope, &key, "windows-x86_64", 1).unwrap()
        };
        let old = signed("1.5.117", 123);
        let staged = signed("1.5.119", 125);
        let next = signed("1.5.120", 126);
        let gate = neardesk_update::ActivityGate::open(&state).unwrap();
        let session = gate.enter().unwrap();
        let owner = Lease::acquire(&state.join("request.lock")).unwrap();
        let store = Store::open(&state.join("downloads")).unwrap();
        let stage = |r: &VerifiedRelease| {
            store.stage(r, |_| Ok(Box::new(std::io::Cursor::new(b"x")))).unwrap();
        };
        stage(&old);
        stage(&staged);
        let queued = requested_release(&store, old.digest(), &key, 1).unwrap();
        assert_eq!(select_downloaded_host(&store, old.digest(), &key, 1, true, "1.5.0").unwrap().digest(), staged.digest());
        assert_eq!(select_downloaded_host(&store, old.digest(), &key, 1, false, "1.5.0").unwrap().digest(), old.digest());
        assert_eq!(queued.digest(), old.digest());
        assert!(store.verify_release_files(&queued).is_ok());
        assert_eq!(store.staged().unwrap().unwrap().digest, staged.digest());
        assert!(store.verify_staged(&queued).is_err());
        assert!(requested_release(&store, old.digest(), &key, 4_000_000_001).is_err());
        assert!(requested_release(&store, old.digest(), &[0; 32], 1).is_err());
        let stale = HostRequest::Apply { digest:old.digest().into() };
        let valid = HostRequest::Apply { digest:staged.digest().into() };
        let rollback = HostRequest::Rollback { digest:staged.digest().into() };
        let plan = replacement_for(&state,&store,&stale,&staged,&next,&key).unwrap();
        // The requested release can still be the selected download when a newer
        // signed external installer arrives before the scheduled worker starts.
        assert!(replacement_for(&state,&store,&valid,&old,&next,&key).is_ok());
        assert!(replacement_for(&state,&store,&valid,&staged,&next,&key).is_err());
        assert!(replacement_for(&state,&store,&rollback,&staged,&next,&key).is_err());
        assert!(replacement_for(&state,&store,&stale,&staged,&staged,&key).is_err());
        assert!(replacement_for(&state,&store,&stale,&staged,&old,&key).is_err());
        stage(&next);
        assert!(replacement_for(&state,&store,&stale,&staged,&next,&key).is_err());
        atomic_write(&state.join("installer-supersession.json"), &serde_json::to_vec(&plan).unwrap()).unwrap();
        // Retry after the staged pointer was published, before replacing request.json.
        assert!(replacement_for(&state,&store,&stale,&staged,&next,&key).is_ok());
        let other = HostRequest::Apply {digest:"a".repeat(64)};
        assert!(replacement_for(&state,&store,&other,&staged,&next,&key).is_err());
        assert!(gate.quiesce().is_err());
        drop(session);
        assert!(gate.quiesce().is_ok());
        drop(store);
        drop(owner);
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
