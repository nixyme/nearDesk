use super::*;
use crate::manifest::Envelope;
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Cursor,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let base = std::env::var_os("NEARDESK_UPDATE_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = base.join(format!(
            "neardesk-update-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(windows)]
#[test]
fn existing_read_only_lease_remains_exclusive_without_writing() {
    let temp = Temp::new();
    let path = temp.0.join("request.lock");
    fs::write(&path, b"existing lease").unwrap();
    let original = fs::metadata(&path).unwrap().permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly).unwrap();
    let acquired = Lease::acquire(&path);
    if let Ok(owner) = &acquired {
        assert!(owner.holds(&path));
        let competing = Lease::acquire(&path).err().unwrap();
        assert_eq!(competing.downcast_ref::<std::io::Error>().unwrap().raw_os_error(), Some(32));
    }
    let result = acquired.map(drop);
    fs::set_permissions(&path, original).unwrap();
    result.unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"existing lease");
    assert!(Lease::acquire(&path).is_ok());
}

fn key() -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[42; 32]).unwrap()
}
fn public_key() -> [u8; 32] {
    key().public_key().as_ref().try_into().unwrap()
}
fn manifest(sequence: u64, content: &[u8]) -> Manifest {
    Manifest {
        schema: 1,
        sequence,
        version: format!("1.5.{sequence}"),
        platform: "windows-x86_64".into(),
        expires_unix: 4_000_000_000,
        minimum_host_version: None,
        components: vec![Component {
            id: "connection-strategy".into(),
            version: format!("1.0.{sequence}"),
            kind: ComponentKind::Strategy,
            host_api: 1,
            host_version: ">=1.5.0, <2.0.0".into(),
            requires: BTreeMap::new(),
            files: vec![FileEntry {
                path: "layer.json".into(),
                sha256: sha256(content),
                size: content.len() as u64,
            }],
        }],
    }
}
fn signed(manifest: &Manifest) -> Vec<u8> {
    let payload = serde_json::to_string(manifest).unwrap();
    let signature = crate::manifest::encode_hex(key().sign(payload.as_bytes()).as_ref());
    serde_json::to_vec(&Envelope { payload, signature }).unwrap()
}
fn verified(manifest: &Manifest) -> VerifiedRelease {
    VerifiedRelease::verify_with_key(&signed(manifest), &public_key(), "windows-x86_64", 1).unwrap()
}
fn bytes_reader(bytes: &[u8]) -> Box<dyn std::io::Read> {
    Box::new(Cursor::new(bytes.to_vec()))
}

#[test]
fn resumable_objects_survive_interruption_but_corrupt_prefixes_never_stage() {
    use std::io::{self, Read};
    struct Interrupted(Cursor<Vec<u8>>);
    impl Read for Interrupted {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.0.position() == self.0.get_ref().len() as u64 {
                return Err(io::Error::other("connection lost"));
            }
            self.0.read(buffer)
        }
    }
    let temp = Temp::new();
    let store = Store::open(&temp.0).unwrap();
    let release = verified(&manifest(1, b"complete object"));
    assert!(store.stage_resumable(&release, |_, offset| {
        assert_eq!(offset, 0);
        Ok(Box::new(Interrupted(Cursor::new(b"complete ".to_vec()))))
    }).is_err());
    assert_eq!(store.staged().unwrap(), None);
    store.stage_resumable(&release, |_, offset| {
        assert_eq!(offset, 9);
        Ok(bytes_reader(b"object"))
    }).unwrap();
    store.verify_staged(&release).unwrap();

    let second = verified(&manifest(2, b"next object"));
    let part = temp.0.join(format!("objects/{}.part", sha256(b"next object")));
    fs::write(&part, b"fake ").unwrap();
    assert!(store.stage_resumable(&second, |_, offset| {
        assert_eq!(offset, 5);
        Ok(bytes_reader(b"object"))
    }).is_err());
    assert_eq!(store.staged().unwrap().unwrap().sequence, 1);
    assert!(!part.exists());
    store.stage_resumable(&second, |_, offset| {
        assert_eq!(offset, 0);
        Ok(bytes_reader(b"next object"))
    }).unwrap();
    store.verify_staged(&second).unwrap();
}

