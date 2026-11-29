use super::*;
use crate::sync::{history, journal};

fn online() -> Peer {
    Peer {
        online: true,
        fail_write: false,
    }
}

#[cfg(windows)]
#[test]
fn returned_name_invalidates_only_its_old_ntfs_departure() {
    let f = Fixture::new();
    for name in ["undo", "deleted"] {
        write(&f.local, name, b"known");
    }
    let agreed = wire::scan_wire_index(f.local.to_str().unwrap())
        .unwrap()
        .observation
        .unwrap();
    fs::rename(f.local.join("undo"), f.base.join("outside")).unwrap();
    fs::rename(f.base.join("outside"), f.local.join("undo")).unwrap();
    fs::remove_file(f.local.join("deleted")).unwrap();
    let ids = agreed.objects.values().map(|id| id.1).collect();
    let changes = journal::changes(&f.local, agreed.cursor.unwrap(), &ids).unwrap();
    assert!(changes
        .removal(&journal::edges(&agreed, "deleted").unwrap())
        .is_some());
    assert!(changes
        .removal(&journal::edges(&agreed, "undo").unwrap())
        .is_none());
}

#[test]
fn first_pairing_rechecks_overlaps_and_preserves_conflicting_destination_files() {
    let f = Fixture::new();
    for i in 0..100 {
        let name = format!("note-{i}");
        write(&f.local, &name, b"source");
        write(&f.remote, &name, b"destination");
    }
    write(&f.local, "new", b"unrelated");
    let held = f.round(Mode::Send, true);
    assert_eq!((held.held, held.sent), (100, 1));
    assert_eq!(fs::read(f.remote.join("note-0")).unwrap(), b"destination");
    assert!(held.recheck && held.review.is_none());
    let done = f.round(Mode::Send, true);
    assert_eq!((done.sent, done.conflicts, done.held), (100, 100, 0));
    let versions = history::directory(&f.remote).unwrap();
    assert!(fs::read_dir(versions)
        .unwrap()
        .flatten()
        .any(|e| fs::read(e.path().join("note-99")).ok().as_deref() == Some(b"destination")));
    assert_eq!(f.round(Mode::Send, true).sent, 0);
}

#[cfg(windows)]
#[test]
fn case_only_changes_preserve_directory_identity_and_ordinary_edits() {
    for deletions in [false, true] {
        let f = Fixture::new();
        write(&f.local, "Folder/Report.txt", b"baseline");
        f.round(Mode::Both, deletions);
        let original = journal::object(&f.remote.join("Folder")).unwrap();
        fs::rename(
            f.local.join("Folder/Report.txt"),
            f.local.join("Folder/report.txt"),
        )
        .unwrap();
        fs::rename(f.local.join("Folder"), f.local.join("folder")).unwrap();
        write(
            &f.remote,
            "Folder/Report.txt",
            b"concurrent legitimate edit",
        );
        write(&f.local, "zz-other", b"other");
        let r = f.round(Mode::Both, deletions);
        assert_eq!((r.conflicts, r.held, r.deleted), (0, 0, 0));
        assert_eq!(journal::object(&f.remote.join("folder")).unwrap(), original);
        assert!(fs::read_dir(&f.remote)
            .unwrap()
            .flatten()
            .any(|e| e.file_name() == "folder"));
        assert!(fs::read_dir(f.remote.join("folder"))
            .unwrap()
            .flatten()
            .any(|e| e.file_name() == "report.txt"));
        assert_eq!(
            fs::read(f.local.join("folder/report.txt")).unwrap(),
            b"concurrent legitimate edit"
        );
        assert!(f.remote.join("zz-other").is_file());
        assert_eq!(f.round(Mode::Both, deletions).received, 0);
    }
}

#[cfg(windows)]
#[test]
fn file_to_directory_retains_the_old_file_and_syncs_unrelated_paths() {
    for deletions in [false, true] {
        let f = Fixture::new();
        write(&f.local, "item", b"old file");
        f.round(Mode::Both, deletions);
        fs::remove_file(f.local.join("item")).unwrap();
        write(&f.local, "item/new", b"child");
        write(&f.local, "zz-other", b"unrelated");
        let r = f.round(Mode::Both, deletions);
        assert!(f.remote.join("zz-other").is_file());
        if deletions {
            assert_eq!(r.held, 0);
            assert!(f.remote.join("item/new").is_file());
            let history = history::directory(&f.remote).unwrap();
            assert!(fs::read_dir(history).unwrap().flatten().any(|e| fs::read(
                e.path().join("item")
            )
            .ok()
            .as_deref()
                == Some(b"old file")));
        } else {
            assert!(r.held > 0);
            assert_eq!(fs::read(f.remote.join("item")).unwrap(), b"old file");
        }
    }
}

