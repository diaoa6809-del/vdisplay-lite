//! Parsec VDD custom resolution registry manager (`HKLM\SOFTWARE\Parsec\vdd\0..4`).
//!
//! Parsec VDD reads up to 5 custom display modes from subkeys `0` through `4`, each holding
//! three `REG_DWORD` values: `width`, `height`, and `hz`.
//! Reading works for standard users; writing requires Administrator (UAC) privileges, and
//! changes take effect the next time virtual displays are plugged / adapter is restarted.

use std::fmt;
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_DWORD, RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};

use crate::win::{OwnedHKey, wide};

pub const VDD_REG_ROOT: &str = r"SOFTWARE\Parsec\vdd";
pub const MAX_SLOTS: u8 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CustomMode {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomModeError {
    InvalidSlot(u8),
    InvalidMode(String),
    NeedElevation,
    Win32(u32),
}

impl fmt::Display for CustomModeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CustomModeError::InvalidSlot(s) => write!(f, "slot {s} out of range (must be 0..=4)"),
            CustomModeError::InvalidMode(s) => write!(f, "invalid custom mode: {s}"),
            CustomModeError::NeedElevation => {
                f.write_str("Administrator privileges required to modify HKLM\\SOFTWARE\\Parsec\\vdd (rerun elevated or pass --elevate)")
            }
            CustomModeError::Win32(c) => write!(f, "registry error ({c})"),
        }
    }
}

pub fn validate_slot_and_mode(slot: u8, mode: CustomMode) -> Result<(), CustomModeError> {
    if slot >= MAX_SLOTS {
        return Err(CustomModeError::InvalidSlot(slot));
    }
    if !(640..=7680).contains(&mode.width) || !(480..=4320).contains(&mode.height) {
        return Err(CustomModeError::InvalidMode(format!(
            "{}x{} out of supported range (640x480 .. 7680x4320)",
            mode.width, mode.height
        )));
    }
    if !(24..=360).contains(&mode.hz) {
        return Err(CustomModeError::InvalidMode(format!("{} Hz out of supported range (24..=360)", mode.hz)));
    }
    Ok(())
}

fn read_dword(hkey: HKEY, name: &str) -> Option<u32> {
    let w = wide(name);
    let mut ty = 0u32;
    let mut val = 0u32;
    let mut sz = 4u32;
    let r = unsafe { RegQueryValueExW(hkey, w.as_ptr(), ptr::null(), &mut ty, (&mut val as *mut u32).cast(), &mut sz) };
    if r == ERROR_SUCCESS && ty == REG_DWORD { Some(val) } else { None }
}

fn write_dword(hkey: HKEY, name: &str, val: u32) -> Result<(), CustomModeError> {
    let w = wide(name);
    let r = unsafe { RegSetValueExW(hkey, w.as_ptr(), 0, REG_DWORD, (&val as *const u32).cast(), 4) };
    match r {
        ERROR_SUCCESS => Ok(()),
        ERROR_ACCESS_DENIED => Err(CustomModeError::NeedElevation),
        c => Err(CustomModeError::Win32(c)),
    }
}

/// Read all configured custom resolution slots (`0..=4`). Works without admin privileges.
pub fn list_modes() -> Vec<(u8, CustomMode)> {
    let mut out = Vec::new();
    for slot in 0..MAX_SLOTS {
        let sub = wide(&format!(r"{VDD_REG_ROOT}\{slot}"));
        let mut hkey = ptr::null_mut();
        let r = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, sub.as_ptr(), 0, KEY_READ, &mut hkey) };
        if r != ERROR_SUCCESS {
            continue;
        }
        let _guard = OwnedHKey(hkey);
        if let (Some(width), Some(height), Some(hz)) =
            (read_dword(hkey, "width"), read_dword(hkey, "height"), read_dword(hkey, "hz"))
        {
            out.push((slot, CustomMode { width, height, hz }));
        }
    }
    out
}

/// Write a custom mode into slot `0..=4` under `HKLM\SOFTWARE\Parsec\vdd\<slot>`.
pub fn set_mode(slot: u8, mode: CustomMode) -> Result<(), CustomModeError> {
    validate_slot_and_mode(slot, mode)?;
    let sub = wide(&format!(r"{VDD_REG_ROOT}\{slot}"));
    let mut hkey = ptr::null_mut();
    let r = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            sub.as_ptr(),
            0,
            ptr::null(),
            0,
            KEY_WRITE,
            ptr::null(),
            &mut hkey,
            ptr::null_mut(),
        )
    };
    if r == ERROR_ACCESS_DENIED {
        return Err(CustomModeError::NeedElevation);
    }
    if r != ERROR_SUCCESS {
        return Err(CustomModeError::Win32(r));
    }
    let _guard = OwnedHKey(hkey);
    write_dword(hkey, "width", mode.width)?;
    write_dword(hkey, "height", mode.height)?;
    write_dword(hkey, "hz", mode.hz)?;
    Ok(())
}

/// Remove custom mode slot `0..=4`.
pub fn remove_mode(slot: u8) -> Result<(), CustomModeError> {
    if slot >= MAX_SLOTS {
        return Err(CustomModeError::InvalidSlot(slot));
    }
    let root = wide(VDD_REG_ROOT);
    let mut hroot = ptr::null_mut();
    let r = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, root.as_ptr(), 0, KEY_WRITE, &mut hroot) };
    match r {
        ERROR_SUCCESS => {}
        ERROR_FILE_NOT_FOUND => return Ok(()),
        ERROR_ACCESS_DENIED => return Err(CustomModeError::NeedElevation),
        c => return Err(CustomModeError::Win32(c)),
    }
    let _guard = OwnedHKey(hroot);
    let sub = wide(&slot.to_string());
    let r = unsafe { RegDeleteTreeW(hroot, sub.as_ptr()) };
    match r {
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
        ERROR_ACCESS_DENIED => Err(CustomModeError::NeedElevation),
        c => Err(CustomModeError::Win32(c)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_slots_and_ranges() {
        assert!(validate_slot_and_mode(0, CustomMode { width: 2560, height: 1600, hz: 120 }).is_ok());
        assert!(validate_slot_and_mode(4, CustomMode { width: 3840, height: 2160, hz: 60 }).is_ok());
        assert_eq!(
            validate_slot_and_mode(5, CustomMode { width: 1920, height: 1080, hz: 60 }),
            Err(CustomModeError::InvalidSlot(5))
        );
        assert!(validate_slot_and_mode(0, CustomMode { width: 100, height: 100, hz: 60 }).is_err());
        assert!(validate_slot_and_mode(0, CustomMode { width: 1920, height: 1080, hz: 1000 }).is_err());
    }
}
