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

/// Scans `path` for the responder role. The fingerprint cache (`.sync-index-sync` in the
/// folder) makes repeated exchanges cheap; `.sync-ignore` in the folder is honored.
pub fn scan_wire_index(path: &str) -> ResultType<FolderIndex> {
    let root = std::path::Path::new(path);
    let meta = std::fs::metadata(root).map_err(|e| {
        hbb_common::anyhow::anyhow!("sync scan: cannot access {path}: {e}")
    })?;
    if !meta.is_dir() {
        bail!("sync scan: not a folder: {path}");
    }
    let previous = scan::load_index(root, "sync");
    let rules = IgnoreRules::from_folder(root);
    Ok(scan::scan(root, Some(&previous), &rules))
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
    let mut index = FolderIndex::default();
    for e in &wire.entries {
        index.files.insert(
            e.path.clone(),
            FileIndexEntry {
                size: e.size,
                mtime: e.mtime,
                blocks: e.blocks.clone(),
            },
        );
    }
    Ok(index)
}
