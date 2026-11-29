//! Space reported by the filesystem containing this replica's actual directory.

use std::{fs, io, path::Path};

#[derive(serde::Serialize)]
struct Space {
    available: u64,
    total: u64,
}

pub(crate) fn query(root: &str) -> String {
    read(Path::new(root))
        .ok()
        .and_then(|space| serde_json::to_string(&space).ok())
        .unwrap_or_default()
}

fn read(root: &Path) -> io::Result<Space> {
    if !root.is_absolute() || !fs::metadata(root)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an absolute directory",
        ));
    }
    let space = volume_space(root)?;
    if space.total == 0 || space.available > space.total {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid filesystem capacity",
        ));
    }
    Ok(space)
}

#[cfg(windows)]
fn volume_space(root: &Path) -> io::Result<Space> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{core::PCWSTR, Win32::Storage::FileSystem::GetDiskFreeSpaceExW};

    // Use the actual directory, including mounted volumes and UNC share roots.
    let mut path: Vec<_> = fs::canonicalize(root)?.as_os_str().encode_wide().collect();
    if path.last() != Some(&(b'\\' as u16)) {
        path.push(b'\\' as u16);
    }
    path.push(0);
    let mut space = Space {
        available: 0,
        total: 0,
    };
    // Both output values reflect the calling user's quota on Windows.
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(path.as_ptr()),
            Some(&mut space.available),
            Some(&mut space.total),
            None,
        )
    }?;
    Ok(space)
}

#[cfg(unix)]
fn volume_space(root: &Path) -> io::Result<Space> {
    use hbb_common::libc;
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};

    let path = CString::new(root.as_os_str().as_bytes())?;
    let mut stats = MaybeUninit::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // statvfs initialized the output. f_bavail excludes reserved blocks.
    let stats = unsafe { stats.assume_init() };
    let unit = if stats.f_frsize == 0 {
        stats.f_bsize
    } else {
        stats.f_frsize
    } as u64;
    let bytes = |blocks: u64| {
        blocks
            .checked_mul(unit)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "filesystem size overflow"))
    };
    Ok(Space {
        available: bytes(stats.f_bavail as u64)?,
        total: bytes(stats.f_blocks as u64)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_volume_of_an_existing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("容量");
        fs::create_dir(&nested).unwrap();
        let result: serde_json::Value =
            serde_json::from_str(&query(nested.to_str().unwrap())).unwrap();
        let available = result["available"].as_u64().unwrap();
        let total = result["total"].as_u64().unwrap();
        assert!(total > 0 && available <= total);
    }

    #[test]
    fn invalid_paths_never_fall_back_to_the_process_disk() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("unmounted");
        assert!(query(missing.to_str().unwrap()).is_empty());
        fs::write(&missing, b"file").unwrap();
        assert!(query(missing.to_str().unwrap()).is_empty());
        assert!(query(".").is_empty());
    }
}
