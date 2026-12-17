use super::super::{apply, mutation, wire, BLOCK_SIZE};
use super::*;

struct Fixture {
    base: PathBuf,
    local: PathBuf,
    remote: PathBuf,
    state: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let base = std::env::temp_dir().join(format!("nd-workspace-{}", uuid::Uuid::new_v4()));
        let local = base.join("local");
        let remote = base.join("remote");
        let state = base.join("state");
        for dir in [&local, &remote, &state] {
            fs::create_dir_all(dir).unwrap();
        }
        Self {
            base,
            local,
            remote,
            state,
        }
    }
    fn request(&self, mode: Mode, deletions: bool) -> Request {
        Request {
            pair_id: "fixture".into(),
            folder_id: String::new(),
            operation: String::new(),
            definition: String::new(),
            local_root: self.local.to_str().unwrap().into(),
            remote_root: self.remote.to_str().unwrap().into(),
            mode,
            deletions,
        }
    }
    fn round(&self, mode: Mode, deletions: bool) -> Report {
        let mut report = Report::default();
        run(
            &self.request(mode, deletions),
            &self.state,
            &mut Peer {
                online: true,
                fail_write: false,
            },
            &mut report,
        )
        .unwrap();
        report
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.base).unwrap();
    }
}
struct Peer {
    online: bool,
    fail_write: bool,
}
thread_local! { static INDEX_REQUESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
impl SyncPeer for Peer {
    fn folder_index(&mut self, root: &str) -> ResultType<FolderIndex> {
        INDEX_REQUESTS.set(INDEX_REQUESTS.get() + 1);
        wire::from_wire(&wire::to_wire(1, &wire::scan_wire_index(root)?))
    }
    fn read_block(&mut self, root: &str, path: &str, block: usize) -> ResultType<Vec<u8>> {
        wire::read_wire_block(root, path, block)
    }
}
impl WorkspacePeer for Peer {
    fn witnesses(&mut self, command: &Mutation) -> ResultType<Vec<Option<Tombstone>>> {
        Ok(serde_json::from_slice(&self.delta_reply(command)?)?)
    }
    fn connected(&self) -> bool {
        self.online
    }
    fn mutate(&mut self, command: &Mutation, data: &[u8]) -> ResultType<()> {
        if self.fail_write && matches!(command, Mutation::Write { .. }) {
            bail!("simulated disconnect");
        }
        mutation::receive(&serde_json::to_string(command)?, data, None).map(drop)
    }
    fn probe_block_reuse(&mut self) -> ResultType<bool> {
        self.mutate(&Mutation::Probe, &[])?;
        Ok(true)
    }
    fn delta_reply(&mut self, command: &Mutation) -> ResultType<Vec<u8>> {
        mutation::receive(&serde_json::to_string(command)?, &[], None)
    }
}
fn write(root: &Path, name: &str, data: &[u8]) {
    let file = root.join(name);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, data).unwrap();
}

#[test]
fn disconnected_index_request_cancels_the_local_scan_even_with_a_ready_reply() {
    use super::super::wire_client::SessionReplies;

    let f = Fixture::new();
    write(&f.local, "untouched", b"original");
    let session = Arc::new(SessionReplies::new());
    let owner = Arc::new(Mutex::new(Some(session.clone())));
    let mut peer = session.peer(Default::default(), Box::new(move |message| {
        let Some(base::message_proto::message::Union::FileAction(action)) = message.union else { panic!() };
        let Some(base::message_proto::file_action::Union::SyncIndexRequest(req)) = action.union else { panic!() };
        let connection = owner.lock().unwrap().take().unwrap();
        assert!(connection.route_index(wire::to_wire(req.id, &FolderIndex::default())));
    }));
    drop(session);
    let error = scan_pair(&f.request(Mode::Both, true), &mut peer).unwrap_err();
    assert_eq!(error.downcast_ref::<std::io::Error>().unwrap().kind(), std::io::ErrorKind::Interrupted);
    assert_eq!(fs::read(f.local.join("untouched")).unwrap(), b"original");
}

#[test]
fn network_index_request_precedes_the_local_scan() {
    use super::super::wire_client::SessionReplies;
    use std::sync::Arc;

    let f = Fixture::new();
    let local = f.local.clone();
    let session = Arc::new(SessionReplies::new());
    let responder = session.clone();
    let mut peer = session.peer(Default::default(), Box::new(move |message| {
        let Some(base::message_proto::message::Union::FileAction(action)) = message.union else { panic!("expected file action") };
        let Some(base::message_proto::file_action::Union::SyncIndexRequest(req)) = action.union else { panic!("expected index request") };
        assert!(req.accepts_unreadable_subtrees);
        write(&local, "created-at-dispatch", b"indexed");
        assert!(responder.route_index(wire::to_wire(req.id, &FolderIndex::default())));
    }));

    let (local, remote) = scan_pair(&f.request(Mode::Receive, false), &mut peer).unwrap();
    assert_eq!(local.files["created-at-dispatch"].size, 7);
    assert!(remote.files.is_empty());
}

#[test]
fn bulk_copy_yields_to_new_files_without_publishing_a_partial_agreement() {
    struct Arrival {
        peer: Peer,
        source: PathBuf,
        changed: bool,
    }
    impl Arrival {
        fn arrive(&mut self) {
            if !self.changed {
                write(&self.source, "late", b"arrived after scan");
                self.changed = true;
            }
        }
    }
    impl SyncPeer for Arrival {
        fn folder_index(&mut self, root: &str) -> ResultType<FolderIndex> {
            self.peer.folder_index(root)
        }
        fn read_block(&mut self, root: &str, path: &str, block: usize) -> ResultType<Vec<u8>> {
            self.arrive();
            self.peer.read_block(root, path, block)
        }
    }
    impl WorkspacePeer for Arrival {
        fn connected(&self) -> bool { true }
        fn source_changed(&self) -> bool { self.changed }
        fn witnesses(&mut self, command: &Mutation) -> ResultType<Vec<Option<Tombstone>>> {
            self.peer.witnesses(command)
        }
        fn mutate(&mut self, command: &Mutation, data: &[u8]) -> ResultType<()> {
            if matches!(command, Mutation::Write { .. }) { self.arrive(); }
            self.peer.mutate(command, data)
        }
    }

    for push in [false, true] {
        if push && !cfg!(windows) { continue; }
        let f = Fixture::new();
        let (source, dest) = if push { (&f.local, &f.remote) } else { (&f.remote, &f.local) };
        write(source, "a-old", b"old");
        fs::File::options().write(true).open(source.join("a-old")).unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_500_000_000)).unwrap();
        write(source, "z-new", &vec![7; BLOCK_SIZE + 1]);
        let mut peer = Arrival {
            peer: Peer { online: true, fail_write: false },
            source: source.clone(), changed: false,
        };
        let mut report = Report::default();
        run(&f.request(Mode::Both, true), &f.state, &mut peer, &mut report).unwrap();
        assert!(report.recheck);
        assert_eq!(report.sent + report.received, 1);
        assert_eq!(fs::read(dest.join("z-new")).unwrap(), vec![7; BLOCK_SIZE + 1]);
        assert!(!dest.join("a-old").exists());
        assert!(scan::load_index(&f.state, "agreed").unwrap().files.is_empty());
        let next = f.round(Mode::Both, true);
        assert_eq!(next.sent + next.received, 2);
        assert_eq!(fs::read(dest.join("late")).unwrap(), b"arrived after scan");
        assert_eq!(scan::load_index(&f.state, "agreed").unwrap().files.len(), 3);
    }
}

#[test]
fn central_round_converges_both_sides_and_second_round_is_idle() {
    let f = Fixture::new();
    write(&f.local, "src/left", b"local");
    write(&f.remote, "logs/right", b"remote");
    write(&f.local, "empty", b"");
    let r = f.round(Mode::Both, false);
    assert_eq!((r.sent, r.received), (2, 1));
    assert_eq!(fs::read(f.remote.join("src/left")).unwrap(), b"local");
    assert_eq!(fs::read(f.local.join("logs/right")).unwrap(), b"remote");
    INDEX_REQUESTS.set(0);
    let r = f.round(Mode::Both, false);
    assert_eq!(INDEX_REQUESTS.get(), 1);
    assert_eq!((r.sent, r.received, r.deleted), (0, 0, 0));
}

