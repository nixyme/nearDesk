//! Servers launched by the service own a process group, including any sudo monitor.
//! Retain the unreaped group leader until the last group signal to prevent PID reuse.
use hbb_common::libc;
use std::{
    io,
    process::Child,
    thread,
    time::{Duration, Instant},
};

pub(super) fn exited(child: &Child) -> io::Result<bool> {
    unsafe {
        let mut status = std::mem::zeroed();
        if libc::waitid(
            libc::P_PID,
            child.id(),
            &mut status,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        ) == -1
        {
            return Err(io::Error::last_os_error());
        }
        Ok(status.si_pid() != 0)
    }
}

pub(super) fn stop(child: &mut Child) -> io::Result<()> {
    let already_exited = exited(child)?;
    let pid = child.id() as libc::pid_t;
    if pid <= 1 || unsafe { libc::getpgid(pid) } != pid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not an owned server group",
        ));
    }
    let signal = |sig| {
        if unsafe { libc::killpg(pid, sig) } < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
        Ok(())
    };
    if !already_exited {
        signal(libc::SIGTERM)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !exited(child)? && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(25));
        }
    }
    // The leader can exit first while a descendant still owns the listener.
    signal(libc::SIGKILL)?;
    child.wait().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        os::unix::process::CommandExt,
        process::{Command, Stdio},
    };

    #[test]
    fn stop_only_reaches_the_service_owned_process_group() {
        let mut other = Command::new("sleep")
            .arg("20")
            .process_group(0)
            .spawn()
            .unwrap();
        let mut owned = Command::new("sh")
            .args(["-c", "sleep 20 & echo $!; wait"])
            .process_group(0)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(owned.stdout.take().unwrap());
        let mut child_pid = String::new();
        output.read_line(&mut child_pid).unwrap();
        stop(&mut owned).unwrap();
        // EOF also requires the inner sleep to release its inherited write end.
        let mut end = String::new();
        assert_eq!(output.read_line(&mut end).unwrap(), 0);
        assert!(other.try_wait().unwrap().is_none());
        stop(&mut other).unwrap();
    }

    #[test]
    fn refuses_to_signal_a_child_that_inherited_our_group() {
        let mut child = std::process::Command::new("sleep")
            .arg("20")
            .spawn()
            .unwrap();
        assert_eq!(
            stop(&mut child).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(child.try_wait().unwrap().is_none());
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
