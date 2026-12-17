use neardesk_update::{
    atomic_write, checked_path, sha256, HostInstallation, HostPhase, ManagedHost, Result, VerifiedRelease,
};
use std::{fs, os::windows::process::CommandExt, path::{Path, PathBuf}, process::Command};

const SCRIPT: &str = concat!(include_str!("recovery_task.ps1"), "\n", include_str!("installation.ps1"));
const UNINSTALL_WORKER: &str = include_str!("../../../../../src/platform/windows/uninstall.ps1");

fn system_powershell() -> Result<PathBuf> {
    let mut system = vec![0u16; 32768];
    let len = unsafe { windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(
        system.as_mut_ptr(), system.len() as u32) } as usize;
    if len == 0 || len >= system.len() { return Err(std::io::Error::last_os_error().into()); }
    Ok(PathBuf::from(String::from_utf16(&system[..len])?)
        .join("WindowsPowerShell/v1.0/powershell.exe"))
}

fn plain(path: &Path) -> String {
    path.to_string_lossy().trim_start_matches(r"\\?\").to_string()
}

fn run_script(root: &Path, action: &str, argument: &str) -> Result<Vec<u8>> {
    let output = Command::new(system_powershell()?)
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command",
               "& ([ScriptBlock]::Create($env:NEARDESK_MAINTENANCE_SCRIPT))"])
        .env("NEARDESK_MAINTENANCE_SCRIPT", SCRIPT)
        .env("NEARDESK_INSTALLATION_ROOT", plain(root))
        .env("NEARDESK_MAINTENANCE_ACTION", action)
        .env("NEARDESK_MAINTENANCE_ARGUMENT", argument)
        .env("NEARDESK_UNINSTALL_WORKER", UNINSTALL_WORKER)
        .creation_flags(0x08000000).output()?;
    if !output.status.success() {
        return Err(format!("installation maintenance: {}", String::from_utf8_lossy(&output.stderr)).into());
    }
    Ok(output.stdout)
}

fn marker(release: &VerifiedRelease) -> String {
    format!("owned-registration-v2:{}", release.digest())
}

pub(super) fn recovery_missing(root: &Path, queued: bool) -> Result<bool> {
    let mode = if queued { "queued-task" } else { "verify-task" };
    let state = run_script(root, mode, "")?;
    match std::str::from_utf8(&state)?.trim() {
        "present" => Ok(false),
        "missing" => Ok(true),
        _ => Err("invalid recovery task inspection response".into()),
    }
}

// Callers retain the installation request lease throughout metadata reconciliation.
pub(super) fn reconcile(root: &Path) -> Result<()> {
    let host = HostInstallation::open(root, "windows-x86_64")?;
    register(root, &host, false)
}

pub(super) fn repair(root: &Path, host: &HostInstallation) -> Result<()> {
    let state = host.activity_directory();
    if !matches!(host.phase()?, Some(HostPhase::Committed | HostPhase::RolledBack))
        || checked_path(state, "request.json")?.try_exists()?
        || checked_path(state, "bootstrap-pending")?.try_exists()? {
        return Err("finish the pending installation before repairing its registration".into());
    }
    register(root, host, true)
}

fn register(root: &Path, host: &HostInstallation, repair_task: bool) -> Result<()> {
    let config = ManagedHost::read(host.activity_directory())?;
    if config.service != "NearDesk" || config.executable != "NearDesk.exe" {
        return Err("unexpected managed host identity".into());
    }
    let release = host.installed_release()?.ok_or("no committed installation")?;
    super::bootstrap::verify_installed(root, &release)?;
    if repair_task {
        let helper = release.manifest().components[0].files.iter()
            .find(|entry| entry.path.eq_ignore_ascii_case("neardesk-update-host.exe"))
            .ok_or("the committed release has no signed recovery helper")?;
        let registration = serde_json::json!({"version":release.manifest().version, "helper_sha256":helper.sha256});
        run_script(root, "reconcile", &registration.to_string())?;
    } else {
        run_script(root, "register", &release.manifest().version)?;
    }
    atomic_write(&checked_path(root, "update-manifest.json")?, release.bytes())?;
    atomic_write(&checked_path(host.activity_directory(), "installation-reconciled")?,
                 marker(&release).as_bytes())
}