#[cfg(windows)]
#[test]
fn sync_preserves_creation_time_on_push_pull_and_replace() {
    use std::{os::windows::fs::FileTimesExt, time::UNIX_EPOCH};

    let f = Fixture::new();
    let stamp = |path: &Path, created, modified| {
        let times = fs::FileTimes::new()
            .set_created(created)
            .set_modified(modified);
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(times)
            .unwrap();
    };
    let check = |path: &Path, created, modified| {
        let meta = fs::metadata(path).unwrap();
        assert_eq!(meta.created().unwrap(), created);
        assert_eq!(meta.modified().unwrap(), modified);
    };
    let created = UNIX_EPOCH + Duration::new(1_200_000_000, 123_456_700);
    let older = UNIX_EPOCH - Duration::new(1, 100);
    let modified = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    write(&f.local, "nested/file", b"original");
    write(&f.remote, "empty", b"");
    stamp(&f.local.join("nested/file"), created, modified);
    stamp(&f.remote.join("empty"), older, modified);
    let report = f.round(Mode::Both, false);
    assert_eq!((report.sent, report.received), (1, 1));
    check(&f.remote.join("nested/file"), created, modified);
    check(&f.local.join("empty"), older, modified);

    write(&f.local, "nested/file", b"replacement");
    let later = modified + Duration::from_secs(10);
    stamp(&f.local.join("nested/file"), older, later);
    assert_eq!(f.round(Mode::Both, false).sent, 1);
    check(&f.remote.join("nested/file"), older, later);
    let idle = f.round(Mode::Both, false);
    assert_eq!((idle.sent, idle.received, idle.bytes), (0, 0, 0));
}

#[test]
fn commit_file_attributes_are_compatible_with_legacy_peers() {
    let f = Fixture::new();
    write(&f.local, "note", b"text");
    let mut source = wire::scan_wire_index(f.local.to_str().unwrap()).unwrap();
    let current = mutation::IncomingFile::from_index(&source, "note");
    let encoded = serde_json::to_vec(&current).unwrap();
    let legacy: FileIndexEntry = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(legacy, source.files["note"]);

    source.observation = None;
    let missing = mutation::IncomingFile::from_index(&source, "note");
    let old_bytes = serde_json::to_vec(&legacy).unwrap();
    assert_eq!(serde_json::to_vec(&missing).unwrap(), old_bytes);
    let decoded: mutation::IncomingFile = serde_json::from_slice(&old_bytes).unwrap();
    assert_eq!(serde_json::to_vec(&decoded).unwrap(), old_bytes);
}

#[test]
fn three_computers_converge_through_two_direct_pairs_with_independent_agreements() {
    let f = Fixture::new();
    let third = f.base.join("third");
    let second_state = f.base.join("second-pair-state");
    fs::create_dir(&third).unwrap();
    fs::create_dir(&second_state).unwrap();
    let ab = f.request(Mode::Both, false);
    let bc = Request {
        local_root: f.remote.to_str().unwrap().into(),
        remote_root: third.to_str().unwrap().into(),
        pair_id: "pair-bc".into(),
        ..f.request(Mode::Both, false)
    };
    let round = |request: &Request, state: &Path| {
        let mut report = Report::default();
        run(request, state, &mut Peer { online: true, fail_write: false }, &mut report).unwrap();
        report
    };
    write(&f.local, "team/note", b"created on A");
    write(&third, "from-c", b"only on C");
    assert_eq!(round(&ab, &f.state).sent, 1);
    let report = round(&bc, &second_state);
    assert_eq!((report.sent, report.received), (1, 1));
    assert_eq!(fs::read(third.join("team/note")).unwrap(), b"created on A");
    assert!(!scan::load_index(&f.state, "agreed").unwrap().files.contains_key("from-c"));
    assert!(scan::load_index(&second_state, "agreed").unwrap().files.contains_key("from-c"));

    write(&third, "team/note", b"edited on C while A is offline");
    assert_eq!(round(&bc, &second_state).received, 1);
    assert_eq!(round(&ab, &f.state).received, 2);
    for root in [&f.local, &f.remote, &third] {
        assert_eq!(fs::read(root.join("team/note")).unwrap(), b"edited on C while A is offline");
        assert_eq!(fs::read(root.join("from-c")).unwrap(), b"only on C");
    }
    for (request, state) in [(&ab, &f.state), (&bc, &second_state)] {
        let report = round(request, state);
        assert_eq!((report.sent, report.received, report.bytes), (0, 0, 0));
    }
}

#[test]
fn three_offline_edits_converge_and_an_unchanged_laptop_accepts_a_later_deletion() {
    let f = Fixture::new();
    let laptop = f.base.join("laptop");
    let bc_state = f.base.join("office-laptop");
    fs::create_dir(&laptop).unwrap();
    fs::create_dir(&bc_state).unwrap();
    let ab = f.request(Mode::Both, true);
    let bc = Request {
        local_root: ab.remote_root.clone(),
        remote_root: laptop.to_str().unwrap().to_owned(),
        pair_id: "office-laptop".into(),
        ..f.request(Mode::Both, true)
    };
    let round = |request: &Request, state: &Path| {
        let mut report = Report::default();
        run(request, state, &mut Peer { online: true, fail_write: false }, &mut report).unwrap();
        report
    };
    write(&f.local, "notes.txt", b"starting version");
    round(&ab, &f.state);
    round(&bc, &bc_state);
    let roots = [&f.local, &f.remote, &laptop];
    let versions: [&[u8]; 3] = [b"home edit", b"office edit", b"laptop edit"];
    let timestamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1700000000);
    for (root, version) in roots.iter().zip(versions) {
        write(root, "notes.txt", version);
        fs::File::options().write(true).open(root.join("notes.txt")).unwrap()
            .set_times(fs::FileTimes::new().set_modified(timestamp)).unwrap();
    }
    round(&ab, &f.state);
    round(&bc, &bc_state);
    round(&ab, &f.state);
    let winner = fs::read(f.local.join("notes.txt")).unwrap();
    assert!(versions.contains(&winner.as_slice()));
    let mut preserved = std::collections::HashSet::from([winner.clone()]);
    for root in roots {
        assert_eq!(fs::read(root.join("notes.txt")).unwrap(), winner);
        for entry in fs::read_dir(root).unwrap().map(Result::unwrap) {
            if entry.file_name().to_string_lossy().contains(".sync-conflict-") {
                preserved.insert(fs::read(entry.path()).unwrap());
            }
        }
    }
    assert!(versions.iter().all(|version| preserved.contains(*version)));

    fs::remove_file(f.local.join("notes.txt")).unwrap();
    // The laptop is away while the first two replicas confirm the deletion.
    for _ in 0..2 { round(&ab, &f.state); }
    assert!(!f.remote.join("notes.txt").exists());
    assert!(laptop.join("notes.txt").is_file());
    for _ in 0..2 { round(&bc, &bc_state); }
    for root in roots { assert!(!root.join("notes.txt").exists()); }
}

#[cfg(windows)]
#[test]
fn concurrent_case_edits_pick_the_same_path_in_either_connection_direction() {
    for reverse in [false, true] {
        let f = Fixture::new();
        write(&f.local, "Work/Note.txt", b"base");
        let mut request = f.request(Mode::Both, true);
        if reverse { std::mem::swap(&mut request.local_root, &mut request.remote_root); }
        let run_pair = || {
            let mut report = Report::default();
            run(&request, &f.state, &mut Peer { online: true, fail_write: false }, &mut report).unwrap();
            report
        };
        run_pair();
        for (root, leaf, dir) in [(&f.local, "note.txt", "WORK"), (&f.remote, "NOTE.txt", "work")] {
            fs::rename(root.join("Work/Note.txt"), root.join("Work").join(leaf)).unwrap();
            fs::rename(root.join("Work"), root.join(dir)).unwrap();
        }
        let result = run_pair();
        assert_eq!((result.deleted, result.held, result.conflicts), (0, 0, 0));
        for root in [&f.local, &f.remote] {
            assert!(fs::read_dir(root).unwrap().map(Result::unwrap).any(|e| e.file_name() == "WORK"));
            assert!(fs::read_dir(root.join("WORK")).unwrap().map(Result::unwrap).any(|e| e.file_name() == "NOTE.txt"));
        }
        let repeat = run_pair();
        assert_eq!((repeat.sent, repeat.received, repeat.deleted), (0, 0, 0));
    }
}

