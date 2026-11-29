#![windows_subsystem = "windows"]

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use bin_reader::BinaryReader;

pub mod bin_reader;
#[cfg(windows)]
mod ui;

const APP_PREFIX: &str = "rustdesk";
const APPNAME_RUNTIME_ENV_KEY: &str = "RUSTDESK_APPNAME";
#[cfg(windows)]
const SET_FOREGROUND_WINDOW_ENV_KEY: &str = "SET_FOREGROUND_WINDOW";

// The extraction directory follows whatever executable the payload asks for, so a
// custom client gets its own directory instead of sharing RustDesk's. Falls back to
// APP_PREFIX when no package is injected, which keeps stock builds unchanged.
fn app_dir_name(exe: &str) -> String {
    Path::new(&exe.replace('\\', "/"))
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| stem.trim().to_lowercase())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| APP_PREFIX.to_owned())
}

fn resolve_within(dir: &Path, relative: &str) -> Option<PathBuf> {
    use std::path::Component;
    let mut path = dir.to_path_buf();
    let mut any = false;
    for component in Path::new(&relative.replace('\\', "/")).components() {
        match component {
            Component::Normal(part) => {
                // A drive-relative name like "C:x" parses as Normal, and only a
                // Windows host would classify "C:/..." as a Prefix, so the colon is
                // rejected outright rather than relying on the host's parser.
                if part.to_string_lossy().contains(':') {
                    return None;
                }
                path.push(part);
                any = true;
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    if any {
        Some(path)
    } else {
        None
    }
}

// Separate payloads cannot leave stale DLLs or branding in one another's runtime.
fn setup(reader: &BinaryReader, base: &Path) -> std::io::Result<PathBuf> {
    use std::io::{Error, ErrorKind};
    let mut identity = md5::Context::new();
    for file in &reader.files {
        identity.consume(file.path.as_bytes());
        identity.consume([0]);
        identity.consume(file.md5_code);
    }
    let dir = base
        .join(app_dir_name(&reader.exe))
        .join("portable-runtime")
        .join(format!("{:x}", identity.compute()));
    let executable = resolve_within(&dir, &reader.exe)
        .ok_or_else(|| Error::new(ErrorKind::InvalidData, "Invalid package executable path"))?;
    if !reader
        .files
        .iter()
        .any(|f| resolve_within(&dir, &f.path).as_ref() == Some(&executable))
    {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "Package executable is missing",
        ));
    }
    for file in &reader.files {
        file.write_to_file(&dir)?;
    }
    #[cfg(windows)]
    win::copy_runtime_broker(&dir);
    Ok(executable)
}

fn use_null_stdio() -> bool {
    #[cfg(windows)]
    {
        // When running in CMD on Windows 7, using Stdio::inherit() with spawn returns an "invalid handle" error.
        // Since using Stdio::null() didn’t cause any issues, and determining whether the program is launched from CMD or by double-clicking would require calling more APIs during startup, we also use Stdio::null() when launched by double-clicking on Windows 7.
        let is_windows_7 = is_windows_7();
        println!("is windows7: {}", is_windows_7);
        return is_windows_7;
    }
    #[cfg(not(windows))]
    false
}

#[cfg(windows)]
fn is_windows_7() -> bool {
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

    unsafe {
        let mut version_info = OSVERSIONINFOW::default();
        version_info.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;

        if RtlGetVersion(&mut version_info).is_ok() {
            // Windows 7 is version 6.1
            println!(
                "Windows version: {}.{}",
                version_info.dwMajorVersion, version_info.dwMinorVersion
            );
            return version_info.dwMajorVersion == 6 && version_info.dwMinorVersion == 1;
        }
    }
    false
}

fn execute(path: PathBuf, args: Vec<String>, _ui: bool) -> std::io::Result<i32> {
    let wait = matches!(
        args.first().map(String::as_str),
        Some("--install" | "--silent-install")
    );
    println!("executing {}", path.display());
    // setup env
    let exe = std::env::current_exe().unwrap_or_default();
    let exe_name = exe.file_name().unwrap_or_default();
    // run executable
    let mut cmd = Command::new(path);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(winapi::um::winbase::CREATE_NO_WINDOW);
        if _ui {
            cmd.env(SET_FOREGROUND_WINDOW_ENV_KEY, "1");
        }
    }

    cmd.env(APPNAME_RUNTIME_ENV_KEY, exe_name);
    if use_null_stdio() {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    } else {
        cmd.stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
    }
    let mut child = cmd.spawn()?;
    #[cfg(windows)]
    if _ui {
        unsafe {
            winapi::um::winuser::AllowSetForegroundWindow(child.id());
        }
    }
    if wait {
        Ok(child.wait()?.code().unwrap_or(1))
    } else {
        Ok(0)
    }
}

