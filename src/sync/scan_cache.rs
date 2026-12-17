use super::{super::journal::{self, Cursor, Object}, ScanBuffer};
use std::{
    collections::{HashMap, VecDeque}, fs, io,
    os::windows::fs::OpenOptionsExt, path::Path, sync::{Arc, Mutex, OnceLock},
};
use winapi::um::{winbase::FILE_FLAG_OPEN_REPARSE_POINT, winnt::FILE_SHARE_READ};

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct Version {
    object: Object,
    journal: u64,
    usn: i64,
    size: u64,
    written: i64,
    changed: i64,
}

type Digests = Arc<[[u8; 16]]>;

struct Cached {
    checked_at: i64,
    blocks: Digests,
}

#[derive(Default)]
struct Cache {
    files: HashMap<Version, Cached>,
    oldest: VecDeque<Version>,
    blocks: usize,
}

const MAX_CACHED_FILES: usize = 16_384;
// One maximum-size index fits in 16 MiB of packed digests, without per-block allocations.
const MAX_CACHED_BLOCKS: usize = super::super::limits::MAX_BLOCKS;

impl Cache {
    fn lookup(&mut self, version: &Version, first: i64, next: i64) -> Option<Digests> {
        let cached = self.files.get_mut(version)?;
        // An unchanged file's last write can predate the oldest retained record.
        // The journal must cover the interval since we last verified this version.
        if !(first..=next).contains(&cached.checked_at) {
            return None;
        }
        cached.checked_at = next;
        Some(cached.blocks.clone())
    }

    fn insert(&mut self, version: Version, checked_at: i64, blocks: Digests) {
        if let Some(previous) = self.files.get_mut(&version) {
            if previous.checked_at <= checked_at {
                *previous = Cached { checked_at, blocks };
            }
            return;
        }
        while self.files.len() >= MAX_CACHED_FILES || self.blocks + blocks.len() > MAX_CACHED_BLOCKS {
            let Some(old) = self.oldest.pop_front() else { break };
            if let Some(previous) = self.files.remove(&old) { self.blocks -= previous.blocks.len(); }
        }
        self.blocks += blocks.len();
        self.files.insert(version, Cached { checked_at, blocks });
        self.oldest.push_back(version);
    }
}

pub(super) fn hashes(path: &Path, object: Object, window: Option<(Cursor, i64)>,
    buffer: &mut ScanBuffer) -> io::Result<Vec<String>> {
    let Some((end, first)) = window else { return buffer.hash(&mut fs::File::open(path)?) };
    // Withhold write/delete sharing through lookup and hashing. Writers can retain an old
    // USN until their handle closes, so a sharing violation requires a full read.
    let Ok(mut file) = fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path) else {
        return buffer.hash(&mut fs::File::open(path)?);
    };
    let Some(usn) = journal::file_usn(&file, object).filter(|v| *v > 0 && *v < end.next) else {
        return buffer.hash(&mut file);
    };
    hash_open(&mut file, object, (end, first), usn, buffer)
}

fn hash_open(file: &mut fs::File, object: Object, (end, first): (Cursor, i64), usn: i64, buffer: &mut ScanBuffer) -> io::Result<Vec<String>> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::{GetFileInformationByHandleEx, FileBasicInfo, FILE_BASIC_INFO}};
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let mut info = FILE_BASIC_INFO::default();
    if unsafe { GetFileInformationByHandleEx(HANDLE(file.as_raw_handle()), FileBasicInfo,
        (&mut info as *mut FILE_BASIC_INFO).cast(), std::mem::size_of_val(&info) as u32) }.is_err() {
        return buffer.hash(file);
    }
    let version = Version { object, journal: end.journal, usn, size:file.metadata()?.len(),
        written:info.LastWriteTime, changed:info.ChangeTime };
    let cache = CACHE.get_or_init(Default::default);
    let hit = cache.lock().unwrap().lookup(&version, first, end.next);
    let blocks = match hit {
        Some(blocks) => blocks,
        None => {
            let blocks: Digests = buffer.hash_with(file, |digest| digest)?.into();
            if blocks.len() as u64 == version.size.div_ceil(super::super::BLOCK_SIZE as u64) {
                cache.lock().unwrap().insert(version, end.next, blocks.clone());
            }
            blocks
        }
    };
    Ok(blocks.iter().map(hex::encode).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::windows::io::AsRawHandle, ptr};
    use winapi::um::{handleapi::CloseHandle, memoryapi::{CreateFileMappingW, FlushViewOfFile, MapViewOfFile, UnmapViewOfFile, FILE_MAP_WRITE},
        winnt::PAGE_READWRITE};

    #[test]
    fn cold_files_are_reusable_only_across_continuous_observations() {
        let mut cache = Cache::default();
        let version = Version {
            object: Object(1, 2, 3), journal: 4, usn: 5, size: 1, written: 6, changed: 7,
        };
        cache.insert(version, 100, Arc::from([[1; 16]]));
        assert!(cache.lookup(&version, 80, 120).is_some());
        assert!(cache.lookup(&version, 110, 140).is_some());
        assert!(cache.lookup(&version, 141, 150).is_none());
        assert!(cache.lookup(&version, 100, 139).is_none());
        assert!(cache.lookup(&Version { journal: 9, ..version }, 100, 150).is_none());
        assert!(cache.lookup(&Version { usn: 8, ..version }, 100, 150).is_none());
        cache.insert(version, 150, Arc::from([[2; 16]]));
        assert_eq!(cache.lookup(&version, 150, 160).unwrap()[0], [2; 16]);
        assert_eq!((cache.blocks, cache.oldest.len()), (1, 1));
    }

    #[test]
    fn unchanged_journal_value_does_not_mask_equal_length_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("same-usn");
        fs::write(&path, b"first").unwrap();
        let object = journal::object(&path).unwrap();
        let hash = || hash_open(&mut fs::File::open(&path).unwrap(), object, (Cursor { journal: 11, next: 13 }, 0), 12,
            &mut ScanBuffer::new(&|| true)).unwrap();
        let before = hash();
        fs::write(&path, b"other").unwrap();
        let future = std::time::SystemTime::now() + std::time::Duration::from_secs(1);
        fs::File::options().write(true).open(&path).unwrap().set_modified(future).unwrap();
        assert_ne!(hash(), before);
    }

    #[test]
    fn mapping_rewrite_after_closing_the_file_handle_changes_the_hash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mapped");
        fs::write(&path, [4; 4096]).unwrap();
        let object = journal::object(&path).unwrap();
        let window = journal::window(dir.path()).expect("NTFS USN journal fixture");
        let mut buffer = ScanBuffer::new(&|| true);
        let mut current = || hashes(&path, object, Some(window), &mut buffer).unwrap();
        let initial = current();
        let file = fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        unsafe {
            let mapping = CreateFileMappingW(file.as_raw_handle().cast(), ptr::null_mut(), PAGE_READWRITE, 0, 0, ptr::null());
            assert!(!mapping.is_null());
            let view = MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, 4096);
            assert!(!view.is_null());
            drop(file);
            ptr::write_bytes(view.cast::<u8>(), 9, 4096);
            assert_ne!(FlushViewOfFile(view, 4096), 0);
            assert_ne!(UnmapViewOfFile(view), 0);
            assert_ne!(CloseHandle(mapping), 0);
        }
        assert_ne!(initial, current());
    }
}
