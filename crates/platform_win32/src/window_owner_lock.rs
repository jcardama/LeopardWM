//! Desktop-scoped exclusion between daemon window ownership and crash recovery.

use std::marker::PhantomData;
use std::rc::Rc;
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::StationsAndDesktops::{
    GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentThreadId, ReleaseMutex, WaitForSingleObject,
};

#[derive(Debug, thiserror::Error)]
pub enum AcquireError {
    #[error("window owner lock timed out")]
    TimedOut,
    #[error("window owner lock: {0}")]
    Os(#[from] windows::core::Error),
}

/// Owns the current desktop's window-owner mutex on the acquiring thread.
/// The daemon holds it for its lifetime; the recovery child holds it while scanning and moving.
pub struct Guard {
    handle: HANDLE,
    _thread_bound: PhantomData<Rc<()>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.handle);
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Acquire the current thread's desktop window-owner mutex within `timeout`.
pub fn acquire(timeout: Duration) -> Result<Guard, AcquireError> {
    unsafe {
        let desktop = GetThreadDesktop(GetCurrentThreadId())?;
        let mut needed = 0;
        let _ = GetUserObjectInformationW(HANDLE(desktop.0), UOI_NAME, None, 0, Some(&mut needed));
        if needed == 0 {
            return Err(windows::core::Error::from_thread().into());
        }
        let mut desktop_name = vec![0u16; (needed as usize).div_ceil(2)];
        GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(desktop_name.as_mut_ptr().cast()),
            needed,
            Some(&mut needed),
        )?;
        desktop_name.truncate(
            desktop_name
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desktop_name.len()),
        );
        let mut wide: Vec<u16> = "Local\\LeopardWM-window-owner-".encode_utf16().collect();
        wide.extend(desktop_name);
        wide.push(0);
        let handle = CreateMutexW(None, false, PCWSTR(wide.as_ptr()))?;
        let millis = timeout.as_millis().min((u32::MAX - 1) as u128) as u32;
        match WaitForSingleObject(handle, millis) {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Guard {
                handle,
                _thread_bound: PhantomData,
            }),
            result => {
                let error = if result == WAIT_TIMEOUT {
                    AcquireError::TimedOut
                } else {
                    AcquireError::Os(windows::core::Error::from_thread())
                };
                let _ = CloseHandle(handle);
                Err(error)
            }
        }
    }
}
