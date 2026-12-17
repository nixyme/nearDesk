//! Scanning: from a folder on disk to a [`FolderIndex`], and block hashing.

pub use super::blocks::{block_hash, hash_blocks};
use hbb_common::serde_json;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::path::Path;

use super::ignore::IgnoreRules;
#[cfg(windows)]
#[path = "scan_cache.rs"]
mod scan_cache;
#[cfg(test)]
use super::BLOCK_SIZE;

/// One file as the index sees it. `blocks` is one 128-bit hash per [`BLOCK_SIZE`] chunk,
/// hex-encoded — the wire and diff format both key on these.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileIndexEntry {
    pub size: u64,
    pub mtime: u64,
    #[serde(default, deserialize_with = "deserialize_blocks")]
    pub blocks: Vec<String>,
}

/// A folder's contents, path → entry, paths `/`-separated and relative to the root.
/// BTreeMap so two indexes of the same folder serialize identically — the last-agreement
/// snapshot is compared and stored, and map-iteration order would make that flaky.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct FolderIndex {
    /// A legacy wire response cannot attest that every locked path was reported.
    #[serde(skip)]
    pub(super) legacy_wire: bool,
    #[serde(default,skip_serializing_if="String::is_empty")]
    pub pair_id: String,
    /// Deletion fingerprints recorded when the source's journal could not prove the
    /// departure. A matching fingerprint on the next healthy scan confirms the
    /// deletion, which is then signed and propagated instead of repaired.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pending_missing: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation: Option<super::journal::Observation>,
    /// Present exclusively in the coordinator's durable agreement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_observation: Option<super::journal::Observation>,
    #[serde(deserialize_with = "deserialize_files")]
    pub files: BTreeMap<String, FileIndexEntry>,
    /// Ciphertext trees can use empty directories as part of their on-disk format.
    #[serde(
        default,
        skip_serializing_if = "BTreeSet::is_empty",
        deserialize_with = "deserialize_paths"
    )]
    pub vault_dirs: BTreeSet<String>,
    /// Local-only gate for serving clients that only protect individual locked files.
    #[serde(skip)]
    pub(super) skipped_directory: bool,
    /// A path that could not be read protects itself and all its descendants on both
    /// replicas. The absence of an indexed child is not evidence of deletion.
    #[serde(
        default,
        skip_serializing_if = "BTreeSet::is_empty",
        deserialize_with = "deserialize_paths"
    )]
    pub unreadable: BTreeSet<String>,
}

fn deserialize_paths<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<BTreeSet<String>, D::Error> {
    struct Dirs;
    impl<'de> serde::de::Visitor<'de> for Dirs {
        type Value = BTreeSet<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("bounded unique ciphertext directories")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            use serde::de::Error;
            let mut dirs = BTreeSet::new();
            let mut budget = super::limits::IndexBudget::default();
            while let Some(path) = seq.next_element::<String>()? {
                budget.admit(&path, 0).map_err(A::Error::custom)?;
                super::paths::validate(&path).map_err(A::Error::custom)?;
                if !dirs.insert(path) {
                    return Err(A::Error::custom("duplicate ciphertext directory"));
                }
            }
            Ok(dirs)
        }
    }
    d.deserialize_seq(Dirs)
}

// Reject expanding collections during decoding; encoded bytes alone do not bound Vec overhead.
fn deserialize_blocks<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    struct Blocks;
    impl<'de> serde::de::Visitor<'de> for Blocks {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("bounded block digests")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            use serde::de::Error;
            let mut blocks = Vec::new();
            while let Some(block) = seq.next_element::<String>()? {
                if blocks.len() >= super::limits::MAX_BLOCKS {
                    return Err(A::Error::custom(super::limits::block_limit()));
                }
                if block.len() != 32
                    || !block.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(A::Error::custom("invalid sync block digest"));
                }
                blocks.push(block);
            }
            Ok(blocks)
        }
    }
    deserializer.deserialize_seq(Blocks)
}

