//! The puller orchestration (task 20 S2): one round of "make my folder match the peer's".
//!
//! Everything hard — scanning, diffing, conflict copies, sparse partials, atomic landing,
//! delete propagation — already exists in S1. This module sequences it against an abstract
//! [`SyncPeer`]: ask for the peer's index, diff against mine and our last agreement, then
//! fetch exactly the missing blocks, one block per call, and land each file through the
//! S1 gates. The wire implementation of `SyncPeer` (index over the FileAction channel,
//! blocks over file-transfer jobs) plugs in without touching this logic, which is also
//! what the loopback test exploits: a `LocalPeer` standing in for the network.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use hbb_common::ResultType;

use super::ignore::IgnoreRules;
use super::scan::{self, FolderIndex};
use super::{apply, diff, BLOCK_SIZE};

/// What a folder pair looks like on the machine doing the pulling.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SyncPair {
    /// Folder on this machine.
    pub local_root: String,
    /// Label of the peer (its nearDesk id) — used in conflict-copy names and logs.
    pub peer_id: String,
    /// Folder on the peer machine.
    pub remote_root: String,
}

/// The peer half of a sync round, as the puller sees it. One call per 128 KiB block keeps
/// the seam explicit; the wire implementation batches behind it.
pub trait SyncPeer {
    fn folder_index(&mut self, remote_root: &str) -> ResultType<FolderIndex>;
    fn read_block(&mut self, remote_root: &str, path: &str, block_id: usize)
        -> ResultType<Vec<u8>>;
}

#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct SyncReport {
    pub files_pulled: usize,
    pub blocks_pulled: usize,
    pub bytes_pulled: u64,
    pub deleted: usize,
    pub conflicts: Vec<String>,
    pub errors: Vec<String>,
}

