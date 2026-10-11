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
    for e in &wire.entries {
        budget.admit(&e.path, e.blocks.len() as u64)?;
        super::paths::validate(&e.path)?;
        super::blocks::validate(e.size, &e.blocks)?;
    }
    let mut index = FolderIndex::default();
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
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;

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
