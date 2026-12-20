use super::*;
use crate::{sha256, ActivityGate, Component, Manifest, Store};
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::{
    io::Cursor,
    sync::atomic::{AtomicU64, Ordering},
};

struct Fixture {
    root: PathBuf,
    key: Ed25519KeyPair,
    host: HostInstallation,
}

#[test]
fn worker_start_failure_reopens_admission_and_retry_clears_the_old_receipt() {
    let fixture = Fixture::new();
    drop(fixture.guard());
    let host = &fixture.host;
    let state = host.activity_directory();
    let request = crate::HostRequest::Apply { digest: "release".into() };
    let request_path = state.join("request.json");
    let result_path = state.join("result.json");
    let write_request = || fs::write(&request_path, serde_json::to_vec(&request).unwrap()).unwrap();
    let lock = || Lease::acquire(&state.join("request.lock")).unwrap();
    write_request();
    assert!(host.launch_request(lock(), &request, || Err("worker unavailable".into())).is_err());
    assert!(host.enter_session().is_ok());
    let receipt = || serde_json::from_slice::<serde_json::Value>(&fs::read(&result_path).unwrap()).unwrap();
    assert_eq!(receipt()["state"], "failed");
    assert_eq!(receipt()["error"], "worker unavailable");
    write_request();
    host.launch_manual_apply(lock(), &request, |attempt| {
        assert_eq!(receipt()["manual"], true);
        assert_eq!(receipt()["attempt"], attempt);
        Ok(())
    }).unwrap();
    let attempt = receipt()["attempt"].clone();
    host.launch_request(lock(), &request, || {
        assert_eq!(receipt()["state"], "queued");
        assert_ne!(receipt()["attempt"], attempt);
        assert_eq!(receipt()["manual"], false);
        assert!(receipt()["error"].is_null());
        Ok(())
    }).unwrap();
}

