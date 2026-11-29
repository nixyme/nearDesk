//! Wire shapes for the S2 index exchange (task 20).
//!
//! The engine speaks [`FolderIndex`]; the wire speaks protobuf
//! [`SyncIndex`](base::message_proto::SyncIndex). Conversions live here so neither side
//! leaks into the other, and the responder-side scan (given a path, produce an index)
//! sits next to them — that is the whole job of the machine being synced *from*.

use base::message_proto::{SyncIndex as WireIndex, SyncIndexEntry as WireEntry};
use hbb_common::{bail, ResultType};

use super::ignore::IgnoreRules;
use super::scan::{self, FileIndexEntry, FolderIndex};

/// Scans `path` for the responder role, honoring `.sync-ignore`. The previous snapshot
/// cannot prove content is unchanged, so every exchange hashes the current content.
pub fn scan_wire_index(path: &str) -> ResultType<FolderIndex> {
    let root = std::path::Path::new(path);
    let meta = std::fs::metadata(root)
        .map_err(|e| hbb_common::anyhow::anyhow!("sync scan: cannot access {path}: {e}"))?;
    if !meta.is_dir() {
        bail!("sync scan: not a folder: {path}");
    }
    let rules = IgnoreRules::from_folder(root)?;
    Ok(scan::scan(root, &rules)?)
}

pub fn to_wire(id: i32, index: &FolderIndex) -> WireIndex {
    let mut wire = WireIndex::new();
    wire.id = id;
    wire.reports_unreadable_paths = !index.legacy_wire;
    if let Some(observation) = &index.observation {
        match serde_json::to_vec(observation) {
            Ok(bytes) => wire.protection_v1 = bytes.into(),
            Err(error) => { wire.error = error.to_string(); return wire; }
        }
    }
    wire.vault_directories.extend(index.vault_dirs.iter().cloned());
    wire.unreadable_paths.extend(index.unreadable.iter().cloned());
    for (path, entry) in &index.files {
        let mut e = WireEntry::new();
        e.path = path.clone();
        e.size = entry.size;
        e.mtime = entry.mtime;
        e.blocks = entry.blocks.clone();
        wire.entries.push(e);
    }
    wire
}

pub fn from_wire(wire: &WireIndex) -> ResultType<FolderIndex> {
    if !wire.error.is_empty() {
        bail!("peer sync scan failed: {}", wire.error);
    }
    // Admission precedes cloning peer-owned strings and digest vectors.
    let mut budget = super::limits::IndexBudget::default();
    for path in wire.vault_directories.iter().chain(&wire.unreadable_paths) {
        budget.admit(path, 0)?;
        super::paths::validate(path)?;
    }
    for e in &wire.entries {
        budget.admit(&e.path, e.blocks.len() as u64)?;
        super::paths::validate(&e.path)?;
        super::blocks::validate(e.size, &e.blocks)?;
    }
    let mut index = FolderIndex {
        legacy_wire: !wire.reports_unreadable_paths,
        ..Default::default()
    };
    if !wire.protection_v1.is_empty() {
        if wire.protection_v1.len() as u64 > super::limits::MAX_SNAPSHOT_BYTES {
            bail!("同步索引验证记录超过 {} MiB 的上限", super::limits::MAX_SNAPSHOT_BYTES / (1024 * 1024));
        }
        index.observation = Some(serde_json::from_slice(&wire.protection_v1)?);
    }
    for dir in &wire.vault_directories {
        if !index.vault_dirs.insert(dir.clone()) {
            bail!("duplicate ciphertext directory: {dir}");
        }
    }
    for path in &wire.unreadable_paths {
        if !index.unreadable.insert(path.clone()) {
            bail!("duplicate unreadable sync path: {path}");
        }
    }
    for e in &wire.entries {
        if index.files.contains_key(&e.path) {
            bail!("duplicate sync path: {}", e.path);
        }
        index.files.insert(
            e.path.clone(),
            FileIndexEntry {
                size: e.size,
                mtime: e.mtime,
                blocks: e.blocks.clone(),
            },
        );
    }
    index.validate()?;
    if let Some(observed) = index.observation.as_ref().filter(|o| o.sync_directories) {
        if observed.modified.len() != index.files.len() || index.files.keys().any(|p| !observed.modified.contains_key(p))
            || index.unreadable.iter().any(|p| observed.is_directory(p)) {
            bail!("inconsistent file and directory observation");
        }
    }
    Ok(index)
}