fn deserialize_files<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, FileIndexEntry>, D::Error> {
    struct Files;
    impl<'de> serde::de::Visitor<'de> for Files {
        type Value = BTreeMap<String, FileIndexEntry>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("bounded unique sync files")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            use serde::de::Error;
            let mut files = BTreeMap::new();
            let mut budget = super::limits::IndexBudget::default();
            while let Some(path) = map.next_key::<String>()? {
                if files.len() >= super::limits::MAX_FILES {
                    return Err(A::Error::custom(super::limits::entry_limit()));
                }
                if files.contains_key(&path) {
                    return Err(A::Error::custom("duplicate sync file"));
                }
                super::paths::validate(&path).map_err(A::Error::custom)?;
                let entry = map.next_value::<FileIndexEntry>()?;
                budget
                    .admit(&path, entry.blocks.len() as u64)
                    .map_err(A::Error::custom)?;
                super::blocks::validate(entry.size, &entry.blocks).map_err(A::Error::custom)?;
                files.insert(path, entry);
            }
            Ok(files)
        }
    }
    deserializer.deserialize_map(Files)
}

/// Reuse hashes only for an unchanged, write-excluded NTFS file in a continuous journal.
pub fn scan(root: &Path, rules: &IgnoreRules) -> io::Result<FolderIndex> {
    scan_while(root, rules, &|| true)
}

/// The live connection or local job already carries cancellation. Consult it in
/// memory, including between blocks of a large file. Never return a partial index.
struct ScanBuffer<'a> {
    bytes: Vec<u8>,
    connected: &'a dyn Fn() -> bool,
}

impl<'a> ScanBuffer<'a> {
    fn new(connected: &'a dyn Fn() -> bool) -> Self {
        Self { bytes: vec![0; super::BLOCK_SIZE], connected }
    }

    fn check(&self) -> io::Result<()> {
        check_connected(self.connected)
    }

    fn hash(&mut self, file: &mut std::fs::File) -> io::Result<Vec<String>> {
        self.hash_with(file, hex::encode)
    }

    fn hash_with<T>(&mut self, file: &mut std::fs::File, encode: impl Fn([u8; 16]) -> T) -> io::Result<Vec<T>> {
        let connected = self.connected;
        super::blocks::hash_reader_with(file, &mut self.bytes, encode, || check_connected(connected))
    }
}

fn check_connected(connected: &dyn Fn() -> bool) -> io::Result<()> {
    if !connected() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "folder sync scan cancelled"));
    }
    Ok(())
}

pub(super) fn scan_while(root: &Path, rules: &IgnoreRules, connected: &dyn Fn() -> bool) -> io::Result<FolderIndex> {
    check_connected(connected)?;
    scan_with_window(root, rules, super::journal::window(root), &mut ScanBuffer::new(connected))
}

fn scan_with_window(root: &Path, rules: &IgnoreRules, window: Option<(super::journal::Cursor, i64)>, buffer: &mut ScanBuffer) -> io::Result<FolderIndex> {
    let mut index = FolderIndex::default();
    rules.validate()?;
    let mut observation = super::journal::Observation::start(root, window.map(|(end, _)| end))?;
    observation.ignore = rules.clone();
    index.observation = Some(observation);
    walk(
        root,
        root,
        std::fs::read_dir(root).map_err(|e| at_path(root, e))?,
        rules,
        &mut index,
        &mut super::limits::IndexBudget::default(),
        buffer,
        false,
        window,
    )?;
    buffer.check()?;
    index.validate()?;
    if index.observation.as_ref().map(|o| o.root) != Some(super::journal::object(root)?) {
        return Err(io::Error::other("sync root changed during scan"));
    }
    if let Some((end, _)) = window {
        if !super::journal::window(root).is_some_and(|(now, first)| now.journal == end.journal && first <= end.next) {
            return scan_with_window(root, rules, None, buffer);
        }
    }
    Ok(index)
}

