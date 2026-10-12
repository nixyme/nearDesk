use neardesk_update::{atomic_write, checked_path, HostInstallation, ManagedHost, Result};
use std::{fs, os::windows::process::CommandExt, path::{Path, PathBuf}, process::Command};

// The caller retains the installation request lease throughout reconciliation.
pub(super) fn reconcile(root: &Path) -> Result<()> {
    let host = HostInstallation::open(root, "windows-x86_64")?;
    let release = host.installed_release()?.ok_or("no committed installation")?;
    super::bootstrap::verify_installed(root, &release)?;
    let mut system = vec![0u16; 32768];
    let length = unsafe { windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(
        system.as_mut_ptr(), system.len() as u32) } as usize;
    if length == 0 || length >= system.len() { return Err(std::io::Error::last_os_error().into()); }
    let output = Command::new(PathBuf::from(String::from_utf16(&system[..length])?)
        .join("WindowsPowerShell/v1.0/powershell.exe"))
        .args(["-NoProfile", "-NonInteractive", "-Command", include_str!("installation.ps1")])
        .env("NEARDESK_INSTALLATION_ROOT", root.to_string_lossy().trim_start_matches(r"\\?\"))
        .env("NEARDESK_INSTALLATION_APPLY", "1")
        .creation_flags(0x08000000).output().map_err(|e| format!("start installation maintenance: {e}"))?;
    if !output.status.success() {
        return Err(format!("installation reconciliation: {}", String::from_utf8_lossy(&output.stderr)).into());
    }
    atomic_write(&checked_path(host.activity_directory(), "installation-reconciled")?, release.digest().as_bytes())
        .map_err(|e| format!("record installation reconciliation: {e}"))?;
    Ok(())
}

pub(super) fn maintain(root: &Path, host: &HostInstallation, config: &ManagedHost) -> Result<()> {
    if config.service != "NearDesk" { return Ok(()); }
    let release = host.installed_release()?.ok_or("no committed installation")?;
    let marker = checked_path(host.activity_directory(), "installation-reconciled")?;
    if fs::read(marker).ok().as_deref() == Some(release.digest().as_bytes())
        && !root.parent().is_some_and(|parent| parent.join("NearDeskTest").exists()) {
        return Ok(());
    }
    reconcile(root)
}
