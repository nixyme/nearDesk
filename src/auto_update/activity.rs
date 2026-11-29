use hbb_common::{anyhow::anyhow, ResultType};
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

pub fn enter_session() -> ResultType<Option<ActivityGuard>> {
    enter(HostInstallation::enter_session)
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
pub struct SessionActivity(Arc<Mutex<Option<ActivityGuard>>>);

impl SessionActivity {
    pub fn enter(&self) -> ResultType<()> {
        let mut guard = self.0.lock().unwrap();
        if guard.is_none() {
            *guard = enter_session()?;
        }
        Ok(())
    }
}