impl SyncReport {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Runs one full sync round for `pair` using `peer`. Idempotent: a converged folder
/// produces an empty report. The `"sync"`-suffix index is the fingerprint cache, the
/// `"agreed"`-suffix one the last consensus — see [`diff::diff`].
pub fn sync_folder(pair: &SyncPair, peer: &mut dyn SyncPeer, tag: &str) -> SyncReport {
    let root = Path::new(&pair.local_root);
    let mut report = SyncReport::default();
    let Ok(theirs) = peer.folder_index(&pair.remote_root) else {
        report
            .errors
            .push(format!("failed to fetch index for {}", pair.remote_root));
        return report;
    };
    let cached = scan::load_index(root, "sync");
    let rules = IgnoreRules::from_folder(root);
    let mine = scan::scan(root, Some(&cached), &rules);
    let agreement = scan::load_index(root, "agreed");
    let plan = diff::diff(&mine, &theirs, &agreement);

    for c in &plan.conflicts {
        let Ok(target) = apply::safe_join(root, &c.path) else {
            report.errors.push(format!("conflict path escapes root: {}", c.path));
            continue;
        };
        if c.winner == "theirs" {
            // The incoming copy wins; keep our loser as a conflict file before landing
            // overwrites it.
            match apply::keep_conflict_copy(&target, &pair.peer_id) {
                Ok(Some(saved)) => report
                    .conflicts
                    .push(format!("{} -> {}", c.path, saved.display())),
                Ok(None) => {} // no local copy to protect
                Err(e) => report.errors.push(format!("conflict copy {}: {e}", c.path)),
            }
        } else {
            // Our copy already won by mtime; nothing to fetch. Still record it.
            report.conflicts.push(format!("{} (kept local)", c.path));
        }
    }

    for d in &plan.local_deletes {
        match apply::apply_delete(root, d) {
            Ok(()) => report.deleted += 1,
            Err(e) => report.errors.push(format!("delete {d}: {e}")),
        }
    }

    for pull in &plan.pulls {
        match pull_file(root, &pair.remote_root, pull, peer, tag, &mut report) {
            true => report.files_pulled += 1,
            false => {
                report.errors.push(format!("incomplete pull: {}", pull.path));
                let partial = apply::partial_path(
                    &apply::safe_join(root, &pull.path).unwrap_or_else(|_| root.to_path_buf()),
                    tag,
                );
                let _ = std::fs::remove_file(partial);
            }
        }
    }

    // Bookkeeping: refresh the fingerprint cache from disk (landing changed files), and
    // on a clean round record the consensus. v1 consensus = peer's view overlaid with
    // local-only files (the peer's own round converges those); a failed round keeps the
    // old agreement so nothing is silently forgotten.
    let refreshed = scan::scan(root, None, &rules);
    let _ = scan::store_index(root, &refreshed, "sync");
    if report.ok() {
        let mut merged = theirs.clone();
        for (p, e) in refreshed.files {
            merged.files.entry(p).or_insert(e);
        }
        let _ = scan::store_index(root, &merged, "agreed");
    }
    report
}

fn pull_file(
    root: &Path,
    remote_root: &str,
    pull: &diff::Pull,
    peer: &mut dyn SyncPeer,
    tag: &str,
    report: &mut SyncReport,
) -> bool {
    let Ok(target) = apply::safe_join(root, &pull.path) else {
        return false;
    };
    let needed: HashSet<usize> = pull.needed_block_ids.iter().copied().collect();
    // Delta pulls keep the unchanged blocks from the local copy: seed the partial with
    // the current file, then overwrite only the fetched blocks on top. Without this the
    // sparse partial holds zeros where nothing was fetched and the completion hash gate
    // (which hashes the WHOLE file, as it must) can never pass.
    if needed.len() < pull.peer_blocks.len() {
        let partial = apply::partial_path(&target, tag);
        if let Some(parent) = partial.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::copy(&target, &partial);
    }
    for (id, advertised) in pull.peer_blocks.iter().enumerate() {
        if !needed.contains(&id) {
            continue;
        }
        let Ok(data) = peer.read_block(remote_root, &pull.path, id) else {
            return false;
        };
        // Digest as it arrives: a mismatch means the peer's copy changed mid-round —
        // abort the file, the next round re-diffs cleanly.
        if scan::block_hash(&data) != *advertised {
            return false;
        }
        if apply::write_block(&target, tag, id, &data, pull.size).is_err() {
            return false;
        }
        report.blocks_pulled += 1;
        report.bytes_pulled += data.len() as u64;
    }
    apply::complete(&target, tag, pull) && apply::land(&target, tag).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct LocalPeer {
        root: PathBuf,
        requests: RefCell<usize>,
    }

    impl SyncPeer for LocalPeer {
        fn folder_index(&mut self, remote_root: &str) -> ResultType<FolderIndex> {
            assert_eq!(remote_root, self.root.to_string_lossy());
            let previous = scan::load_index(&self.root, "sync");
            let rules = IgnoreRules::from_folder(&self.root);
            Ok(scan::scan(&self.root, Some(&previous), &rules))
        }

        fn read_block(
            &mut self,
            _remote_root: &str,
            path: &str,
            block_id: usize,
        ) -> ResultType<Vec<u8>> {
            *self.requests.borrow_mut() += 1;
            let file = apply::safe_join(&self.root, path)?;
            let data = std::fs::read(&file)?;
            let start = block_id * BLOCK_SIZE;
            if start >= data.len() {
                hbb_common::bail!("block past EOF");
            }
            let end = (start + BLOCK_SIZE).min(data.len());
            Ok(data[start..end].to_vec())
        }
    }

    static DIR_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let n = DIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!(
                "nd-sync-s2-{name}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn write(&self, rel: &str, contents: &[u8]) {
            let p = self.0.join(rel);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(p, contents).unwrap();
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn pair(local: &TempDir, remote: &TempDir) -> (SyncPair, LocalPeer) {
        (
            SyncPair {
                local_root: local.0.to_string_lossy().to_string(),
                peer_id: "peer-test".into(),
                remote_root: remote.0.to_string_lossy().to_string(),
            },
            LocalPeer {
                root: remote.0.clone(),
                requests: RefCell::new(0),
            },
        )
    }

    fn bump_mtime(path: &std::path::PathBuf, secs: u64) {
        let t = std::time::SystemTime::now() + std::time::Duration::from_secs(secs);
        set_mtime(path, t).unwrap();
    }

    #[cfg(windows)]
    fn set_mtime(path: &std::path::Path, t: std::time::SystemTime) -> std::io::Result<()> {
        use std::os::windows::ffi::OsStrExt;
        #[repr(C)]
        struct FileTime(i32, i32);
        let unix_offset: i64 = 11_644_473_600 * 10_000_000; // 100ns ticks between 1601 and 1970
        // FILETIME counts 100ns ticks from 1601: unix ticks PLUS the epoch distance.
        let ticks = t
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.as_nanos() as i64 / 100).saturating_add(unix_offset))
            .unwrap_or(unix_offset)
            .max(0);
        let ft = FileTime((ticks & 0xFFFF_FFFF) as i32, (ticks >> 32) as i32);
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let handle = unsafe { create_file_w(wide.as_ptr()) };
        if handle == -1 {
            return Err(std::io::Error::last_os_error());
        }
        let ok = unsafe { set_file_time(handle, &ft as *const FileTime as *const core::ffi::c_void) };
        unsafe { close_handle(handle) };
        if ok == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    #[cfg(windows)]
    unsafe fn create_file_w(name: *const u16) -> isize {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateFileW(
                name: *const u16,
                access: u32,
                share: u32,
                sa: *mut core::ffi::c_void,
                disp: u32,
                flags: u32,
                templ: *mut core::ffi::c_void,
            ) -> isize;
        }
        CreateFileW(
            name,
            0x4000_0000 | 0x8000_0000,
            0,
            std::ptr::null_mut(),
            3,
            0x80,
            std::ptr::null_mut(),
        )
    }