#[test]
fn resumable_staging_reports_monotonic_byte_progress() {
    let temp = Temp::new();
    let store = Store::open(&temp.0).unwrap();
    let content = b"progress payload";
    let release = verified(&manifest(3, content));
    let mut observations = Vec::new();
    store
        .stage_resumable_with_progress(
            &release,
            |_, offset| {
                assert_eq!(offset, 0);
                Ok(bytes_reader(content))
            },
            |done, total| observations.push((done, total)),
        )
        .unwrap();

    assert!(!observations.is_empty());
    let total = content.len() as u64;
    assert_eq!(observations.first().copied(), Some((0, total)));
    assert_eq!(observations.last().copied(), Some((total, total)));
    assert!(observations
        .windows(2)
        .all(|pair| pair[0].0 <= pair[1].0 && pair[0].1 == total && pair[1].1 == total));
}

#[test]
fn verifies_exact_payload_bytes_and_rejects_tampering() {
    let bytes = signed(&manifest(1, b"hello"));
    let mut envelope: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let pretty = serde_json::to_vec_pretty(&envelope).unwrap();
    assert!(VerifiedRelease::verify_with_key(&pretty, &public_key(), "windows-x86_64", 1).is_ok());
    envelope["payload"] = envelope["payload"]
        .as_str()
        .unwrap()
        .replace("1.5.1", "1.5.9")
        .into();
    assert!(VerifiedRelease::verify_with_key(
        &serde_json::to_vec(&envelope).unwrap(),
        &public_key(),
        "windows-x86_64",
        1
    )
    .is_err());
    assert!(VerifiedRelease::verify(&bytes, "windows-x86_64", 1).is_err());
}

#[test]
fn plugins_cannot_change_the_host_security_floor() {
    let mut manifest = manifest(1, b"hello");
    manifest.minimum_host_version = Some("1.5.0".into());
    assert!(VerifiedRelease::verify_with_key(
        &signed(&manifest),
        &public_key(),
        "windows-x86_64",
        1
    )
    .is_err());
    manifest.components[0].kind = ComponentKind::Host;
    manifest.components[0].id = "host".into();
    manifest.components[0].version = "1.5.1".into();
    assert!(VerifiedRelease::verify_with_key(
        &signed(&manifest),
        &public_key(),
        "windows-x86_64",
        1
    )
    .is_ok());
    manifest.minimum_host_version = Some("1.5.2".into());
    assert!(VerifiedRelease::verify_with_key(
        &signed(&manifest),
        &public_key(),
        "windows-x86_64",
        1
    )
    .is_err());
}

#[test]
fn rejects_expired_wrong_platform_unknown_fields_and_unicode_signature() {
    let bytes = signed(&manifest(1, b"hello"));
    assert!(VerifiedRelease::verify_with_key(&bytes, &public_key(), "linux-x86_64", 1).is_err());
    assert!(VerifiedRelease::verify_with_key(
        &bytes,
        &public_key(),
        "windows-x86_64",
        4_000_000_000
    )
    .is_err());
    let mut envelope: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    envelope["signature"] = "中".repeat(64).into();
    assert!(VerifiedRelease::verify_with_key(
        &serde_json::to_vec(&envelope).unwrap(),
        &public_key(),
        "windows-x86_64",
        1
    )
    .is_err());
    envelope["unknown"] = true.into();
    assert!(VerifiedRelease::verify_with_key(
        &serde_json::to_vec(&envelope).unwrap(),
        &public_key(),
        "windows-x86_64",
        1
    )
    .is_err());
}

#[test]
fn rejects_windows_path_aliases_on_every_platform() {
    for name in [
        "../evil",
        "C:evil",
        "C:/evil",
        "/abs",
        "a\\b",
        "a//b",
        "a/./b",
        "a/../b",
        "file:stream",
        "CON",
        "aux.txt",
        "LPT1.dll",
        "COM0",
        "file.",
        "file ",
        "a%2fb",
        "a?b",
        "",
    ] {
        let mut m = manifest(1, b"hello");
        m.components[0].files[0].path = name.into();
        assert!(
            VerifiedRelease::verify_with_key(&signed(&m), &public_key(), "windows-x86_64", 1)
                .is_err(),
            "{name}"
        );
    }
}

#[test]
fn rejects_case_collisions_and_directory_file_collisions() {
    for paths in [["data/A.json", "data/a.json"], ["data", "data/a.json"]] {
        let mut m = manifest(1, b"hello");
        let mut entry = m.components[0].files[0].clone();
        m.components[0].files[0].path = paths[0].into();
        entry.path = paths[1].into();
        m.components[0].files.push(entry);
        assert!(
            VerifiedRelease::verify_with_key(&signed(&m), &public_key(), "windows-x86_64", 1)
                .is_err()
        );
    }
}