#[test]
fn one_way_modes_never_copy_destination_only_files_back() {
    for mode in [Mode::Send, Mode::Receive] {
        let f = Fixture::new();
        write(&f.local, "left", b"local");
        write(&f.remote, "right", b"remote");
        let r = f.round(mode, false);
        assert_eq!(r.sent, usize::from(mode == Mode::Send));
        assert_eq!(r.received, usize::from(mode == Mode::Receive));
        assert_eq!(f.local.join("right").exists(), mode == Mode::Receive);
        assert_eq!(f.remote.join("left").exists(), mode == Mode::Send);
        assert_eq!(scan::load_index(&f.state, "agreed").unwrap().files.len(), 1);
    }
}
#[test]
fn equal_time_conflicts_converge_and_keep_the_loser() {
    let f = Fixture::new();
    write(&f.local, "shared", b"base");
    f.round(Mode::Both, false);
    write(&f.local, "shared", b"ours");
    write(&f.remote, "shared", b"theirs");
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1700000000);
    for root in [&f.local, &f.remote] {
        fs::File::options()
            .write(true)
            .open(root.join("shared"))
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(time))
            .unwrap();
    }
    assert_eq!(f.round(Mode::Both, false).conflicts, 1);
    assert_eq!(fs::read(f.remote.join("shared")).unwrap(), b"ours");
    let copies: Vec<_> = fs::read_dir(&f.remote)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().contains(".sync-conflict-"))
        .collect();
    assert_eq!(copies.len(), 1);
    assert_eq!(fs::read(&copies[0]).unwrap(), b"theirs");
    assert_eq!(f.round(Mode::Both, false).sent, 0);
}
#[test]
fn deletion_is_opt_in_and_never_removes_an_edited_survivor() {
    let f = Fixture::new();
    write(&f.local, "x", b"base");
    f.round(Mode::Both, false);
    fs::remove_file(f.remote.join("x")).unwrap();
    assert_eq!(f.round(Mode::Both, false).sent, 1);
    fs::remove_file(f.remote.join("x")).unwrap();
    assert_eq!(f.round(Mode::Both, true).deleted, 1);
    assert!(!f.local.join("x").exists());
    write(&f.local, "x", b"base");
    f.round(Mode::Both, true);
    fs::remove_file(f.remote.join("x")).unwrap();
    write(&f.local, "x", b"edited");
    assert_eq!(f.round(Mode::Both, true).deleted, 0);
    assert_eq!(fs::read(f.remote.join("x")).unwrap(), b"edited");
}
#[test]
fn failed_round_retains_agreement_and_retry_rescans() {
    let f = Fixture::new();
    write(&f.local, "x", b"base");
    f.round(Mode::Both, false);
    let before = scan::load_index(&f.state, "agreed").unwrap();
    write(&f.local, "x", b"new");
    assert!(run(
        &f.request(Mode::Both, false),
        &f.state,
        &mut Peer {
            online: true,
            fail_write: true
        },
        &mut Report::default()
    )
    .is_err());
    assert_eq!(scan::load_index(&f.state, "agreed").unwrap(), before);
    assert_eq!(fs::read(f.remote.join("x")).unwrap(), b"base");
    f.round(Mode::Both, false);
    assert_eq!(fs::read(f.remote.join("x")).unwrap(), b"new");
}
#[test]
fn multiblock_tail_and_empty_files_roundtrip() {
    let f = Fixture::new();
    let data = vec![7u8; BLOCK_SIZE + 19];
    write(&f.remote, "big", &data);
    write(&f.remote, "empty", b"");
    assert_eq!(f.round(Mode::Receive, false).received, 2);
    assert_eq!(fs::read(f.local.join("big")).unwrap(), data);
    assert_eq!(fs::metadata(f.local.join("empty")).unwrap().len(), 0);
}

#[path = "delta_tests.rs"]
mod delta_tests;

#[test]
fn long_kdbx_conflicts_keep_two_openable_names_beyond_a_260_character_path() {
    let f = Fixture::new();
    let folder = "deep".repeat(25);
    let name = format!("{}.kdbx", "k".repeat(250));
    let sibling = format!("{}.kdbx", "k".repeat(249) + "x");
    let path = format!("{folder}/{name}");
    write(&f.local, &path, b"base");
    write(&f.local, &format!("{folder}/{sibling}"), b"independent");
    assert_eq!(f.round(Mode::Both, false).sent, 2);
    write(&f.remote, &path, b"edit from a slow clock");
    fs::File::options()
        .write(true)
        .open(f.remote.join(&path))
        .unwrap()
        .set_times(
            fs::FileTimes::new()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(3600)),
        )
        .unwrap();
    assert_eq!(f.round(Mode::Both, false).received, 1);
    assert_eq!(
        fs::read(f.local.join(&path)).unwrap(),
        b"edit from a slow clock"
    );
    write(&f.local, &path, b"version A");
    write(&f.remote, &path, b"version B");
    assert_eq!(f.round(Mode::Both, false).conflicts, 1);
    let mut versions = BTreeSet::new();
    for root in [&f.local, &f.remote] {
        for entry in fs::read_dir(root.join(&folder)).unwrap() {
            let p = entry.unwrap().path();
            assert_eq!(p.extension().unwrap(), "kdbx");
            if p.file_name().unwrap() != sibling.as_str() {
                versions.insert(fs::read(p).unwrap());
            }
        }
    }
    assert_eq!(
        versions,
        BTreeSet::from([b"version A".to_vec(), b"version B".to_vec()])
    );
    assert_eq!(f.round(Mode::Both, false).conflicts, 0);
}

#[test]
fn closed_ciphertext_trees_keep_sidecars_and_empty_directories_in_both_directions() {
    let f = Fixture::new();
    let longname = format!("go/{}", "Z".repeat(255));
    let sidecar = format!("go/gocryptfs.longname.{}", "Y".repeat(43));
    for (path, bytes) in [
        ("go/gocryptfs.conf", b"config".as_slice()),
        ("go/gocryptfs.diriv", b"iv"),
        (&longname, b"long ciphertext"),
        (&sidecar, b"shortened ciphertext"),
        (&format!("{sidecar}.name"), b"full encrypted name"),
    ] {
        write(&f.local, path, bytes);
    }
    write(&f.remote, "cm/vault.cryptomator", b"config");
    write(&f.remote, "cm/masterkey.cryptomator", b"key");
    write(
        &f.remote,
        "cm/d/AB/dir/short.c9s/name.c9s",
        b"encrypted name",
    );
    write(
        &f.remote,
        "cm/d/AB/dir/short.c9s/contents.c9r",
        b"ciphertext",
    );
    fs::create_dir_all(f.remote.join("cm/d/CD/empty")).unwrap();
    let r = f.round(Mode::Both, false);
    assert_eq!((r.sent, r.received), (5, 4));
    assert!(f.local.join("cm/d/CD/empty").is_dir());
    assert_eq!(
        fs::read(f.remote.join(longname)).unwrap(),
        b"long ciphertext"
    );
    assert_eq!(
        fs::read(f.remote.join(format!("{sidecar}.name"))).unwrap(),
        b"full encrypted name"
    );
    let left = wire::scan_wire_index(f.local.to_str().unwrap()).unwrap();
    let right = wire::scan_wire_index(f.remote.to_str().unwrap()).unwrap();
    assert_eq!(left.files, right.files);
    assert_eq!(left.vault_dirs, right.vault_dirs);

    // Different paths in the same vault may depend on one another.
    write(&f.local, "go/gocryptfs.diriv", b"changed locally");
    write(&f.remote, &sidecar, b"changed remotely");
    let mut report = Report::default();
    let error = run(
        &f.request(Mode::Both, true),
        &f.state,
        &mut Peer {
            online: true,
            fail_write: false,
        },
        &mut report,
    )
    .unwrap_err();
    assert!(error.to_string().contains("分歧"));
    assert_eq!((report.sent, report.received, report.deleted), (0, 0, 0));
    assert_eq!(
        fs::read(f.remote.join("go/gocryptfs.diriv")).unwrap(),
        b"iv"
    );
}

