use neardesk_update::{ManagedHost, Result};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    mem::{size_of, zeroed},
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    thread::sleep,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, WAIT_OBJECT_0},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Process32FirstW,
            Process32NextW, MODULEENTRY32W, PROCESSENTRY32W, TH32CS_SNAPMODULE,
            TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS,
        },
        Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
        RemoteDesktop::{ProcessIdToSessionId, WTSQueryUserToken},
        Services::*,
        Threading::{
            CreateProcessAsUserW, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
            WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
            STARTUPINFOW,
        },
    },
    UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE},
};

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}
fn error() -> neardesk_update::Error {
    std::io::Error::last_os_error().into()
}
fn plain(path: &Path) -> String {
    path.to_string_lossy()
        .trim_start_matches("\\\\?\\")
        .to_owned()
}
fn equal_path(first: &Path, second: &Path) -> bool {
    plain(first).eq_ignore_ascii_case(&plain(second))
}

struct Handle(HANDLE);
impl Handle {
    fn new(handle: HANDLE) -> Result<Self> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            Err(error())
        } else {
            Ok(Self(handle))
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// Elevation alone cannot authorize the worker. Read the account SID from this process token.
pub(super) fn current_process_is_system() -> Result<bool> {
    use windows_sys::Win32::{
        Security::{GetTokenInformation, IsWellKnownSid, TokenUser, WinLocalSystemSid, TOKEN_QUERY, TOKEN_USER},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(error());
    }
    let token = Handle::new(token)?;
    let mut needed = 0;
    unsafe { GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut needed); }
    if needed < size_of::<TOKEN_USER>() as u32 || needed > 65536 {
        return Err("invalid process token user information size".into());
    }
    let mut buffer = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
    let data = buffer.as_mut_ptr().cast();
    if unsafe { GetTokenInformation(token.0, TokenUser, data, needed, &mut needed) } == 0 {
        return Err(error());
    }
    let user = unsafe { &*data.cast::<TOKEN_USER>() };
    Ok(unsafe { IsWellKnownSid(user.User.Sid, WinLocalSystemSid) != 0 })
}

pub struct Process {
    handle: Handle,
    pub pid: u32,
    pub session: u32,
}
impl Process {
    pub fn alive(&self) -> bool {
        unsafe { WaitForSingleObject(self.handle.0, 0) != WAIT_OBJECT_0 }
    }
    fn error_if_alive(&self, reason: neardesk_update::Error) -> Result<()> {
        if self.alive() { Err(reason) } else { Ok(()) }
    }

    pub fn loaded(&self, library: &Path) -> Result<bool> {
        let snapshot = Handle::new(unsafe {
            CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, self.pid)
        }).map_err(|e| format!("CreateToolhelp32Snapshot(modules) PID {}: {e}", self.pid))?;
        let mut module: MODULEENTRY32W = unsafe { zeroed() };
        module.dwSize = size_of::<MODULEENTRY32W>() as u32;
        let mut more = unsafe { Module32FirstW(snapshot.0, &mut module) };
        if more == 0 {
            let reason = std::io::Error::last_os_error();
            if reason.raw_os_error() == Some(18) { return Ok(false); } // ERROR_NO_MORE_FILES
            return Err(format!("Module32FirstW PID {}: {reason}", self.pid).into());
        }
        while more != 0 {
            let count = module
                .szExePath
                .iter()
                .position(|v| *v == 0)
                .unwrap_or(module.szExePath.len());
            let path = PathBuf::from(OsString::from_wide(&module.szExePath[..count]));
            if equal_path(&path, library) {
                return Ok(true);
            }
            more = unsafe { Module32NextW(snapshot.0, &mut module) };
        }
        let reason = std::io::Error::last_os_error();
        if reason.raw_os_error() != Some(18) {
            return Err(format!("Module32NextW PID {}: {reason}", self.pid).into());
        }
        Ok(false)
    }
}

fn open_executable(pid: u32, executable: &Path) -> Result<Option<Process>> {
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid) };
    if raw.is_null() {
        let reason = std::io::Error::last_os_error();
        if reason.raw_os_error() == Some(87) { return Ok(None); }
        return Err(format!("OpenProcess PID {pid}: {reason}").into());
    }
    let handle = Handle(raw);
    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    if unsafe { QueryFullProcessImageNameW(handle.0, 0, buffer.as_mut_ptr(), &mut length) } == 0 {
        return Err(format!("QueryFullProcessImageNameW PID {pid}: {}", error()).into());
    }
    let path = PathBuf::from(OsString::from_wide(&buffer[..length as usize]));
    if !equal_path(&path, executable) { return Ok(None); }
    let mut session = 0;
    if unsafe { ProcessIdToSessionId(pid, &mut session) } == 0 {
        return Err(format!("ProcessIdToSessionId PID {pid}: {}", error()).into());
    }
    Ok(Some(Process { handle, pid, session }))
}