#[test]
fn validates_host_and_dependency_versions() {
    let release = verified(&manifest(1, b"hello"));
    assert!(release.compatible_with("1.5.0", 1).is_ok());
    assert!(release.compatible_with("2.0.0", 1).is_err());
    assert!(release.compatible_with("1.5.0", 2).is_err());
    let mut m = manifest(1, b"hello");
    m.components[0]
        .requires
        .insert("missing".into(), ">=1.0.0".into());
    assert!(
        VerifiedRelease::verify_with_key(&signed(&m), &public_key(), "windows-x86_64", 1).is_err()
    );
}

#[test]
fn stage_is_idempotent_and_reuses_verified_unchanged_objects() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    let release = verified(&manifest(1, b"hello"));
    let path = store
        .stage(&release, |_| Ok(bytes_reader(b"hello")))
        .unwrap();
    assert_eq!(
        fs::read(path.join("connection-strategy/layer.json")).unwrap(),
        b"hello"
    );
    assert_eq!(store.active().unwrap(), None);
    store
        .stage(&release, |_| panic!("same release must not download again"))
        .unwrap();
    store
        .stage(&verified(&manifest(2, b"hello")), |_| {
            panic!("unchanged object must be reused")
        })
        .unwrap();
    assert_eq!(store.staged().unwrap().unwrap().sequence, 2);
}

#[test]
fn download_failure_preserves_previous_ready_release() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    let first = verified(&manifest(1, b"old"));
    store.stage(&first, |_| Ok(bytes_reader(b"old"))).unwrap();
    let second = verified(&manifest(2, b"new"));
    assert!(store.stage(&second, |_| Err("offline".into())).is_err());
    assert_eq!(store.staged().unwrap().unwrap().sequence, 1);
    assert!(store.verify_staged(&first).is_ok());
    store.stage(&second, |_| Ok(bytes_reader(b"new"))).unwrap();
}

#[test]
fn rejects_truncated_oversized_and_wrong_hash_downloads() {
    for bad in [
        b"he".as_slice(),
        b"helloworld".as_slice(),
        b"xxxxx".as_slice(),
    ] {
        let dir = Temp::new();
        let store = Store::open(&dir.0).unwrap();
        assert!(store
            .stage(&verified(&manifest(1, b"hello")), |_| Ok(bytes_reader(bad)))
            .is_err());
        assert_eq!(store.staged().unwrap(), None);
        assert_eq!(store.active().unwrap(), None);
    }
}

#[test]
fn damaged_cache_is_redownloaded_and_stage_is_rechecked_before_activation() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    let release = verified(&manifest(1, b"hello"));
    fs::write(dir.0.join("objects").join(sha256(b"hello")), b"wrong").unwrap();
    let path = store
        .stage(&release, |_| Ok(bytes_reader(b"hello")))
        .unwrap();
    fs::write(path.join("connection-strategy/layer.json"), b"wrong").unwrap();
    assert!(store.begin_activation(&release).is_err());
    assert_eq!(store.active().unwrap(), None);
}

#[test]
fn rejects_rollback_and_same_sequence_different_content() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    store
        .stage(&verified(&manifest(2, b"hello")), |_| {
            Ok(bytes_reader(b"hello"))
        })
        .unwrap();
    for m in [manifest(1, b"hello"), manifest(2, b"changed")] {
        assert!(store
            .stage(&verified(&m), |_| panic!(
                "must reject before requesting payload"
            ))
            .is_err());
    }
}

#[test]
fn interrupted_activation_recovers_complete_previous_generation_and_quarantines_failure() {
    let dir = Temp::new();
    let first = verified(&manifest(1, b"old"));
    let second = verified(&manifest(2, b"new"));
    {
        let store = Store::open(&dir.0).unwrap();
        store.stage(&first, |_| Ok(bytes_reader(b"old"))).unwrap();
        store.begin_activation(&first).unwrap();
        store.confirm_activation(&first).unwrap();
        store.stage(&second, |_| Ok(bytes_reader(b"new"))).unwrap();
        store.begin_activation(&second).unwrap();
        assert!(store.confirm_activation(&first).is_err());
    }
    let store = Store::open(&dir.0).unwrap();
    assert!(store.recover_activation().unwrap());
    assert!(!store.recover_activation().unwrap());
    assert_eq!(store.active().unwrap().unwrap().sequence, 1);
    assert!(store.begin_activation(&second).is_err());
}

