//! Large observations, persistent snapshots and pair agreements share a bounded
//! streaming representation. No full-size JSON or protobuf buffer is materialized.
use super::{limits, FolderIndex};
use std::io::{self, BufReader, BufWriter, Read, Write};

// A completed agreement includes both replicas' file IDs and exact timestamps.
// Each path can occur in five maps. Bound decoded bytes independently of zstd.
const MAX_JSON: u64 = 512 * 1024 * 1024;
pub(super) const MAGIC: &[u8; 4] = b"NDX1";

impl FolderIndex {
    pub(super) fn needs_large_index(&self) -> bool {
        fn over<'a>(count: usize, keys: impl Iterator<Item = &'a String>) -> bool {
            count > limits::LEGACY_FILES
                || keys.map(String::len).sum::<usize>() > limits::LEGACY_PATH_BYTES
        }
        over(self.files.len() + self.unreadable.len() + self.vault_dirs.len(),
            self.files.keys().chain(&self.unreadable).chain(&self.vault_dirs))
            || self.observation.iter().chain(&self.peer_observation)
                .any(|obs| over(obs.objects.len(), obs.objects.keys()))
    }
}

pub(super) fn write(index: &FolderIndex, out: impl Write) -> io::Result<()> {
    let mut encoder = zstd::Encoder::new(limits::SnapshotWriter::new(out), 3)?;
    {
        let mut writer = BufWriter::with_capacity(128 * 1024, limits::SnapshotWriter::bounded(&mut encoder, MAX_JSON));
        serde_json::to_writer(&mut writer, index)?;
        writer.flush()?;
    }
    encoder.finish()?;
    Ok(())
}

pub(super) fn read(input: &[u8]) -> io::Result<FolderIndex> {
    if input.len() as u64 > limits::MAX_SNAPSHOT_BYTES {
        return Err(limits::snapshot_limit());
    }
    let mut decoder = zstd::Decoder::with_buffer(input)?;
    decoder.window_log_max(24)?;
    let mut reader = BufReader::with_capacity(128 * 1024, decoder.take(MAX_JSON + 1));
    let index: FolderIndex = serde_json::from_reader(&mut reader)?;
    if reader.get_ref().limit() == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "同步索引解压后超过上限"));
    }
    Ok(index)
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod tests {
    use super::*;
    use crate::sync::{block_hash, journal::{Object, Observation}, scan, wire, FileIndexEntry, BLOCK_SIZE};

    #[test]
    fn large_scan_and_bilateral_agreement_round_trip_without_truncation() {
        let tmp = tempfile::tempdir().unwrap();
        let mut observed = Observation::start(tmp.path(), None).unwrap();
        let mut index = FolderIndex::default();
        for i in 0..377040usize {
            let name = format!("dataset/frames/{:05}/{}-{i:08}.bin", i / 500, "x".repeat(87));
            let stamp = 1_700_000_000 + i as u64;
            observed.objects.insert(name.clone(), Object(1, i as u64, stamp));
            observed.modified.insert(name.clone(), (stamp, 123_456_700));
            let blocks = [i, i + 1].map(|n| block_hash(&n.to_le_bytes()));
            index.files.insert(name, FileIndexEntry {
                size: BLOCK_SIZE as u64 + 1, mtime: stamp, blocks: blocks.to_vec(),
            });
        }
        index.observation = Some(observed);
        assert!(index.needs_large_index());
        assert!(wire::index_frames(42, &index, true, false).is_err());
        let frames = wire::index_frames(42, &index, true, true).unwrap();
        let mut packed = Vec::new();
        for part in frames {
            assert_eq!(part.part_offset as usize, packed.len());
            assert!(part.zstd_part.len() <= wire::INDEX_PART);
            packed.extend_from_slice(&part.zstd_part);
        }
        assert!(wire::unpack_index(41, &packed).is_err());
        assert_eq!(wire::unpack_index(42, &packed).unwrap(), index);
        assert!(wire::unpack_index(42, &packed[..packed.len() / 32]).is_err());
        index.peer_observation = index.observation.clone();
        index.pair_id = "folder/peer".into();
        scan::store_index(tmp.path(), &index, "agreed").unwrap();
        assert_eq!(scan::load_index(tmp.path(), "agreed").unwrap(), index);
    }
}
