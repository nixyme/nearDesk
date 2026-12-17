//! Wire shapes for the S2 index exchange (task 20).
//!
//! The engine speaks [`FolderIndex`]; the wire speaks protobuf
//! [`SyncIndex`](base::message_proto::SyncIndex). Conversions live here so neither side
//! leaks into the other, and the responder-side scan (given a path, produce an index)
//! sits next to them — that is the whole job of the machine being synced *from*.

use base::message_proto::{SyncIndex as WireIndex, SyncIndexEntry as WireEntry};
use hbb_common::{bail, ResultType};
use std::borrow::Cow;

use super::ignore::IgnoreRules;
use super::scan::{self, FileIndexEntry, FolderIndex};

// Direct NearLink sessions admit at most 8 MiB per message. Leave room for
// framing and interleave ordinary connection traffic while an index is in flight.
pub(super) const INDEX_PART: usize = 1024 * 1024;
pub(super) const INDEX_LIMIT: usize = super::limits::MAX_SNAPSHOT_BYTES as usize;

pub(super) fn index_frames(id: i32, index: &FolderIndex, parts: bool, streamed: bool) -> ResultType<Vec<WireIndex>> {
    use hbb_common::protobuf::Message as _;
    let packed = if index.needs_large_index() {
        if !parts || !streamed {
            bail!("文件夹超过旧版索引容量，请更新发起同步的电脑后重试");
        }
        let mut data = Vec::new();
        data.extend_from_slice(super::snapshot::MAGIC);
        data.extend_from_slice(&id.to_le_bytes());
        super::snapshot::write(index, &mut data)?;
        data
    } else {
        let wire = to_wire(id, index);
        let size = if parts { wire.compute_size() } else { 0 };
        if size <= INDEX_PART as u64 {
            return Ok(vec![wire]);
        }
        if size > INDEX_LIMIT as u64 {
            bail!("sync index exceeds the snapshot limit");
        }
        hbb_common::compress::compress(&wire.write_to_bytes()?)
    };
    if packed.is_empty() || packed.len() > INDEX_LIMIT {
        bail!("cannot compress sync index within the snapshot limit");
    }
    let packed = bytes::Bytes::from(packed);
    Ok((0..packed.len()).step_by(INDEX_PART).map(|start| {
        let mut part = WireIndex::new();
        part.id = id;
        part.part_offset = start as u32;
        part.zstd_size = packed.len() as u32;
        part.zstd_part = packed.slice(start..(start + INDEX_PART).min(packed.len()));
        part
    }).collect())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(super) fn unpack_index(id: i32, packed: &[u8]) -> ResultType<FolderIndex> {
    use hbb_common::protobuf::Message as _;
    if let Some(snapshot) = packed.strip_prefix(super::snapshot::MAGIC) {
        let Some(payload) = snapshot.strip_prefix(&id.to_le_bytes()) else {
            bail!("mismatched sync index response");
        };
        let index = super::snapshot::read(payload)?;
        if index.peer_observation.is_some() || !index.pair_id.is_empty() || !index.pending_missing.is_empty() {
            bail!("agreement data inside a scan response");
        }
        return validate_scan(index);
    }
    let bytes = hbb_common::compress::decompress_with_limit(packed, INDEX_LIMIT)?;
    let wire = WireIndex::parse_from_bytes(&bytes)?;
    drop(bytes);
    if wire.id != id {
        bail!("mismatched sync index response");
    }
    decode_index(Cow::Owned(wire))
}

/// Scans `path` for the responder role, honoring `.sync-ignore` and the same
/// journal-checked digest cache as the coordinator.
pub fn scan_wire_index(path: &str) -> ResultType<FolderIndex> {
    scan_wire_index_while(path, &|| true)
}

pub(super) fn scan_wire_index_while(path: &str, connected: &dyn Fn() -> bool) -> ResultType<FolderIndex> {
    let root = std::path::Path::new(path);
    let meta = std::fs::metadata(root)
        .map_err(|e| hbb_common::anyhow::anyhow!("sync scan: cannot access {path}: {e}"))?;
    if !meta.is_dir() {
        bail!("sync scan: not a folder: {path}");
    }
    let rules = IgnoreRules::from_folder(root)?;
    Ok(scan::scan_while(root, &rules, connected)?)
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
    decode_index(Cow::Borrowed(wire))
}

pub(super) fn decode_index(wire: Cow<'_, WireIndex>) -> ResultType<FolderIndex> {
    if !wire.zstd_part.is_empty() || wire.part_offset != 0 || wire.zstd_size != 0 {
        bail!("incomplete or nested sync index");
    }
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
    // The live connection owns the decoded message. Move its paths and digests
    // directly into the index instead of cloning hundreds of thousands of strings.
    let wire = wire.into_owned();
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
    for e in wire.entries {
        if index.files.contains_key(&e.path) {
            bail!("duplicate sync path: {}", e.path);
        }
        index.files.insert(
            e.path,
            FileIndexEntry {
                size: e.size,
                mtime: e.mtime,
                blocks: e.blocks,
            },
        );
    }
    validate_scan(index)
}

fn validate_scan(index: FolderIndex) -> ResultType<FolderIndex> {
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
    let mut file = super::rooted::read(std::path::Path::new(root), path)?;
    let meta = file.metadata()?;
    let want = super::blocks::length(meta.len(), block_id).ok_or_else(|| {
        hbb_common::anyhow::anyhow!("sync block: block {block_id} is past the end of {path}")
    })?;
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
