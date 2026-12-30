//! Thin RAII wrappers and helpers around raw Win32 handles.

use std::ptr;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{HDEVINFO, SetupDiDestroyDeviceInfoList};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

/// UTF-16, NUL terminated.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Decode a (possibly NUL terminated) UTF-16 buffer.
pub fn from_wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

pub fn last_error() -> u32 {
    unsafe { GetLastError() }
}

/// Short human readable description of common Win32 error codes.
pub fn error_text(code: u32) -> &'static str {
    match code {
        2 => "file not found",
        3 => "path not found",
        5 => "access denied",
        6 => "invalid handle",
        22 => "device does not recognize the command",
        31 => "device is not functioning (ERROR_GEN_FAILURE)",
        87 => "invalid parameter",
        258 => "wait timed out",
        995 => "I/O operation aborted",
        1167 => "device is not connected",
        1617 => "device has been removed",
        _ => "win32 error",
    }
}

/// Owned kernel `HANDLE`, closed on drop.
pub struct OwnedHandle(HANDLE);

// Kernel handles are process-wide values; sharing them across threads is safe.
unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    pub fn from_raw(h: HANDLE) -> Option<Self> {
        if h.is_null() || h == INVALID_HANDLE_VALUE { None } else { Some(Self(h)) }
    }
    pub fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// Manual- or auto-reset unnamed event.
pub fn new_event(manual_reset: bool) -> Option<OwnedHandle> {
    OwnedHandle::from_raw(unsafe { CreateEventW(ptr::null(), manual_reset as i32, 0, ptr::null()) })
}

pub fn set_event(h: &OwnedHandle) {
    unsafe { SetEvent(h.raw()) };
}

/// Owned SetupAPI device information set.
pub struct DevInfoList(HDEVINFO);

impl DevInfoList {
    pub fn from_raw(h: HDEVINFO) -> Option<Self> {
        if h == 0 || h == -1 { None } else { Some(Self(h)) }
    }
    pub fn raw(&self) -> HDEVINFO {
        self.0
    }
}

impl Drop for DevInfoList {
    fn drop(&mut self) {
        unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}