fn walk(
    root: &Path,
    dir: &Path,
    entries: std::fs::ReadDir,
    rules: &IgnoreRules,
    index: &mut FolderIndex,
    budget: &mut super::limits::IndexBudget,
    hash_buffer: &mut ScanBuffer,
    inside_vault: bool,
    window: Option<(super::journal::Cursor, i64)>,
) -> io::Result<()> {
    let inside_vault = inside_vault || super::vault::on_disk(dir);
    if inside_vault && dir != root {
        let rel = rel_path(root, dir);
        budget.admit(&rel, 0)?;
        index.vault_dirs.insert(rel);
    }
    for entry in entries {
        hash_buffer.check()?;
        let entry = entry.map_err(|e| at_path(dir, e))?;
        let name = entry.file_name().into_string().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("non-UTF-8 sync filename in {}", dir.display()),
            )
        })?;
        let path = entry.path();
        let rel = rel_path(root, &path);
        let reserved = is_reserved(&name);
        if reserved || rules.is_ignored(&rel) {
            if let (Some(observation), Some((parent, _))) = (&mut index.observation, rel.rsplit_once('/')) {
                observation.local_children.insert(parent.into());
            }
            if inside_vault && !reserved {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(".sync-ignore excludes part of an encrypted repository: {rel}"),
                ));
            }
            continue;
        }
        super::paths::validate(&rel)?;
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if unavailable(&error) => {
                let Ok(kind) = entry.file_type() else { return Err(at_path(&path, error)) };
                if !kind.is_file() && (!kind.is_dir() || inside_vault) {
                    return Err(at_path(&path, error));
                }
                budget.admit(&rel, 0)?;
                index.skipped_directory |= kind.is_dir();
                index.unreadable.insert(rel);
                continue;
            }
            Err(error) => return Err(at_path(&path, error)),
        };
        if super::paths::is_link(&meta) || !(meta.is_dir() || meta.is_file()) {
            // Keep directory trees atomic. A skipped leaf must never look like a deletion.
            #[cfg(windows)]
            let leaf = {
                use std::os::windows::fs::MetadataExt;
                meta.file_attributes() & winapi::um::winnt::FILE_ATTRIBUTE_DIRECTORY == 0
            };
            #[cfg(not(windows))]
            let leaf = !meta.file_type().is_symlink()
                || std::fs::metadata(&path).is_ok_and(|target| target.is_file());
            if leaf && !inside_vault {
                budget.admit(&rel, 0)?;
                index.unreadable.insert(rel);
                continue;
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "sync scan cannot represent linked or special file {}",
                    path.display()
                ),
            ));
        }
        if meta.is_dir() {
            // Admit a child only after both its identity and its listing are available.
            // A root failure or a failed iterator halfway through a listing still aborts.
            let open = super::journal::object(&path)
                .and_then(|id| std::fs::read_dir(&path).map(|entries| (id, entries)));
            let (dir_id, children) = match open {
                Ok(pair) => pair,
                Err(error) if !inside_vault && unavailable(&error) => {
                    budget.admit(&rel, 0)?;
                    index.skipped_directory = true;
                    index.unreadable.insert(rel);
                    continue;
                }
                Err(error) => return Err(at_path(&path, error)),
            };
            index.observation.as_mut().unwrap().objects.insert(rel, dir_id);
            walk(root, &path, children, rules, index, budget, hash_buffer, inside_vault, window)?;
        } else {
            budget.admit(&rel, meta.len().div_ceil(super::BLOCK_SIZE as u64))?;
            // The metadata handles before and after hashing can be denied independently
            // of opening the data stream. Treat all three as a single observation.
            let mut read = || -> io::Result<_> {
                let object = super::journal::object(&path)?;
                let modified = meta.modified()?;
                #[cfg(windows)]
                let blocks = scan_cache::hashes(&path, object, window, hash_buffer)?;
                #[cfg(not(windows))]
                let blocks = hash_buffer.hash(&mut std::fs::File::open(&path)?)?;
                let after = std::fs::symlink_metadata(&path)?;
                if super::paths::is_link(&after)
                    || super::journal::object(&path)? != object
                    || after.len() != meta.len()
                    || after.modified()? != modified
                {
                    return Ok(None);
                }
                Ok(Some((object, modified, blocks)))
            };
            let (object, modified, blocks) = match read() {
                Ok(Some(observed)) => observed,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
                Err(error) if !unavailable(&error) => return Err(at_path(&path, error)),
                _ => {
                    index.unreadable.insert(rel);
                    continue;
                }
            };
            let mtime = modified.duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let observation = index.observation.as_mut().unwrap();
            observation.modified.insert(rel.clone(), (mtime.as_secs(), mtime.subsec_nanos()));
            observation.objects.insert(rel.clone(), object);
            index.files.insert(rel, FileIndexEntry { size: meta.len(), mtime: mtime.as_secs(), blocks });
        }
    }
    Ok(())
}