#[cfg(windows)]
#[test]
fn unrelated_real_deletes_do_not_reset_a_missing_files_second_scan() {
    let f = Fixture::new();
    for name in ["missing", "other1", "other2"] {
        write(&f.local, name, b"keep");
    }
    f.round(Mode::Both, true);
    let mut old = scan::load_index(&f.state, "agreed").unwrap();
    old.observation
        .as_mut()
        .unwrap()
        .pending_cursors
        .insert("missing".into(), None);
    scan::store_index(&f.state, &old, "agreed").unwrap();
    fs::remove_file(f.local.join("missing")).unwrap();
    fs::remove_file(f.local.join("other1")).unwrap();
    let first = f.round(Mode::Both, true);
    assert_eq!((first.held, first.deleted), (1, 1));
    fs::remove_file(f.local.join("other2")).unwrap();
    let second = f.round(Mode::Both, true);
    assert_eq!(
        (second.received, second.deleted, second.held),
        (0, 2, 0),
        "the second scan confirms both the untestified and the journal-proven delete"
    );
    assert!(!f.local.join("missing").exists());
    assert!(!f.remote.join("missing").exists());
}

#[test]
fn a_send_only_unproven_delete_is_confirmed_on_the_second_scan() {
    let f = Fixture::new();
    write(&f.local, "report", b"original");
    f.round(Mode::Send, true);
    let mut agreed = scan::load_index(&f.state, "agreed").unwrap();
    agreed.observation.as_mut().unwrap().cursor = None;
    scan::store_index(&f.state, &agreed, "agreed").unwrap();
    fs::remove_file(f.local.join("report")).unwrap();
    let held = f.round(Mode::Send, true);
    assert_eq!((held.held, held.deleted), (1, 0));
    assert_eq!(fs::read(f.remote.join("report")).unwrap(), b"original");
    let confirmed = f.round(Mode::Send, true);
    assert_eq!((confirmed.held, confirmed.deleted), (0, 1));
    assert!(!f.remote.join("report").exists());
}

/// An older receiver answers the index request without its protection observation.
struct LegacyPeer(Peer);
impl SyncPeer for LegacyPeer {
    fn folder_index(&mut self, root: &str) -> ResultType<FolderIndex> {
        let mut index = self.0.folder_index(root)?;
        index.observation = None;
        Ok(index)
    }
    fn read_block(&mut self, root: &str, path: &str, block: usize) -> ResultType<Vec<u8>> {
        self.0.read_block(root, path, block)
    }
}
impl WorkspacePeer for LegacyPeer {
    fn witnesses(&mut self, command: &Mutation) -> ResultType<Vec<Option<Tombstone>>> {
        self.0.witnesses(command)
    }
    fn connected(&self) -> bool {
        self.0.connected()
    }
    fn mutate(&mut self, command: &Mutation, data: &[u8]) -> ResultType<()> {
        self.0.mutate(command, data)
    }
    fn probe_block_reuse(&mut self) -> ResultType<bool> {
        self.0.probe_block_reuse()
    }
    fn delta_reply(&mut self, command: &Mutation) -> ResultType<Vec<u8>> {
        self.0.delta_reply(command)
    }
}

#[test]
fn a_peer_without_protection_holds_the_delete_and_keeps_syncing_the_rest() {
    let f = Fixture::new();
    write(&f.local, "gone", b"keep");
    f.round(Mode::Both, true);
    fs::remove_file(f.local.join("gone")).unwrap();
    write(&f.local, "added", b"new");
    for _ in 0..2 {
        let mut report = Report::default();
        run(
            &f.request(Mode::Both, true),
            &f.state,
            &mut LegacyPeer(online()),
            &mut report,
        )
        .unwrap();
        assert!(report
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("对端版本尚不能验证同步删除")));
        assert!(report.held >= 1);
        assert!(!f.local.join("gone").exists(), "the local delete must not be undone");
        assert_eq!(
            fs::read(f.remote.join("gone")).unwrap(),
            b"keep",
            "the peer copy stays until that peer can verify the deletion"
        );
        assert_eq!(
            fs::read(f.remote.join("added")).unwrap(),
            b"new",
            "other files keep syncing while the deletion is held"
        );
    }
}

