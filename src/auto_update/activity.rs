use base::message_proto::file_action;
use fs2::FileExt;
use hbb_common::{anyhow::anyhow, log, ResultType};
use neardesk_update::{checked_path, ActivityGuard, HostInstallation, ManagedHost};
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// The installer writes this marker only after replacing every legacy process. An absent
/// marker keeps existing installations usable, but also forbids unattended host replacement.
pub(super) fn managed_directory() -> ResultType<Option<PathBuf>> {
    if !super::owns_product() {
        return Ok(None);
    }
    let executable = std::env::current_exe()?;
    let root = executable
        .parent()
        .ok_or_else(|| anyhow!("missing install directory"))?;
    let state = checked_path(root, ".neardesk-update").map_err(|e| anyhow!("{e}"))?;
    if checked_path(&state, "enrolling")
        .map_err(|e| anyhow!("{e}"))?
        .exists()
    {
        return Err(anyhow!("nearDesk is completing its initial update setup"));
    }
    let marker = checked_path(&state, "managed.json").map_err(|e| anyhow!("{e}"))?;
    let metadata = match fs::metadata(&marker) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() || metadata.len() > 4096 {
        return Err(anyhow!("invalid managed update marker"));
    }
    let config = ManagedHost::read(&state).map_err(|error| anyhow!("{error}"))?;
    if executable.file_name().and_then(|name| name.to_str()) != Some(config.executable.as_str())
        || !config.service.eq_ignore_ascii_case(&crate::get_app_name())
    {
        return Err(anyhow!(
            "process identity differs from managed installation"
        ));
    }
    Ok(Some(state))
}

pub fn enter_operation() -> ResultType<Option<ActivityGuard>> {
    enter(HostInstallation::enter_operation)
}

// Windows sharing modes still protect every operation until its last handle closes.
// A shared byte-range lock on that same handle distinguishes interactive sessions
// across the server, tray and UI without opening another file per transfer.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionUse {
    Interactive,
    FolderSync,
    ManualTransfer,
}

pub(crate) struct SessionGuard {
    activity: ActivityGuard,
    usage: SessionUse,
}

impl SessionGuard {
    fn new(activity: ActivityGuard) -> ResultType<Self> {
        FileExt::lock_shared(activity.as_ref())?;
        Ok(Self { activity, usage: SessionUse::Interactive })
    }

    fn classify(&mut self, usage: SessionUse) {
        if self.usage == usage || self.usage == SessionUse::ManualTransfer { return; }
        if self.usage == SessionUse::Interactive && usage == SessionUse::ManualTransfer {
            self.usage = usage;
            return;
        }
        let file = self.activity.as_ref();
        let result = if usage == SessionUse::FolderSync {
            FileExt::unlock(file)
        } else {
            FileExt::lock_shared(file)
        };
        if let Err(error) = result {
            log::warn!("update session classification: {error}");
        }
        self.usage = usage;
    }

    pub(crate) fn observe_file_action(&mut self, action: &file_action::Union) {
        match action {
            file_action::Union::SyncIndexRequest(_) => self.classify(SessionUse::FolderSync),
            file_action::Union::Send(_) | file_action::Union::Receive(_) => self.classify(SessionUse::ManualTransfer),
            _ => {}
        }
    }

    pub(crate) fn should_yield(&self) -> bool {
        self.usage == SessionUse::FolderSync && defer_folder_sync()
    }
}

pub(crate) fn enter_session() -> ResultType<Option<SessionGuard>> {
    enter(HostInstallation::enter_session)?.map(SessionGuard::new).transpose()
}

fn interactive(probe: &ActivityGuard) -> std::io::Result<bool> {
    match FileExt::try_lock_exclusive(probe.as_ref()) {
        Ok(()) => {
            FileExt::unlock(probe.as_ref())?;
            Ok(false)
        }
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => Ok(true),
        Err(error) => Err(error),
    }
}

pub(super) fn interactive_session_active() -> neardesk_update::Result<bool> {
    let probe = enter_operation().map_err(|error| error.to_string())?;
    Ok(probe.as_ref().map(interactive).transpose()?.unwrap_or(false))
}

fn input_idle(now: u32, last_input: u32) -> bool {
    // Both Windows timestamps wrap at 32 bits. A slightly future timestamp
    // must not turn into weeks of apparent inactivity.
    (120_000..=i32::MAX as u32).contains(&now.wrapping_sub(last_input))
}

