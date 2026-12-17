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

// The installer child also writes temporary files before and during its handoff.
// Keep the selected temp parent valid after the per-run payload is removed.
fn installer_tempdir(
    temp: &Path,
    local_data: Option<&Path>,
    exe: &str,
    low_data: impl FnOnce() -> std::io::Result<Option<PathBuf>>,
) -> Result<tempfile::TempDir, String> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("neardesk-setup-");
    let mut errors = match builder.tempdir_in(temp) {
        Ok(dir) => return Ok(dir),
        Err(e) => format!("{}: {e}", temp.display()),
    };
    let app = app_dir_name(exe);
    let mut try_data = |root: &Path| {
        let parent = root.join(&app).join("setup-temp");
        match std::fs::create_dir_all(&parent).and_then(|()| builder.tempdir_in(&parent)) {
            Ok(dir) => Some(dir),
            Err(e) => {
                errors.push_str(&format!("\n{}: {e}", parent.display()));
                None
            }
        }
    };
    if let Some(dir) = local_data.and_then(&mut try_data) {
        return Ok(dir);
    }
    match low_data() {
        Ok(Some(low)) => try_data(&low).ok_or(errors),
        Ok(None) => Err(errors),
        Err(e) => Err(format!("{errors}\nLocalLow: {e}")),
    }
}