/// Reads one block for the responder role (S2 block pull). The requester already holds the
/// index it was given, so `path`/`block_id` are validated against the file's current size
/// rather than trusted: a file that shrank since the scan answers with an error instead of
/// a short or clamped block, and the next round re-scans anyway.
pub fn read_wire_block(root: &str, path: &str, block_id: usize) -> ResultType<Vec<u8>> {
    super::paths::validate(path)?;
    let file_path = std::path::Path::new(root).join(path);
    let meta = std::fs::symlink_metadata(&file_path)
        .map_err(|e| hbb_common::anyhow::anyhow!("sync block: cannot access {path}: {e}"))?;
    if super::paths::is_link(&meta) || !meta.is_file() {
        bail!("sync block: not a regular file: {path}");
    }
    let want = super::blocks::length(meta.len(), block_id).ok_or_else(|| {
        hbb_common::anyhow::anyhow!("sync block: block {block_id} is past the end of {path}")
    })?;
    let mut file = std::fs::File::open(&file_path)?;
    let offset = (block_id as u64)
        .checked_mul(super::BLOCK_SIZE as u64)
        .ok_or_else(|| hbb_common::anyhow::anyhow!("sync block: block id overflow"))?;
    {
        use std::io::{Seek, SeekFrom};
        file.seek(SeekFrom::Start(offset))?;
    }
    let mut data = vec![0u8; want];
    {
        use std::io::Read;
        file.read_exact(&mut data)?;
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "nd-sync-wire-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn block_read_serves_full_short_and_rejects_past_the_end() {
        let root = temp_root("blocks");
        let data: Vec<u8> = (0..super::super::BLOCK_SIZE + 10)
            .map(|i| (i % 251) as u8)
            .collect();
        std::fs::write(root.join("big.bin"), &data).unwrap();
        let r = root.to_str().unwrap();

        let first = read_wire_block(r, "big.bin", 0).unwrap();
        assert_eq!(first, &data[..super::super::BLOCK_SIZE]);
        let tail = read_wire_block(r, "big.bin", 1).unwrap();
        assert_eq!(tail, &data[super::super::BLOCK_SIZE..]);
        assert!(read_wire_block(r, "big.bin", 2).is_err());
        assert!(read_wire_block(r, "big.bin", usize::MAX).is_err());

        std::fs::create_dir_all(root.join("sub")).unwrap();
        assert!(read_wire_block(r, "sub", 0).is_err());
        assert!(read_wire_block(r, "missing.bin", 0).is_err());
        assert!(read_wire_block(r, "../outside.bin", 0).is_err());
        assert!(read_wire_block(r, "C:/outside.bin", 0).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn wire_index_rejects_bad_layout_paths_and_duplicates() {
        let mut wire = WireIndex::new();
        let mut entry = WireEntry::new();
        entry.path = "valid.txt".into();
        entry.size = 1;
        entry.blocks = vec![scan::block_hash(b"x")];
        wire.entries.push(entry.clone());
        assert!(from_wire(&wire).is_ok());
        wire.entries.push(entry);
        assert!(from_wire(&wire).is_err());
        wire.entries.pop();
        wire.entries[0].blocks.clear();
        assert!(from_wire(&wire).is_err());
        wire.entries[0].size = 0;
        assert!(from_wire(&wire).is_ok());
        wire.entries[0].path = "C:/outside.txt".into();
        assert!(from_wire(&wire).is_err());
    }
}