    #[cfg(windows)]
    unsafe fn set_file_time(h: isize, wt: *const core::ffi::c_void) -> i32 {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetFileTime(
                h: isize,
                ct: *const core::ffi::c_void,
                at: *const core::ffi::c_void,
                wt: *const core::ffi::c_void,
            ) -> i32;
        }
        SetFileTime(h, std::ptr::null(), wt, wt)
    }

    #[cfg(windows)]
    unsafe fn close_handle(h: isize) -> i32 {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CloseHandle(h: isize) -> i32;
        }
        CloseHandle(h)
    }

    #[cfg(not(windows))]
    fn set_mtime(path: &std::path::Path, t: std::time::SystemTime) -> std::io::Result<()> {
        let f = std::fs::OpenOptions::new().write(true).open(path)?;
        f.set_times(std::fs::FileTimes::new().set_accessed(t).set_modified(t))
    }

    #[test]
    fn roundtrip_converges_and_only_pulls_missing_blocks() {
        let a = TempDir::new("a");
        let b = TempDir::new("b");
        let small = vec![7u8; 100];
        let big = vec![9u8; BLOCK_SIZE * 3 + 5]; // 4 blocks
        b.write("small.txt", &small);
        b.write("big.bin", &big);
        b.write("sub/nested.txt", b"nested");

        let (p, mut peer) = pair(&a, &b);
        let r1 = sync_folder(&p, &mut peer, "t");
        assert!(r1.ok(), "{r1:?}");
        assert_eq!(r1.files_pulled, 3);
        assert_eq!(std::fs::read(a.0.join("big.bin")).unwrap(), big);
        assert_eq!(std::fs::read(a.0.join("sub/nested.txt")).unwrap(), b"nested");
        assert_eq!(r1.blocks_pulled, 4 + 1 + 1, "{r1:?}");

        // Converged: a second round is a no-op.
        let r2 = sync_folder(&p, &mut peer, "t");
        assert!(r2.ok() && r2.files_pulled == 0, "{r2:?}");

        // Change the middle block only (block 1) of big.bin on the peer.
        let mut changed = big.clone();
        changed[BLOCK_SIZE + 10] ^= 0xff;
        b.write("big.bin", &changed);
        bump_mtime(&b.0.join("big.bin"), 5);
        let before = *peer.requests.borrow();
        let r3 = sync_folder(&p, &mut peer, "t");
        assert!(r3.ok() && r3.files_pulled == 1, "{r3:?}");
        let fetched = *peer.requests.borrow() - before;
        assert!(fetched >= 1 && fetched <= 4, "fetched {fetched}");
        assert_eq!(std::fs::read(a.0.join("big.bin")).unwrap(), changed);
    }

    #[test]
    fn peer_delete_propagates_and_conflict_keeps_copy() {
        let a = TempDir::new("d-a");
        let b = TempDir::new("d-b");
        a.write("doomed.txt", b"bye");
        b.write("doomed.txt", b"bye");
        a.write("contested.txt", b"local version");
        b.write("contested.txt", b"peer version wins");
        // Writes land within one mtime tick; give the peer's copy a decisive age so
        // the never-agreed conflict resolves to "theirs" deterministically.
        bump_mtime(&b.0.join("contested.txt"), 2);
        let (p, mut peer) = pair(&a, &b);
        // Round 1 converges both existing files and records the consensus.
        let r1 = sync_folder(&p, &mut peer, "t");
        assert!(r1.ok(), "{r1:?}");
        assert_eq!(std::fs::read(a.0.join("contested.txt")).unwrap(), b"peer version wins");

        // Peer deletes doomed.txt; we have not touched ours since the agreement.
        std::fs::remove_file(b.0.join("doomed.txt")).unwrap();
        let r2 = sync_folder(&p, &mut peer, "t");
        assert!(r2.ok(), "{r2:?}");
        assert_eq!(r2.deleted, 1, "{r2:?}");
        assert!(!a.0.join("doomed.txt").exists());
    }

    #[test]
    fn conflict_leaves_loser_as_conflict_file() {
        let a = TempDir::new("c-a");
        let b = TempDir::new("c-b");
        a.write("shared.txt", b"base");
        b.write("shared.txt", b"base");
        let (p, mut peer) = pair(&a, &b);
        let r1 = sync_folder(&p, &mut peer, "t");
        // Identical content on both sides: nothing to pull, but the round records
        // the consensus that the conflict round below then diverges from.
        assert!(r1.ok() && r1.files_pulled == 0, "{r1:?}");

        // Both sides change the same file; peer's mtime is newer => peer wins,
        // our loser survives as a .sync-conflict-* copy.
        a.write("shared.txt", b"my edit");
        bump_mtime(&a.0.join("shared.txt"), 5);
        b.write("shared.txt", b"their edit");
        bump_mtime(&b.0.join("shared.txt"), 10);
        let r2 = sync_folder(&p, &mut peer, "t");
        assert!(r2.ok(), "{r2:?}");
        assert_eq!(std::fs::read(a.0.join("shared.txt")).unwrap(), b"their edit");
        let leftovers: Vec<_> = std::fs::read_dir(&a.0)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .contains(super::super::CONFLICT_MARKER)
            })
            .collect();
        assert_eq!(leftovers.len(), 1, "conflict copy must exist exactly once");
    }
}
