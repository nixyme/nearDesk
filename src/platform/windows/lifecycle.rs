use hbb_common::{config::Config, log};
use std::{
    path::Path,
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};
use std::os::windows::process::CommandExt;

pub(crate) fn automatic() -> bool {
    crate::get_app_name() == "NearDesk"
}

// Explorer, SCM and SSH can retain a deleted machine environment variable until reboot.
// A branded production executable must never become the independently installed test app.
pub(crate) fn pin_identity() {
    if std::env::current_exe().is_ok_and(|exe| is_product_executable(&exe)) {
        *hbb_common::config::APP_NAME.write().unwrap() = "NearDesk".into();
        std::env::set_var("RUSTDESK_APP_NAME", "NearDesk");
    }
}

fn is_product_executable(exe: &Path) -> bool {
    exe.file_name()
        .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("NearDesk.exe"))
}

// Copies opened from Downloads must use the managed product already on the machine.
pub(crate) fn redirect_to_installed() -> bool {
    if !automatic() { return false; }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let ordinary = args.first().is_none_or(|arg| {
        let arg = arg.to_string_lossy();
        arg.starts_with("neardesk://") || ["--connect", "--play", "--file-transfer",
            "--view-camera", "--port-forward", "--terminal", "--rdp"].contains(&arg.as_ref())
    });
    if !ordinary { return false; }
    let Ok(current) = std::env::current_exe() else { return false };
    if !is_product_executable(&current) { return false; }
    let root = std::path::PathBuf::from(super::get_default_install_path());
    let installed = root.join("NearDesk.exe");
    if !root.join(".neardesk-update/managed.json").is_file() || !installed.is_file()
        || std::fs::canonicalize(&current).ok().zip(std::fs::canonicalize(&installed).ok())
            .is_some_and(|(a, b)| a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())) {
        return false;
    }
    if let Err(error) = Command::new(installed).args(args).spawn() {
        log::error!("Cannot open installed NearDesk: {error}");
    }
    true
}

pub(crate) fn initialize() {
    if automatic() && !Config::get_option("stop-service").is_empty() {
        Config::set_option("stop-service".into(), String::new());
    }
    request_start();
}

pub(crate) fn request_start() {
    static LAST_REQUEST: Mutex<Option<Instant>> = Mutex::new(None);
    if !automatic() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    if !exe.parent().is_some_and(|root| root.join(".neardesk-update/managed.json").is_file()) {
        return;
    }
    let mut last = LAST_REQUEST.lock().unwrap();
    if last.is_some_and(|time| time.elapsed() < Duration::from_secs(15)) {
        return;
    }
    *last = Some(Instant::now());
    drop(last);
    std::thread::spawn(|| {
        let result = super::installer_shell::get_system_executable("schtasks.exe")
            .and_then(|program| Ok(Command::new(program)
                .args(["/Run", "/TN", "NearDesk-update-recovery"])
                .creation_flags(winapi::um::winbase::CREATE_NO_WINDOW)
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
                .status()?));
        match result {
            Ok(status) if status.success() => (),
            Ok(status) => log::debug!("NearDesk startup request deferred to scheduled recovery: {status}"),
            Err(error) => log::warn!("NearDesk startup request: {error}"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_identity_cannot_be_redirected_to_test_by_inherited_environment() {
        assert!(is_product_executable(Path::new(r"C:\Program Files\NearDesk\NearDesk.exe")));
        assert!(is_product_executable(Path::new("neardesk.EXE")));
        assert!(!is_product_executable(Path::new("NearDeskTest.exe")));
        assert!(!is_product_executable(Path::new("rustdesk.exe")));
        assert!(!is_product_executable(Path::new("NearDesk-install.exe")));
    }
}