/// A receipt names a candidate only. Bind both samples to the same live process instance,
/// exact installed executable and loaded library, even if Windows later reuses the PID.
pub(super) fn health_process(pid: u32, executable: &Path, library: &Path) -> Result<Option<u64>> {
    use windows_sys::Win32::{Foundation::{FILETIME, WAIT_TIMEOUT}, System::Threading::GetProcessTimes};
    let Some(process) = open_executable(pid, executable)? else { return Ok(None) };
    if !process.loaded(library)? { return Ok(None); }
    let (mut created, mut ended, mut kernel, mut user): (FILETIME, FILETIME, FILETIME, FILETIME) = unsafe { zeroed() };
    if unsafe { GetProcessTimes(process.handle.0, &mut created, &mut ended, &mut kernel, &mut user) } == 0 {
        return Err(format!("GetProcessTimes PID {pid}: {}", error()).into());
    }
    match unsafe { WaitForSingleObject(process.handle.0, 0) } {
        WAIT_TIMEOUT => Ok(Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))),
        WAIT_OBJECT_0 => Ok(None),
        _ => Err(format!("WaitForSingleObject PID {pid}: {}", error()).into()),
    }
}

/// Retain handles after resolving the executable path so PID reuse cannot change the target.
pub fn processes(executable: &Path) -> Result<Vec<Process>> {
    let name = executable
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("invalid executable name")?;
    let snapshot = Handle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })?;
    let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) };
    let mut found = Vec::new();
    while more != 0 {
        let count = entry
            .szExeFile
            .iter()
            .position(|v| *v == 0)
            .unwrap_or(entry.szExeFile.len());
        if String::from_utf16_lossy(&entry.szExeFile[..count]).eq_ignore_ascii_case(name) {
            if let Some(process) = open_executable(entry.th32ProcessID, executable)? {
                found.push(process);
            }
        }
        more = unsafe { Process32NextW(snapshot.0, &mut entry) };
    }
    Ok(found)
}

struct ServiceHandle(SC_HANDLE);
impl Drop for ServiceHandle {
    fn drop(&mut self) {
        unsafe {
            CloseServiceHandle(self.0);
        }
    }
}
pub struct Service(ServiceHandle);
impl Service {
    pub fn open(root: &Path, config: &ManagedHost) -> Result<Self> {
        Self::open_impl(root, config, false)
    }

    pub(super) fn open_automatic(root: &Path, config: &ManagedHost) -> Result<Self> {
        if config.service != "NearDesk" {
            return Err("automatic availability is limited to NearDesk".into());
        }
        Self::open_impl(root, config, true)
    }

