use crate::{atomic_write, checked_path, Lease, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
struct Schedule {
    source: String,
    checked_unix: u64,
    next_unix: u64,
}

// Persist the regular interval and first retry. Longer backoff belongs to the
// live worker. Ignore older clients' 15-minute schedules after an upgrade.
const MAX_INTERVAL_SECS: u64 = 60;

/// One network check per installation profile, even when UI, tray and server coexist.
/// An abandoned check releases its OS lease without advancing the next check time.
pub struct PollPermit {
    _lease: Lease,
    path: PathBuf,
    source: String,
    checked_unix: u64,
}

impl PollPermit {
    pub fn acquire(root: &Path, source: &str, now: u64, manual: bool) -> Result<Option<Self>> {
        fs::create_dir_all(root)?;
        let lease = Lease::acquire(&checked_path(root, "poll.lock")?)?;
        let path = checked_path(root, "poll.json")?;
        let schedule = match fs::File::open(&path) {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(16 * 1024).read_to_end(&mut bytes)?;
                serde_json::from_slice::<Schedule>(&bytes).ok()
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        if !manual
            && schedule.is_some_and(|s| {
                s.source == source
                    && s.checked_unix <= now
                    && now < s.next_unix
                    && s.next_unix.saturating_sub(s.checked_unix) <= MAX_INTERVAL_SECS
            })
        {
            return Ok(None);
        }
        Ok(Some(Self {
            _lease: lease,
            path,
            source: source.into(),
            checked_unix: now,
        }))
    }

    pub fn finish(self, next_unix: u64) -> Result<()> {
        if next_unix < self.checked_unix || next_unix - self.checked_unix > MAX_INTERVAL_SECS {
            return Err("invalid update poll deadline".into());
        }
        atomic_write(
            &self.path,
            &serde_json::to_vec(&Schedule {
                source: self.source,
                checked_unix: self.checked_unix,
                next_unix,
            })?,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn directory() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::var_os("NEARDESK_UPDATE_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        root.join(format!(
            "poll-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn profiles_share_deadline_but_manual_and_source_changes_are_immediate() {
        let root = directory();
        PollPermit::acquire(&root, "source-a", 100, false)
            .unwrap()
            .unwrap()
            .finish(110)
            .unwrap();
        assert!(PollPermit::acquire(&root, "source-a", 109, false)
            .unwrap()
            .is_none());
        assert!(PollPermit::acquire(&root, "source-a", 110, false)
            .unwrap()
            .is_some());
        assert!(PollPermit::acquire(&root, "source-b", 101, false)
            .unwrap()
            .is_some());
        assert!(PollPermit::acquire(&root, "source-a", 101, true)
            .unwrap()
            .is_some());
        // A clock correction cannot postpone updates indefinitely.
        assert!(PollPermit::acquire(&root, "source-a", 99, false)
            .unwrap()
            .is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn upgrade_ignores_legacy_deadline_but_shares_first_retry() {
        let root = directory();
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("poll.json"),
            br#"{"source":"feed","checked_unix":100,"next_unix":1000}"#,
        )
        .unwrap();
        PollPermit::acquire(&root, "feed", 102, false)
            .unwrap()
            .unwrap()
            .finish(162)
            .unwrap();
        assert!(PollPermit::acquire(&root, "feed", 161, false).unwrap().is_none());
        assert!(PollPermit::acquire(&root, "feed", 162, false).unwrap().is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn abandoned_owner_does_not_suppress_another_process() {
        let root = directory();
        let owner = PollPermit::acquire(&root, "source", 100, false)
            .unwrap()
            .unwrap();
        assert!(PollPermit::acquire(&root, "source", 100, false).is_err());
        drop(owner);
        assert!(PollPermit::acquire(&root, "source", 100, false)
            .unwrap()
            .is_some());
        fs::remove_dir_all(root).unwrap();
    }
}