fn at_path(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

/// Errors a program holding a file produces when we try to read it. `ERROR_LOCK_VIOLATION`
/// (33) and `ERROR_SHARING_VIOLATION` (32) arrive as uncategorized on Windows; access
/// denied (5) covers files whose ACL forbids the scanning account.
fn unavailable(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound)
        || matches!(error.raw_os_error(), Some(32 | 33))
}

impl FolderIndex {
    pub(super) fn unreadable_at(&self, path: &str) -> bool {
        !self.unreadable.is_empty() && (self.unreadable.contains(path)
            || path.match_indices('/').any(|(i, _)| self.unreadable.contains(&path[..i])))
    }

    /// Validate persisted, local and remote indexes before they can participate in a diff.
    pub fn validate(&self) -> io::Result<()> {
        if self.pending_missing.len() > super::limits::MAX_FILES || self.pending_missing.iter().any(|(path, key)| {
            let agreed_dir = self.observation.as_ref().zip(self.peer_observation.as_ref())
                .is_some_and(|(a,b)| a.is_directory(path) && b.is_directory(path));
            !(self.files.contains_key(path) || agreed_dir) || key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit())
        }) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid missing-file evidence"));
        }
        for observation in self.observation.iter().chain(&self.peer_observation) {
            observation.validate()?;
        }
        if !self.unreadable.is_empty() && self.observation.as_ref().is_some_and(|o|
            o.objects.keys().any(|path| self.unreadable_at(path)))
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "observation inside an unreadable path"));
        }
        let mut budget = super::limits::IndexBudget::default();
        for path in &self.vault_dirs {
            budget.admit(path, 0)?;
            super::paths::validate(path)?;
            if self.files.contains_key(path) || self.unreadable_at(path)
                || path
                    .match_indices('/')
                    .any(|(i, _)| self.files.contains_key(&path[..i]))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "ciphertext directory collides with a file",
                ));
            }
        }
        for path in &self.unreadable {
            budget.admit(path, 0)?;
            super::paths::validate(path)?;
            if self.files.contains_key(path)
                || self.vault_dirs.contains(path)
                || path.match_indices('/').any(|(i, _)| {
                    self.files.contains_key(&path[..i]) || self.unreadable.contains(&path[..i])
                })
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unreadable sync path collides with an indexed entry",
                ));
            }
        }
        for (path, entry) in &self.files {
            budget.admit(path, entry.blocks.len() as u64)?;
            super::paths::validate(path)?;
            for (offset, _) in path.match_indices('/') {
                if self.files.contains_key(&path[..offset]) || self.unreadable.contains(&path[..offset]) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "sync path has a file or unreadable parent",
                    ));
                }
            }
            super::blocks::validate(entry.size, &entry.blocks)
                .map_err(|e| at_path(Path::new(path), e))?;
        }
        Ok(())
    }
}

fn rel_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("/")
}

/// The engine's own bookkeeping never syncs: the ignore list, in-flight partials, conflict
/// copies, and the index snapshots. They are per-machine facts, not folder content —
/// syncing them would be copying one machine's state at another.
pub(super) fn is_reserved(name: &str) -> bool {
    // A remote spelling must not alias internal state on case-insensitive filesystems.
    // Apply the same portable rule while scanning and admitting a peer's index.
    let contains_marker = |marker: &str| {
        name.as_bytes()
            .windows(marker.len())
            .any(|part| part.eq_ignore_ascii_case(marker.as_bytes()))
    };
    name.eq_ignore_ascii_case(super::history::DIRECTORY) || name.eq_ignore_ascii_case(super::IGNORE_FILE)
        || contains_marker(super::PARTIAL_SUFFIX_PREFIX)
        || contains_marker(super::CONFLICT_MARKER)
        || (name.starts_with('.') && contains_marker(".sync-index-"))
}