/// The update owner is --server in the interactive Windows session. Check
/// only when a verified host is ready, never from the session-0 helper.
pub(super) fn desktop_idle() -> neardesk_update::Result<bool> {
    use winapi::um::winuser::{GetLastInputInfo, LASTINPUTINFO};
    use windows::Win32::System::SystemInformation::GetTickCount;

    let mut input = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    if unsafe { GetLastInputInfo(&mut input) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(input_idle(unsafe { GetTickCount() }, input.dwTime))
}

pub(crate) fn maintenance_requested() -> ResultType<bool> {
    static MANAGED: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let directory = match MANAGED.get() {
        Some(directory) => directory,
        None => match managed_directory()? {
            Some(directory) => MANAGED.get_or_init(|| directory),
            None => return Ok(false),
        },
    };
    Ok(checked_path(directory, "request.json").map_err(|e| anyhow!("{e}"))?.try_exists()?)
}

/// After the initial drain window, keep syncing while a user is still connected.
/// When they leave, background work alone must not postpone a queued restart.
pub(crate) fn defer_folder_sync() -> bool {
    match maintenance_requested() {
        Ok(false) => false,
        Ok(true) => match enter(HostInstallation::enter_session) {
            Ok(Some(probe)) => !interactive(&probe).unwrap_or(false),
            Ok(None) => false,
            Err(_) => true,
        },
        Err(_) => true,
    }
}

fn enter(admit: fn(&HostInstallation) -> neardesk_update::Result<ActivityGuard>) -> ResultType<Option<ActivityGuard>> {
    managed_directory()?
        .map(|directory| {
            let root = directory
                .parent()
                .ok_or_else(|| anyhow!("missing install directory"))?;
            HostInstallation::open(root, &super::platform())
                .and_then(|host| {
                    if host.phase()?.is_none() {
                        return Err("managed installation has no verified baseline".into());
                    }
                    admit(&host)
                })
                .map_err(|e| anyhow!("nearDesk is completing an update; reconnect shortly: {e}"))
        })
        .transpose()
}

/// Session clones retain the admission across reconnects and until their workers are gone.
#[derive(Clone, Default)]
pub struct SessionActivity(Arc<Mutex<Option<SessionGuard>>>);

impl SessionActivity {
    pub(crate) fn folder_sync(&self) {
        if let Some(session) = self.0.lock().unwrap().as_mut() {
            session.classify(SessionUse::FolderSync);
        }
    }

    pub fn enter(&self) -> ResultType<()> {
        let mut guard = self.0.lock().unwrap();
        if guard.is_none() {
            *guard = enter_session()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neardesk_update::ActivityGate;

    #[test]
    fn idle_restart_waits_for_two_minutes_including_at_tick_wrap() {
        assert!(!input_idle(130_000, 10_001));
        assert!(input_idle(130_000, 10_000));
        assert!(input_idle(20_000, u32::MAX - 99_999));
        assert!(!input_idle(20_000, u32::MAX - 99_998));
        assert!(!input_idle(123, 124));
    }

    #[test]
    fn background_sync_can_yield_without_losing_the_installation_guard() {
        let dir = std::env::temp_dir().join(format!("NearDesk-drain-{}", uuid::Uuid::new_v4()));
        let gate = ActivityGate::open(&dir).unwrap();
        let busy = || interactive(&gate.enter().unwrap()).unwrap();
        let mut incoming = SessionGuard::new(gate.enter().unwrap()).unwrap();
        assert!(busy());
        let index = file_action::Union::SyncIndexRequest(Default::default());
        incoming.observe_file_action(&index);
        incoming.observe_file_action(&index);
        let outgoing = SessionActivity(Arc::new(Mutex::new(Some(SessionGuard::new(gate.enter().unwrap()).unwrap()))));
        assert!(busy());
        outgoing.folder_sync();
        assert!(!busy());
        assert!(gate.quiesce().is_err());
        let desktop = SessionGuard::new(gate.enter().unwrap()).unwrap();
        assert!(busy());
        drop(desktop);
        assert!(!busy());
        incoming.observe_file_action(&file_action::Union::Receive(Default::default()));
        incoming.observe_file_action(&index);
        assert!(busy());
        assert!(!incoming.should_yield());
        drop(incoming);
        let worker = outgoing.clone();
        drop(outgoing);
        assert!(gate.quiesce().is_err());
        drop(worker);
        assert!(gate.quiesce().is_ok());
        fs::remove_dir_all(dir).unwrap();
    }
}
