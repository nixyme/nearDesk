use std::{
    io,
    os::windows::{ffi::OsStrExt, io::{AsRawHandle, FromRawHandle, OwnedHandle}},
    ptr,
    time::{Duration, Instant},
};
use winapi::{shared::{ntdef::HANDLE, winerror::WAIT_TIMEOUT}, um::synchapi::WaitForSingleObject};

pub(super) mod boot;

extern "C" {
    fn StartFolderSyncWorkerWin(session: u32, exe: *const u16, job: *mut HANDLE, child: *mut HANDLE) -> u32;
}

pub(super) struct Supervisor {
    session: Option<u32>,
    process: Option<(OwnedHandle, OwnedHandle)>,
    retry: Instant,
}

impl Supervisor {
    pub(super) fn new() -> Self {
        Self { session: None, process: None, retry: Instant::now() }
    }

    // This handle pins the exact process launched in the user's session. No SID,
    // executable path or task arguments are accepted from an IPC message.
    pub(super) fn requesting_user(&self, caller: Option<u32>) -> hbb_common::ResultType<String> {
        use winapi::um::processthreadsapi::GetProcessId;
        let (_, child) = self.process.as_ref().ok_or_else(|| io::Error::from(io::ErrorKind::PermissionDenied))?;
        let handle = child.as_raw_handle();
        let pid = unsafe { GetProcessId(handle.cast()) };
        if pid == 0 || caller != Some(pid) ||
            unsafe { WaitForSingleObject(handle.cast(), 0) } != WAIT_TIMEOUT {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
        }
        super::acl::process_user_sid(windows::Win32::Foundation::HANDLE(handle))
    }

    pub(super) fn update(&mut self, session: u32) {
        if self.session != Some(session) {
            self.process = None;
            self.retry = Instant::now();
            self.session = Some(session);
        }
        if session == u32::MAX || session == 0 || Instant::now() < self.retry { return; }
        self.retry = Instant::now() + Duration::from_secs(5);
        if let Some((_, child)) = &self.process {
            if unsafe { WaitForSingleObject(child.as_raw_handle().cast(), 0) } == WAIT_TIMEOUT { return; }
        }
        self.process = None;
        match launch(session) {
            Ok(process) => self.process = Some(process),
            // A token is available once the user has signed in.
            Err(e) if e.raw_os_error() == Some(1008) => (),
            Err(e) => {
                hbb_common::log::warn!("Folder sync worker in session {session}: {e}");
                self.retry = Instant::now() + Duration::from_secs(60);
            }
        }
    }
}

fn launch(session: u32) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let exe: Vec<_> = std::env::current_exe()?.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut job, mut child) = (ptr::null_mut(), ptr::null_mut());
    let error = unsafe { StartFolderSyncWorkerWin(session, exe.as_ptr(), &mut job, &mut child) };
    if error != 0 { return Err(io::Error::from_raw_os_error(error as i32)); }
    Ok(unsafe { (OwnedHandle::from_raw_handle(job.cast()), OwnedHandle::from_raw_handle(child.cast())) })
}

pub(crate) fn enter_user_worker() -> hbb_common::ResultType<Option<i32>> {
    if super::is_root() {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
    }
    if !super::is_elevated(None)? { return Ok(None); }
    // LeastPrivilege may still give a built-in administrator a full token. Only
    // the restricted child may read the user's configuration and run Flutter.
    use winapi::um::{processthreadsapi::GetExitCodeProcess, winbase::{INFINITE, WAIT_OBJECT_0}};
    let (_job, child) = launch(0)?;
    let handle = child.as_raw_handle().cast();
    let mut code = 0;
    if unsafe { WaitForSingleObject(handle, INFINITE) } != WAIT_OBJECT_0 ||
        unsafe { GetExitCodeProcess(handle, &mut code) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(Some(code as i32))
}