#[test]
fn one_way_rechecks_suspicious_bytes_before_applying_the_configured_direction() {
    let f = Fixture::new();
    write(&f.local, "data", b"good");
    f.round(Mode::Send, true);
    let path = f.local.join("data");
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    write(&f.local, "data", b"edit");
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(time)
        .unwrap();
    let held = f.round(Mode::Send, true);
    assert_eq!((held.held, held.sent), (1, 0));
    assert_eq!(fs::read(f.remote.join("data")).unwrap(), b"good");
    assert_eq!(fs::read(&path).unwrap(), b"edit");
    assert!(held.recheck && held.review.is_none());
    assert_eq!(f.round(Mode::Send, true).sent, 1);
    assert_eq!(fs::read(f.remote.join("data")).unwrap(), b"edit");
}

#[test]
fn continuous_unrelated_edits_do_not_hold_a_stable_first_overlap() {
    let f = Fixture::new();
    write(&f.local,"log",b"initial");
    f.round(Mode::Send,true);
    write(&f.local,"conflict",b"source");
    write(&f.remote,"conflict",b"destination");
    write(&f.local,"log",b"next entry");
    let first = f.round(Mode::Send,true);
    assert!(first.recheck && first.held==1);
    assert_eq!(fs::read(f.remote.join("log")).unwrap(),b"next entry");
    write(&f.local,"log",b"another entry");
    let done = f.round(Mode::Send,true);
    assert_eq!((done.sent,done.held,done.conflicts),(2,0,1));
    assert_eq!(fs::read(f.remote.join("conflict")).unwrap(),b"source");
}

#[test]
fn one_way_destination_recreation_is_local_and_never_blocks_the_pair() {
    for mode in [Mode::Send, Mode::Receive] {
        let f = Fixture::new();
        let (source,dest) = if mode == Mode::Send { (&f.local,&f.remote) } else { (&f.remote,&f.local) };
        write(source,"same",b"old");
        f.round(mode,true);
        fs::remove_file(source.join("same")).unwrap();
        fs::rename(dest.join("same"), f.base.join("old-object")).unwrap();
        write(dest,"same",b"old");
        let done=f.round(mode,true);
        assert_eq!((done.held,done.deleted,done.sent,done.received),(0,0,0,0));
        assert!(!source.join("same").exists());
        assert_eq!(fs::read(dest.join("same")).unwrap(),b"old");
    }
}

struct DisconnectAfterFirstCommit {
    commits: usize,
}
impl SyncPeer for DisconnectAfterFirstCommit {
    fn folder_index(&mut self, root: &str) -> ResultType<FolderIndex> {
        online().folder_index(root)
    }
    fn read_block(&mut self, root: &str, path: &str, id: usize) -> ResultType<Vec<u8>> {
        online().read_block(root, path, id)
    }
}
impl WorkspacePeer for DisconnectAfterFirstCommit {
    fn witnesses(&mut self, c: &Mutation) -> ResultType<Vec<Option<Tombstone>>> {
        online().witnesses(c)
    }
    fn connected(&self) -> bool {
        true
    }
    fn mutate(&mut self, c: &Mutation, data: &[u8]) -> ResultType<()> {
        if matches!(c, Mutation::Commit { .. }) {
            if self.commits == 1 {
                bail!("disconnect after first commit");
            }
            self.commits += 1;
        }
        online().mutate(c, data)
    }
}

