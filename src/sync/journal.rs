//! Identity of the directory entry seen at agreement, and a bounded read of the NTFS journal.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    path::Path,
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct Object(pub u64, pub u64, pub u64); // volume, file reference, creation time

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Cursor {
    pub journal: u64,
    pub next: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub root: Object,
    pub key: String,
    pub cursor: Option<Cursor>,
    pub objects: BTreeMap<String, Object>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pending_cursors: BTreeMap<String, Option<Cursor>>,
    #[serde(default)]
    pub safety_v2: bool,
    /// This endpoint synchronizes ordinary directories and can keep empty parent directories.
    #[serde(default)]
    pub sync_directories: bool,
    /// These directories contain local-only names. An empty-directory deletion cannot remove them.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub local_children: std::collections::BTreeSet<String>,
    #[serde(default, skip_serializing_if = "super::ignore::IgnoreRules::is_empty")]
    pub ignore: super::ignore::IgnoreRules,
    /// Exact per-device mtime, including when equal content has different dates on each side.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub modified: BTreeMap<String, (u64, u32)>,
}

impl Observation {
    pub fn start(root: &Path, cursor: Option<Cursor>) -> io::Result<Self> {
        Ok(Self {
            root: object(root)?,
            key: hex::encode(hbb_common::config::Config::get_key_pair().1),
            cursor,
            objects: BTreeMap::new(),
            pending_cursors: BTreeMap::new(),
            safety_v2: true,
            sync_directories: true,
            local_children: Default::default(),
            ignore: Default::default(),
            modified: BTreeMap::new(),
        })
    }
    pub fn validate(&self) -> io::Result<()> {
        if self.key.len() != 64
            || !self.key.bytes().all(|b| b.is_ascii_hexdigit())
            || self.cursor.is_some_and(|c| c.next < 0)
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid sync observation identity or cursor"));
        }
        let mut budget = super::limits::IndexBudget::default();
        self.ignore.validate()?;
        if self.local_children.iter().any(|p| !self.is_directory(p)) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid local-only directory children"));
        }
        if self.modified.len() > self.objects.len()
            || self.modified.iter().any(|(p, (_, n))| *n >= 1_000_000_000 || !self.objects.contains_key(p))
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid sync modification records"));
        }
        for name in self.objects.keys() {
            super::paths::validate(name)?;
            budget.admit(name, 0)?;
        }
        if self.pending_cursors.len() > self.objects.len()
            || self
                .pending_cursors
                .iter()
                .any(|(p, c)| !self.objects.contains_key(p) || c.is_some_and(|s| s.next < 0))
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid pending sync cursors"));
        }
        Ok(())
    }
    pub fn is_directory(&self, path: &str) -> bool {
        self.sync_directories && self.objects.contains_key(path) && !self.modified.contains_key(path)
    }
    pub fn same_root(&self, other: &Self) -> bool {
        self.root == other.root && self.key == other.key
    }
}

#[cfg(unix)]
pub(super) fn handle_object(file: &fs::File) -> io::Result<Object> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok(Object(meta.dev(), meta.ino(), 0))
}

#[cfg(unix)]
pub fn object(path: &Path) -> io::Result<Object> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path)?;
    Ok(Object(meta.dev(), meta.ino(), 0))
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Edge {
    pub name: String,
    pub file: Object,
    pub parent: Object,
}

