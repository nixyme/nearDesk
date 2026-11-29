//! Local landing and remote read boundaries for binary log files.
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const BLOCK_BYTES: usize = 128 * 1024;

pub fn hash_prefix(file: &mut File, length: u64) -> Result<Sha256, String> {
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut left = length;
    let mut buffer = vec![0; BLOCK_BYTES];
    while left > 0 {
        let size = left.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..size])
            .map_err(|e| e.to_string())?;
        hash.update(&buffer[..size]);
        left -= size as u64;
    }
    Ok(hash)
}

// Check the opened handle as well as the path: swapping a symlink between canonicalize and
// open must not turn a granted log directory into arbitrary read access.
#[cfg(target_os = "linux")]
pub(crate) fn opened_path(file: &File) -> io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

#[cfg(target_os = "macos")]
pub(crate) fn opened_path(file: &File) -> io::Result<PathBuf> {
    use std::os::{fd::AsRawFd, unix::ffi::OsStringExt};
    let mut buffer = vec![0u8; 1024];
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buffer.as_mut_ptr()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    buffer.truncate(buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len()));
    Ok(PathBuf::from(std::ffi::OsString::from_vec(buffer)))
}

#[cfg(windows)]
pub(crate) fn opened_path(file: &File) -> io::Result<PathBuf> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut buffer = vec![0u16; 32768];
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            0,
        )
    };
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    if length as usize >= buffer.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "path too long"));
    }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(
        &buffer[..length as usize],
    )))
}