    fn open_impl(root: &Path, config: &ManagedHost, automatic: bool) -> Result<Self> {
        let access = SC_MANAGER_CONNECT | if automatic { SC_MANAGER_CREATE_SERVICE } else { 0 };
        let manager = unsafe { OpenSCManagerW(null(), null(), access) };
        if manager.is_null() {
            return Err(error());
        }
        let manager = ServiceHandle(manager);
        let rights = SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS | SERVICE_START | SERVICE_STOP
            | if automatic { SERVICE_CHANGE_CONFIG } else { 0 };
        let mut handle = unsafe {
            OpenServiceW(
                manager.0,
                wide(&config.service).as_ptr(),
                rights,
            )
        };
        if handle.is_null() && automatic
            && std::io::Error::last_os_error().raw_os_error() == Some(1060)
        {
            let command = format!("\"{}\" --service", plain(&root.join(&config.executable)));
            handle = unsafe { CreateServiceW(manager.0, wide(&config.service).as_ptr(),
                wide("NearDesk").as_ptr(), rights, SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START, SERVICE_ERROR_NORMAL, wide(&command).as_ptr(),
                null(), null_mut(), null(), null(), null()) };
        }
        if handle.is_null() {
            return Err(error());
        }
        let service = Self(ServiceHandle(handle));
        let mut needed = 0;
        unsafe {
            QueryServiceConfigW(service.0 .0, null_mut(), 0, &mut needed);
        }
        if needed == 0 || needed > 65536 {
            return Err("invalid service configuration size".into());
        }
        let mut buffer =
            vec![0usize; (needed as usize + size_of::<usize>() - 1) / size_of::<usize>()];
        let configuration = buffer.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
        if unsafe { QueryServiceConfigW(service.0 .0, configuration, needed, &mut needed) } == 0 {
            return Err(error());
        }
        let configuration = unsafe { &*configuration };
        if configuration.dwStartType == SERVICE_DISABLED && !automatic {
            return Err("managed service is disabled".into());
        }
        let pointer = configuration.lpBinaryPathName;
        if pointer.is_null() {
            return Err("managed service has no executable".into());
        }
        let mut length = 0;
        while length < 32768 && unsafe { *pointer.add(length) } != 0 {
            length += 1;
        }
        if length == 32768 {
            return Err("invalid service executable length".into());
        }
        let command =
            String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(pointer, length) });
        let expected = format!("\"{}\" --service", plain(&root.join(&config.executable)));
        if !command.eq_ignore_ascii_case(&expected) {
            return Err("service executable differs from managed installation".into());
        }
        if automatic {
            service.configure_automatic()?;
        }
        Ok(service)
    }

    fn configure_automatic(&self) -> Result<()> {
        if unsafe { ChangeServiceConfigW(self.0 .0, SERVICE_NO_CHANGE, SERVICE_AUTO_START,
            SERVICE_NO_CHANGE, null(), null(), null_mut(), null(), null(), null(), null()) } == 0 {
            return Err(error());
        }
        let mut actions = [
            SC_ACTION { Type: SC_ACTION_RESTART, Delay: 1000 },
            SC_ACTION { Type: SC_ACTION_RESTART, Delay: 3000 },
            SC_ACTION { Type: SC_ACTION_RESTART, Delay: 10000 },
        ];
        let policy = SERVICE_FAILURE_ACTIONSW { dwResetPeriod: 3600, lpRebootMsg: null_mut(),
            lpCommand: null_mut(), cActions: actions.len() as u32, lpsaActions: actions.as_mut_ptr() };
        if unsafe { ChangeServiceConfig2W(self.0 .0, SERVICE_CONFIG_FAILURE_ACTIONS,
            &policy as *const _ as *const _) } == 0 {
            return Err(error());
        }
        let flag = SERVICE_FAILURE_ACTIONS_FLAG { fFailureActionsOnNonCrashFailures: 1 };
        if unsafe { ChangeServiceConfig2W(self.0 .0, SERVICE_CONFIG_FAILURE_ACTIONS_FLAG,
            &flag as *const _ as *const _) } == 0 {
            return Err(error());
        }
        Ok(())
    }

    fn state(&self) -> Result<u32> {
        let mut status: SERVICE_STATUS = unsafe { zeroed() };
        if unsafe { QueryServiceStatus(self.0 .0, &mut status) } == 0 {
            return Err(error());
        }
        Ok(status.dwCurrentState)
    }
    pub fn running(&self) -> Result<bool> {
        Ok(self.state()? == SERVICE_RUNNING)
    }
    pub fn stop(&self) -> Result<()> {
        if self.state()? == SERVICE_STOPPED {
            return Ok(());
        }
        let mut status: SERVICE_STATUS = unsafe { zeroed() };
        if unsafe { ControlService(self.0 .0, SERVICE_CONTROL_STOP, &mut status) } == 0 {
            let stop_error = error();
            match self.state()? {
                SERVICE_STOPPED => return Ok(()),
                SERVICE_STOP_PENDING => (),
                _ => return Err(stop_error),
            }
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.state()? != SERVICE_STOPPED {
            if Instant::now() >= deadline {
                return Err("managed service did not stop".into());
            }
            sleep(Duration::from_millis(100));
        }
        Ok(())
    }
    pub fn start(&self) -> Result<()> {
        if self.running()? {
            return Ok(());
        }
        if unsafe { StartServiceW(self.0 .0, 0, null()) } == 0 {
            return Err(error());
        }
        Ok(())
    }
}

unsafe extern "system" fn close_window(window: HWND, context: LPARAM) -> i32 {
    let pids = &*(context as *const BTreeSet<u32>);
    let mut pid = 0;
    GetWindowThreadProcessId(window, &mut pid);
    if pids.contains(&pid) {
        PostMessageW(window, WM_CLOSE, 0, 0);
    }
    1
}