fn execute(path: PathBuf, args: Vec<String>, _ui: bool, temp: Option<&Path>) -> std::io::Result<i32> {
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
    if let Some(temp) = temp {
        cmd.env("TEMP", temp).env("TMP", temp).env("TMPDIR", temp);
    }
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
    let local_data = dirs::data_local_dir();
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
        #[cfg(windows)]
        let low_data = win::low_integrity_data;
        #[cfg(not(windows))]
        let low_data = || Ok(None);
        Some(
            installer_tempdir(&std::env::temp_dir(), local_data.as_deref(), &reader.exe, low_data)
                .map_err(|e| format!("Cannot create installer temporary directory: {e}"))?,
        )
    } else {
        None
    };
    let base = temporary.as_ref().map(|dir| dir.path()).or(local_data.as_deref())
        .ok_or("Cannot find local application data")?;
    let executable = setup(&reader, base).map_err(|e| format!("Cannot extract installer: {e}"))?;
    let child_temp = temporary.as_ref().and_then(|dir| dir.path().parent());
    execute(executable, args, click_setup, child_temp)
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

    // A low-labelled installer can read LocalAppData but cannot write there.
    // Never run a normal or elevated installer payload from low-writable storage.
    pub(super) fn low_integrity_data() -> std::io::Result<Option<std::path::PathBuf>> {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        use windows::{
            core::Owned,
            Win32::{
                Foundation::HANDLE,
                Security::{
                    GetTokenInformation, IsWellKnownSid, TokenIntegrityLevel, WinLowLabelSid,
                    SID, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
                },
                System::{Com::CoTaskMemFree, Threading::{GetCurrentProcess, OpenProcessToken}},
                UI::Shell::{FOLDERID_LocalAppDataLow, KF_FLAG_DEFAULT, SHGetKnownFolderPath},
            },
        };

        // TOKEN_MANDATORY_LABEL points into the same buffer at the S-1-16-RID SID.
        #[repr(C)]
        #[derive(Default)]
        struct Label {
            header: TOKEN_MANDATORY_LABEL,
            sid: SID,
        }
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
            let token = Owned::new(token);
            let mut label = Label::default();
            GetTokenInformation(
                *token,
                TokenIntegrityLevel,
                Some(std::ptr::addr_of_mut!(label).cast()),
                std::mem::size_of::<Label>() as u32,
                &mut 0,
            )?;
            if !IsWellKnownSid(label.header.Label.Sid, WinLowLabelSid).as_bool() {
                return Ok(None);
            }
            let path = SHGetKnownFolderPath(&FOLDERID_LocalAppDataLow, KF_FLAG_DEFAULT, None)?;
            let dir = OsString::from_wide(path.as_wide());
            CoTaskMemFree(Some(path.0.cast()));
            Ok(Some(dir.into()))
        }
    }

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
    fn writable_temp_takes_precedence_and_both_errors_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("file");
        std::fs::write(&bad, b"").unwrap();
        let ok = installer_tempdir(dir.path(), Some(&bad), "NearDesk.exe", || unreachable!()).unwrap();
        assert_eq!(ok.path().parent(), Some(dir.path()));
        let missing = dir.path().join("missing");
        let error = installer_tempdir(&missing, Some(&bad), "NearDesk.exe", || Ok(None)).unwrap_err();
        assert!(error.contains(missing.to_str().unwrap()));
        assert!(error.contains(bad.to_str().unwrap()));
        let low = bad.join("LocalLow");
        let error = installer_tempdir(&missing, Some(&bad), "NearDesk.exe", || Ok(Some(low.clone())))
            .unwrap_err();
        assert!(error.contains(low.to_str().unwrap()));
    }

    #[cfg(windows)]
    fn deny_subdirectories(root: &Path) -> PathBuf {
        let denied = root.join("denied");
        std::fs::create_dir(&denied).unwrap();
        let acl = Command::new("icacls.exe")
            .arg(&denied)
            .args(["/deny", "*S-1-1-0:(AD)"])
            .output()
            .unwrap();
        assert!(acl.status.success(), "{}", String::from_utf8_lossy(&acl.stderr));
        assert_eq!(std::fs::create_dir(denied.join("probe")).unwrap_err().raw_os_error(), Some(5));
        denied
    }

    #[cfg(windows)]
    #[test]
    fn denied_temp_and_local_data_use_low_integrity_storage() {
        let root = tempfile::tempdir().unwrap();
        let denied = deny_subdirectories(root.path());
        let low = root.path().join("LocalLow");
        let run = installer_tempdir(&denied, Some(&denied), "NearDesk.exe", || Ok(Some(low.clone())))
            .unwrap();
        assert_eq!(run.path().parent(), Some(low.join("neardesk/setup-temp").as_path()));
        let error = installer_tempdir(&denied, Some(&denied), "NearDesk.exe", || Ok(None)).unwrap_err();
        assert_eq!(error.matches("os error 5").count(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn denied_temp_uses_private_runs_and_a_writable_child_temp() {
        let dir = tempfile::tempdir().unwrap();
        let denied = deny_subdirectories(dir.path());
        let local = dir.path().join("local data");
        let first = installer_tempdir(&denied, Some(&local), "NearDesk.exe", || unreachable!()).unwrap();
        let second = installer_tempdir(&denied, Some(&local), "NearDesk.exe", || unreachable!()).unwrap();
        let child_temp = local.join("neardesk").join("setup-temp");
        assert_eq!(first.path().parent(), Some(child_temp.as_path()));
        assert_ne!(first.path(), second.path());
        let script = first.path().join("child.cmd");
        std::fs::write(&script, concat!(
            "@echo off\r\n",
            "if not \"%TEMP%\"==\"%TMP%\" exit /b 20\r\n",
            "if not \"%TEMP%\"==\"%TMPDIR%\" exit /b 21\r\n",
            "> \"%TEMP%\\child.marker\" echo ready\r\n",
            "exit /b %errorlevel%\r\n",
        )).unwrap();
        assert_eq!(execute(script, vec!["--silent-install".into()], false, first.path().parent()).unwrap(), 0);
        assert!(child_temp.join("child.marker").is_file());
        let first_path = first.path().to_owned();
        drop(first);
        assert!(!first_path.exists());
        assert!(second.path().is_dir());
    }

    #[test]
    fn missing_child_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        assert!(execute(
            dir.path().join("missing.exe"),
            vec!["--silent-install".into()],
            false,
            None,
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
            assert_eq!(execute(script.clone(), vec!["--silent-install".into()], false, None).unwrap(), code);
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