#[test]
fn initial_activation_can_rollback_to_builtins() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    let release = verified(&manifest(1, b"hello"));
    store
        .stage(&release, |_| Ok(bytes_reader(b"hello")))
        .unwrap();
    store.begin_activation(&release).unwrap();
    store.recover_activation().unwrap();
    assert_eq!(store.active().unwrap(), None);
}

#[test]
fn explicit_rollback_preserves_the_download_and_allows_updating_again() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    let first = verified(&manifest(1, b"old"));
    let second = verified(&manifest(2, b"new"));
    store.stage(&first, |_| Ok(bytes_reader(b"old"))).unwrap();
    assert!(!store.can_rollback().unwrap());
    assert_eq!(store.active().unwrap(), None);
    store.begin_activation(&first).unwrap();
    store.confirm_activation(&first).unwrap();
    store.stage(&second, |_| Ok(bytes_reader(b"new"))).unwrap();
    assert_eq!(store.active().unwrap().unwrap().sequence, 1);
    store.begin_activation(&second).unwrap();
    store.confirm_activation(&second).unwrap();
    assert!(store.rollback_active(1).is_err());
    store.rollback_active(2).unwrap();
    assert_eq!(store.active().unwrap().unwrap().sequence, 1);
    assert_eq!(store.staged().unwrap().unwrap().sequence, 2);
    assert!(!store.is_rejected(2).unwrap());
    assert!(store.automatic_candidate(true, 1).unwrap().is_none());
    assert!(!store.can_rollback().unwrap());
    store.begin_activation(&second).unwrap();
    store.confirm_activation(&second).unwrap();
    assert_eq!(store.active().unwrap().unwrap().sequence, 2);
}

#[test]
fn first_explicit_rollback_restores_builtins_without_quarantining_the_download() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    let release = verified(&manifest(1, b"hello"));
    store
        .stage(&release, |_| Ok(bytes_reader(b"hello")))
        .unwrap();
    store.begin_activation(&release).unwrap();
    store.confirm_activation(&release).unwrap();
    assert!(store.can_rollback().unwrap());
    store.rollback_active(1).unwrap();
    assert!(store.active().unwrap().is_none());
    assert!(!store.can_rollback().unwrap());
    assert!(!store.is_rejected(1).unwrap());
    store.begin_activation(&release).unwrap();
    store.confirm_activation(&release).unwrap();
}

#[test]
fn exclusive_writer_lease_is_released_when_owner_drops() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    assert!(Store::open(&dir.0).is_err());
    drop(store);
    assert!(Store::open(&dir.0).is_ok());
}

#[test]
fn read_only_processes_follow_publication_without_acquiring_write_access() {
    let dir = Temp::new();
    let writer = Store::open(&dir.0).unwrap();
    let reader = Store::view(&dir.0).unwrap();
    let release = verified(&manifest(1, b"hello"));
    writer
        .stage(&release, |_| Ok(bytes_reader(b"hello")))
        .unwrap();
    assert_eq!(reader.staged().unwrap(), writer.staged().unwrap());
    writer.begin_activation(&release).unwrap();
    let before = fs::read(dir.0.join("pending.json")).unwrap();
    assert!(reader
        .stage(&release, |_| panic!("read-only views must not download"))
        .is_err());
    assert!(reader.confirm_activation(&release).is_err());
    assert!(reader.recover_activation().is_err());
    assert!(reader.prune(&BTreeSet::new()).is_err());
    assert!(reader.reject_active(1).is_err());
    assert!(reader.rollback_active(1).is_err());
    assert_eq!(fs::read(dir.0.join("pending.json")).unwrap(), before);
    assert_eq!(reader.active().unwrap(), writer.active().unwrap());
    writer.confirm_activation(&release).unwrap();
    assert!(reader.can_rollback().unwrap());
}

#[test]
fn atomic_state_replaces_existing_file() {
    let dir = Temp::new();
    let path = dir.0.join("state.json");
    atomic_write(&path, b"long initial state").unwrap();
    atomic_write(&path, b"new").unwrap();
    assert_eq!(fs::read(path).unwrap(), b"new");
}

#[test]
fn late_failure_rolls_back_once_and_stale_reports_cannot_undo_new_release() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    for sequence in [1, 2] {
        let release = verified(&manifest(sequence, b"policy"));
        store
            .stage(&release, |_| Ok(bytes_reader(b"policy")))
            .unwrap();
        store.begin_activation(&release).unwrap();
        store.confirm_activation(&release).unwrap();
    }
    assert!(!store.reject_active(1).unwrap());
    assert!(store.reject_active(2).unwrap());
    assert!(store.is_rejected(2).unwrap());
    assert_eq!(store.active().unwrap().unwrap().sequence, 1);
    assert_eq!(store.previous().unwrap(), None);
    assert!(store.reject_active(1).unwrap());
    assert_eq!(store.active().unwrap(), None);
}