/// Replaces one snapshot atomically. A write/serialization failure keeps the old snapshot;
/// a successful round is reported only after the cache and then the agreement are persisted.
pub fn store_index(root: &Path, index: &FolderIndex, suffix: &str) -> io::Result<()> {
    index.validate()?;
    let path = index_path(root, suffix);
    let temp = root.join(format!(
        ".index{}{}",
        super::PARTIAL_SUFFIX_PREFIX,
        uuid::Uuid::new_v4()
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| {
        if index.needs_large_index() {
            let mut out = super::limits::SnapshotWriter::new(&mut file);
            out.write_all(super::snapshot::MAGIC)?;
            super::snapshot::write(index, out)?;
        } else {
            let mut writer = io::BufWriter::new(super::limits::SnapshotWriter::new(&mut file));
            serde_json::to_writer(&mut writer, index)?;
            writer.flush()?;
        }
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, &path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// A missing snapshot starts an empty history; corruption and access failures abort the round.
pub fn load_index(root: &Path, suffix: &str) -> io::Result<FolderIndex> {
    Ok(load_optional_index(root, suffix)?.unwrap_or_default())
}

pub(super) fn load_optional_index(root: &Path, suffix: &str) -> io::Result<Option<FolderIndex>> {
    let path = index_path(root, suffix);
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(at_path(&path, e)),
    };
    if file.metadata()?.len() > super::limits::MAX_SNAPSHOT_BYTES {
        return Err(super::limits::snapshot_limit());
    }
    let mut data = Vec::new();
    file.take(super::limits::MAX_SNAPSHOT_BYTES + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > super::limits::MAX_SNAPSHOT_BYTES {
        return Err(super::limits::snapshot_limit());
    }
    let index: FolderIndex = if let Some(encoded) = data.strip_prefix(super::snapshot::MAGIC) {
        super::snapshot::read(encoded)?
    } else {
        serde_json::from_slice(&data).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
    };
    index.validate()?;
    Ok(Some(index))
}

pub(super) fn index_path(root: &Path, suffix: &str) -> std::path::PathBuf {
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "folder".to_string());
    let leaf = format!(".{name}.sync-index-{suffix}.json");
    #[cfg(windows)]
    let length = leaf.encode_utf16().count();
    #[cfg(not(windows))]
    let length = leaf.len();
    root.join(if length <= 255 {
        leaf
    } else {
        format!(".sync-index-{suffix}.json")
    })
}

pub(super) fn index_exists(root: &Path, suffix: &str) -> io::Result<bool> {
    index_path(root, suffix).try_exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn cancellation_discards_partial_indexes_and_stops_hashing_between_blocks() {
        use std::{cell::Cell, io::Seek};
        let dir = tempfile::tempdir().unwrap();
        for name in ["one", "two", "three"] {
            fs::write(dir.path().join(name), b"data").unwrap();
        }
        let checks = Cell::new(0);
        let error = scan_while(dir.path(), &IgnoreRules::default(), &|| {
            checks.set(checks.get() + 1);
            checks.get() <= 2
        }).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(scan(dir.path(), &IgnoreRules::default()).unwrap().files.len(), 3);

        let path = dir.path().join("large");
        fs::write(&path, vec![5; 3 * BLOCK_SIZE]).unwrap();
        let mut file = fs::File::open(path).unwrap();
        let error = ScanBuffer::new(&|| false).hash(&mut file).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(file.stream_position().unwrap(), BLOCK_SIZE as u64);
    }

    #[test]
    fn failed_scan_and_corrupt_history_are_not_empty_indexes() {
        let dir = temp_dir("errors");
        assert!(scan(&dir.join("missing"), &IgnoreRules::default()).is_err());
        assert!(hash_blocks(&dir.join("missing")).is_err());
        assert_eq!(load_index(&dir, "agreed").unwrap(), FolderIndex::default());
        fs::write(index_path(&dir, "agreed"), b"{corrupt").unwrap();
        assert!(load_index(&dir, "agreed").is_err());
        fs::create_dir(dir.join(super::super::IGNORE_FILE)).unwrap();
        assert!(IgnoreRules::from_folder(&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_file_is_skipped_and_failed_snapshot_replace_keeps_old_bytes() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp_dir("locked");
        let data_path = dir.join("data");
        fs::write(&data_path, b"data").unwrap();
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&data_path)
            .unwrap();
        let scanning = scan(&dir, &IgnoreRules::default()).unwrap();
        assert!(scanning.unreadable.contains("data"));
        assert!(!scanning.files.contains_key("data"));
        drop(held);

        let index = scan(&dir, &IgnoreRules::default()).unwrap();
        assert!(!index.unreadable.contains("data"));
        assert!(index.files.contains_key("data"));
        store_index(&dir, &index, "agreed").unwrap();
        let path = index_path(&dir, "agreed");
        let before = fs::read(&path).unwrap();
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(store_index(&dir, &FolderIndex::default(), "agreed").is_err());
        drop(held);
        assert_eq!(fs::read(path).unwrap(), before);
        assert!(!fs::read_dir(&dir).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains("sync-partial")));
        fs::remove_dir_all(dir).unwrap();
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "ndsync_scan_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn scan_sees_files_and_ignores_rules() {
        let dir = temp_dir("basic");
        fs::write(dir.join("a.txt"), b"hello").unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub").join("b.txt"), b"world!").unwrap();
        fs::write(dir.join(".sync-ignore"), "*.tmp\n").unwrap();
        fs::write(dir.join("junk.tmp"), b"x").unwrap();
        fs::write(dir.join("a.SYNC-PARTIAL-tag"), b"in flight").unwrap();
        fs::write(dir.join(".folder.SYNC-INDEX-agreed.json"), b"state").unwrap();

        let rules = IgnoreRules::from_folder(&dir).unwrap();
        let index = scan(&dir, &rules).unwrap();
        assert!(index.files.contains_key("a.txt"));
        assert!(index.files.contains_key("sub/b.txt"));
        assert!(!index.files.contains_key("junk.tmp"), "ignored by rule");
        assert_eq!(
            index.files.len(),
            2,
            "reserved aliases must not enter a scan"
        );
        assert!(
            !index.files.contains_key(".sync-ignore"),
            "the rule file itself is reserved"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn same_size_rewrite_with_restored_mtime_is_observed() {
        let dir = temp_dir("same-mtime");
        let path = dir.join("file.bin");
        fs::write(&path, b"old").unwrap();
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        let rules = IgnoreRules::default();
        let first = scan(&dir, &rules).unwrap();
        fs::write(&path, b"new").unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(time))
            .unwrap();
        let second = scan(&dir, &rules).unwrap();
        assert_eq!(
            first.files["file.bin"].mtime,
            second.files["file.bin"].mtime
        );
        assert_eq!(first.files["file.bin"].size, second.files["file.bin"].size);
        assert_ne!(
            first.files["file.bin"].blocks,
            second.files["file.bin"].blocks
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn oversized_snapshot_and_file_directory_collision_are_rejected() {
        let dir = temp_dir("limits");
        let file = fs::File::create(index_path(&dir, "agreed")).unwrap();
        file.set_len(super::super::limits::MAX_SNAPSHOT_BYTES + 1)
            .unwrap();
        drop(file);
        assert!(load_index(&dir, "agreed").is_err());
        let mut index = FolderIndex::default();
        index.files.insert("a".into(), FileIndexEntry::default());
        index.files.insert("a/b".into(), FileIndexEntry::default());
        assert!(index.validate().is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn snapshot_decode_rejects_duplicates_and_invalid_digests() {
        let entry = r#"{"size":0,"mtime":0,"blocks":[]}"#;
        let duplicate = format!(r#"{{"files":{{"a":{entry},"a":{entry}}}}}"#);
        assert!(serde_json::from_str::<FolderIndex>(&duplicate).is_err());
        let invalid = r#"{"files":{"a":{"size":1,"mtime":0,"blocks":[""]}}}"#;
        assert!(serde_json::from_str::<FolderIndex>(invalid).is_err());
    }

    #[test]
    fn block_hash_is_stable_and_truncated() {
        let h = block_hash(b"abc");
        assert_eq!(h.len(), 32, "128 bits hex");
        assert_eq!(h, block_hash(b"abc"));
        assert_ne!(h, block_hash(b"abd"));
    }
}
