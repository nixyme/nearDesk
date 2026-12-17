use crate::{manifest::validate_path, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

pub fn checked_path(root: &Path, relative: &str) -> Result<PathBuf> {
    validate_path(relative)?;
    reject_link(root)?;
    let mut path = root.to_path_buf();
    for part in relative.split('/') {
        path.push(part);
        reject_link(&path)?;
    }
    Ok(path)
}

fn reject_link(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            #[cfg(windows)]
            let link = {
                use std::os::windows::fs::MetadataExt;
                metadata.file_attributes() & 0x400 != 0
            };
            #[cfg(not(windows))]
            let link = metadata.file_type().is_symlink();
            if link {
                return Err(format!("refusing link or reparse point: {}", path.display()).into());
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// The lease must cover an entire mutation, not just the write of its ready marker.
/// OS ownership is released on process death; there is no stale PID file to guess about.
pub struct Lease {
    _file: File,
    path: PathBuf,
}

impl Lease {
    pub fn acquire(path: &Path) -> Result<Self> {
        reject_link(path)?;
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            // Share mode enforces exclusivity. An existing lease has no data to write.
            let mut options = OpenOptions::new();
            options.read(true).share_mode(0);
            match options.open(path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    options.write(true).create(true).truncate(false).open(path)?
                }
                result => result?,
            }
        };
        #[cfg(not(windows))]
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // The open descriptor is retained in the guard, so flock lives for exactly this lease.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        Ok(Self { _file: file, path: path.to_owned() })
    }

    pub(crate) fn holds(&self, path: &Path) -> bool {
        self.path == path
    }
}

/// Callers hold their store lease. A fixed temporary name is then safe and recoverable after death.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    reject_link(path)?;
    let tmp = path.with_extension("writing");
    reject_link(&tmp)?;
    let mut file = File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    replace(&tmp, path)?;
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn replace(from: &Path, to: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let from: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    // Windows readers can briefly omit FILE_SHARE_DELETE. Keep the previous file
    // intact while waiting; a persistent lock/permission failure still propagates.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        // Both strings remain NUL-terminated and live for every synchronous attempt.
        if unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } != 0
        {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(5 | 32 | 33))
            || std::time::Instant::now() >= deadline
        {
            return Err(error.into());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(not(windows))]
pub(crate) fn replace(from: &Path, to: &Path) -> Result<()> {
    fs::rename(from, to)?;
    Ok(())
}
