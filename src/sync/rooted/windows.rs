use super::*;
use ntapi::{ntioapi::*, ntrtl::RtlNtStatusToDosError};
use std::{fs::OpenOptions, mem, os::windows::{fs::OpenOptionsExt, io::{AsRawHandle, FromRawHandle}}, ptr};
use winapi::{shared::ntdef::{OBJECT_ATTRIBUTES, OBJ_CASE_INSENSITIVE, UNICODE_STRING}, um::{winbase::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT}, winnt::*}};

pub(super) fn root(path: &Path) -> io::Result<File> {
    let root = OpenOptions::new().access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).open(path)?;
    let meta = root.metadata()?;
    if !meta.is_dir() || super::super::paths::is_link(&meta) { return Err(io::ErrorKind::InvalidInput.into()); }
    Ok(root)
}

fn status(value: i32) -> io::Result<()> {
    if value < 0 { Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(value) } as i32)) } else { Ok(()) }
}

fn child(parent: &File, name: &str, access: u32, flags: u32, share: u32, create: bool) -> io::Result<File> {
    let mut text: Vec<u16> = name.encode_utf16().collect();
    let len = u16::try_from(text.len() * 2).map_err(|_| io::ErrorKind::InvalidInput)?;
    let mut name = UNICODE_STRING { Length: len, MaximumLength: len, Buffer: text.as_mut_ptr() };
    unsafe {
        let mut attr: OBJECT_ATTRIBUTES = mem::zeroed();
        attr.Length = mem::size_of_val(&attr) as _;
        attr.RootDirectory = parent.as_raw_handle().cast();
        attr.Attributes = OBJ_CASE_INSENSITIVE;
        attr.ObjectName = &mut name;
        let mut handle = ptr::null_mut();
        status(NtCreateFile(&mut handle, access | SYNCHRONIZE, &mut attr, &mut mem::zeroed(),
            ptr::null_mut(), FILE_ATTRIBUTE_NORMAL, share, if create { FILE_OPEN_IF } else { FILE_OPEN },
            flags | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT, ptr::null_mut(), 0))?;
        let file = File::from_raw_handle(handle.cast());
        if super::super::paths::is_link(&file.metadata()?) { return Err(io::ErrorKind::InvalidInput.into()); }
        Ok(file)
    }
}

pub(super) fn directory(parent: &File, name: &str, create: bool) -> io::Result<File> {
    child(parent, name, FILE_TRAVERSE | FILE_READ_ATTRIBUTES, FILE_DIRECTORY_FILE, FILE_SHARE_READ | FILE_SHARE_WRITE, create)
}

pub(super) fn file(entry: &Entry, write: bool, create: bool) -> io::Result<File> {
    let (access, share) = if write { (GENERIC_READ | GENERIC_WRITE | DELETE, FILE_SHARE_READ) }
        else { (GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE) };
    child(&entry.parent, &entry.name, access, FILE_NON_DIRECTORY_FILE, share, create)
}

pub(super) fn links(file: &File) -> io::Result<u64> {
    super::super::journal::handle_links(file).map(u64::from)
}

pub(super) fn replace(_: &Entry, verified: File, dest: &Entry) -> io::Result<()> {
    let name: Vec<u16> = dest.name.encode_utf16().collect();
    let size = mem::size_of::<FILE_RENAME_INFORMATION>() + name.len() * 2;
    let mut storage = vec![0usize; size.div_ceil(mem::size_of::<usize>())];
    unsafe {
        let info = storage.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        (*info).ReplaceIfExists = 1;
        (*info).RootDirectory = dest.parent.as_raw_handle().cast();
        (*info).FileNameLength = (name.len() * 2) as _;
        ptr::copy_nonoverlapping(name.as_ptr(), (*info).FileName.as_mut_ptr(), name.len());
        status(NtSetInformationFile(verified.as_raw_handle().cast(), &mut mem::zeroed(),
            info.cast(), size as _, FileRenameInformation))
    }
}
