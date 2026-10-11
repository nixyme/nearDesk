//! One bounded index contract for disk snapshots, scans and peer indexes.
//! These are admission limits, not truncation: exceeding one aborts the entire observation.

use std::io::{self, Write};

pub(super) const MAX_FILES: usize = 100_000;
pub(super) const MAX_BLOCKS: usize = 1_048_576;
pub(super) const MAX_PATH_BYTES: usize = 8 * 1024 * 1024;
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
        if self.files >= MAX_FILES
            || blocks > (MAX_BLOCKS - self.blocks) as u64
            || path.len() > MAX_PATH_BYTES - self.path_bytes
        {
            return Err(exceeded());
        }
        self.files += 1;
        self.blocks += blocks as usize;
        self.path_bytes += path.len();
        Ok(())
    }
}

pub(super) fn exceeded() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "sync index exceeds its resource limits",
    )
}

pub(super) struct SnapshotWriter<W> {
    inner: W,
    remaining: u64,
}

impl<W> SnapshotWriter<W> {
    pub(super) fn new(inner: W) -> Self {
        Self {
            inner,
            remaining: MAX_SNAPSHOT_BYTES,
        }
    }
}

impl<W: Write> Write for SnapshotWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            return Err(exceeded());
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
        assert!(budget.admit("b", 1).is_err());
        budget.admit("empty", 0).unwrap();
        budget.files = MAX_FILES;
        assert!(budget.admit("c", 0).is_err());
        budget.files = 0;
        budget.path_bytes = MAX_PATH_BYTES;
        assert!(budget.admit("d", 0).is_err());
    }

    #[test]
    fn serialized_limit_accounts_for_json_escaping() {
        let mut writer = SnapshotWriter {
            inner: Vec::new(),
            remaining: 4,
        };
        writer.write_all(b"abc").unwrap();
        assert!(writer.write_all(b"de").is_err());
        assert_eq!(writer.inner, b"abc");
        writer.write_all(b"d").unwrap();
    }
}