#[test]
fn interrupted_automatic_batch_resumes_its_unchanged_remainder_and_rechecks_edits() {
    for changed in [false, true] {
        let f = Fixture::new();
        for path in ["a", "b", "c"] {
            write(&f.local, path, b"source");
            write(&f.remote, path, b"old destination");
        }
        assert!(f.round(Mode::Send, true).recheck);
        let error = run(&f.request(Mode::Send,true), &f.state,
            &mut DisconnectAfterFirstCommit { commits: 0 }, &mut Report::default()).unwrap_err();
        assert!(format!("{error:#}").contains("disconnect after first commit"));
        assert_eq!(fs::read(f.remote.join("a")).unwrap(), b"source");
        assert_eq!(fs::read(f.remote.join("b")).unwrap(), b"old destination");
        if changed {
            write(&f.remote, "b", b"new destination edit");
            let rescan = f.round(Mode::Send,true);
            assert!(rescan.recheck && rescan.review.is_none());
            assert_eq!(rescan.sent,0);
        }
        let done = f.round(Mode::Send,true);
        assert_eq!((done.sent,done.conflicts,done.held),(2,2,0));
        let copies:Vec<_> = fs::read_dir(&f.remote).unwrap().flatten()
            .filter(|entry|entry.file_name().to_string_lossy().contains(".sync-conflict-"))
            .map(|entry|fs::read(entry.path()).unwrap()).collect();
        assert_eq!(copies.len(),3);
        assert!(copies.iter().any(|b| b == if changed { &b"new destination edit"[..] } else { &b"old destination"[..] }));
        assert_eq!(f.round(Mode::Send,true).sent,0);
    }
}

#[test]
fn vault_retry_repairs_missing_archive_entries_without_mixing_generations() {
    for recoverable in [true, false] {
        let f = Fixture::new();
        write(&f.local, "private/gocryptfs.conf", b"config");
        write(&f.local, "private/a", b"old A");
        write(&f.local, "private/b", b"old B");
        fs::create_dir_all(f.local.join("private/empty")).unwrap();
        f.round(Mode::Both, true);
        write(&f.local, "private/a", b"new A");
        write(&f.local, "private/b", b"new B");
        let err = run(
            &f.request(Mode::Both, true),
            &f.state,
            &mut DisconnectAfterFirstCommit { commits: 0 },
            &mut Report::default(),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("disconnect after first commit"));
        assert_eq!(fs::read(f.remote.join("private/a")).unwrap(), b"new A");
        assert_eq!(fs::read(f.remote.join("private/b")).unwrap(), b"old B");
        let versions = history::directory(&f.remote).unwrap();
        let saved = fs::read_dir(&versions)
            .unwrap()
            .flatten()
            .map(|e| e.path().join("private"))
            .find(|p| p.join("a").is_file())
            .unwrap();
        fs::rename(
            saved.join(if recoverable { "b" } else { "a" }),
            f.base.join("test-held-bytes"),
        )
        .unwrap();
        fs::remove_dir(saved.join("empty")).unwrap();
        let mut r = Report::default();
        let outcome = run(
            &f.request(Mode::Both, true),
            &f.state,
            &mut online(),
            &mut r,
        );
        if recoverable {
            outcome.unwrap();
            assert!(fs::read_dir(&versions).unwrap().flatten().any(|e| {
                let p = e.path().join("private");
                fs::read(p.join("a")).ok().as_deref() == Some(b"old A")
                    && fs::read(p.join("b")).ok().as_deref() == Some(b"old B")
                    && p.join("empty").is_dir()
            }));
            assert_eq!(fs::read(f.remote.join("private/b")).unwrap(), b"new B");
        } else {
            assert!(outcome.is_err());
            assert_eq!(fs::read(f.remote.join("private/b")).unwrap(), b"old B");
        }
    }
}

#[test]
fn suspicious_ciphertext_keeps_both_vaults_intact_and_allows_other_files_to_sync() {
    let f = Fixture::new();
    write(&f.local, "private/gocryptfs.conf", b"config");
    write(&f.local, "private/data", b"known");
    f.round(Mode::Both, true);
    let target = f.local.join("private/data");
    let time = fs::metadata(&target).unwrap().modified().unwrap();
    write(&f.local, "private/data", b"other");
    fs::File::options()
        .write(true)
        .open(&target)
        .unwrap()
        .set_modified(time)
        .unwrap();
    write(&f.local, "notes", b"unrelated");
    let held = f.round(Mode::Both, true);
    assert!(held.recheck && held.review.is_none());
    assert_eq!(fs::read(f.local.join("private/data")).unwrap(), b"other");
    assert_eq!(fs::read(f.remote.join("private/data")).unwrap(), b"known");
    assert!(f.remote.join("notes").is_file());
    assert_eq!(f.round(Mode::Both, true).sent, 1);
}