/// The transaction owner calls this after signed preparation, or under exclusive recovery.
/// Only processes running the enrolled executable belong to this installation.
pub fn stop_processes(service: &Service, executable: &Path) -> Result<BTreeSet<u32>> {
    let mut sessions = BTreeSet::new();
    for process in processes(executable)? {
        if process.session != 0 {
            sessions.insert(process.session);
        }
    }
    service.stop().map_err(|e| format!("stop Windows service: {e}"))?;
    for _ in 0..3 {
        let targets = processes(executable)?;
        if targets.is_empty() {
            return Ok(sessions);
        }
        let pids: BTreeSet<u32> = targets.iter().map(|process| process.pid).collect();
        unsafe {
            EnumWindows(Some(close_window), &pids as *const _ as LPARAM);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while targets.iter().any(Process::alive) && Instant::now() < deadline {
            sleep(Duration::from_millis(100));
        }
        for process in targets {
            if process.alive() {
                // Only a still-live managed process that ignored the close request needs
                // termination rights. Keep the verified image's original handle throughout.
                let raw = unsafe { OpenProcess(PROCESS_TERMINATE, 0, process.pid) };
                if raw.is_null() {
                    let open_error = error();
                    process.error_if_alive(format!("open verified process {} for termination: {open_error}", process.pid).into())?;
                    continue;
                }
                let terminate = Handle::new(raw)?;
                if !process.alive() { continue; }
                if unsafe { TerminateProcess(terminate.0, 0) } == 0 {
                    let terminate_error = error();
                    process.error_if_alive(format!("terminate verified process {}: {terminate_error}", process.pid).into())?;
                    continue;
                }
                if unsafe { WaitForSingleObject(process.handle.0, 5000) } != WAIT_OBJECT_0 {
                    return Err(format!("managed process {} did not exit", process.pid).into());
                }
            }
        }
    }
    if !processes(executable)?.is_empty() {
        return Err("managed processes keep restarting".into());
    }
    Ok(sessions)
}

fn session_token(session: u32) -> Result<Option<Handle>> {
    let mut raw_token = null_mut();
    if unsafe { WTSQueryUserToken(session, &mut raw_token) } == 0 {
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(1008 | 7022) => Ok(None), // No logon token or session no longer present.
            _ => Err(error.into()),
        };
    }
    Handle::new(raw_token).map(Some)
}

fn launch_tray(executable: &Path, session: u32, token: &Handle) -> Result<Process> {
    let mut environment = null_mut();
    if unsafe { CreateEnvironmentBlock(&mut environment, token.0, 0) } == 0 {
        return Err(error());
    }
    let mut startup: STARTUPINFOW = unsafe { zeroed() };
    startup.cb = size_of::<STARTUPINFOW>() as u32;
    let mut desktop = wide("winsta0\\default");
    startup.lpDesktop = desktop.as_mut_ptr();
    let mut process: PROCESS_INFORMATION = unsafe { zeroed() };
    let application = wide(&plain(executable));
    let mut command = wide(&format!("\"{}\" --tray", plain(executable)));
    let success = unsafe {
        CreateProcessAsUserW(
            token.0,
            application.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_UNICODE_ENVIRONMENT,
            environment,
            null(),
            &startup,
            &mut process,
        )
    };
    let result = if success == 0 {
        Err(error())
    } else {
        let handle = Handle::new(process.hProcess)?;
        let _thread = Handle::new(process.hThread)?;
        Ok(Process { handle, pid: process.dwProcessId, session })
    };
    unsafe {
        DestroyEnvironmentBlock(environment);
    }
    result
}

// The service can win the race to create the per-session tray. In that case the
// duplicate we launched exits, and the original must also match the --tray role.
fn is_tray(process: &Process) -> bool {
    use windows_sys::{Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation},
        Win32::Foundation::UNICODE_STRING};
    let mut length = 0;
    unsafe { NtQueryInformationProcess(process.handle.0, ProcessCommandLineInformation, null_mut(), 0, &mut length) };
    if (length as usize) < size_of::<UNICODE_STRING>() || length > 65536 + size_of::<UNICODE_STRING>() as u32 {
        return false;
    }
    let mut words = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
    let start = words.as_mut_ptr() as usize;
    let status = unsafe { NtQueryInformationProcess(process.handle.0, ProcessCommandLineInformation,
        words.as_mut_ptr().cast(), length, &mut length) };
    if status < 0 { return false; }
    let command = unsafe { &*words.as_ptr().cast::<UNICODE_STRING>() };
    let address = command.Buffer as usize;
    let bytes = usize::from(command.Length);
    if bytes % 2 != 0 || address % 2 != 0 || address < start + size_of::<UNICODE_STRING>()
        || address.saturating_add(bytes) > start + words.len() * size_of::<usize>() {
        return false;
    }
    let value = unsafe { std::slice::from_raw_parts(command.Buffer, bytes / 2) };
    let line = String::from_utf16_lossy(value);
    let line = line.trim_start();
    let arguments = match line.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"'),
        None => line.split_once(char::is_whitespace),
    };
    arguments.is_some_and(|(_, rest)| matches!(rest.trim(), "--tray" | "\"--tray\""))
}