#[test]
fn signed_code_release_changes_execution_without_restarting_host() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    let slot = HotSlot::default();
    let pid = std::process::id();
    let mut retained = None;
    for sequence in [1, 2] {
        let code = wat::parse_str(format!(
            r#"(module
            (func (export "neardesk_abi") (result i32) i32.const 1)
            (func (export "encoder_mask") (param i32 i32 i32 i32) (result i32)
                i32.const {sequence}))"#
        ))
        .unwrap();
        let mut m = manifest(sequence, &code);
        m.components[0].id = "encoder-policy".into();
        m.components[0].kind = ComponentKind::WasmPlugin;
        let release = verified(&m);
        let root = store.stage(&release, |_| Ok(bytes_reader(&code))).unwrap();
        let next = HotGeneration::prepare(&root, &release, "1.5.0").unwrap();
        store.begin_activation(&release).unwrap();
        let previous = slot.replace(Some(std::sync::Arc::new(next)));
        store.confirm_activation(&release).unwrap();
        if sequence == 2 {
            retained = previous;
        }
        assert_eq!(
            slot.snapshot()
                .unwrap()
                .evaluate(EncoderInput::default())
                .unwrap(),
            sequence as u8
        );
        assert_eq!(std::process::id(), pid);
    }
    assert_eq!(
        retained.unwrap().evaluate(EncoderInput::default()).unwrap(),
        1
    );
}

#[cfg(windows)]
#[test]
fn atomic_state_waits_for_a_transient_windows_reader() {
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt, thread, time::Duration};
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    let dir = Temp::new();
    let path = dir.0.join("state.json");
    atomic_write(&path, b"previous").unwrap();
    // A reader that omits FILE_SHARE_DELETE temporarily prevents atomic replacement.
    let reader = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&path).unwrap();
    let destination = path.clone();
    let writer = thread::spawn(move || atomic_write(&destination, b"committed"));
    thread::sleep(Duration::from_millis(100));
    drop(reader);
    writer.join().unwrap().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"committed");
}

#[cfg(windows)]
#[test]
fn atomic_state_does_not_replace_a_persistently_locked_file() {
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt, time::{Duration, Instant}};
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    let dir = Temp::new();
    let path = dir.0.join("state.json");
    atomic_write(&path, b"previous").unwrap();
    let _reader = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&path).unwrap();
    let start = Instant::now();
    assert!(atomic_write(&path, b"uncommitted").is_err());
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(fs::read(&path).unwrap(), b"previous");
}

#[test]
fn automatic_updates_require_enabled_writer_and_a_newer_complete_release() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    assert!(store.automatic_candidate(true, 0).unwrap().is_none());
    let release = verified(&manifest(2, b"new"));
    store.stage(&release, |_| Ok(bytes_reader(b"new"))).unwrap();
    assert!(store.automatic_candidate(false, 0).unwrap().is_none());
    assert!(store.automatic_candidate(true, 2).unwrap().is_none());
    assert!(store.automatic_candidate(true, 3).unwrap().is_none());
    assert_eq!(store.automatic_candidate(true, 1).unwrap().unwrap().digest, release.digest());
    let reader = Store::view(&dir.0).unwrap();
    assert!(reader.automatic_candidate(true, 1).unwrap().is_none());
    assert!(reader.hold_automatic_updates_through(2).is_err());
}

#[test]
fn automatic_rollback_hold_survives_restart_but_allows_a_later_release() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    let release = verified(&manifest(2, b"new"));
    store.stage(&release, |_| Ok(bytes_reader(b"new"))).unwrap();
    store.hold_automatic_updates_through(2).unwrap();
    drop(store);
    let store = Store::open(&dir.0).unwrap();
    store.hold_automatic_updates_through(1).unwrap(); // an older request cannot erase the hold
    assert!(store.automatic_candidate(true, 1).unwrap().is_none());
    assert!(!store.is_rejected(2).unwrap());
    store.begin_activation(&release).unwrap(); // explicit re-application remains possible
    store.confirm_activation(&release).unwrap();
    let later = verified(&manifest(3, b"later"));
    store.stage(&later, |_| Ok(bytes_reader(b"later"))).unwrap();
    assert_eq!(store.automatic_candidate(true, 2).unwrap().unwrap().sequence, 3);
}

