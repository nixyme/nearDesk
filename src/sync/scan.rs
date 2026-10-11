//! Scanning: from a folder on disk to a [`FolderIndex`], and block hashing.

pub use super::blocks::{block_hash, hash_blocks};
use hbb_common::serde_json;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::Path;

use super::ignore::IgnoreRules;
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
    #[serde(deserialize_with = "deserialize_files")]
    pub files: BTreeMap<String, FileIndexEntry>,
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
                if blocks.len() >= super::limits::MAX_BLOCKS
                    || block.len() != 32
                    || !block.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(A::Error::custom("invalid or excessive sync block digests"));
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
                if files.len() >= super::limits::MAX_FILES || files.contains_key(&path) {
                    return Err(A::Error::custom("duplicate or excessive sync files"));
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

/// Scans and stream-hashes every included file. Even a nanosecond mtime can be restored
/// after an edit; reusing hashes safely requires a reliable filesystem change journal,
/// which this portable scanner does not have. A snapshot is an observation, not a cache key.
pub fn scan(root: &Path, rules: &IgnoreRules) -> io::Result<FolderIndex> {
    let mut index = FolderIndex::default();
    walk(
        root,
        root,
        rules,
        &mut index,
        &mut super::limits::IndexBudget::default(),
    )?;
    index.validate()?;
    Ok(index)
}

fn walk(
    root: &Path,
    dir: &Path,
    rules: &IgnoreRules,
    index: &mut FolderIndex,
    budget: &mut super::limits::IndexBudget,
) -> io::Result<()> {
    let entries = std::fs::read_dir(dir).map_err(|e| at_path(dir, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| at_path(dir, e))?;
        let name = entry.file_name().into_string().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("non-UTF-8 sync filename in {}", dir.display()),
            )
        })?;
        let path = entry.path();
        let rel = rel_path(root, &path);
        if is_reserved(&name) || rules.is_ignored(&rel) {
            continue;
        }
        super::paths::validate(&rel)?;
        let meta = std::fs::symlink_metadata(&path).map_err(|e| at_path(&path, e))?;
        if super::paths::is_link(&meta) || !(meta.is_dir() || meta.is_file()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "sync scan cannot represent linked or special file {}",
                    path.display()
                ),
            ));
        }
        if meta.is_dir() {
            walk(root, &path, rules, index, budget)?;
        } else if meta.is_file() {
            let modified = meta.modified().map_err(|e| at_path(&path, e))?;
            let mtime = modified
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
                .as_secs();
            budget.admit(&rel, meta.len().div_ceil(super::BLOCK_SIZE as u64))?;
            let blocks = hash_blocks(&path).map_err(|e| at_path(&path, e))?;
            let after = std::fs::symlink_metadata(&path).map_err(|e| at_path(&path, e))?;
            if super::paths::is_link(&after)
                || after.len() != meta.len()
                || after.modified()? != modified
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("sync file changed while scanning: {}", path.display()),
                ));
            }
            index.files.insert(
                rel,
                FileIndexEntry {
                    size: meta.len(),
                    mtime,
                    blocks,
                },
            );
        }
    }
    Ok(())
}

fn at_path(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

impl FolderIndex {
    /// Validate persisted, local and remote indexes before they can participate in a diff.
    pub fn validate(&self) -> io::Result<()> {
        let mut budget = super::limits::IndexBudget::default();
        for (path, entry) in &self.files {
            budget.admit(path, entry.blocks.len() as u64)?;
            super::paths::validate(path)?;
            for (offset, _) in path.match_indices('/') {
                if self.files.contains_key(&path[..offset]) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "sync path is both a file and a parent directory",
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
    name.eq_ignore_ascii_case(super::IGNORE_FILE)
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
        {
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
    let path = index_path(root, suffix);
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(FolderIndex::default()),
        Err(e) => return Err(at_path(&path, e)),
    };
    if file.metadata()?.len() > super::limits::MAX_SNAPSHOT_BYTES {
        return Err(super::limits::exceeded());
    }
    let mut data = Vec::new();
    file.take(super::limits::MAX_SNAPSHOT_BYTES + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > super::limits::MAX_SNAPSHOT_BYTES {
        return Err(super::limits::exceeded());
    }
    let index: FolderIndex =
        serde_json::from_slice(&data).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    index.validate()?;
    Ok(index)
}

fn index_path(root: &Path, suffix: &str) -> std::path::PathBuf {
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "folder".to_string());
    root.join(format!(".{name}.sync-index-{suffix}.json"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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
    fn locked_file_aborts_scan_and_failed_snapshot_replace_keeps_old_bytes() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp_dir("locked");
        let data_path = dir.join("data");
        fs::write(&data_path, b"data").unwrap();
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&data_path)
            .unwrap();
        assert!(scan(&dir, &IgnoreRules::default()).is_err());
        drop(held);

        let index = scan(&dir, &IgnoreRules::default()).unwrap();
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
