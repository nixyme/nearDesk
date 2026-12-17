use neardesk_update::Result;
use std::{os::windows::process::CommandExt, path::Path, process::Command};

pub fn complete(root: &Path, name: &str) -> Result<()> {
    if name != "NearDesk" {
        return Err("public setup supports the NearDesk identity only".into());
    }
    let mut system = vec![0u16; 32768];
    let length = unsafe {
        windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(
            system.as_mut_ptr(),
            system.len() as u32,
        )
    } as usize;
    if length == 0 || length >= system.len() {
        return Err(std::io::Error::last_os_error().into());
    }
    let powershell = std::path::PathBuf::from(String::from_utf16(&system[..length])?)
        .join("WindowsPowerShell/v1.0/powershell.exe");
    // This script is compiled into the signed-release helper. No user-writable script
    // is elevated and no persistent PowerShell execution policy is changed.
    let output = Command::new(powershell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            concat!(include_str!("recovery_task.ps1"), "\n", include_str!("fresh_install.ps1")),
        ])
        .env(
            "NEARDESK_BOOTSTRAP_ROOT",
            root.to_string_lossy().trim_start_matches(r"\\?\"),
        )
        .env("NEARDESK_BOOTSTRAP_NAME", name)
        .creation_flags(0x08000000)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "initial update setup failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    print!("{}", String::from_utf8_lossy(&output.stdout));
    Ok(())
}