#[test]
fn an_unreadable_vault_member_blocks_planning_and_publication() {
    use super::super::vault::Plans;

    let empty = FolderIndex::default();
    let mut readable = FolderIndex::default();
    readable.files.insert("go/gocryptfs.conf".into(), FileIndexEntry::default());
    readable.files.insert("go/file".into(), FileIndexEntry::default());
    // A lock outside this vault does not affect its snapshot.
    readable.unreadable.insert("go-extra/locked".into());
    let plans = Plans::new(&readable, &empty, &empty, Mode::Send, false).unwrap();
    let group = &plans.groups[0];
    for path in ["go/gocryptfs.conf", "go/file", "go/newly-created"] {
        let mut locked = readable.clone();
        locked.files.remove(path);
        locked.unreadable.insert(path.into());
        for mode in [Mode::Both, Mode::Send, Mode::Receive] {
            assert!(Plans::new(&locked, &empty, &empty, mode, false).is_err());
            assert!(Plans::new(&empty, &locked, &empty, mode, true).is_err());
        }
        assert!(group.verify_staged(&readable, &locked, &empty, &empty).is_err());
        assert!(group.verify_staged(&readable, &readable, &empty, &locked).is_err());
        assert!(group.verify_complete(&locked, &locked).is_err());
    }
    let mut restic = FolderIndex::default();
    restic.files.insert("config".into(), FileIndexEntry::default());
    restic.unreadable.insert(format!("keys/{}", "a".repeat(64)));
    assert!(Plans::new(&restic, &empty, &empty, Mode::Send, false).is_err());

    let mut nested = FolderIndex::default();
    nested.files.insert("private/go/gocryptfs.conf".into(), FileIndexEntry::default());
    let mut hidden = FolderIndex::default();
    hidden.unreadable.insert("private".into());
    assert!(Plans::new(&hidden, &nested, &nested, Mode::Both, true).is_err());
    nested.unreadable = hidden.unreadable;
    assert!(wire::from_wire(&wire::to_wire(1, &nested)).is_err());
}

#[test]
fn legacy_indexes_can_sync_ordinary_files_but_cannot_attest_to_a_vault_snapshot() {
    use super::super::vault::Plans;
    let empty = FolderIndex::default();
    let mut peer = FolderIndex::default();
    peer.files.insert("note".into(), FileIndexEntry::default());
    let legacy = |index: &FolderIndex| {
        let mut message = wire::to_wire(1, index);
        message.reports_unreadable_paths = false;
        wire::from_wire(&message).unwrap()
    };
    assert!(Plans::new(&empty, &legacy(&peer), &empty, Mode::Both, false).is_ok());
    peer.vault_dirs.insert("vault".into());
    assert!(Plans::new(&empty, &legacy(&peer), &empty, Mode::Receive, false).is_err());
    peer.vault_dirs.clear();
    peer.files.insert("gocryptfs.conf".into(), FileIndexEntry::default());
    assert!(Plans::new(&empty, &legacy(&peer), &empty, Mode::Receive, false).is_err());
    assert!(Plans::new(&peer, &legacy(&empty), &empty, Mode::Send, false).is_err());
}

#[test]
fn restic_requires_one_direction_and_both_repositories_to_be_idle() {
    let f = Fixture::new();
    let key = format!("keys/{}", "a".repeat(64));
    write(&f.local, "config", b"sealed");
    write(&f.local, &key, b"key");
    write(&f.local, "data/ab/pack", b"pack");
    fs::create_dir_all(f.local.join("snapshots")).unwrap();
    fs::create_dir_all(f.local.join("locks")).unwrap();
    let attempt = |mode| {
        run(
            &f.request(mode, true),
            &f.state,
            &mut Peer {
                online: true,
                fail_write: false,
            },
            &mut Report::default(),
        )
    };
    assert!(attempt(Mode::Both)
        .unwrap_err()
        .to_string()
        .contains("单向"));
    write(&f.local, "locks/busy", b"busy");
    assert!(attempt(Mode::Send).unwrap_err().to_string().contains("锁"));
    assert!(fs::read_dir(&f.remote).unwrap().next().is_none());
    fs::remove_file(f.local.join("locks/busy")).unwrap();
    attempt(Mode::Send).unwrap();
    assert!(f.remote.join("snapshots").is_dir());
    write(&f.remote, "locks/restore", b"held");
    fs::remove_file(f.local.join("data/ab/pack")).unwrap();
    assert!(attempt(Mode::Send).is_err());
    assert!(f.remote.join("data/ab/pack").is_file());
    fs::remove_file(f.remote.join("locks/restore")).unwrap();
    assert_eq!(f.round(Mode::Send, true).deleted, 1);
    assert!(f.remote.join("data/ab").is_dir());
}

#[test]
fn failed_ciphertext_staging_and_interrupted_publication_are_retryable() {
    struct Interrupted {
        peer: Peer,
        edit_on_write: Option<PathBuf>,
        remaining_commits: Option<usize>,
    }
    impl SyncPeer for Interrupted {
        fn folder_index(&mut self, root: &str) -> ResultType<FolderIndex> {
            self.peer.folder_index(root)
        }
        fn read_block(&mut self, root: &str, path: &str, block: usize) -> ResultType<Vec<u8>> {
            self.peer.read_block(root, path, block)
        }
    }
    impl WorkspacePeer for Interrupted {
        fn witnesses(&mut self, command: &Mutation) -> ResultType<Vec<Option<Tombstone>>> {
            self.peer.witnesses(command)
        }
        fn connected(&self) -> bool {
            true
        }
        fn mutate(&mut self, command: &Mutation, data: &[u8]) -> ResultType<()> {
            if matches!(command, Mutation::Write { .. }) {
                if let Some(path) = self.edit_on_write.take() {
                    fs::write(path, b"concurrent change")?;
                }
            }
            if matches!(command, Mutation::Commit { .. }) {
                if let Some(left) = &mut self.remaining_commits {
                    if *left == 0 {
                        bail!("connection interrupted");
                    }
                    *left -= 1;
                }
            }
            self.peer.mutate(command, data)
        }
    }
    let f = Fixture::new();
    write(&f.local, "gocryptfs.conf", b"config");
    write(&f.local, "payload", b"old");
    f.round(Mode::Both, true);
    let agreed = scan::load_index(&f.state, "agreed").unwrap();
    write(&f.local, "payload", b"new");
    write(&f.local, "extra", b"new");
    write(&f.local, "transient/withdrawn", b"temporary revision");
    let mut peer = Interrupted {
        peer: Peer {
            online: true,
            fail_write: false,
        },
        edit_on_write: Some(f.local.join("gocryptfs.conf")),
        remaining_commits: None,
    };
    let request = f.request(Mode::Both, true);
    let error = run(&request, &f.state, &mut peer, &mut Report::default()).unwrap_err();
    assert!(error.to_string().contains("changed while staging"));
    assert_eq!(fs::read(f.remote.join("payload")).unwrap(), b"old");
    assert!(!f.remote.join("extra").exists());
    assert!(!f.remote.join("transient").exists());
    fs::remove_file(f.local.join("transient/withdrawn")).unwrap();
    fs::remove_dir(f.local.join("transient")).unwrap();
    peer.remaining_commits = Some(1);
    let mut partial = Report::default();
    assert!(run(&request, &f.state, &mut peer, &mut partial).is_err());
    assert_eq!(partial.sent, 1);
    assert_eq!(scan::load_index(&f.state, "agreed").unwrap(), agreed);
    assert_eq!(f.round(Mode::Both, true).sent, 2);
    assert_eq!(fs::read(f.remote.join("payload")).unwrap(), b"new");
    assert_eq!(
        fs::read(f.remote.join("gocryptfs.conf")).unwrap(),
        b"concurrent change"
    );
    assert!(fs::read_dir(&f.remote)
        .unwrap()
        .all(|e| !scan::is_reserved(e.unwrap().file_name().to_str().unwrap())));
}

#[test]
fn vault_sidecars_excluded_on_either_peer_prevent_partial_replication() {
    for mode in [Mode::Send, Mode::Receive] {
        let f = Fixture::new();
        let (source, dest) = if mode == Mode::Send {
            (&f.local, &f.remote)
        } else {
            (&f.remote, &f.local)
        };
        write(source, "vault/gocryptfs.conf", b"config");
        write(source, "vault/gocryptfs.diriv", b"iv");
        write(&f.local, ".sync-ignore", b"*.diriv");
        assert!(run(
            &f.request(mode, false),
            &f.state,
            &mut Peer {
                online: true,
                fail_write: false
            },
            &mut Report::default()
        )
        .is_err());
        assert!(!dest.join("vault/gocryptfs.conf").exists());
    }
}