#[test]
fn failed_activation_and_invalid_hold_never_schedule_an_automatic_retry() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    let release = verified(&manifest(1, b"new"));
    store.stage(&release, |_| Ok(bytes_reader(b"new"))).unwrap();
    store.begin_activation(&release).unwrap();
    store.recover_activation().unwrap();
    assert!(store.automatic_candidate(true, 0).unwrap().is_none());
    fs::write(dir.0.join("automatic-hold.json"), b"corrupt").unwrap();
    assert!(store.automatic_candidate(true, 0).is_err());
}

#[test]
fn prune_retains_reachable_generations_and_their_objects() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    let active = verified(&manifest(1, b"one"));
    let superseded = verified(&manifest(2, b"two"));
    let staged = verified(&manifest(3, b"three"));
    store.stage(&active, |_| Ok(bytes_reader(b"one"))).unwrap();
    store.begin_activation(&active).unwrap();
    store.confirm_activation(&active).unwrap();
    store.stage(&superseded, |_| Ok(bytes_reader(b"two"))).unwrap();
    store.stage(&staged, |_| Ok(bytes_reader(b"three"))).unwrap();
    store.prune(&BTreeSet::new()).unwrap();
    assert!(dir.0.join("releases").join(active.directory_name()).exists());
    assert!(!dir.0.join("releases").join(superseded.directory_name()).exists());
    assert!(dir.0.join("releases").join(staged.directory_name()).exists());
    assert!(dir.0.join("objects").join(sha256(b"one")).exists());
    assert!(!dir.0.join("objects").join(sha256(b"two")).exists());
    assert!(dir.0.join("objects").join(sha256(b"three")).exists());
    store.verify_release_files(&active).unwrap();
    store.verify_release_files(&staged).unwrap();
}

#[test]
fn prune_keeps_a_generation_pinned_by_the_caller() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    let pinned = verified(&manifest(1, b"pinned"));
    let superseded = verified(&manifest(2, b"discarded"));
    store.stage(&pinned, |_| Ok(bytes_reader(b"pinned"))).unwrap();
    store.stage(&superseded, |_| Ok(bytes_reader(b"discarded"))).unwrap();
    store.stage(&verified(&manifest(3, b"staged")), |_| Ok(bytes_reader(b"staged"))).unwrap();
    store.prune(&BTreeSet::from([pinned.digest().to_owned()])).unwrap();
    assert!(dir.0.join("releases").join(pinned.directory_name()).exists());
    assert!(dir.0.join("objects").join(sha256(b"pinned")).exists());
    assert!(!dir.0.join("releases").join(superseded.directory_name()).exists());
    assert!(!dir.0.join("objects").join(sha256(b"discarded")).exists());
}

#[test]
fn read_only_views_can_retire_replayed_sequences_before_forwarding() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    let staged = verified(&manifest(2, b"same"));
    store.stage(&staged, |_| Ok(bytes_reader(b"same"))).unwrap();
    let view = Store::view(&dir.0).unwrap();
    assert!(view.advances_seen(&staged).unwrap());
    assert!(!view.advances_seen(&verified(&manifest(1, b"older"))).unwrap());
    assert!(!view.advances_seen(&verified(&manifest(2, b"different"))).unwrap());
    assert!(view.advances_seen(&verified(&manifest(3, b"newer"))).unwrap());
}

#[test]
fn prune_removes_transfer_directories_below_the_observed_sequence() {
    let dir = Temp::new();
    let store = Store::open(&dir.0).unwrap();
    store.stage(&verified(&manifest(2, b"staged")), |_| Ok(bytes_reader(b"staged"))).unwrap();
    let write_transfer = |name: &str, sequence: u64| {
        let transfer = dir.0.join("incoming-ipc").join(name);
        fs::create_dir_all(&transfer).unwrap();
        let envelope = serde_json::json!({
            "payload": serde_json::to_string(&manifest(sequence, b"payload")).unwrap(),
            "signature": "",
        });
        fs::write(transfer.join("manifest.json"), serde_json::to_vec(&envelope).unwrap()).unwrap();
        transfer
    };
    let stale = write_transfer(&sha256(b"stale"), 1);
    let current = write_transfer(&sha256(b"current"), 3);
    store.prune(&BTreeSet::new()).unwrap();
    assert!(!stale.exists());
    assert!(current.exists());
}