pub fn edges(old: &Observation, path: &str) -> Option<Vec<Edge>> {
    let mut result = Vec::new();
    let mut rel = path;
    while !rel.is_empty() {
        let (parent, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        let file = *old.objects.get(rel)?;
        let dir = if parent.is_empty() {
            old.root
        } else {
            *old.objects.get(parent)?
        };
        if file.0 != old.root.0 || dir.0 != old.root.0 {
            return None;
        }
        result.push(Edge {
            name: name.into(),
            file,
            parent: dir,
        });
        rel = parent;
    }
    Some(result)
}

#[derive(Default)]
pub struct Changes {
    // A file reference alone also matches another hard link to the same file.
    removed: HashMap<(u64, u64, String), i64>,
}
impl Changes {
    pub fn removal(&self, chain: &[Edge]) -> Option<i64> {
        chain.iter().find_map(|e| {
            self.removed
                .get(&(e.file.1, e.parent.1, e.name.clone()))
                .copied()
        })
    }
}
#[cfg(not(windows))]
pub fn window(_: &Path) -> Option<(Cursor, i64)> {
    None
}
#[cfg(not(windows))]
pub fn changes(_: &Path, _: Cursor, _: &std::collections::HashSet<u64>) -> Option<Changes> {
    None
}

#[cfg(windows)]
pub use windows::{changes, dispose_file, file_usn, lock_file, object, window};
#[cfg(windows)]
pub(super) use windows::handle_object;
#[cfg(windows)]
pub(super) use windows::handle_links;

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{
        ffi::OsString,
        mem::MaybeUninit,
        os::windows::{
            ffi::{OsStrExt, OsStringExt},
            fs::OpenOptionsExt,
            io::AsRawHandle,
        },
    };
    use winapi::um::{
        fileapi::{
            GetFileInformationByHandle, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
            BY_HANDLE_FILE_INFORMATION,
        },
        ioapiset::DeviceIoControl,
        winbase::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT},
        winnt::FILE_READ_ATTRIBUTES,
    };

    pub fn object(path: &Path) -> io::Result<Object> {
        let file = fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        handle_object(&file)
    }
    pub(in crate::sync) fn handle_object(file: &fs::File) -> io::Result<Object> {
        let info = handle_info(file)?;
        let join = |hi: u32, lo: u32| (u64::from(hi) << 32) | u64::from(lo);
        Ok(Object(
            info.dwVolumeSerialNumber.into(),
            join(info.nFileIndexHigh, info.nFileIndexLow),
            join(info.ftCreationTime.dwHighDateTime, info.ftCreationTime.dwLowDateTime),
        ))
    }
    pub(in crate::sync) fn handle_links(file: &fs::File) -> io::Result<u32> {
        Ok(handle_info(file)?.nNumberOfLinks)
    }
    fn handle_info(file: &fs::File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
        let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), info.as_mut_ptr()) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { info.assume_init() })
    }
    pub fn lock_file(path: &Path, expected: Object) -> io::Result<fs::File> {
        use winapi::um::winnt::{DELETE, FILE_SHARE_READ, GENERIC_READ};
        let file = fs::OpenOptions::new()
            .access_mode(GENERIC_READ | DELETE)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        if handle_object(&file)? != expected {
            return Err(io::Error::other("目标文件已重建"));
        }
        Ok(file)
    }
    pub fn dispose_file(file: fs::File) -> io::Result<()> {
        use winapi::um::{
            fileapi::{SetFileInformationByHandle, FILE_DISPOSITION_INFO},
            minwinbase::FileDispositionInfo,
        };
        let mut info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle().cast(),
                FileDispositionInfo,
                (&mut info as *mut FILE_DISPOSITION_INFO).cast(),
                std::mem::size_of_val(&info) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    fn volume(root: &Path) -> Option<fs::File> {
        let path: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut mount = vec![0u16; 32768];
        let mut guid = [0u16; 64];
        unsafe {
            if GetVolumePathNameW(path.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) == 0
                || GetVolumeNameForVolumeMountPointW(
                    mount.as_ptr(),
                    guid.as_mut_ptr(),
                    guid.len() as u32,
                ) == 0
            {
                return None;
            }
        }
        let end = guid.iter().position(|&v| v == 0)?.checked_sub(1)?;
        if guid[end] != b'\\' as u16 {
            return None;
        }
        let device = OsString::from_wide(&guid[..end]);
        fs::OpenOptions::new()
            .read(true)
            .open(&device)
            .or_else(|_| fs::OpenOptions::new().access_mode(0).open(&device))
            .ok()
    }
    fn control(file: &fs::File, code: u32, input: &[u8], output: &mut [u8]) -> Option<usize> {
        let mut count = 0;
        let input_ptr = if input.is_empty() {
            std::ptr::null_mut()
        } else {
            input.as_ptr() as *mut _
        };
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle().cast(),
                code,
                input_ptr,
                input.len() as u32,
                output.as_mut_ptr().cast(),
                output.len() as u32,
                &mut count,
                std::ptr::null_mut(),
            )
        };
        (ok != 0 && count as usize <= output.len()).then_some(count as usize)
    }
    fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
        Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
    }
    fn query(file: &fs::File) -> Option<(Cursor, i64)> {
        let mut buf = [0u8; 128];
        let len = control(file, 0x900f4, &[], &mut buf)?;
        if len < 32 {
            return None;
        }
        Some((
            Cursor {
                journal: u64_at(&buf, 0)?,
                next: u64_at(&buf, 16)? as i64,
            },
            (u64_at(&buf, 8)? as i64).max(u64_at(&buf, 24)? as i64),
        ))
    }
    pub fn window(root: &Path) -> Option<(Cursor, i64)> {
        query(&volume(root)?)
    }

    pub fn file_usn(file: &fs::File, expected: Object) -> Option<i64> {
        if handle_object(file).ok()? != expected { return None; }
        let mut bytes = [0u8; 512];
        // FSCTL_READ_FILE_USN_DATA with a V2 record containing the NTFS file ID.
        let count = control(file, 0x900eb, &[2, 0, 2, 0], &mut bytes)?;
        let record = bytes.get(..count)?;
        if record.get(4..6)? != 2u16.to_le_bytes() || u64_at(record, 8)? != expected.1 {
            return None;
        }
        i64::try_from(u64_at(record, 24)?).ok()
    }

    pub fn changes(
        root: &Path,
        from: Cursor,
        interested: &std::collections::HashSet<u64>,
    ) -> Option<Changes> {
        let file = volume(root)?;
        let (end, first) = query(&file)?;
        if from.journal != end.journal || from.next < first || from.next > end.next {
            return None;
        }
        let mut result = Changes::default();
        let mut buf = vec![0u8; 64 * 1024];
        let mut input = [0u8; 48]; // READ_USN_JOURNAL_DATA_V1, including version range
        input[8..12].copy_from_slice(&0x0000_3300u32.to_le_bytes()); // create, delete, rename old/new
        input[32..40].copy_from_slice(&from.journal.to_le_bytes());
        input[40..42].copy_from_slice(&2u16.to_le_bytes());
        input[42..44].copy_from_slice(&3u16.to_le_bytes());
        let mut pos = from.next;
        let mut pending = HashMap::new();
        let mut total = 0usize;
        while pos < end.next {
            input[..8].copy_from_slice(&pos.to_le_bytes());
            let len = control(&file, 0x900bb, &input, &mut buf)
                .or_else(|| control(&file, 0x903ab, &input, &mut buf))?;
            let next = u64_at(buf.get(..len)?, 0)? as i64;
            if next <= pos {
                return None;
            }
            examine_records(buf.get(8..len)?, end.next, interested,
                &mut pending, &mut result, &mut total)?;
            pos = next;
        }
        let (last, first) = query(&file)?;
        (last.journal == end.journal && first <= from.next).then_some(result)
    }

    fn examine_records(
        mut rows: &[u8],
        end: i64,
        interested: &std::collections::HashSet<u64>,
        pending: &mut HashMap<u64, ((u64, u64, String), i64)>,
        result: &mut Changes,
        total: &mut usize,
    ) -> Option<()> {
        while !rows.is_empty() {
            let length = u32::from_le_bytes(rows.get(..4)?.try_into().ok()?) as usize;
            if length < 60 || length % 8 != 0 {
                return None;
            }
            let rec = rows.get(..length)?;
            let major = u16::from_le_bytes(rec.get(4..6)?.try_into().ok()?);
            let (parent_off, usn_off, reason_off, name_off) = match major {
                2 => (16, 24, 40, 56),
                3 if u64_at(rec, 16)? == 0 && u64_at(rec, 32)? == 0 => (24, 40, 56, 72),
                _ => return None,
            };
            let usn = u64_at(rec, usn_off)? as i64;
            if usn >= end {
                break;
            }
            let id = u64_at(rec, 8)?;
            let parent = u64_at(rec, parent_off)?;
            let flags =
                u32::from_le_bytes(rec.get(reason_off..reason_off + 4)?.try_into().ok()?);
            let n =
                u16::from_le_bytes(rec.get(name_off..name_off + 2)?.try_into().ok()?) as usize;
            let off = u16::from_le_bytes(rec.get(name_off + 2..name_off + 4)?.try_into().ok()?)
                as usize;
            if n % 2 != 0 || off < name_off + 4 {
                return None;
            }
            if n > 0 && interested.contains(&id) {
                *total += 1;
                if *total > super::super::limits::LEGACY_FILES {
                    return None;
                }
                let name = String::from_utf16(
                    &rec.get(off..off + n)?
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect::<Vec<_>>(),
                )
                .ok()?;
                let edge = (id, parent, name);
                if flags & 0x0200 != 0 {
                    result.removed.insert(edge, usn);
                } else if flags & 0x2000 != 0 {
                    // A later arrival at the same directory entry revokes a prior departure.
                    result.removed.remove(&edge);
                    if let Some((old, at)) = pending.remove(&id) {
                        if old != edge {
                            result.removed.insert(old, at);
                        }
                    }
                } else if flags & 0x1000 != 0 {
                    pending.insert(id, (edge, usn));
                } else if flags & 0x0100 != 0 {
                    result.removed.remove(&edge);
                    pending.remove(&id);
                }
            }
            rows = &rows[length..];
        }
        Some(())
    }

    #[cfg(test)]
    #[test]
    fn volume_traffic_does_not_consume_the_tracked_file_budget() {
        let mut row = [0u8; 64];
        row[..4].copy_from_slice(&64u32.to_le_bytes());
        row[4..6].copy_from_slice(&2u16.to_le_bytes());
        row[8..16].copy_from_slice(&5u64.to_le_bytes());
        row[16..24].copy_from_slice(&9u64.to_le_bytes());
        row[24..32].copy_from_slice(&1i64.to_le_bytes());
        row[40..44].copy_from_slice(&0x200u32.to_le_bytes());
        row[56..58].copy_from_slice(&2u16.to_le_bytes());
        row[58..60].copy_from_slice(&60u16.to_le_bytes());
        row[60..62].copy_from_slice(&u16::from(b'x').to_le_bytes());
        let interested = std::collections::HashSet::from([8]);
        let mut changes = Changes::default();
        let mut pending = HashMap::new();
        let mut total = 0;
        let batch = row.repeat(1000);
        for _ in 0..150 {
            examine_records(&batch, 10, &interested, &mut pending, &mut changes, &mut total).unwrap();
        }
        row[8..16].copy_from_slice(&8u64.to_le_bytes());
        examine_records(&row, 10, &interested, &mut pending, &mut changes, &mut total).unwrap();
        assert_eq!(total, 1);
        assert_eq!(changes.removed.get(&(8, 9, "x".into())), Some(&1));
    }
}
