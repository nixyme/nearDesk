use crate::{checked_path, Result};
use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

/// All processes using one installation must hold a shared guard for the full lifetime
/// of an operation, including reconnects. The exclusive guard prevents new admissions.
pub struct ActivityGate {
    path: PathBuf,
}

pub struct ActivityGuard {
    _file: File,
}

#[cfg(windows)]
impl AsRef<File> for ActivityGuard {
    fn as_ref(&self) -> &File {
        &self._file
    }
}

pub struct QuiescenceGuard {
    _file: File,
    path: PathBuf,
}

impl ActivityGate {
    pub fn open(directory: &Path) -> Result<Self> {
        let path = checked_path(directory, "activity.lock")?;
        fs::create_dir_all(directory)?;
        if !path.exists() {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => (),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(Self { path })
    }

    pub fn enter(&self) -> Result<ActivityGuard> {
        Ok(ActivityGuard {
            _file: open_guard(&self.path, false)?,
        })
    }

    pub fn quiesce(&self) -> Result<QuiescenceGuard> {
        Ok(QuiescenceGuard {
            _file: open_guard(&self.path, true)?,
            path: self.path.clone(),
        })
    }
}

impl QuiescenceGuard {
    pub(crate) fn covers(&self, directory: &Path) -> bool {
        self.path == directory.join("activity.lock")
    }
}

fn open_guard(path: &Path, exclusive: bool) -> Result<File> {
    let parent = path.parent().ok_or("activity gate has no parent")?;
    checked_path(parent, "activity.lock")?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        options.share_mode(if exclusive { 0 } else { FILE_SHARE_READ });
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let kind = if exclusive {
            libc::LOCK_EX
        } else {
            libc::LOCK_SH
        };
        if unsafe { libc::flock(file.as_raw_fd(), kind | libc::LOCK_NB) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        process::Command,
        sync::atomic::{AtomicU64, Ordering},
    };

    fn directory() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        std::env::var_os("NEARDESK_UPDATE_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!(
                "activity-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ))
    }

    #[test]
    fn active_operations_block_activation_and_activation_blocks_new_operations() {
        let root = directory();
        let gate = ActivityGate::open(&root).unwrap();
        let first = gate.enter().unwrap();
        let second = gate.enter().unwrap();
        assert!(gate.quiesce().is_err());
        drop(first);
        assert!(gate.quiesce().is_err());
        drop(second);
        let activation = gate.quiesce().unwrap();
        assert!(gate.enter().is_err());
        assert!(gate.quiesce().is_err());
        drop(activation);
        assert!(gate.enter().is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn admission_is_enforced_across_processes() {
        let root = directory();
        let gate = ActivityGate::open(&root).unwrap();
        let activation = gate.quiesce().unwrap();
        let child = |busy: bool| {
            Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "activity::tests::child_admission"])
                .env("NEARDESK_ACTIVITY_TEST_DIR", &root)
                .env("NEARDESK_ACTIVITY_TEST_BUSY", if busy { "1" } else { "0" })
                .output()
                .unwrap()
        };
        assert!(child(true).status.success());
        drop(activation);
        assert!(child(false).status.success());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "subprocess helper for admission_is_enforced_across_processes"]
    fn child_admission() {
        let root = PathBuf::from(std::env::var_os("NEARDESK_ACTIVITY_TEST_DIR").unwrap());
        let gate = ActivityGate::open(&root).unwrap();
        let busy = std::env::var("NEARDESK_ACTIVITY_TEST_BUSY").unwrap() == "1";
        assert_eq!(gate.enter().is_err(), busy);
    }
}