#[test]
fn enabling_deletion_can_reuse_the_previous_versions_confirmed_record() {
    let f = Fixture::new();
    let request = f.request(Mode::Send, true);
    let root = f.local.canonicalize().unwrap();
    let old_key =
        serde_json::to_vec(&("peer", &root, &request.remote_root, Mode::Send, false)).unwrap();
    let old_dir = f.base.join(hex::encode(Sha256::digest(old_key)));
    fs::create_dir(&old_dir).unwrap();
    write(&f.local, "gocryptfs.conf", b"config");
    let old = wire::scan_wire_index(f.local.to_str().unwrap()).unwrap();
    scan::store_index(&old_dir, &old, "agreed").unwrap();
    migrate_agreement(&f.base, &f.state, "peer", &root, &request).unwrap();
    assert_eq!(scan::load_index(&f.state, "agreed").unwrap(), old);
    scan::store_index(&f.state, &FolderIndex::default(), "agreed").unwrap();
    migrate_agreement(&f.base, &f.state, "peer", &root, &request).unwrap();
    assert_eq!(
        scan::load_index(&f.state, "agreed").unwrap(),
        FolderIndex::default()
    );
}

#[test]
#[ignore = "uses a prepared source directory of application-generated vaults"]
fn mirror_application_fixtures() {
    let base = PathBuf::from(std::env::var_os("NEARDESK_SYNC_TEST_FIXTURES").unwrap());
    let source = base.join("source");
    let replica = base.join("replica");
    fs::create_dir(&replica).unwrap();
    let f = Fixture::new();
    let request = Request {
        local_root: source.to_str().unwrap().into(),
        remote_root: replica.to_str().unwrap().into(),
        ..f.request(Mode::Send, false)
    };
    let mut peer = Peer {
        online: true,
        fail_write: false,
    };
    let mut report = Report::default();
    run(&request, &f.state, &mut peer, &mut report).unwrap();
    assert!(report.sent > 0);
    let mut idle = Report::default();
    run(&request, &f.state, &mut peer, &mut idle).unwrap();
    assert_eq!((idle.sent, idle.received, idle.deleted), (0, 0, 0));
}

#[test]
fn commit_rejects_partial_corruption_and_destination_changed_after_scan() {
    let f = Fixture::new();
    write(&f.local, "x", b"base");
    write(&f.remote, "x", b"good");
    let old = wire::scan_wire_index(f.local.to_str().unwrap())
        .unwrap()
        .files["x"]
        .clone();
    let source = wire::scan_wire_index(f.remote.to_str().unwrap()).unwrap();
    let tag = "0123456789abcdef0123456789abcdef";
    let commit = Mutation::Commit {
        root: f.local.to_str().unwrap().into(),
        path: "x".into(),
        tag: tag.into(),
        stage: None,
        expected: Some(old),
        incoming: mutation::IncomingFile::from_index(&source, "x"),
        conflict: false,
    };
    apply::write_block(&f.local.join("x"), tag, 0, b"evil", 4).unwrap();
    assert!(mutation::apply(&commit, &[]).is_err());
    apply::write_block(&f.local.join("x"), tag, 0, b"good", 4).unwrap();
    write(&f.local, "x", b"edit");
    assert!(mutation::apply(&commit, &[]).is_err());
    assert_eq!(fs::read(f.local.join("x")).unwrap(), b"edit");
}
#[test]
fn disconnected_peer_and_overlapping_root_are_rejected_before_mutations() {
    let f = Fixture::new();
    write(&f.local, "x", b"keep");
    assert!(run(
        &f.request(Mode::Both, false),
        &f.state,
        &mut Peer {
            online: false,
            fail_write: false
        },
        &mut Report::default()
    )
    .is_err());
    let _lock = RootGuard::acquire(&f.local).unwrap();
    fs::create_dir(f.local.join("sub")).unwrap();
    assert!(RootGuard::acquire(&f.local.join("sub")).is_err());
    assert!(fs::read_dir(&f.remote).unwrap().next().is_none());
}
#[test]
fn directory_drop_collects_empty_nested_folders_and_rejects_unsafe_names() {
    let f = Fixture::new();
    fs::create_dir_all(f.local.join("a/b")).unwrap();
    write(&f.local, "file", b"x");
    let mut dirs = Vec::new();
    collect_directories(&f.local, &f.local, &mut dirs).unwrap();
    assert_eq!(dirs, vec!["a", "a/b"]);
    assert!(mutation::apply(
        &Mutation::InboxDirectories {
            top: "../escape".into(),
            directories: vec![]
        },
        &[]
    )
    .is_err());
}

#[cfg(windows)]
struct Denied(PathBuf);

#[cfg(windows)]
impl Denied {
    fn read(path: PathBuf, rights: &str) -> Self {
        let denied = Self(path);
        denied.acl(&["/deny", &format!("*S-1-1-0:({rights})")]);
        denied
    }

    fn acl(&self, args: &[&str]) {
        let result = std::process::Command::new("icacls.exe")
            .arg(&self.0).args(args).output().unwrap();
        assert!(result.status.success(), "icacls failed: {result:?}");
    }
}

#[cfg(windows)]
impl Drop for Denied {
    fn drop(&mut self) {
        self.acl(&["/remove:d", "*S-1-1-0"]);
    }
}

#[test]
#[cfg(windows)]
fn denied_subtrees_preserve_history_and_allow_sibling_transfers() {
    let f = Fixture::new();
    let file = "job/images/nested/data";
    write(&f.local, file, b"original");
    write(&f.local, "job/plan", b"plan");
    fs::create_dir_all(f.local.join("job/images/empty")).unwrap();
    f.round(Mode::Both, true);
    let before = scan::load_index(&f.state, "agreed").unwrap();
    let directory = Denied::read(f.remote.join("job/images"), "RA,RD");
    let leaf = Denied::read(f.remote.join("job/plan"), "RA,RD");
    write(&f.local, "job/images/new", b"wait");
    write(&f.local, "job/images-copy/data", b"push");
    write(&f.remote, "job/log", b"pull");
    for round in 0..2 {
        let report = f.round(Mode::Both, true);
        assert_eq!(report.deleted, 0);
        assert_eq!(report.held, 2);
        assert!(report.notice.unwrap().contains("对端有 2 项"));
        assert_eq!((report.sent, report.received), if round == 0 { (1, 1) } else { (0, 0) });
        let saved = scan::load_index(&f.state, "agreed").unwrap();
        for path in [file, "job/plan", "job/images/empty", "job/images/nested"] {
            assert_eq!(saved.files.get(path), before.files.get(path));
            assert_eq!(saved.peer_observation.as_ref().unwrap().objects[path],
                before.peer_observation.as_ref().unwrap().objects[path]);
            assert!(!saved.pending_missing.contains_key(path));
        }
    }
    drop((directory, leaf));
    assert!(!f.remote.join("job/images/new").exists());
    assert_eq!(fs::read(f.local.join(file)).unwrap(), b"original");
    assert_eq!(fs::read(f.remote.join("job/images-copy/data")).unwrap(), b"push");
    assert_eq!(fs::read(f.local.join("job/log")).unwrap(), b"pull");
    let next = f.round(Mode::Both, true);
    assert_eq!((next.held, next.sent, next.deleted), (0, 1, 0));
    assert_eq!(fs::read(f.remote.join("job/images/new")).unwrap(), b"wait");
}

#[test]
#[cfg(windows)]
fn denied_local_subtree_cannot_authorize_a_one_way_delete() {
    let f = Fixture::new();
    write(&f.local, "private/sub/file", b"keep");
    f.round(Mode::Send, true);
    let deny = Denied::read(f.local.join("private"), "RD");
    write(&f.local, "visible", b"sent");
    for _ in 0..2 {
        let report = f.round(Mode::Send, true);
        assert_eq!((report.deleted, report.held), (0, 1));
        assert!(report.notice.unwrap().contains("本机有 1 项"));
        assert_eq!(fs::read(f.remote.join("private/sub/file")).unwrap(), b"keep");
        assert_eq!(fs::read(f.remote.join("visible")).unwrap(), b"sent");
    }
    drop(deny);
    assert_eq!(f.round(Mode::Send, true).held, 0);
}

