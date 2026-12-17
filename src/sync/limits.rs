//! One bounded index contract for disk snapshots, scans and peer indexes.
//! These are admission limits, not truncation: exceeding one aborts the entire observation.

use std::io::{self, Write};

// Entry and path budgets apply to each decoded index. Compressed frames and
// persisted snapshots still fit the original 64 MiB envelope.
pub(super) const LEGACY_FILES: usize = 100_000;
pub(super) const LEGACY_PATH_BYTES: usize = 8 * 1024 * 1024;
pub(super) const MAX_FILES: usize = 500_000;
pub(super) const MAX_BLOCKS: usize = 1_048_576;
pub(super) const MAX_PATH_BYTES: usize = 64 * 1024 * 1024;
pub(super) const MAX_SNAPSHOT_BYTES: u64 = 64 * 1024 * 1024;
pub(super) const MAX_PATH_LEN: usize = 4096;
pub(super) const MAX_DEPTH: usize = 64;

#[derive(Default)]
pub(super) struct IndexBudget {
    files: usize,
    blocks: usize,
    path_bytes: usize,
}

impl IndexBudget {
    pub(super) fn admit(&mut self, path: &str, blocks: u64) -> io::Result<()> {
        if self.files >= MAX_FILES {
            return Err(entry_limit());
        }
        if blocks > (MAX_BLOCKS - self.blocks) as u64 {
            return Err(block_limit());
        }
        if path.len() > MAX_PATH_BYTES - self.path_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("同步索引中路径总长度超过上限（{} 字节）", MAX_PATH_BYTES),
            ));
        }
        self.files += 1;
        self.blocks += blocks as usize;
        self.path_bytes += path.len();
        Ok(())
    }
}

pub(super) fn entry_limit() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("同步索引超过 {} 个条目的上限", MAX_FILES),
    )
}

pub(super) fn block_limit() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "同步索引超过 {} 个数据块的上限（每块 {} KiB）",
            MAX_BLOCKS,
            super::BLOCK_SIZE / 1024
        ),
    )
}

pub(super) fn snapshot_limit() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "同步索引快照超过 {} MiB 的上限",
            MAX_SNAPSHOT_BYTES / (1024 * 1024)
        ),
    )
}

pub(super) struct SnapshotWriter<W> {
    inner: W,
    remaining: u64,
}

impl<W> SnapshotWriter<W> {
    pub(super) fn new(inner: W) -> Self {
        Self::bounded(inner, MAX_SNAPSHOT_BYTES)
    }

    pub(super) fn bounded(inner: W, remaining: u64) -> Self {
        Self { inner, remaining }
    }
}

impl<W: Write> Write for SnapshotWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            return Err(snapshot_limit());
        }
        let written = self.inner.write(bytes)?;
        self.remaining -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budgets_reject_before_overflow_and_do_not_consume_on_failure() {
        let mut budget = IndexBudget::default();
        assert!(budget.admit("a", u64::MAX).is_err());
        budget.admit("a", MAX_BLOCKS as u64).unwrap();
        assert!(budget
            .admit("b", 1)
            .unwrap_err()
            .to_string()
            .contains("1048576 个数据块"));
        budget.admit("empty", 0).unwrap();
        budget.files = MAX_FILES;
        assert!(budget
            .admit("c", 0)
            .unwrap_err()
            .to_string()
            .contains("500000 个条目"));
        budget.files = 0;
        budget.path_bytes = MAX_PATH_BYTES;
        assert!(budget
            .admit("d", 0)
            .unwrap_err()
            .to_string()
            .contains("67108864 字节"));
    }

    #[test]
    fn serialized_limit_accounts_for_json_escaping() {
        let mut writer = SnapshotWriter {
            inner: Vec::new(),
            remaining: 4,
        };
        writer.write_all(b"abc").unwrap();
        assert!(writer
            .write_all(b"de")
            .unwrap_err()
            .to_string()
            .contains("64 MiB"));
        assert_eq!(writer.inner, b"abc");
        writer.write_all(b"d").unwrap();
    }
}