fn run() -> Result<i32, String> {
    let mut args = std::env::args();
    let wrapper = args.next().unwrap_or_default();
    let mut args: Vec<_> = args.collect();
    let click_setup = args.is_empty() && wrapper.to_lowercase().ends_with("install.exe");
    let reader = BinaryReader::new()?;
    let base = dirs::data_local_dir().ok_or("Cannot find local application data")?;
    #[cfg(windows)]
    if click_setup {
        ui::setup();
    }
    if click_setup {
        args.push("--silent-install".to_owned());
    } else if args.is_empty() {
        #[cfg(windows)]
        if win::is_quick_support_exe(&wrapper) {
            args.push("--quick_support".to_owned());
        }
    }
    // A silent installer only needs its payload until the child returns.
    let temporary = if args.first().is_some_and(|arg| arg == "--silent-install") {
        Some(
            tempfile::Builder::new()
                .prefix("neardesk-setup-")
                .tempdir()
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let executable = setup(
        &reader,
        temporary.as_ref().map(|t| t.path()).unwrap_or(&base),
    )
    .map_err(|e| format!("Cannot extract installer: {e}"))?;
    execute(executable, args, click_setup)
        .map_err(|e| format!("Cannot start or wait for NearDesk: {e}"))
}

fn main() {
    let code = run().unwrap_or_else(|error| {
        eprintln!("{error}");
        #[cfg(windows)]
        if std::env::args_os().len() == 1 {
            let message: Vec<_> = error.encode_utf16().chain(Some(0)).collect();
            let title: Vec<_> = "NearDesk".encode_utf16().chain(Some(0)).collect();
            unsafe {
                winapi::um::winuser::MessageBoxW(
                    std::ptr::null_mut(),
                    message.as_ptr(),
                    title.as_ptr(),
                    winapi::um::winuser::MB_OK | winapi::um::winuser::MB_ICONERROR,
                );
            }
        }
        1
    });
    std::process::exit(code);
}

#[cfg(windows)]
mod win {
    use std::{fs, path::Path};

    // Used for privacy mode(magnifier impl).
    pub const RUNTIME_BROKER_EXE: &'static str = "C:\\Windows\\System32\\RuntimeBroker.exe";
    pub const WIN_TOPMOST_INJECTED_PROCESS_EXE: &'static str = "RuntimeBroker_rustdesk.exe";

    pub(super) fn copy_runtime_broker(dir: &Path) {
        let src = RUNTIME_BROKER_EXE;
        let tgt = WIN_TOPMOST_INJECTED_PROCESS_EXE;
        let target_file = dir.join(tgt);
        if target_file.exists() {
            if let (Ok(src_file), Ok(tgt_file)) = (fs::read(src), fs::read(&target_file)) {
                let src_md5 = format!("{:x}", md5::compute(&src_file));
                let tgt_md5 = format!("{:x}", md5::compute(&tgt_file));
                if src_md5 == tgt_md5 {
                    return;
                }
            }
        }
        // Other clients may still own a running broker.
        if let Err(error) = fs::copy(src, target_file) {
            eprintln!("Cannot prepare optional privacy broker: {error}");
        }
    }

    /// Check if the executable is a Quick Support version.
    /// Note: This function must be kept in sync with `src/core_main.rs`.
    #[inline]
    pub(super) fn is_quick_support_exe(exe: &str) -> bool {
        let exe = exe.to_lowercase();
        exe.contains("-qs-") || exe.contains("-qs.exe") || exe.contains("_qs.exe")
    }
}

#[cfg(test)]
mod meta_tests {
    use super::*;

    #[test]
    fn missing_child_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        assert!(execute(
            dir.path().join("missing.exe"),
            vec!["--silent-install".into()],
            false
        )
        .is_err());
    }

    #[cfg(windows)]
    #[test]
    fn silent_wrapper_returns_child_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fixture.cmd");
        for code in [0, 37, 997] {
            std::fs::write(&script, format!("@exit /b {code}\r\n")).unwrap();
            assert_eq!(execute(script.clone(), vec!["--silent-install".into()], false).unwrap(), code);
        }
    }

    #[test]
    fn resolve_within_rejects_paths_that_escape() {
        let base = Path::new("/base");
        assert_eq!(
            resolve_within(base, "./data/logo.png"),
            Some(base.join("data").join("logo.png"))
        );
        assert_eq!(
            resolve_within(base, ".\\data\\logo.png"),
            Some(base.join("data").join("logo.png"))
        );
        // Invalid package paths must not be extracted.
        assert_eq!(resolve_within(base, "../../etc/passwd"), None);
        assert_eq!(resolve_within(base, "/etc/passwd"), None);
        assert_eq!(resolve_within(base, "C:\\Windows\\System32\\x.dll"), None);
        assert_eq!(resolve_within(base, "."), None);
        assert_eq!(resolve_within(base, ""), None);
    }
}
