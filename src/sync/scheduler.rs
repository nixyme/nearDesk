//! A foreground window and a service worker use the same authenticated sync engine.
//! The locks live in the user's configuration and Windows releases them on process exit.
use fs2::FileExt;
use hbb_common::{config::Config, log, tokio};
use std::{
    fs::{self, File}, io, path::Path,
    sync::{mpsc, Mutex, OnceLock},
    time::{Duration, Instant},
};

#[derive(Default)]
struct Scheduler {
    foreground: Option<File>,
    owner: Option<File>,
}

fn lock_file(path: &Path, name: &str) -> io::Result<File> {
    File::options().create(true).truncate(false).read(true).write(true).open(path.join(name))
}

fn try_exclusive(file: &File) -> io::Result<bool> {
    match FileExt::try_lock_exclusive(file) {
        Ok(()) => Ok(true),
        Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => Ok(false),
        Err(e) => Err(e),
    }
}

impl Scheduler {
    fn claim(&mut self, dir: &Path, worker: bool) -> io::Result<bool> {
        if worker {
            let foreground = lock_file(dir, "foreground.lock")?;
            if !try_exclusive(&foreground)? { return Ok(false); }
        } else if self.foreground.is_none() {
            fs::create_dir_all(dir)?;
            let foreground = lock_file(dir, "foreground.lock")?;
            // A worker holds this lock only while checking for a foreground window.
            FileExt::lock_shared(&foreground)?;
            self.foreground = Some(foreground);
        }
        if self.owner.is_none() {
            let owner = lock_file(dir, "scheduler.lock")?;
            if !try_exclusive(&owner)? { return Ok(false); }
            self.owner = Some(owner);
        }
        Ok(true)
    }
}

static SCHEDULER: Mutex<Scheduler> = Mutex::new(Scheduler { foreground: None, owner: None });
static INTERACTIVE_WORKER: OnceLock<File> = OnceLock::new();
static BOOT_WORKER: OnceLock<bool> = OnceLock::new();

fn boot_can_claim(dir: &Path) -> io::Result<bool> {
    try_exclusive(&lock_file(dir, "interactive-worker.lock")?)
}

fn boot_ready(mut configured: impl FnMut() -> io::Result<bool>, mut can_claim: impl FnMut() -> io::Result<bool>,
    mut wait: impl FnMut(Duration)) -> io::Result<bool> {
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut delay = Duration::from_secs(2);
    loop {
        if !can_claim()? { return Ok(false); }
        let state = configured();
        if matches!(state, Ok(true)) { return can_claim(); }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() { return state; }
        wait(delay.min(remaining));
        delay = (delay * 2).min(Duration::from_secs(5));
    }
}

#[no_mangle]
pub extern "C" fn neardesk_sync_scheduler_claim(worker: bool) -> bool {
    let dir = Config::path("workspace-sync");
    let claim = || {
        if worker && BOOT_WORKER.get() == Some(&true) && !boot_can_claim(&dir)? {
            return Ok(false);
        }
        SCHEDULER.lock().unwrap().claim(&dir, worker)
    };
    claim().unwrap_or_else(|e| {
        log::error!("Could not acquire folder scheduler: {e}");
        false
    })
}

#[no_mangle]
pub extern "C" fn neardesk_sync_scheduler_release() {
    *SCHEDULER.lock().unwrap() = Scheduler::default();
}

/// Called on the worker's main thread before starting Flutter. Wait for folder changes
/// and for the interactive scheduler to leave without keeping a second engine in RAM.
pub(crate) fn wait_for_work() -> io::Result<bool> {
    let dir = Config::path("workspace-sync");
    let session = crate::platform::windows::get_session_id_of_process(std::process::id())
        .ok_or_else(io::Error::last_os_error)?;
    let boot = session == 0;
    let _ = BOOT_WORKER.set(boot);
    if boot {
        fs::create_dir_all(&dir)?;
        // A removed or paused definition must not wake Flutter on the next boot.
        return boot_ready(|| super::workspace::configured_scheduler(&crate::ui_interface::get_id()).map_err(io::Error::other),
            || boot_can_claim(&dir), std::thread::sleep);
    }
    fs::create_dir_all(&dir)?;
    let interactive = lock_file(&dir, "interactive-worker.lock")?;
    FileExt::lock_shared(&interactive)?;
    INTERACTIVE_WORKER.set(interactive).map_err(|_| io::Error::other("Worker already initialized"))?;
    let foreground = lock_file(&dir, "foreground.lock")?;
    let owner = lock_file(&dir, "scheduler.lock")?;
    let (send, ready) = mpsc::sync_channel(1);
    std::thread::Builder::new().name("folder-sync-config".into()).spawn(move || {
        if let Err(e) = watch_config(&dir, send) { log::error!("Folder sync configuration watcher: {e}"); }
    })?;
    while ready.recv().is_ok() {
        // A foreground window or a boot worker can have a round to drain.
        for file in [&foreground, &owner] {
            FileExt::lock_exclusive(file)?;
            FileExt::unlock(file)?;
        }
        if super::workspace::has_active_folders(&crate::ui_interface::get_id()) { return Ok(true); }
    }
    Err(io::Error::other("Folder sync configuration watcher stopped"))
}