#[test]
fn abandoned_receipt_releases_sessions_only_after_the_worker_exits() {
    let fixture = Fixture::new();
    drop(fixture.guard());
    let host = &fixture.host;
    let state = host.activity_directory();
    for status in ["failed", "installing"] {
        let lock = Lease::acquire(&state.join("request.lock")).unwrap();
        fs::write(state.join("request.json"), br#"{"action":"apply","digest":"release"}"#).unwrap();
        fs::write(state.join("result.json"), serde_json::to_vec(&serde_json::json!({"state":status,"digest":"release","error":"reason"})).unwrap()).unwrap();
        assert!(!host.recover_abandoned_request().unwrap());
        assert!(host.enter_session().is_err());
        drop(lock);
        assert!(host.recover_abandoned_request().unwrap());
        assert!(host.enter_session().is_ok());
    }
    fs::write(state.join("request.json"), br#"{"action":"apply","digest":"release"}"#).unwrap();
    fs::write(state.join("result.json"), br#"{"state":"waiting-idle","digest":"release","error":null}"#).unwrap();
    assert!(host.cancel_waiting_request("other").is_err());
    assert!(host.enter_session().is_err());
    host.cancel_waiting_request("release").unwrap();
    assert!(host.enter_session().is_ok());
}

#[test]
fn long_idle_wait_keeps_the_committed_host_reachable_without_losing_the_update() {
    use std::time::{Duration, SystemTime};
    let fixture = Fixture::new();
    drop(fixture.guard());
    let host = &fixture.host;
    let state = host.activity_directory();
    let gate = ActivityGate::open(state).unwrap();
    let old = host.enter_session().unwrap();
    let request = state.join("request.json");
    let receipt = state.join("result.json");
    let queue = |action: &str, seconds| {
        fs::write(&request, serde_json::json!({"action":action,"digest":"release"}).to_string()).unwrap();
        File::options().write(true).open(&request).unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(seconds)).unwrap();
    };
    let report = |status: &str, digest: &str| {
        fs::write(&receipt, serde_json::json!({"state":status,"digest":digest}).to_string()).unwrap();
    };
    queue("apply", 30);
    report("waiting-idle", "release");
    assert!(host.enter_session().is_err());
    queue("apply", 125);
    for status in ["queued", "installing", "failed"] {
        report(status, "release");
        assert!(host.enter_session().is_err());
    }
    report("waiting-idle", "other");
    assert!(host.enter_session().is_err());
    report("waiting-idle", "release");
    let resumed = host.enter_session().unwrap();
    let retry = crate::HostRequest::Apply { digest: "release".into() };
    host.launch_request(host.try_request_lease().unwrap().unwrap(), &retry, || Ok(())).unwrap();
    report("waiting-idle", "release");
    assert!(host.enter_session().is_err(), "an explicit retry must reopen the drain window");
    assert!(gate.quiesce().is_err(), "existing sessions remain protected");
    queue("apply", 125);
    report("waiting-idle", "release");
    assert!(host.enter_session().is_ok(), "routine retries do not extend the window");
    drop(old);
    assert!(gate.quiesce().is_err());
    assert!(request.exists());
    drop(resumed);
    let exclusive = gate.quiesce().unwrap();
    assert!(host.enter_session().is_err());
    drop(exclusive);
    queue("rollback", 125);
    assert!(host.enter_session().is_err());
}

#[test]
fn bootstrap_preflight_rejects_recovery_paths_and_pending_health_blocks_admission() {
    let fixture = Fixture::new();
    for (index, path) in [
        ".neardesk-update/host-helper.exe",
        "data/.NEARDESK-UPDATE/config",
        ".neardesk-copy-part",
    ]
    .into_iter()
    .enumerate()
    {
        let (release, _) = fixture.release(index as u64 + 1, &[(path, b"payload")]);
        assert!(HostInstallation::validate_payload(&release).is_err());
    }
    let pending = fixture.host.activity_directory().join("bootstrap-pending");
    fs::write(&pending, b"pending startup").unwrap();
    assert!(fixture.host.enter_operation().is_err());
    fs::remove_file(pending).unwrap();
    assert!(fixture.host.enter_operation().is_ok());
}

#[test]
fn queued_update_drains_existing_sessions_and_their_suboperations() {
    let fixture = Fixture::new();
    let gate = ActivityGate::open(fixture.host.activity_directory()).unwrap();
    let request = fixture.host.activity_directory().join("request.json");
    let session = fixture.host.enter_session().unwrap();
    fs::write(&request, b"queued").unwrap();
    assert!(fixture.host.enter_session().is_err());
    let write = fixture.host.enter_operation().unwrap();
    drop(session);
    assert!(gate.quiesce().is_err());
    drop(write);
    let maintenance = gate.quiesce().unwrap();
    assert!(fixture.host.enter_operation().is_err());
    fs::remove_file(request).unwrap();
    assert!(fixture.host.enter_session().is_err());
    drop(maintenance);
    assert!(fixture.host.enter_session().is_ok());
}

#[test]
fn install_preflight_checks_helper_and_all_signed_files() {
    let fixture = Fixture::new();
    let root = fixture.root.join("installed");
    let (release, _) = fixture.release(1, &[("NearDesk.exe", b"baseline"), ("neardesk-update-host.exe", b"helper")]);
    assert!(HostInstallation::verify_files(&root, &release).is_err());
    fs::write(root.join("neardesk-update-host.exe"), b"helper").unwrap();
    HostInstallation::verify_files(&root, &release).unwrap();
    fs::write(root.join("neardesk-update-host.exe"), b"change").unwrap();
    assert!(HostInstallation::verify_files(&root, &release).is_err());
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::var_os("NEARDESK_UPDATE_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!(
                "host-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(root.join("installed")).unwrap();
        fs::write(root.join("installed/NearDesk.exe"), b"baseline").unwrap();
        let key = Ed25519KeyPair::from_seed_unchecked(&[57; 32]).unwrap();
        let mut host = HostInstallation::open(&root.join("installed"), "windows-x86_64").unwrap();
        host.public_key = key.public_key().as_ref().try_into().unwrap();
        Self { root, key, host }
    }

    fn release(&self, sequence: u64, files: &[(&str, &[u8])]) -> (VerifiedRelease, PathBuf) {
        self.release_with_floor(sequence, files, None)
    }

    fn release_with_floor(
        &self,
        sequence: u64,
        files: &[(&str, &[u8])],
        floor: Option<&str>,
    ) -> (VerifiedRelease, PathBuf) {
        self.release_version(sequence, &format!("1.5.{sequence}"), files, floor)
    }

    fn release_version(
        &self,
        sequence: u64,
        version: &str,
        files: &[(&str, &[u8])],
        floor: Option<&str>,
    ) -> (VerifiedRelease, PathBuf) {
        let manifest = Manifest {
            schema: 1,
            sequence: sequence + 1,
            version: version.into(),
            platform: "windows-x86_64".into(),
            expires_unix: 4_000_000_000,
            minimum_host_version: floor.map(str::to_owned),
            components: vec![Component {
                id: "host".into(),
                version: version.into(),
                kind: ComponentKind::Host,
                host_api: 1,
                host_version: ">=1.5.0, <2.0.0".into(),
                requires: BTreeMap::new(),
                files: files
                    .iter()
                    .map(|(path, bytes)| FileEntry {
                        path: (*path).into(),
                        sha256: sha256(bytes),
                        size: bytes.len() as u64,
                    })
                    .collect(),
            }],
        };
        let release = self.sign_release(&manifest);
        let store = Store::open(&self.root.join(if sequence == 0 {
            "bootstrap"
        } else {
            "downloads"
        }))
        .unwrap();
        let stage = store
            .stage(&release, |entry| {
                let (_, bytes) = files.iter().find(|(path, _)| *path == entry.path).unwrap();
                Ok(Box::new(Cursor::new(bytes.to_vec())))
            })
            .unwrap();
        (release, stage)
    }

    fn sign_release(&self, manifest: &Manifest) -> VerifiedRelease {
        let payload = serde_json::to_string(manifest).unwrap();
        let envelope = serde_json::to_vec(&serde_json::json!({"signature": crate::manifest::encode_hex(self.key.sign(payload.as_bytes()).as_ref()), "payload": payload})).unwrap();
        VerifiedRelease::verify_with_key(&envelope, &self.host.public_key, "windows-x86_64", 1)
            .unwrap()
    }

    fn guard(&self) -> QuiescenceGuard {
        let guard = ActivityGate::open(self.host.activity_directory())
            .unwrap()
            .quiesce()
            .unwrap();
        if self.host.phase().unwrap().is_none() {
            let inventory: Vec<_> = fs::read_dir(&self.host.root)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.is_file())
                .map(|path| {
                    (
                        path.file_name().unwrap().to_str().unwrap().to_owned(),
                        fs::read(path).unwrap(),
                    )
                })
                .collect();
            let files: Vec<_> = inventory
                .iter()
                .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
                .collect();
            let (baseline, _) = self.release_version(0, "1.5.0", &files, None);
            self.host.adopt_installed(&guard, &baseline, 1).unwrap();
        }
        guard
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn waiting_apply_tracks_only_a_verified_newer_download_without_disturbing_the_session() {
    use crate::HostRequest;
    let fixture = Fixture::new();
    drop(fixture.guard());
    let host = &fixture.host;
    let state = host.activity_directory();
    let gate = ActivityGate::open(state).unwrap();
    let session = host.enter_session().unwrap();
    let files: &[(&str, &[u8])] = &[("NearDesk.exe", b"new"), ("neardesk.dll", b"dll")];
    let (old, _) = fixture.release(1, files);
    let (next, dir) = fixture.release(2, files);
    fs::rename(fixture.root.join("downloads"), state.join("downloads")).unwrap();
    let library = state.join("downloads/releases").join(dir.file_name().unwrap()).join("host/neardesk.dll");
    fs::write(state.join("managed.json"), br#"{"service":"NearDesk","executable":"NearDesk.exe","library":"neardesk.dll","activity_api":1}"#).unwrap();
    let request = state.join("request.json");
    let receipt = state.join("result.json");
    let apply = HostRequest::Apply { digest: old.digest().into() };
    let save = |r: &HostRequest| fs::write(&request, serde_json::to_vec(r).unwrap()).unwrap();
    let read = || serde_json::from_slice::<HostRequest>(&fs::read(&request).unwrap()).unwrap();
    let report = |status: &str| fs::write(&receipt, serde_json::json!({"state":status,"digest":old.digest()}).to_string()).unwrap();
    let owner = host.try_request_lease().unwrap().unwrap();
    let refresh = |target| host.retarget_waiting_apply(&owner, target, 1);
    report("waiting-idle");
    save(&HostRequest::Rollback { digest: old.digest().into() });
    assert!(refresh(None).unwrap().is_none());
    save(&apply);
    assert!(refresh(Some("stale choice")).unwrap().is_none());
    for status in ["installing", "failed", "cancelled"] {
        report(status);
        assert!(refresh(None).unwrap().is_none());
    }
    report("waiting-idle");
    fs::write(&library, b"bad").unwrap();
    assert!(refresh(None).is_err());
    assert_eq!(read(), apply);
    fs::write(&library, b"dll").unwrap();
    assert_eq!(refresh(Some(next.digest())).unwrap().unwrap().digest(), next.digest());
    assert_eq!(read().digest(), next.digest());
    let result: serde_json::Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    assert_eq!(result["digest"], next.digest());
    assert_eq!(result["state"], "waiting-idle");
    assert!(refresh(None).unwrap().is_none());
    assert!(gate.quiesce().is_err());
    drop(session);
    assert!(gate.quiesce().is_ok());
}

#[test]
fn verified_update_prepares_during_a_session_and_replaces_only_after_stop() {
    let fixture = Fixture::new();
    drop(fixture.guard());
    let host = &fixture.host;
    let state = host.activity_directory();
    let gate = ActivityGate::open(state).unwrap();
    let session = host.enter_session().unwrap();
    let (release, stage) = fixture.release(1, &[("NearDesk.exe", b"new")]);
    let previous = fs::read(host.root.join("NearDesk.exe")).unwrap();
    let wrong = Lease::acquire(&fixture.root.join("other.lock")).unwrap();
    assert!(host.prepare_requested(&wrong, &release, &stage, "1.5.0", 1).is_err());
    let owner = Lease::acquire(&state.join("request.lock")).unwrap();
    host.prepare_requested(&owner, &release, &stage, "1.5.0", 1).unwrap();
    assert_eq!(host.phase().unwrap(), Some(HostPhase::Prepared));
    assert_eq!(fs::read(host.root.join("NearDesk.exe")).unwrap(), previous);
    assert!(gate.quiesce().is_err());
    drop(session);
    let exclusive = gate.quiesce().unwrap();
    host.apply(&exclusive).unwrap();
    assert_eq!(fs::read(host.root.join("NearDesk.exe")).unwrap(), b"new");
}

#[test]
fn idle_install_prepares_and_commits_with_the_already_acquired_exclusive_guard() {
    let fixture = Fixture::new();
    drop(fixture.guard());
    let host = &fixture.host;
    let state = host.activity_directory();
    let owner = Lease::acquire(&state.join("request.lock")).unwrap();
    let gate = ActivityGate::open(state).unwrap();
    let session = host.enter_session().unwrap();
    let (release, stage) = fixture.release(1, &[("NearDesk.exe", b"new")]);
    assert!(gate.quiesce().is_err());
    drop(session);

    let guard = gate.quiesce().unwrap();
    let conflict = host.prepare_requested(&owner, &release, &stage, "1.5.0", 1).unwrap_err();
    let error = conflict.downcast_ref::<std::io::Error>().unwrap();
    #[cfg(windows)]
    assert!(matches!(error.raw_os_error(), Some(32 | 33)));
    #[cfg(unix)]
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(host.phase().unwrap(), Some(HostPhase::Committed));
    host.prepare(&guard, &release, &stage, "1.5.0", 1).unwrap();
    assert!(gate.enter().is_err());
    host.apply(&guard).unwrap();
    host.confirm_started(&guard, release.digest()).unwrap();
    assert_eq!(host.installed_release().unwrap().unwrap().digest(), release.digest());
}

#[test]
fn only_matching_health_confirmation_commits_and_obsolete_managed_files_are_removed() {
    let fixture = Fixture::new();
    let guard = fixture.guard();
    fs::write(fixture.host.root.join("user-data.txt"), b"keep").unwrap();
    let (first, stage) = fixture.release(1, &[("NearDesk.exe", b"one"), ("old.dll", b"old")]);
    fixture
        .host
        .prepare(&guard, &first, &stage, "1.5.0", 1)
        .unwrap();
    assert_eq!(fixture.host.phase().unwrap(), Some(HostPhase::Prepared));
    fixture.host.apply(&guard).unwrap();
    assert_eq!(
        fixture.host.phase().unwrap(),
        Some(HostPhase::AwaitingHealth)
    );
    assert!(fixture
        .host
        .confirm_started(&guard, "wrong startup")
        .is_err());
    fixture
        .host
        .confirm_started(&guard, first.digest())
        .unwrap();
    assert!(!fixture.host.recover(&guard).unwrap());
    let (second, stage) = fixture.release(2, &[("NearDesk.exe", b"two"), ("new.dll", b"new")]);
    fixture
        .host
        .prepare(&guard, &second, &stage, "1.5.0", 1)
        .unwrap();
    fixture.host.apply(&guard).unwrap();
    assert!(!fixture.host.root.join("old.dll").exists());
    assert_eq!(
        fs::read(fixture.host.root.join("user-data.txt")).unwrap(),
        b"keep"
    );
    fixture
        .host
        .confirm_started(&guard, second.digest())
        .unwrap();
    assert!(fixture
        .host
        .prepare(&guard, &first, &stage, "1.5.0", 1)
        .is_err());
}

#[test]
fn interrupted_partial_replacement_and_failed_startup_restore_the_complete_previous_version() {
    let fixture = Fixture::new();
    fs::write(fixture.host.root.join("NearDesk.exe"), b"original exe").unwrap();
    fs::write(fixture.host.root.join("engine.dll"), b"original dll").unwrap();
    let (release, stage) = fixture.release(
        1,
        &[
            ("NearDesk.exe", b"new exe"),
            ("engine.dll", b"new dll"),
            ("extra.dll", b"new"),
        ],
    );
    {
        let guard = fixture.guard();
        fixture
            .host
            .prepare(&guard, &release, &stage, "1.5.0", 1)
            .unwrap();
        let mut journal = fixture.host.journal().unwrap().unwrap();
        journal.phase = HostPhase::Applying;
        fixture.host.save(&journal).unwrap();
        fixture
            .host
            .install_file(
                &release,
                "NearDesk.exe",
                &host_files(&release).unwrap()["NearDesk.exe"],
            )
            .unwrap();
        // Simulate process death after the first replacement, before the remaining files.
    }
    let guard = fixture.guard();
    assert!(fixture.host.recover(&guard).unwrap());
    assert_eq!(
        fs::read(fixture.host.root.join("NearDesk.exe")).unwrap(),
        b"original exe"
    );
    assert_eq!(
        fs::read(fixture.host.root.join("engine.dll")).unwrap(),
        b"original dll"
    );
    assert!(!fixture.host.root.join("extra.dll").exists());
    assert!(!fixture.host.recover(&guard).unwrap());
    let (second, stage) =
        fixture.release(2, &[("NearDesk.exe", b"second"), ("extra.dll", b"added")]);
    fixture
        .host
        .prepare(&guard, &second, &stage, "1.5.0", 1)
        .unwrap();
    fixture.host.apply(&guard).unwrap();
    assert!(fixture.host.recover(&guard).unwrap());
    assert_eq!(
        fs::read(fixture.host.root.join("NearDesk.exe")).unwrap(),
        b"original exe"
    );
    assert!(!fixture.host.root.join("extra.dll").exists());
}

#[cfg(windows)]
#[test]
fn recovery_leaves_a_matching_open_file_in_place_while_restoring_a_changed_file() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    let fixture = Fixture::new();
    let host = &fixture.host;
    let executable = host.root.join("NearDesk.exe");
    let library = host.root.join("engine.dll");
    fs::write(&library, b"old dll").unwrap();
    let guard = fixture.guard();
    let (release, stage) = fixture.release(1, &[("NearDesk.exe", b"new exe"), ("engine.dll", b"new dll")]);
    host.prepare(&guard, &release, &stage, "1.5.0", 1).unwrap();
    let mut journal = host.journal().unwrap().unwrap();
    journal.phase = HostPhase::Applying;
    host.save(&journal).unwrap();
    fs::write(&library, b"new dll").unwrap();
    let _open = fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&executable).unwrap();

    assert!(host.recover(&guard).unwrap());
    assert_eq!(fs::read(executable).unwrap(), b"baseline");
    assert_eq!(fs::read(library).unwrap(), b"old dll");
    assert_eq!(host.phase().unwrap(), Some(HostPhase::RolledBack));
}

#[test]
fn automatic_rollback_blocks_the_failed_sequence_before_admission_including_old_journals() {
    let fixture = Fixture::new();
    let guard = fixture.guard();
    let (failed, stage) = fixture.release_version(128, "1.5.123", &[("NearDesk.exe", b"payload")], None);
    let mut alternate = failed.manifest().clone();
    alternate.components[0].files[0].sha256 = sha256(b"changed package");
    let alternate = fixture.sign_release(&alternate);
    assert_ne!(failed.digest(), alternate.digest());
    assert!(!fixture.host.quarantines_candidate(&failed).unwrap());
    fixture.host.prepare(&guard, &failed, &stage, "1.5.0", 1).unwrap();
    fixture.host.apply(&guard).unwrap();
    assert!(fixture.host.recover(&guard).unwrap());

    // Existing journals may predate the manual_rollback flag.
    let file = fixture.host.activity_directory().join("host.json");
    let mut old: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    old.as_object_mut().unwrap().remove("manual_rollback");
    fs::write(&file, serde_json::to_vec(&old).unwrap()).unwrap();

    for release in [&failed, &alternate] {
        assert!(fixture.host.quarantines_candidate(release).unwrap());
        assert!(fixture.host.prepare(&guard, release, &stage, "1.5.0", 1).is_err());
    }
    let (newer, stage) = fixture.release_version(129, "1.5.124", &[("NearDesk.exe", b"new payload")], None);
    assert!(!fixture.host.quarantines_candidate(&newer).unwrap());
    fixture.host.prepare(&guard, &newer, &stage, "1.5.0", 1).unwrap();
    fixture.host.apply(&guard).unwrap();
    fixture.host.confirm_started(&guard, newer.digest()).unwrap();
    assert_eq!(fixture.host.installed_version().unwrap(), "1.5.124");
}

#[test]
fn corrupted_candidate_or_foreign_guard_cannot_change_the_installation() {
    let fixture = Fixture::new();
    fs::write(fixture.host.root.join("NearDesk.exe"), b"original").unwrap();
    let (release, stage) = fixture.release(1, &[("NearDesk.exe", b"next")]);
    let other = ActivityGate::open(&fixture.root.join("different installation"))
        .unwrap()
        .quiesce()
        .unwrap();
    assert!(fixture
        .host
        .prepare(&other, &release, &stage, "1.5.0", 1)
        .is_err());
    let guard = fixture.guard();
    fixture
        .host
        .prepare(&guard, &release, &stage, "1.5.0", 1)
        .unwrap();
    fs::write(
        fixture
            .host
            .transaction_path(&release, "candidate", "NearDesk.exe")
            .unwrap(),
        b"bad",
    )
    .unwrap();
    assert!(fixture.host.apply(&guard).is_err());
    assert_eq!(fixture.host.phase().unwrap(), Some(HostPhase::Prepared));
    assert_eq!(
        fs::read(fixture.host.root.join("NearDesk.exe")).unwrap(),
        b"original"
    );
}

#[test]
fn corrupt_backup_keeps_recovery_pending_without_partly_restoring_files() {
    let fixture = Fixture::new();
    fs::write(fixture.host.root.join("NearDesk.exe"), b"old exe").unwrap();
    fs::write(fixture.host.root.join("engine.dll"), b"old dll").unwrap();
    let (release, stage) = fixture.release(
        1,
        &[("NearDesk.exe", b"new exe"), ("engine.dll", b"new dll")],
    );
    let guard = fixture.guard();
    fixture
        .host
        .prepare(&guard, &release, &stage, "1.5.0", 1)
        .unwrap();
    fixture.host.apply(&guard).unwrap();
    let backup = fixture
        .host
        .transaction_path(&release, "backup", "engine.dll")
        .unwrap();
    fs::write(&backup, b"corrupt").unwrap();
    assert!(fixture.host.recover(&guard).is_err());
    assert_eq!(
        fixture.host.phase().unwrap(),
        Some(HostPhase::AwaitingHealth)
    );
    assert_eq!(
        fs::read(fixture.host.root.join("NearDesk.exe")).unwrap(),
        b"new exe"
    );
    fs::write(backup, b"old dll").unwrap();
    assert!(fixture.host.recover(&guard).unwrap());
}

#[test]
fn supervisor_death_does_not_reopen_admission_into_an_unconfirmed_installation() {
    let fixture = Fixture::new();
    assert!(fixture.host.enter_operation().is_ok());
    let (release, stage) = fixture.release(1, &[("NearDesk.exe", b"new exe")]);
    {
        let guard = fixture.guard();
        assert!(fixture.host.enter_operation().is_err());
        fixture
            .host
            .prepare(&guard, &release, &stage, "1.5.0", 1)
            .unwrap();
        fixture.host.apply(&guard).unwrap();
    }
    assert!(fixture.host.enter_operation().is_err());
    {
        let guard = fixture.guard();
        fixture.host.recover(&guard).unwrap();
    }
    assert!(fixture.host.enter_operation().is_ok());
}

#[test]
fn security_floor_advances_only_after_health_and_cannot_be_lowered_by_later_releases() {
    let fixture = Fixture::new();
    let guard = fixture.guard();
    let (first, stage) = fixture.release_with_floor(1, &[("NearDesk.exe", b"one")], Some("1.5.1"));
    fixture
        .host
        .prepare(&guard, &first, &stage, "1.5.0", 1)
        .unwrap();
    fixture.host.apply(&guard).unwrap();
    fixture
        .host
        .confirm_started(&guard, first.digest())
        .unwrap();
    let (failed, stage) = fixture.release_with_floor(2, &[("NearDesk.exe", b"two")], Some("1.5.2"));
    fixture
        .host
        .prepare(&guard, &failed, &stage, "1.5.0", 1)
        .unwrap();
    fixture.host.apply(&guard).unwrap();
    assert!(fixture.host.recover(&guard).unwrap());
    assert_eq!(
        fs::read(fixture.host.root.join("NearDesk.exe")).unwrap(),
        b"one"
    );
    let (lower, stage) = fixture.release_version(3, "1.5.0", &[("NearDesk.exe", b"unsafe")], None);
    assert!(fixture
        .host
        .prepare(&guard, &lower, &stage, "1.5.0", 1)
        .is_err());
    let (next, stage) = fixture.release_with_floor(4, &[("NearDesk.exe", b"four")], Some("1.5.0"));
    fixture
        .host
        .prepare(&guard, &next, &stage, "1.5.0", 1)
        .unwrap();
    fixture.host.apply(&guard).unwrap();
    fixture.host.confirm_started(&guard, next.digest()).unwrap();
    let reopened = HostInstallation {
        root: fixture.host.root.clone(),
        state: fixture.host.state.clone(),
        platform: fixture.host.platform.clone(),
        public_key: fixture.host.public_key,
    };
    assert_eq!(
        reopened
            .security_floor(&reopened.journal().unwrap().unwrap())
            .unwrap(),
        Some(Version::new(1, 5, 1))
    );
    let (lower, stage) = fixture.release_version(5, "1.5.0", &[("NearDesk.exe", b"unsafe")], None);
    assert!(reopened
        .prepare(&guard, &lower, &stage, "1.5.0", 1)
        .is_err());
}

#[test]
fn drifted_installed_files_cannot_become_a_verified_rollback_target() {
    let fixture = Fixture::new();
    let guard = fixture.guard();
    let (first, stage) = fixture.release(1, &[("NearDesk.exe", b"one")]);
    fixture
        .host
        .prepare(&guard, &first, &stage, "1.5.0", 1)
        .unwrap();
    fixture.host.apply(&guard).unwrap();
    fixture
        .host
        .confirm_started(&guard, first.digest())
        .unwrap();
    fs::write(
        fixture.host.root.join("NearDesk.exe"),
        b"unexpected modification",
    )
    .unwrap();
    let (second, stage) = fixture.release(2, &[("NearDesk.exe", b"two")]);
    assert!(fixture
        .host
        .prepare(&guard, &second, &stage, "1.5.0", 1)
        .is_err());
    assert_eq!(fixture.host.phase().unwrap(), Some(HostPhase::Committed));
}

#[test]
fn explicit_host_rollback_can_update_again_but_must_respect_the_security_floor() {
    let fixture = Fixture::new();
    let guard = fixture.guard();
    let (release, stage) = fixture.release(1, &[("NearDesk.exe", b"one")]);
    fixture
        .host
        .prepare(&guard, &release, &stage, "1.5.0", 1)
        .unwrap();
    fixture.host.apply(&guard).unwrap();
    fixture
        .host
        .confirm_started(&guard, release.digest())
        .unwrap();
    assert!(fixture.host.can_rollback().unwrap());
    assert!(fixture.host.rollback_committed(&guard, "stale").is_err());
    fixture
        .host
        .rollback_committed(&guard, release.digest())
        .unwrap();
    assert_eq!(fixture.host.installed_version().unwrap(), "1.5.0");
    assert_eq!(
        fs::read(fixture.host.root.join("NearDesk.exe")).unwrap(),
        b"baseline"
    );
    assert!(!fixture.host.can_rollback().unwrap());
    assert!(!fixture.host.quarantines_candidate(&release).unwrap());
    let mut changed = release.manifest().clone();
    changed.components[0].files[0].sha256 = sha256(b"another package at the same sequence");
    assert!(fixture.host.quarantines_candidate(&fixture.sign_release(&changed)).unwrap());
    fixture
        .host
        .prepare(&guard, &release, &stage, "1.5.0", 1)
        .unwrap();
    fixture.host.apply(&guard).unwrap();
    fixture
        .host
        .confirm_started(&guard, release.digest())
        .unwrap();
    let (secured, stage) =
        fixture.release_with_floor(2, &[("NearDesk.exe", b"two")], Some("1.5.2"));
    fixture
        .host
        .prepare(&guard, &secured, &stage, "1.5.1", 1)
        .unwrap();
    fixture.host.apply(&guard).unwrap();
    fixture
        .host
        .confirm_started(&guard, secured.digest())
        .unwrap();
    assert!(!fixture.host.can_rollback().unwrap());
    assert!(fixture
        .host
        .rollback_committed(&guard, secured.digest())
        .is_err());
    assert_eq!(
        fs::read(fixture.host.root.join("NearDesk.exe")).unwrap(),
        b"two"
    );
}

#[test]
fn peer_export_contains_only_signed_objects_and_refuses_expired_or_changed_installs() {
    let fixture = Fixture::new();
    let _guard = fixture.guard();
    let release = fixture.host.installed_release().unwrap().unwrap();
    let digest = release.digest();
    fs::write(fixture.host.root.join("user-data.txt"), b"private").unwrap();
    let export = fixture.host.export_committed(&fixture.root, digest, 1).unwrap();
    assert_eq!(fs::read(export.join("manifest.json")).unwrap(), release.bytes());
    let objects: Vec<_> = fs::read_dir(export.join("objects")).unwrap().collect();
    assert_eq!(objects.len(), 1);
    assert_eq!(fs::read(export.join("objects").join(sha256(b"baseline"))).unwrap(), b"baseline");
    assert!(!export.join("user-data.txt").exists());
    assert!(fixture.host.export_committed(&fixture.root, "different", 1).is_err());
    assert!(fixture.host.export_committed(&fixture.root, digest, release.manifest().expires_unix).is_err());
    let other = fixture.root.join("other");
    fs::create_dir(&other).unwrap();
    fs::write(fixture.host.root.join("NearDesk.exe"), b"modified").unwrap();
    assert!(fixture.host.export_committed(&other, digest, 1).is_err());
    assert!(!other.join(release.directory_name()).join("manifest.json").exists());
}

#[test]
fn committed_generation_keeps_only_its_own_transaction_material() {
    let fixture = Fixture::new();
    let guard = fixture.guard();
    let (first, stage) = fixture.release(1, &[("NearDesk.exe", b"one")]);
    fixture
        .host
        .prepare(&guard, &first, &stage, "1.5.0", 1)
        .unwrap();
    fixture.host.apply(&guard).unwrap();
    fixture
        .host
        .confirm_started(&guard, first.digest())
        .unwrap();

    let (second, stage) = fixture.release(2, &[("NearDesk.exe", b"two")]);
    fixture
        .host
        .prepare(&guard, &second, &stage, "1.5.0", 1)
        .unwrap();
    // An uncommitted transaction still needs its predecessor's material intact.
    fixture.host.prune_superseded_transactions().unwrap();
    assert!(fixture
        .host
        .transaction_path(&first, "backup", "NearDesk.exe")
        .unwrap()
        .exists());
    fixture.host.apply(&guard).unwrap();
    fixture
        .host
        .confirm_started(&guard, second.digest())
        .unwrap();

    fixture.host.prune_superseded_transactions().unwrap();
    assert!(!fixture
        .host
        .activity_directory()
        .join("transactions")
        .join(first.directory_name())
        .exists());
    assert!(fixture
        .host
        .transaction_path(&second, "backup", "NearDesk.exe")
        .unwrap()
        .exists());
    assert!(!fixture
        .host
        .transaction_path(&second, "candidate", "NearDesk.exe")
        .unwrap()
        .exists());
    // The retained backup is still the rollback material for the committed generation.
    fixture
        .host
        .rollback_committed(&guard, second.digest())
        .unwrap();
    assert_eq!(
        fixture.host.phase().unwrap(),
        Some(HostPhase::RolledBack)
    );
    assert_eq!(
        fs::read(fixture.host.root.join("NearDesk.exe")).unwrap(),
        b"one"
    );
}