#[tokio::test]
#[cfg(windows)]
async fn denied_directory_requires_subtree_support_and_an_accessible_root() {
    use base::message_proto::{file_response, message};
    let f = Fixture::new();
    write(&f.remote, "closed/old", b"old");
    write(&f.remote, "open", b"ok");
    let _deny_listing = Denied::read(f.remote.join("closed"), "RD");
    for supports in [false, true] {
        let mut replies = index_responses(1, f.remote.to_str().unwrap().into(), true, false,
            supports, true, Default::default()).await;
        let message::Union::FileResponse(response) = replies.pop().unwrap().union.unwrap()
            else { panic!("expected file response") };
        let file_response::Union::SyncIndex(index) = response.union.unwrap()
            else { panic!("expected sync index") };
        if supports {
            let decoded = wire::from_wire(&index).unwrap();
            assert!(decoded.unreadable_at("closed/old"));
            assert!(!decoded.unreadable_at("closed-other/old"));
            assert!(decoded.files.contains_key("open"));
        } else {
            assert!(!index.error.is_empty() && index.entries.is_empty());
        }
    }
    assert!(wire::scan_wire_index(f.remote.join("closed").to_str().unwrap()).is_err());
}

#[tokio::test]
#[cfg(windows)]
async fn locked_remote_files_stay_visible_to_new_clients_and_stop_legacy_scans() {
    use base::message_proto::{file_response, message};
    use std::os::windows::fs::OpenOptionsExt;

    let f = Fixture::new();
    write(&f.remote, "vault/gocryptfs.conf", b"config");
    write(&f.remote, "vault/locked", b"ciphertext");
    let held = fs::File::options().read(true).share_mode(0)
        .open(f.remote.join("vault/locked")).unwrap();
    let root = f.remote.to_str().unwrap().to_owned();
    for accepts in [false, true] {
        let message::Union::FileResponse(response) = index_responses(1, root.clone(), accepts, false, false, false, Default::default()).await.pop().unwrap().union.unwrap()
            else { panic!("expected file response") };
        let file_response::Union::SyncIndex(index) = response.union.unwrap()
            else { panic!("expected sync index") };
        if accepts {
            let decoded = wire::from_wire(&index).unwrap();
            assert!(decoded.unreadable.contains("vault/locked"));
            assert!(decoded.files.contains_key("vault/gocryptfs.conf"));
        } else {
            assert!(!index.error.is_empty());
            assert!(index.entries.is_empty());
        }
    }
    assert!(run(&f.request(Mode::Receive, true), &f.state,
        &mut Peer { online: true, fail_write: false }, &mut Report::default()).is_err());
    assert!(!f.local.join("vault").exists());
    drop(held);
    assert_eq!(f.round(Mode::Receive, true).received, 2);
}

#[tokio::test]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn workspace_ipc_transfers_binary_payloads_and_keeps_legacy_json_framing() {
    use crate::ipc::{ConnectionTmpl, Data, FS};
    let (service, cm) = tokio::io::duplex(2 * 1024 * 1024);
    let mut service = ConnectionTmpl::new(service);
    let mut cm = ConnectionTmpl::new(cm);
    let bytes = vec![255; BLOCK_SIZE];
    for binary in [false, true] {
        cm.send_workspace_reply(bytes.clone(), binary).await.unwrap();
        match service.next().await.unwrap().unwrap() {
            Data::WorkspaceReply { data } if binary => {
                assert!(data.is_empty());
                assert_eq!(&service.next_raw().await.unwrap()[..], &bytes);
            }
            Data::RawMessage(data) if !binary => assert_eq!(data, bytes),
            _ => panic!("unexpected sync IPC reply"),
        }
        for body in [&bytes[..], &[][..]] {
            let command = Data::FS(FS::WorkspaceMutation {
                id: 1, command: "write".into(), data: body.to_vec(), binary: false, sender: None,
            });
            service.send_to_cm(command, binary).await.unwrap();
            let Some(Data::FS(FS::WorkspaceMutation { data, binary: raw, .. })) = cm.next().await.unwrap()
                else { panic!("missing mutation header") };
            assert_eq!(raw, binary && !body.is_empty());
            if raw {
                assert!(data.is_empty());
                assert_eq!(&cm.next_raw().await.unwrap()[..], body);
            } else {
                assert_eq!(data, body);
            }
        }
    }
    service.send(&Data::Test).await.unwrap();
    assert!(matches!(cm.next().await.unwrap(), Some(Data::Test)));
}

#[cfg(windows)]
#[test]
fn idle_scan_worker_retirement_is_not_a_source_change() {
    use base::message_proto::{file_response, message};
    let f = Fixture::new();
    write(&f.remote, "file", b"data");
    let root = f.remote.to_str().unwrap().to_owned();
    let session: Arc<Responder> = Arc::default();
    let (stopped, retired) = std::sync::mpsc::channel();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .thread_keep_alive(Duration::from_millis(20))
        .on_thread_stop(move || { let _ = stopped.send(()); })
        .build().unwrap();
    runtime.block_on(index_responses(1, root.clone(), true, true, true, true, session.clone()));
    retired.recv_timeout(Duration::from_secs(5)).unwrap();
    let changed = || {
        let message::Union::FileResponse(response) = runtime.block_on(
            block_response(2, root.clone(), "file".into(), 0, session.clone())
        ).union.unwrap() else { panic!("missing response") };
        let file_response::Union::SyncBlock(block) = response.union.unwrap()
            else { panic!("missing block") };
        assert!(block.error.is_empty());
        block.source_changed
    };
    assert!(!changed(), "retiring a worker forced a new scan");
    write(&f.remote, "next", b"new");
    assert!(changed());
}

#[tokio::test]
async fn user_context_responses_preserve_request_ids_and_report_read_failures() {
    use base::message_proto::{file_response, message};
    let f = Fixture::new();
    write(&f.remote, "file", b"data");
    let root = f.remote.to_str().unwrap().to_owned();
    let session: Arc<Responder> = Arc::default();
    let message::Union::FileResponse(response) =
        index_responses(9000000, root.clone(), false, true, true, true, session.clone()).await.pop().unwrap().union.unwrap()
    else {
        panic!()
    };
    let file_response::Union::SyncIndex(index) = response.union.unwrap() else {
        panic!()
    };
    assert_eq!(index.id, 9000000);
    assert_eq!(index.entries.len(), 1);
    assert!(index.error.is_empty());
    write(&f.remote, "new", b"after index");
    for (path, good) in [("file", true), ("../escape", false), ("missing", false)] {
        let message::Union::FileResponse(response) =
            block_response(9000001, root.clone(), path.into(), 0, session.clone())
                .await
                .union
                .unwrap()
        else {
            panic!()
        };
        let file_response::Union::SyncBlock(block) = response.union.unwrap() else {
            panic!()
        };
        assert_eq!(block.id, 9000001);
        assert_eq!(block.error.is_empty(), good);
        if good {
            assert_eq!(&block.data[..], b"data");
            #[cfg(windows)]
            assert!(block.source_changed);
        } else {
            assert!(block.data.is_empty());
        }
    }
}

#[test]
fn peer_ignore_rule_is_not_mistaken_for_a_deletion() {
    let f = Fixture::new();
    write(&f.local, "important", b"keep");
    f.round(Mode::Both, true);
    write(&f.remote, ".sync-ignore", b"important\n*.tmp");
    write(&f.local, "only-here.tmp", b"excluded before arrival");
    write(&f.local, "unrelated", b"ordinary update");
    let mut report = Report::default();
    run(&f.request(Mode::Both,true),&f.state,&mut Peer {online:true,fail_write:false},&mut report).unwrap();
    assert_eq!(fs::read(f.remote.join("unrelated")).unwrap(), b"ordinary update");
    assert!(!f.remote.join("only-here.tmp").exists());
    assert_eq!(f.round(Mode::Both,true).held,0);
    assert_eq!(fs::read(f.local.join("important")).unwrap(),b"keep");
    assert_eq!(fs::read(f.remote.join("important")).unwrap(),b"keep");
    assert_eq!(report.deleted,0);
}