pub fn open_granted(path: &Path, roots: &[PathBuf]) -> Result<File, String> {
    if !path.is_absolute() {
        return Err("remote file path must be absolute".into());
    }
    let canonical = path.canonicalize().map_err(|e| e.to_string())?;
    if !roots.iter().any(|root| canonical.starts_with(root)) {
        return Err("file is outside this controller's granted roots".into());
    }
    if !canonical.is_file() {
        return Err("only regular files can be downloaded".into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(canonical).map_err(|e| e.to_string())?;
    let actual = opened_path(&file).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file()
        || !roots.iter().any(|root| actual.starts_with(root))
    {
        return Err("opened file escaped the granted roots".into());
    }
    Ok(file)
}

/// A persistent partial file is bound to the paired device key and remote path. Successful
/// delivery uses a hard link as an atomic no-replace publish; existing user files are safe.
pub struct Landing {
    pub file: File,
    pub hash: Sha256,
    pub offset: u64,
    pub destination: PathBuf,
    part: PathBuf,
    metadata: PathBuf,
    _lock_file: File,
}

impl Landing {
    pub fn open(root: &Path, requested: &Path, source: &str) -> Result<Self, String> {
        if !requested.is_absolute() {
            return Err("destination must be an absolute local path".into());
        }
        let parent = requested
            .parent()
            .ok_or("destination has no parent")?
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !parent.starts_with(root) {
            return Err("destination is outside download_root".into());
        }
        let name = requested
            .file_name()
            .ok_or("destination has no filename")?
            .to_str()
            .ok_or("destination filename must be UTF-8")?;
        let destination = parent.join(name);
        if std::fs::symlink_metadata(&destination).is_ok() {
            return Err("destination already exists; choose a new filename".into());
        }
        let part = parent.join(format!(".{name}.neardesk-part"));
        let metadata = parent.join(format!(".{name}.neardesk-part.json"));
        let lock = parent.join(format!(".{name}.neardesk-lock"));
        let lock_file = crate::lock::acquire(&lock)?;
        Self::open_locked(root, destination, part, metadata, lock_file, source)
    }

    fn open_locked(
        root: &Path,
        destination: PathBuf,
        part: PathBuf,
        metadata: PathBuf,
        lock_file: File,
        source: &str,
    ) -> Result<Self, String> {
        let expected = serde_json::json!({"version":1,"source":source}).to_string();
        let file = if std::fs::symlink_metadata(&part).is_ok() {
            let mut meta = open_granted(&metadata, &[root.to_path_buf()])?;
            if meta.metadata().map_err(|e| e.to_string())?.len() > 4096 {
                return Err("invalid partial metadata".into());
            }
            let mut text = String::new();
            meta.read_to_string(&mut text).map_err(|e| e.to_string())?;
            if text != expected {
                return Err("partial file belongs to a different remote source".into());
            }
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&part)
                .map_err(|e| e.to_string())?;
            if opened_path(&file).map_err(|e| e.to_string())? != part {
                return Err("partial file is redirected".into());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if file.metadata().map_err(|e| e.to_string())?.nlink() != 1 {
                    return Err("partial file has unexpected hard links".into());
                }
            }
            file
        } else {
            let mut meta = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&metadata)
                .map_err(|e| e.to_string())?;
            meta.write_all(expected.as_bytes())
                .map_err(|e| e.to_string())?;
            meta.sync_all().map_err(|e| e.to_string())?;
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&part)
            {
                Ok(file) => file,
                Err(error) => {
                    // This invocation created the metadata; do not leave an orphan that
                    // prevents retry after an ordinary creation/permission failure.
                    drop(meta);
                    let _ = std::fs::remove_file(&metadata);
                    return Err(error.to_string());
                }
            }
        };
        let offset = file.metadata().map_err(|e| e.to_string())?.len();
        let mut result = Self {
            file,
            hash: Sha256::new(),
            offset,
            destination,
            part,
            metadata,
            _lock_file: lock_file,
        };
        result.hash = hash_prefix(&mut result.file, offset)?;
        Ok(result)
    }

    pub fn finish(&mut self, expected: &str, size: u64) -> Result<(), String> {
        if self.file.metadata().map_err(|e| e.to_string())?.len() != size
            || hex::encode(self.hash.clone().finalize()) != expected
        {
            return Err("file size or SHA-256 mismatch; partial retained".into());
        }
        self.file.sync_all().map_err(|e| e.to_string())?;
        std::fs::hard_link(&self.part, &self.destination)
            .map_err(|e| format!("cannot publish verified file without overwriting: {e}"))?;
        let _ = std::fs::remove_file(&self.part);
        let _ = std::fs::remove_file(&self.metadata);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "agent-landing-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn concurrent_downloads_cannot_share_a_partial_and_drop_unlocks_it() {
        let root = Scratch::new();
        let target = root.0.join("flight.bin");
        let first = Landing::open(&root.0, &target, "paired-key:/logs/1").unwrap();
        assert!(Landing::open(&root.0, &target, "paired-key:/logs/1").is_err());
        drop(first);
        assert!(Landing::open(&root.0, &target, "other-key:/logs/1").is_err());
        assert!(Landing::open(&root.0, &target, "paired-key:/logs/1").is_ok());
    }

    #[test]
    fn wrong_hash_never_publishes_a_final_file_and_existing_files_survive() {
        let root = Scratch::new();
        let target = root.0.join("flight.bin");
        let mut file = Landing::open(&root.0, &target, "source").unwrap();
        file.file.write_all(b"log").unwrap();
        file.hash.update(b"log");
        assert!(file.finish(&"0".repeat(64), 3).is_err());
        assert!(!target.exists());
        std::fs::write(&target, b"user file").unwrap();
        assert!(file
            .finish(&hex::encode(Sha256::digest(b"log")), 3)
            .is_err());
        assert_eq!(std::fs::read(target).unwrap(), b"user file");
    }

    #[cfg(unix)]
    #[test]
    fn remote_symlink_cannot_escape_its_granted_directory() {
        let root = Scratch::new();
        let logs = root.0.join("logs");
        std::fs::create_dir(&logs).unwrap();
        let secret = root.0.join("outside");
        std::fs::write(&secret, b"not a log").unwrap();
        std::os::unix::fs::symlink(secret, logs.join("escape")).unwrap();
        assert!(open_granted(&logs.join("escape"), &[logs]).is_err());
    }
}
