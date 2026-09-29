//! Scanning: from a folder on disk to a [`FolderIndex`], and block hashing.

use hbb_common::serde_json;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;

use super::{ignore::IgnoreRules, BLOCK_SIZE};

/// One file as the index sees it. `blocks` is one 128-bit hash per [`BLOCK_SIZE`] chunk,
/// hex-encoded — the wire and diff format both key on these.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileIndexEntry {
    pub size: u64,
    pub mtime: u64,
    #[serde(default)]
    pub blocks: Vec<String>,
}

/// A folder's contents, path → entry, paths `/`-separated and relative to the root.
/// BTreeMap so two indexes of the same folder serialize identically — the last-agreement
/// snapshot is compared and stored, and map-iteration order would make that flaky.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct FolderIndex {
    pub files: BTreeMap<String, FileIndexEntry>,
}

/// Scans `root`, skipping ignored paths (see [`IgnoreRules`]). Fingerprints every file;
/// content-hashes only files whose (size, mtime) differs from `previous` — a large unchanged
/// folder costs a walk, not a re-hash.
pub fn scan(root: &Path, previous: Option<&FolderIndex>, rules: &IgnoreRules) -> FolderIndex {
    let mut index = FolderIndex::default();
    walk(root, root, previous, rules, &mut index);
    index
}

fn walk(
    root: &Path,
    dir: &Path,
    previous: Option<&FolderIndex>,
    rules: &IgnoreRules,
    index: &mut FolderIndex,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let path = entry.path();
        let rel = rel_path(root, &path);
        if is_reserved(&name) || rules.is_ignored(&rel) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            walk(root, &path, previous, rules, index);
        } else if meta.is_file() {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let prev = previous.and_then(|p| p.files.get(&rel));
            let unchanged = prev.map(|p| p.size == meta.len() && p.mtime == mtime).unwrap_or(false);
            let blocks = if unchanged {
                prev.unwrap().blocks.clone()
            } else {
                hash_blocks(&path)
            };
            index.files.insert(
                rel,
                FileIndexEntry { size: meta.len(), mtime, blocks },
            );
        }
    }
}

/// Hashes one file into per-block digests. Read errors yield an empty list: an unreadable
/// file is a fact about this machine the diff will surface (as an undownloadable pull), not
/// a reason to crash a scan.
pub fn hash_blocks(path: &Path) -> Vec<String> {
    let Ok(data) = std::fs::read(path) else {
        return Vec::new();
    };
    data.chunks(BLOCK_SIZE).map(block_hash).collect()
}

/// One block's digest, hex-encoded SHA-256 truncated to 128 bits. 128 bits is Syncthing's
/// truncation too: collision odds at file-system scales are noise, and halving the index
/// size is real on folders with many small files.
pub fn block_hash(block: &[u8]) -> String {
    let d = Sha256::digest(block);
    d[..16].iter().map(|b| format!("{b:02x}")).collect()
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
fn is_reserved(name: &str) -> bool {
    name == super::IGNORE_FILE
        || name.contains(super::PARTIAL_SUFFIX_PREFIX)
        || name.contains(super::CONFLICT_MARKER)
        || (name.starts_with('.') && name.contains(".sync-index-"))
}

/// Persists an index beside the folder it describes (as `<name>.sync-index.json`). The
/// last-agreement snapshot and the local cache are both this call.
pub fn store_index(root: &Path, index: &FolderIndex, suffix: &str) -> std::io::Result<()> {
    let path = index_path(root, suffix);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, serde_json::to_vec(index).unwrap_or_default())
}

pub fn load_index(root: &Path, suffix: &str) -> FolderIndex {
    let path = index_path(root, suffix);
    std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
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

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("ndsync_scan_{tag}_{}_{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()));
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

        let rules = IgnoreRules::from_folder(&dir);
        let index = scan(&dir, None, &rules);
        assert!(index.files.contains_key("a.txt"));
        assert!(index.files.contains_key("sub/b.txt"));
        assert!(!index.files.contains_key("junk.tmp"), "ignored by rule");
        assert!(!index.files.contains_key(".sync-ignore"), "the rule file itself is reserved");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unchanged_files_are_not_rehashed() {
        let dir = temp_dir("cache");
        fs::write(dir.join("big.bin"), vec![7u8; BLOCK_SIZE * 2 + 5]).unwrap();
        let rules = IgnoreRules::default();
        let first = scan(&dir, None, &rules);
        // Poison the cache: an unchanged file must reuse it, proof being the hash values
        // come from the cache and not the disk we then mutate behind the fingerprint's back.
        let mut cached = first.clone();
        cached.files.get_mut("big.bin").unwrap().blocks[0] = "poisoned".into();

        let second = scan(&dir, Some(&cached), &rules);
        assert_eq!(
            second.files["big.bin"].blocks[0], "poisoned",
            "size+mtime unchanged means the cached hash is trusted"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn block_hash_is_stable_and_truncated() {
        let h = block_hash(b"abc");
        assert_eq!(h.len(), 32, "128 bits hex");
        assert_eq!(h, block_hash(b"abc"));
        assert_ne!(h, block_hash(b"abd"));
    }
}