pub fn start_tray(executable: &Path, library: &Path, session: u32) -> Result<()> {
    let Some(token) = session_token(session)? else { return Ok(()) };
    let launched = launch_tray(executable, session, &token)?;
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut seen = None;
    let mut last_error = None;
    while Instant::now() < deadline {
        let candidate = if launched.alive() {
            health_process(launched.pid, executable, library)
        } else {
            if session_token(session)?.is_none() { return Ok(()); }
            processes(executable).and_then(|items| {
                for item in items.iter().filter(|p| p.session == session && is_tray(p)) {
                    if let Some(id) = health_process(item.pid, executable, library)? {
                        return Ok(Some(id));
                    }
                }
                Ok(None)
            })
        };
        match candidate {
            Ok(Some(id)) => match seen {
                Some((previous, since)) if previous == id => {
                    if Instant::now().duration_since(since) >= Duration::from_secs(2) { return Ok(()); }
                }
                _ => seen = Some((id, Instant::now())),
            },
            Ok(None) => seen = None,
            Err(error) => { seen = None; last_error = Some(error); }
        }
        sleep(Duration::from_millis(250));
    }
    Err(last_error.unwrap_or_else(|| format!("tray did not keep the installed DLL loaded in session {session}").into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_process_with_the_tray_argument_can_be_the_existing_tray() {
        use std::process::{Command, Stdio};
        let executable = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32").join("findstr.exe");
        for (argument, expected) in [("--tray", true), ("--server", false)] {
            let mut child = Command::new(&executable).arg(argument).stdin(Stdio::piped())
                .stdout(Stdio::null()).spawn().unwrap();
            let process = open_executable(child.id(), &executable).unwrap().unwrap();
            let tray = is_tray(&process);
            drop(child.stdin.take());
            child.wait().unwrap();
            assert_eq!(tray, expected);
        }
    }

    #[test]
    fn process_identity_requires_the_full_executable_path() {
        let executable = std::env::current_exe().unwrap();
        let found = processes(&executable).unwrap();
        assert!(found
            .iter()
            .any(|process| process.pid == std::process::id() && process.alive()));
        let foreign = executable
            .parent()
            .unwrap()
            .join("another-installation")
            .join(executable.file_name().unwrap());
        assert!(processes(&foreign).unwrap().is_empty());
        assert!(!found
            .iter()
            .find(|process| process.pid == std::process::id())
            .unwrap()
            .loaded(&foreign.with_extension("dll"))
            .unwrap());
    }

    #[test]
    fn worker_account_matches_the_windows_token_identity() {
        let system = std::env::var_os("SystemRoot").unwrap();
        let output = std::process::Command::new(Path::new(&system).join("System32").join("whoami.exe"))
            .args(["/user", "/fo", "csv", "/nh"]).output().unwrap();
        assert!(output.status.success());
        let reported = String::from_utf8_lossy(&output.stdout);
        assert_eq!(current_process_is_system().unwrap(), reported.contains("\"S-1-5-18\""));
    }

    #[test]
    fn a_stop_error_is_suppressed_only_after_the_original_process_has_exited() {
        use std::os::windows::io::IntoRawHandle;
        use windows_sys::Win32::System::Threading::GetCurrentProcessId;
        let active = unsafe { GetCurrentProcessId() };
        let current = Process {pid: active, session:0, handle:Handle::new(unsafe {
            OpenProcess(PROCESS_SYNCHRONIZE,0,active)
        }).unwrap()};
        let denied = || std::io::Error::from_raw_os_error(5).into();
        assert!(current.error_if_alive(denied()).is_err());

        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--list", "no-such-test"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let pid = child.id();
        assert!(child.wait().unwrap().success());
        let finished = Process {pid, session:0, handle:Handle::new(child.into_raw_handle().cast()).unwrap()};
        finished.error_if_alive(denied()).unwrap();
    }
}
