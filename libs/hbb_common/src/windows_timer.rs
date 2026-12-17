use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null,
    sync::Mutex,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    System::Threading::{
        CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimer, WaitForMultipleObjects,
        WaitForSingleObject,
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, SYNCHRONIZATION_SYNCHRONIZE,
        TIMER_MODIFY_STATE,
    },
};

/// A single-consumer, auto-reset wakeup. A notification before the wait stays signaled.
pub struct WakeEvent(OwnedHandle);

impl WakeEvent {
    pub fn new() -> Option<Self> {
        let raw = unsafe { CreateEventW(null(), 0, 0, null()) };
        (!raw.is_null()).then(|| Self(unsafe { OwnedHandle::from_raw_handle(raw.cast()) }))
    }

    pub fn notify(&self) {
        unsafe { SetEvent(self.0.as_raw_handle()) };
    }
}

pub struct SessionTimer {
    handle: Option<OwnedHandle>,
    _legacy_period: Option<TimerResolution>,
}

impl SessionTimer {
    pub fn new() -> Self {
        let raw = unsafe {
            CreateWaitableTimerExW(
                null(), null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                SYNCHRONIZATION_SYNCHRONIZE | TIMER_MODIFY_STATE,
            )
        };
        let handle = (!raw.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(raw.cast()) });
        let legacy_period = handle.is_none().then(TimerResolution::acquire);
        Self { handle, _legacy_period: legacy_period }
    }

    pub fn sleep(&mut self, duration: Duration) {
        self.wait(duration, None);
    }

    /// The timer has a single owner. Recheck the queue and deadline after either wakeup.
    pub fn wait(&mut self, duration: Duration, wake: Option<&WakeEvent>) {
        if duration.is_zero() {
            return;
        }
        if let Some(handle) = &self.handle {
            let handle = handle.as_raw_handle();
            // Relative deadlines are negative, in units of 100 ns.
            let due = -(duration.as_nanos().div_ceil(100).min(i64::MAX as u128) as i64);
            unsafe {
                if SetWaitableTimer(handle, &due, 0, None, null(), 0) != 0 {
                    if let Some(wake) = wake {
                        let handles = [wake.0.as_raw_handle(), handle];
                        let result = WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE);
                        if result == WAIT_OBJECT_0 || result == WAIT_OBJECT_0 + 1 {
                            return;
                        }
                    } else if WaitForSingleObject(handle, INFINITE) == WAIT_OBJECT_0 {
                        return;
                    }
                }
            }
        }
        if let Some(wake) = wake {
            let ms = duration.as_nanos().div_ceil(1_000_000).min((INFINITE - 1) as u128);
            unsafe { WaitForSingleObject(wake.0.as_raw_handle(), ms as u32) };
        } else {
            std::thread::sleep(duration);
        }
    }
}

#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(period: u32) -> u32;
    fn timeEndPeriod(period: u32) -> u32;
}

static USERS: Mutex<usize> = Mutex::new(0);

/// Requests 1 ms scheduling while at least one capture or sender needs it.
#[must_use]
struct TimerResolution(Option<&'static Mutex<usize>>);

impl TimerResolution {
    fn acquire() -> Self {
        Self::acquire_for(&USERS)
    }

    fn acquire_for(users: &'static Mutex<usize>) -> Self {
        let mut count = users.lock().unwrap_or_else(|e| e.into_inner());
        if *count == 0 && unsafe { timeBeginPeriod(1) } != 0 {
            return Self(None);
        }
        *count += 1;
        Self(Some(users))
    }
}

impl Drop for TimerResolution {
    fn drop(&mut self) {
        if let Some(users) = self.0 {
            let mut count = users.lock().unwrap_or_else(|e| e.into_inner());
            *count -= 1;
            if *count == 0 && unsafe { timeEndPeriod(1) } != 0 {
                log::warn!("Failed to release Windows 1 ms timer period");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_active_user_releases_the_timer() {
        static TEST_USERS: Mutex<usize> = Mutex::new(0);
        let capture = TimerResolution::acquire_for(&TEST_USERS);
        let sender = TimerResolution::acquire_for(&TEST_USERS);
        assert_eq!(*TEST_USERS.lock().unwrap(), 2);
        drop(capture);
        assert_eq!(*TEST_USERS.lock().unwrap(), 1);
        drop(sender);
        assert_eq!(*TEST_USERS.lock().unwrap(), 0);
    }
}