fn watch_config(dir: &Path, ready: mpsc::SyncSender<()>) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use winapi::{shared::winerror::WAIT_TIMEOUT, um::{fileapi::{FindCloseChangeNotification, FindFirstChangeNotificationW,
        FindNextChangeNotification}, handleapi::INVALID_HANDLE_VALUE, synchapi::WaitForSingleObject,
        winbase::{INFINITE, WAIT_OBJECT_0}, winnt::{FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE}}};
    let configure_boot = crate::platform::windows::supports_sync_at_boot(&std::env::current_exe()?);
    let rpc = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let changed = unsafe { FindFirstChangeNotificationW(wide.as_ptr(), 0,
        FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE) };
    if changed == INVALID_HANDLE_VALUE { return Err(io::Error::last_os_error()); }
    let result = (|| {
        let mut confirmed = None;
        let mut retry_at: Option<Instant> = None;
        let mut local_id = String::new();
        loop {
            if local_id.is_empty() { local_id = crate::ui_interface::get_id(); }
            let state = super::workspace::configured_scheduler(&local_id);
            if state.as_ref().copied().unwrap_or(true) { let _ = ready.try_send(()); }
            if let Ok(active) = state {
                if !configure_boot || confirmed == Some(active) {
                    retry_at = None;
                } else if retry_at.is_none_or(|deadline| deadline <= Instant::now()) {
                    match rpc.block_on(set_boot_state(active)) {
                        Ok(()) => { confirmed = Some(active); retry_at = None; }
                        Err(e) => {
                            log::warn!("Could not set folder sync at boot: {e}");
                            retry_at = Some(Instant::now() + Duration::from_secs(60));
                        }
                    }
                }
            } else {
                // Keep the last enrollment while the profile or device ID is unavailable.
                retry_at = Some(Instant::now() + Duration::from_secs(60));
            }
            let timeout = retry_at.map_or(INFINITE, |d| d.saturating_duration_since(Instant::now()).as_millis() as u32);
            match unsafe { WaitForSingleObject(changed, timeout) } {
                WAIT_TIMEOUT => (),
                WAIT_OBJECT_0 if unsafe { FindNextChangeNotification(changed) } != 0 => (),
                _ => return Err(io::Error::last_os_error()),
            }
        }
    })();
    unsafe { FindCloseChangeNotification(changed); }
    result
}

async fn set_boot_state(active: bool) -> hbb_common::ResultType<()> {
    use crate::ipc::{self, Data};
    let mut service = ipc::connect_service(1500).await?;
    service.send(&Data::FolderSyncAtBoot(active)).await?;
    match service.next_timeout(8_000).await? {
        Some(Data::FolderSyncBootResult(result)) => result.map_err(|e| hbb_common::anyhow::anyhow!(e)),
        _ => hbb_common::bail!("No folder sync enrollment receipt"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boot_readiness_waits_for_identity_and_yields_to_an_interactive_worker() {
        use std::cell::Cell;
        for interactive in [false, true] {
            let tries = Cell::new(0);
            let ready = boot_ready(|| {
                tries.set(tries.get()+1);
                if tries.get() < 4 { Err(io::Error::other("Waiting for local device ID")) } else { Ok(true) }
            }, || Ok(!interactive || tries.get() < 2), |_| {}).unwrap();
            assert_eq!(ready, !interactive);
            assert_eq!(tries.get(), if interactive {2} else {4});
        }
    }
    #[test]
    fn interactive_worker_has_priority_over_the_same_accounts_boot_worker() {
        let dir = tempfile::tempdir().unwrap();
        let interactive = lock_file(dir.path(), "interactive-worker.lock").unwrap();
        assert!(boot_can_claim(dir.path()).unwrap());
        FileExt::lock_shared(&interactive).unwrap();
        assert!(!boot_can_claim(dir.path()).unwrap());
        drop(interactive);
        assert!(boot_can_claim(dir.path()).unwrap());
    }
    #[test]
    fn foreground_and_worker_handoff_waits_for_the_previous_round() {
        let dir = tempfile::tempdir().unwrap();
        let (mut worker, mut ui) = (Scheduler::default(), Scheduler::default());
        assert!(worker.claim(dir.path(), true).unwrap());
        assert!(!ui.claim(dir.path(), false).unwrap());
        assert!(!worker.claim(dir.path(), true).unwrap());
        assert!(!ui.claim(dir.path(), false).unwrap());
        drop(worker);
        assert!(ui.claim(dir.path(), false).unwrap());
        let mut restarted = Scheduler::default();
        assert!(!restarted.claim(dir.path(), true).unwrap());
        drop(ui);
        assert!(restarted.claim(dir.path(), true).unwrap());
    }
}