#[tokio::test]
async fn quick_drop_streams_without_overwrite_prompt_and_keeps_existing_file() {
    use base::fs::{DataSource, JobType, TransferJob};
    let f = Fixture::new();
    write(&f.local, "notes.txt", b"new content");
    write(&f.remote, "notes.txt", b"original");
    let source = f.local.join("notes.txt");
    let destination = f.remote.join("notes.txt");
    let version = hbb_common::get_version_number("1.5.34");
    assert!(upload_overwrite_detection(version, destination.to_str().unwrap()));
    let mut sender = TransferJob::new_read(7, JobType::Generic, ":quick-inbox/notes.txt".into(),
        DataSource::FilePath(source),0,true,false,upload_overwrite_detection(version, ":quick-inbox/notes.txt")).unwrap();
    let mut receiver = TransferJob::new_write(7,JobType::Generic,String::new(),DataSource::FilePath(destination.clone()),0,true,false,false);
    receiver.auto_dedup = true;
    receiver.set_files(sender.files().clone()).unwrap();
    assert!(sender.init_data_stream_for_cm().await.unwrap().is_none());
    assert!(!sender.file_is_waiting());
    for _ in 0..3 {
        match sender.read().await.unwrap() { Some(block)=>receiver.write(block).await.unwrap(), None=>break }
    }
    receiver.modify_time();
    assert_eq!(fs::read(destination).unwrap(), b"original");
    let arrivals:Vec<_>=fs::read_dir(&f.remote).unwrap().map(|e|e.unwrap().path()).filter(|p|p.file_name().unwrap().to_string_lossy().starts_with("notes-")).collect();
    assert_eq!(arrivals.len(),1);assert_eq!(fs::read(&arrivals[0]).unwrap(),b"new content");
}

#[cfg(windows)]
#[test]
fn locked_completion_record_reports_partial_progress_and_retry_finishes() {
    use std::os::windows::fs::OpenOptionsExt;

    struct LockAtVerification {
        inner: Peer,
        record: PathBuf,
        scans: usize,
        held: Option<fs::File>,
    }
    impl SyncPeer for LockAtVerification {
        fn folder_index(&mut self, root: &str) -> ResultType<FolderIndex> {
            self.scans += 1;
            if self.scans == 2 {
                self.held = Some(fs::OpenOptions::new().read(true).share_mode(0).open(&self.record)?);
            }
            self.inner.folder_index(root)
        }
        fn read_block(&mut self, root: &str, path: &str, block: usize) -> ResultType<Vec<u8>> {
            self.inner.read_block(root, path, block)
        }
    }
    impl WorkspacePeer for LockAtVerification {
        fn witnesses(&mut self, command: &Mutation) -> ResultType<Vec<Option<Tombstone>>> {
            self.inner.witnesses(command)
        }
        fn connected(&self) -> bool { true }
        fn mutate(&mut self, command: &Mutation, data: &[u8]) -> ResultType<()> {
            self.inner.mutate(command, data)
        }
    }

    let f = Fixture::new();
    write(&f.local, "data", b"old");
    f.round(Mode::Both, false);
    let previous = scan::load_index(&f.state, "agreed").unwrap();
    let record = fs::read_dir(&f.state).unwrap().next().unwrap().unwrap().path();
    let mut peer = LockAtVerification {
        inner: Peer { online: true, fail_write: false },
        record, scans: 0, held: None,
    };
    write(&f.local, "data", b"new");
    let mut report = Report::default();
    let error = run(&f.request(Mode::Both, false), &f.state, &mut peer, &mut report).unwrap_err();
    assert!(format!("{error:#}").contains("save sync completion record"));
    // Windows may surface a rename blocked by sharing as ACCESS_DENIED.
    assert!(matches!(error.downcast_ref::<std::io::Error>().unwrap().raw_os_error(), Some(5 | 32 | 33)));
    assert_eq!((report.sent, report.received), (1, 0));
    assert_eq!(fs::read(f.remote.join("data")).unwrap(), b"new");
    drop(peer);
    assert_eq!(scan::load_index(&f.state, "agreed").unwrap(), previous);
    assert_eq!(f.round(Mode::Both, false).sent, 0);
    assert_eq!(scan::load_index(&f.state, "agreed").unwrap().files, wire::scan_wire_index(f.local.to_str().unwrap()).unwrap().files);
}

#[test]
fn a_confirmed_delete_propagates_without_a_journal_proof() {
    let f = Fixture::new();
    write(&f.local, "report", b"original");
    f.round(Mode::Both, true);
    let mut agreed = scan::load_index(&f.state, "agreed").unwrap();
    agreed.observation.as_mut().unwrap().cursor = None;
    scan::store_index(&f.state, &agreed, "agreed").unwrap();
    fs::remove_file(f.local.join("report")).unwrap();
    write(&f.remote, "unrelated", b"other change");
    let held = f.round(Mode::Both, true);
    assert_eq!((held.held, held.deleted, held.received), (1, 0, 1));
    assert!(!f.local.join("report").exists());
    assert_eq!(fs::read(f.remote.join("report")).unwrap(), b"original");
    let confirmed = f.round(Mode::Both, true);
    assert_eq!(
        (confirmed.held, confirmed.deleted, confirmed.received),
        (0, 1, 0)
    );
    assert!(!f.local.join("report").exists());
    assert!(
        !f.remote.join("report").exists(),
        "the peer copy is archived and then deleted, not restored to either side"
    );
}

#[test]
fn changed_bytes_even_with_unchanged_mtime_restore_the_agreed_copy_and_preserve_changed_bytes() {
    let f = Fixture::new();
    write(&f.local, "sub/data", b"good");
    f.round(Mode::Both, false);
    let path = f.local.join("sub/data");
    let stamp = fs::metadata(&path).unwrap().modified().unwrap();
    write(&f.local, "sub/data", b"bad!");
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let result = f.round(Mode::Both, false);
    assert_eq!((result.received, result.conflicts), (1, 0));
    let versions = super::super::history::directory(&f.local).unwrap();
    assert!(fs::read_dir(versions)
        .unwrap()
        .flatten()
        .any(|v| fs::read(v.path().join("sub/data")).ok().as_deref() == Some(b"bad!")));
    assert_eq!(fs::read(f.remote.join("sub/data")).unwrap(), b"good");
}

#[test]
fn unavailable_recovery_storage_stops_before_an_overwrite() {
    let f = Fixture::new();
    write(&f.local, "doc", b"healthy");
    f.round(Mode::Both, false);
    fs::write(f.base.join(super::super::history::DIRECTORY), b"occupied").unwrap();
    write(&f.local, "doc", b"changed");
    let mut report = Report::default();
    let result = run(
        &f.request(Mode::Both, false),
        &f.state,
        &mut Peer {
            online: true,
            fail_write: false,
        },
        &mut report,
    );
    assert!(result.is_err());
    assert_eq!(report.sent, 0);
    assert_eq!(fs::read(f.remote.join("doc")).unwrap(), b"healthy");
}

#[test]
fn signed_delete_retries_preserve_a_new_file_and_reject_tampering() {
    let f = Fixture::new();
    write(&f.local, "doc", b"original");
    f.round(Mode::Both, true);
    let agreed = scan::load_index(&f.state, "agreed").unwrap();
    let source = agreed.observation.as_ref().unwrap();
    let destination = agreed.peer_observation.as_ref().unwrap();
    let base = &agreed.files["doc"];
    let binding = Binding::new(
        &protection::digest(&"receipt test").unwrap(),
        source,
        destination,
    );
    binding.register_source(&f.local).unwrap();
    binding.register(&f.remote).unwrap();
    assert!(super::super::history::available(&f.remote).is_none());
    fs::remove_file(f.local.join("doc")).unwrap();
    let chain = super::super::journal::edges(source, "doc").unwrap();
    let candidate = Candidate {
        claim: Claim {
            binding,
            path: "doc".into(),
            original: chain[0].file,
            target: destination.objects["doc"],
            content: protection::digest(&(false, base.size, &base.blocks)).unwrap(),
        },
        chain,
        replacement_directory: None,
    };
    let receipt = protection::witness(f.local.to_str().unwrap(), None, &[candidate], true)
        .unwrap()
        .pop()
        .unwrap()
        .unwrap();
    let root = f.remote.to_str().unwrap();
    let mut invalid = receipt.clone();
    invalid.signed[0] ^= 1;
    assert!(protection::remove(root, &invalid, base, false, false).is_err());
    assert_eq!(fs::read(f.remote.join("doc")).unwrap(), b"original");
    protection::remove(root, &receipt, base, false, false).unwrap();
    assert!(super::super::history::available(&f.remote).is_some());
    write(&f.remote, "doc", b"replacement");
    protection::remove(root, &receipt, base, false, false).unwrap();
    assert_eq!(fs::read(f.remote.join("doc")).unwrap(), b"replacement");
}

