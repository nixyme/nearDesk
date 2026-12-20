use std::{
    fs, io,
    path::Path,
    sync::{atomic::{AtomicBool, AtomicU64, Ordering}, Arc, OnceLock, RwLock},
    time::Instant,
};

// Config files are replaced as well as edited in place. Watch their parent
// before loading the first snapshot so a rename cannot strand an old file handle.
static GENERATION: AtomicU64 = AtomicU64::new(1);
static WATCHING: AtomicBool = AtomicBool::new(false);
const FILES: [&str; 3] = ["transport-composition.json", "encoder-composition.json", "qos-composition.json"];

pub struct Live<T> {
    snapshot: RwLock<(u64, Arc<T>)>,
}

impl<T> Live<T> {
    pub fn get(slot: &'static OnceLock<Self>, load: impl Fn() -> T) -> Arc<T> where T: 'static {
        Self::at_revision(slot, generation(), load)
    }

    fn at_revision(slot: &OnceLock<Self>, current: u64, load: impl Fn() -> T) -> Arc<T> {
        let state = slot.get_or_init(|| Self { snapshot: RwLock::new((current, Arc::new(load()))) });
        {
            let snapshot = state.snapshot.read().unwrap();
            if snapshot.0 >= current { return snapshot.1.clone(); }
        }
        let mut snapshot = state.snapshot.write().unwrap();
        if snapshot.0 < current { *snapshot = (current, Arc::new(load())); }
        snapshot.1.clone()
    }
}

fn generation() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let since = START.get_or_init(|| {
        let root = hbb_common::config::Config::path("");
        let registered = fs::create_dir_all(&root).and_then(|_| watch(&root));
        if let Err(e) = registered { hbb_common::log::debug!("Configuration watch: {e}"); }
        Instant::now()
    });
    let revision = GENERATION.load(Ordering::Acquire);
    if WATCHING.load(Ordering::Acquire) { revision } else { revision + since.elapsed().as_secs() }
}

// The fallback re-reads only on an actual consumer call. Healthy desktop watches
// avoid even metadata reads in the selector and QoS paths.
fn run_watch(mut next: impl FnMut() -> io::Result<()> + Send + 'static, root: &Path) -> io::Result<()> {
    let root = root.to_owned();
    let snapshot = move || FILES.map(|name| fs::read(root.join(name)).ok());
    let mut last = snapshot();
    WATCHING.store(true, Ordering::Release);
    let worker = std::thread::Builder::new().name("composition-watch".into()).spawn(move || {
        while next().is_ok() {
            let current = snapshot();
            if current != last {
                last = current;
                GENERATION.fetch_add(1, Ordering::Release);
            }
        }
        WATCHING.store(false, Ordering::Release);
    });
    if worker.is_err() { WATCHING.store(false, Ordering::Release); }
    worker.map(|_| ())
}

#[cfg(windows)]
fn watch(root: &Path) -> io::Result<()> {
    run_watch(directory_events(root)?, root)
}

#[cfg(windows)]
pub(crate) fn directory_events(root: &Path) -> io::Result<impl FnMut() -> io::Result<()> + Send + 'static> {
    use std::{ffi::OsStr, os::windows::ffi::OsStrExt};
    use winapi::um::{fileapi::*, handleapi::INVALID_HANDLE_VALUE, synchapi::WaitForSingleObject,
        winbase::{INFINITE, WAIT_OBJECT_0}, winnt::*};
    let path: Vec<u16> = OsStr::new(root).encode_wide().chain(Some(0)).collect();
    let handle = unsafe { FindFirstChangeNotificationW(path.as_ptr(), 0,
        FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE) };
    if handle == INVALID_HANDLE_VALUE { return Err(io::Error::last_os_error()); }
    struct Notification(usize);
    impl Drop for Notification { fn drop(&mut self) { unsafe { FindCloseChangeNotification(self.0 as _); } } }
    impl Notification {
        fn next(&self) -> io::Result<()> {
            let ok = unsafe { WaitForSingleObject(self.0 as _, INFINITE) == WAIT_OBJECT_0 &&
                FindNextChangeNotification(self.0 as _) != 0 };
            if ok { Ok(()) } else { Err(io::Error::last_os_error()) }
        }
    }
    let subscription = Notification(handle as usize);
    Ok(move || subscription.next())
}

#[cfg(target_os = "linux")]
fn watch(root: &Path) -> io::Result<()> {
    use hbb_common::libc;
    use std::{ffi::CString, io::Read, os::{fd::{AsRawFd, FromRawFd}, unix::ffi::OsStrExt}};
    let path = CString::new(root.as_os_str().as_bytes())?;
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
    if fd < 0 { return Err(io::Error::last_os_error()); }
    let mut file = unsafe { fs::File::from_raw_fd(fd) };
    let mask = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_MOVED_FROM | libc::IN_DELETE | libc::IN_DELETE_SELF;
    if unsafe { libc::inotify_add_watch(file.as_raw_fd(), path.as_ptr(), mask) } < 0 {
        return Err(io::Error::last_os_error());
    }
    run_watch(move || {
        let mut buffer = [0u8; 4096];
        let count = file.read(&mut buffer)?;
        let mut offset = 0;
        while offset + std::mem::size_of::<libc::inotify_event>() <= count {
            let event = unsafe { std::ptr::read_unaligned(buffer.as_ptr().add(offset).cast::<libc::inotify_event>()) };
            if event.mask & (libc::IN_IGNORED | libc::IN_DELETE_SELF) != 0 {
                return Err(io::ErrorKind::NotFound.into());
            }
            offset += std::mem::size_of::<libc::inotify_event>() + event.len as usize;
        }
        Ok(())
    }, root)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn watch(_: &Path) -> io::Result<()> { Err(io::ErrorKind::Unsupported.into()) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_keep_their_snapshot_and_new_calls_adopt_the_new_revision() {
        let slot = OnceLock::new();
        let first = Live::at_revision(&slot, 1, || "old");
        let cached = Live::at_revision(&slot, 1, || panic!("reloaded unchanged composition"));
        assert!(Arc::ptr_eq(&first, &cached));
        let updated = Live::at_revision(&slot, 2, || "new");
        let stale_reader = Live::at_revision(&slot, 1, || panic!("restored an old revision"));
        assert!(Arc::ptr_eq(&updated, &stale_reader));
        assert_eq!((*first, *updated), ("old", "new"));
    }
}
