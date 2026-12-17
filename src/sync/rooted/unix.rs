use super::*;
use std::{ffi::CString, fs::OpenOptions, os::unix::{fs::{OpenOptionsExt, MetadataExt}, io::{AsRawFd, FromRawFd}}};

pub(super) fn root(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(path)
}

fn open(parent: &File, name: &CString, flags: i32) -> io::Result<File> {
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC | libc::O_NOFOLLOW, 0o600) };
    if fd < 0 { return Err(io::Error::last_os_error()); }
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(super) fn directory(parent: &File, name: &str, create: bool) -> io::Result<File> {
    let name = CString::new(name)?;
    let flags = libc::O_DIRECTORY | libc::O_RDONLY;
    match open(parent, &name, flags) {
        Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
            if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::AlreadyExists { return Err(e); }
            }
            open(parent, &name, flags)
        }
        result => result,
    }
}

pub(super) fn file(entry: &Entry, write: bool, create: bool) -> io::Result<File> {
    let mut flags = if write { libc::O_RDWR } else { libc::O_RDONLY };
    if create { flags |= libc::O_CREAT; }
    let file = open(&entry.parent, &CString::new(entry.name.as_str())?, flags | libc::O_NONBLOCK)?;
    if !file.metadata()?.is_file() { return Err(io::ErrorKind::InvalidInput.into()); }
    Ok(file)
}

pub(super) fn links(file: &File) -> io::Result<u64> { Ok(file.metadata()?.nlink()) }

pub(super) fn replace(from: &Entry, verified: File, to: &Entry) -> io::Result<()> {
    let expected = verified.metadata()?;
    let current = from.read()?.metadata()?;
    if (expected.dev(), expected.ino(), expected.nlink()) != (current.dev(), current.ino(), 1) {
        return Err(io::Error::other("sync staging file changed"));
    }
    let (a, b) = (CString::new(from.name.as_str())?, CString::new(to.name.as_str())?);
    if unsafe { libc::renameat(from.parent.as_raw_fd(), a.as_ptr(), to.parent.as_raw_fd(), b.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