#[test]
fn bulk_deletions_are_rechecked_automatically_and_changed_effects_need_a_new_scan() {
    let f = Fixture::new();
    for i in 0..16 {
        write(&f.local, &format!("doc{i}"), b"old");
    }
    f.round(Mode::Both, true);
    for i in 0..16 {
        fs::remove_file(f.local.join(format!("doc{i}"))).unwrap();
    }
    let first = f.round(Mode::Both, true);
    assert!(first.recheck && first.review.is_none());
    assert_eq!((first.held, first.deleted), (16, 0));
    write(&f.local, "doc0", b"bring back");
    let changed = f.round(Mode::Both, true);
    assert!(changed.recheck && changed.review.is_none());
    assert_eq!(changed.deleted, 0);
    let done = f.round(Mode::Both, true);
    assert_eq!(done.deleted, 15);
    assert_eq!(fs::read(f.remote.join("doc0")).unwrap(), b"bring back");
    assert_eq!(f.round(Mode::Both, true).deleted, 0);
}

#[test]
fn an_empty_replaced_root_is_rebuilt_from_the_peer_without_authorizing_deletes() {
    let f = Fixture::new();
    write(&f.local, "item", b"base");
    f.round(Mode::Both, true);
    fs::rename(&f.local, f.base.join("original-volume")).unwrap();
    fs::create_dir(&f.local).unwrap();
    let mut report = Report::default();
    run(
        &f.request(Mode::Both, true),
        &f.state,
        &mut Peer {
            online: true,
            fail_write: false,
        },
        &mut report,
    )
    .unwrap();
    assert_eq!((report.deleted, report.received), (0, 1));
    assert_eq!(fs::read(f.local.join("item")).unwrap(), b"base");
    assert_eq!(fs::read(f.remote.join("item")).unwrap(), b"base");
}

#[test]
fn a_recreated_target_file_is_not_deleted_by_a_confirmed_delete() {
    let f = Fixture::new();
    write(&f.local, "item", b"base");
    f.round(Mode::Both, true);
    fs::remove_file(f.local.join("item")).unwrap();
    fs::rename(f.remote.join("item"), f.base.join("original-file")).unwrap();
    write(&f.remote, "item", b"base");
    let first = f.round(Mode::Both, true);
    assert_eq!((first.deleted, first.received, first.held), (0, 1, 0));
    assert_eq!(fs::read(f.remote.join("item")).unwrap(), b"base");
    assert_eq!(fs::read(f.local.join("item")).unwrap(), b"base");
    let idle = f.round(Mode::Both, true);
    assert_eq!((idle.deleted, idle.received, idle.sent), (0, 0, 0));
}

#[test]
fn an_undone_move_keeps_both_files_and_whole_vault_versions_open_together() {
    let f = Fixture::new();
    write(&f.local, "doc", b"document");
    write(&f.local, "private/gocryptfs.conf", b"config");
    write(&f.local, "private/gocryptfs.diriv", b"iv");
    write(&f.local, "private/payload", b"old");
    fs::create_dir(f.local.join("private/empty")).unwrap();
    f.round(Mode::Both, true);
    let outside = f.base.join("recycled");
    fs::rename(f.local.join("doc"), &outside).unwrap();
    fs::rename(outside, f.local.join("doc")).unwrap();
    write(&f.local, "private/payload", b"new");
    let result = f.round(Mode::Both, true);
    assert_eq!((result.sent, result.deleted, result.held), (1, 0, 0));
    let versions = super::super::history::directory(&f.remote).unwrap();
    assert!(fs::read_dir(versions).unwrap().flatten().any(|e| {
        let root = e.path().join("private");
        fs::read(root.join("payload")).ok().as_deref() == Some(b"old")
            && root.join("gocryptfs.conf").is_file()
            && root.join("gocryptfs.diriv").is_file()
            && root.join("empty").is_dir()
    }));
}

#[test]
fn stale_sync_partials_are_reclaimed_but_recent_ones_are_kept() {
    let f = Fixture::new();
    write(&f.local, "old.sync-partial-ab", b"x");
    write(&f.local, "new.sync-partial-ab", b"x");
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 24 * 3600);
    std::fs::File::options()
        .write(true)
        .open(f.local.join("old.sync-partial-ab"))
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(old))
        .unwrap();
    remove_stale_partials(&f.local, 0);
    assert!(!f.local.join("old.sync-partial-ab").exists());
    assert!(f.local.join("new.sync-partial-ab").exists());
}

#[path = "workspace_safety_tests.rs"]
mod safety_tests;

#[path = "directory_tests.rs"]
mod directory_tests;

#[test]
fn switching_initiator_uses_the_receivers_confirmed_agreement_after_restart() {
    use super::super::pair_agreement;
    struct Receiver<'a> {
        data: Peer,
        state: &'a Path,
        sender: WorkspaceSender,
    }
    impl SyncPeer for Receiver<'_> {
        fn folder_index(&mut self, root: &str) -> ResultType<FolderIndex> { self.data.folder_index(root) }
        fn read_block(&mut self, root: &str, path: &str, block: usize) -> ResultType<Vec<u8>> { self.data.read_block(root,path,block) }
    }
    impl WorkspacePeer for Receiver<'_> {
        fn connected(&self) -> bool { true }
        fn supports_pair_agreement(&self) -> bool { true }
        fn has_pair_agreement(&mut self, query: &Mutation) -> ResultType<bool> {
            let Mutation::PairAgreementKnown { folder, fingerprint, .. } = query else { unreachable!() };
            Ok(pair_agreement::known_at(self.state, &self.sender, folder, fingerprint)? == [1])
        }
        fn mutate(&mut self, command: &Mutation, bytes: &[u8]) -> ResultType<()> {
            match command {
                Mutation::PairAgreement { folder, root, digest, offset, total, .. } => {
                    pair_agreement::receive_at(self.state, &self.sender, folder, root, digest, *offset, *total, bytes)
                }
                _ => self.data.mutate(command,bytes),
            }
        }
        fn witnesses(&mut self, command: &Mutation) -> ResultType<Vec<Option<Tombstone>>> { self.data.witnesses(command) }
    }
    let fixture = Fixture::new();
    let b_state = fixture.base.join("state-b");
    fs::create_dir(&b_state).unwrap();
    write(&fixture.local, "keep.txt", b"unchanged");
    write(&fixture.local, "notes.txt", b"old version");
    let run_from = |reversed:bool| {
        let mut request = fixture.request(Mode::Both, true);
        let (a,b,local_state,other_state) = if reversed {
            std::mem::swap(&mut request.local_root, &mut request.remote_root);
            ("B", "A", &b_state, &fixture.state)
        } else { ("A", "B", &fixture.state, &b_state) };
        request.folder_id = "work".into();
        request.pair_id = format!("work/{b}");
        let mut receiver = Receiver { state: other_state, data: Peer { online:true, fail_write:false },
            sender: WorkspaceSender { peer:a.into(), recipient:b.into(), verified_key:None } };
        let mut report = Report::default();
        run(&request, local_state, &mut receiver, &mut report).unwrap();
        report
    };
    assert_eq!(run_from(false).sent, 2);
    assert_eq!(scan::load_index(&b_state,"agreed").unwrap().pair_id, "work/A");
    fs::remove_file(fixture.local.join("notes.txt")).unwrap();
    let first = run_from(true);
    assert!(!fixture.local.join("notes.txt").exists());
    if first.deleted == 0 { assert_eq!(run_from(false).deleted, 1); }
    assert!(!fixture.remote.join("notes.txt").exists());
    assert_eq!(fs::read(fixture.remote.join("keep.txt")).unwrap(), b"unchanged");
}
