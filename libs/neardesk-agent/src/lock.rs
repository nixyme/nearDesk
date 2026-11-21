use std::{
    fs::{File, OpenOptions},
    path::Path,
};

/// Kernel-owned lock; a crash releases it automatically. The zero-byte lock file stays in
/// place because unlinking a locked inode lets a second process lock a different inode.
pub(super) fn acquire(path: &Path) -> Result<File, String> {
    if std::fs::symlink_metadata(path).map_or(false, |m| !m.is_file() || m.file_type().is_symlink())
    {
        return Err("lock path must be an ordinary file".into());
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("cannot acquire {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(format!("{} is in use", path.display()));
        }
    }
    Ok(file)
}
