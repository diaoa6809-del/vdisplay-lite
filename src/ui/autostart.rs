//! Per-user Run-at-logon toggle (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`).

use std::ptr;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};

use crate::win::{OwnedHKey, wide};

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "vdisplay-lite";

pub fn is_enabled() -> bool {
    let subkey = wide(RUN_SUBKEY);
    let val = wide(VALUE_NAME);
    let mut hkey = ptr::null_mut();
    let r = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if r != ERROR_SUCCESS {
        return false;
    }
    let _guard = OwnedHKey(hkey);
    let mut ty = 0u32;
    let mut size = 0u32;
    unsafe { RegQueryValueExW(hkey, val.as_ptr(), ptr::null(), &mut ty, ptr::null_mut(), &mut size) == ERROR_SUCCESS }
}

pub fn set_enabled(enable: bool) -> Result<(), String> {
    let subkey = wide(RUN_SUBKEY);
    let val = wide(VALUE_NAME);
    let mut hkey = ptr::null_mut();
    let r = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            ptr::null(),
            0,
            KEY_SET_VALUE,
            ptr::null(),
            &mut hkey,
            ptr::null_mut(),
        )
    };
    if r != ERROR_SUCCESS {
        return Err(format!("RegCreateKeyExW failed ({r})"));
    }
    let _guard = OwnedHKey(hkey);
    if !enable {
        let r = unsafe { RegDeleteValueW(hkey, val.as_ptr()) };
        if r == ERROR_SUCCESS || r == 2 {
            return Ok(());
        }
        return Err(format!("RegDeleteValueW failed ({r})"));
    }

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let cmd = format!("\"{}\" --tray", exe.display());
    let wcmd = wide(&cmd);
    let bytes = (wcmd.len() * 2) as u32;
    let r = unsafe { RegSetValueExW(hkey, val.as_ptr(), 0, REG_SZ, wcmd.as_ptr().cast(), bytes) };
    if r == ERROR_SUCCESS { Ok(()) } else { Err(format!("RegSetValueExW failed ({r})")) }
}
