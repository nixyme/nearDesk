//! One OS notification per source, armed before enumeration. The hint only shortens a
//! copy round. A fresh pair of validated indexes still decides what to transfer.
use std::path::Path;

#[derive(Default)]
pub(super) struct SourceWatch {
    #[cfg(windows)]
    handle: Option<usize>,
}

impl SourceWatch {
    pub fn start(root: &Path) -> Self {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use winapi::um::{
                fileapi::FindFirstChangeNotificationW, handleapi::INVALID_HANDLE_VALUE,
                winnt::{FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE},
            };
            let path: Vec<_> = root.as_os_str().encode_wide().chain(Some(0)).collect();
            let handle = unsafe {
                FindFirstChangeNotificationW(
                    path.as_ptr(), 1, FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
                )
            };
            Self { handle: (handle != INVALID_HANDLE_VALUE).then_some(handle as usize) }
        }
        #[cfg(not(windows))]
        {
            let _ = root;
            Self::default()
        }
    }

    pub fn changed(&self) -> bool {
        #[cfg(windows)]
        if let Some(handle) = self.handle {
            use winapi::um::{synchapi::WaitForSingleObject, winbase::WAIT_OBJECT_0};
            return unsafe { WaitForSingleObject(handle as _, 0) == WAIT_OBJECT_0 };
        }
        false
    }
}

#[cfg(windows)]
impl Drop for SourceWatch {
    fn drop(&mut self) {
        if let Some(handle) = self.handle {
            unsafe { winapi::um::fileapi::FindCloseChangeNotification(handle as _) };
        }
    }
}
