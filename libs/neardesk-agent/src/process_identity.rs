//! OS process incarnation, used to distinguish a running generation from an old receipt.
//! A PID alone is insufficient: the OS can reuse it after a crash or reboot.

/// Returns a stable token only while this particular process is alive. An unavailable
/// query is an error, never proof that a disk receipt describes a running process.
pub fn running(pid: u32) -> Result<String, String> {
    if pid == 0 {
        return Err("invalid process id".into());
    }
    platform(pid)
}

#[cfg(target_os = "linux")]
fn platform(pid: u32) -> Result<String, String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|e| e.to_string())?;
    // comm can contain spaces and ')'; fields after its final ')' have fixed positions.
    let (_, fields) = stat.rsplit_once(')').ok_or("invalid process stat")?;
    let fields: Vec<_> = fields.split_whitespace().collect();
    if matches!(fields.first().copied(), Some("Z" | "X" | "x") | None) {
        return Err("process exited".into());
    }
    let start = fields.get(19).ok_or("missing process start time")?;
    start.parse::<u64>().map_err(|e| e.to_string())?;
    let boot =
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id").map_err(|e| e.to_string())?;
    Ok(format!("linux:{}:{start}", boot.trim()))
}

#[cfg(windows)]
fn platform(pid: u32) -> Result<String, String> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME, WAIT_TIMEOUT},
        System::Threading::{
            GetProcessTimes, OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE,
        },
    };
    unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        if handle.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut start: FILETIME = std::mem::zeroed();
        let mut exit: FILETIME = std::mem::zeroed();
        let mut kernel: FILETIME = std::mem::zeroed();
        let mut user: FILETIME = std::mem::zeroed();
        let result = if WaitForSingleObject(handle, 0) != WAIT_TIMEOUT {
            Err("process exited or its liveness could not be established".into())
        } else if GetProcessTimes(handle, &mut start, &mut exit, &mut kernel, &mut user) == 0 {
            Err(std::io::Error::last_os_error().to_string())
        } else {
            let ticks = ((start.dwHighDateTime as u64) << 32) | start.dwLowDateTime as u64;
            Ok(format!("windows:{ticks}"))
        };
        CloseHandle(handle);
        result
    }
}

#[cfg(target_os = "macos")]
fn platform(pid: u32) -> Result<String, String> {
    let pid = libc::pid_t::try_from(pid).map_err(|_| "invalid process id")?;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let len = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // proc_pidinfo initializes the complete BSD info record only on a full-size return.
    let read = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), len) };
    if read != len {
        return Err("process start time is unavailable".into());
    }
    let info = unsafe { info.assume_init() };
    if info.pbi_pid != pid as u32 || info.pbi_status == libc::SZOMB as u32 {
        return Err("process exited".into());
    }
    Ok(format!("macos:{}:{}", info.pbi_start_tvsec, info.pbi_start_tvusec))
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn platform(_pid: u32) -> Result<String, String> {
    Err("process incarnation queries are unsupported on this platform".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    fn the_current_process_has_a_stable_incarnation() {
        let pid = std::process::id();
        let token = running(pid).unwrap();
        assert!(!token.is_empty());
        assert_eq!(running(pid).unwrap(), token);
        assert!(running(0).is_err());
        assert!(running(u32::MAX).is_err());
    }
}