pub(super) fn maintain(root: &Path, host: &HostInstallation, config: &ManagedHost) -> Result<()> {
    if config.service != "NearDesk" { return Ok(()); }
    let release = host.installed_release()?.ok_or("no committed installation")?;
    let path = checked_path(host.activity_directory(), "installation-reconciled")?;
    if fs::read(path).ok().as_deref() == Some(marker(&release).as_bytes()) { return Ok(()); }
    reconcile(root)
}

// Called by the external installer with the request lease, before the SYSTEM task
// is admitted. The installed task keeps its protected action and independent image.
pub(super) fn refresh_recovery_helper(root: &Path, source: &Path, installed: &VerifiedRelease, release: &VerifiedRelease) -> Result<()> {
    const IMAGE: &str = "neardesk-update-host.exe";
    let entry = release.manifest().components[0].files.iter()
        .find(|file| file.path.eq_ignore_ascii_case(IMAGE))
        .ok_or("signed installer does not include its recovery helper")?;
    let bytes = super::read(&checked_path(source, &entry.path)?, entry.size)?;
    if bytes.len() as u64 != entry.size || sha256(&bytes) != entry.sha256 {
        return Err("source recovery helper differs from the signed release".into());
    }
    let state = checked_path(root, ".neardesk-update")?;
    let target = checked_path(&state, "host-helper.exe")?;
    let receipt_path = checked_path(&state, "recovery-task.json")?;
    let mut receipt: serde_json::Value = serde_json::from_slice(&super::read(&receipt_path, 32768)?)?;
    let expected_args = format!("--run \"{}\"", plain(root));
    if receipt["task_name"] != "NearDesk-update-recovery"
        || !receipt["executable"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(&plain(&target)))
        || !receipt["arguments"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(&expected_args)) {
        return Err("recovery receipt is for another installation".into());
    }
    let current = sha256(&super::read(&target, 512 * 1024 * 1024)?);
    let installed_hash = installed.manifest().components[0].files.iter()
        .find(|file| file.path.eq_ignore_ascii_case(IMAGE)).map(|file| file.sha256.as_str());
    if !known_helper(&current, receipt["helper_sha256"].as_str(), installed_hash, &entry.sha256) {
        return Err("independent recovery helper differs from its enrollment receipt".into());
    }
    let restore = recovery_missing(root, false)?;
    if current != entry.sha256 {
        atomic_write(&target, &bytes)?;
    }
    if restore {
        run_script(root, "restore-task", &entry.sha256)?;
    }
    if receipt["helper_sha256"].as_str() != Some(&entry.sha256) {
        receipt["helper_sha256"] = entry.sha256.clone().into();
        atomic_write(&receipt_path, &serde_json::to_vec(&receipt)?)?;
    }
    Ok(())
}

fn known_helper(current: &str, enrolled: Option<&str>, installed: Option<&str>, incoming: &str) -> bool {
    [enrolled, installed, Some(incoming)].into_iter().flatten()
        .any(|digest| current.eq_ignore_ascii_case(digest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_signed_helper_can_have_an_older_enrollment_receipt() {
        let original = sha256(b"original enrolled helper");
        let installed = sha256(b"1.5.119 committed helper");
        let incoming = sha256(b"incoming helper");
        assert!(known_helper(&installed, Some(&original), Some(&installed), &incoming));
        assert!(known_helper(&original.to_uppercase(), Some(&original), None, &incoming));
        assert!(known_helper(&incoming, Some(&original), Some(&installed), &incoming));
        assert!(!known_helper(&sha256(b"unknown executable"), Some(&original), Some(&installed), &incoming));
    }

    #[test]
    fn maintenance_changes_only_current_metadata_and_checks_the_recovery_task() {
        let output = Command::new(system_powershell().unwrap())
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command",
                   "& ([ScriptBlock]::Create($env:NEARDESK_TEST_FIXTURE))"])
            .env("NEARDESK_TEST_FIXTURE", include_str!("installation.tests.ps1"))
            .env("NEARDESK_TEST_MAINTENANCE_SCRIPT", SCRIPT)
            .creation_flags(0x08000000).output().unwrap();
        assert!(output.status.success(), "{:?}: {} {}", output.status,
                String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
}
