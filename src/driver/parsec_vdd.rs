//! Parsec Virtual Display Driver backend.
//!
//! Protocol (from nomi-san/parsec-vdd `core/parsec-vdd.h`):
//! * device interface GUID `{00b41627-04c4-429e-a26e-0265cf50c8fa}`
//! * every IOCTL sends a 32-byte input buffer and receives a 4-byte DWORD, overlapped I/O
//! * ADD returns the new display index, REMOVE takes the index as a big-endian u16
//! * UPDATE is the watchdog ping; without it the driver unplugs all displays (~1 s)

use std::{mem, ptr};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::CreateFileW;
use windows_sys::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED};
use windows_sys::Win32::System::Threading::ResetEvent;
use windows_sys::core::GUID;

use super::{DeviceStatus, DisplayDriver, DriverError};
use crate::win::{DevInfoList, OwnedHandle, from_wide, last_error, new_event};

pub const VDD_ADAPTER_GUID: GUID = GUID::from_u128(0x00b41627_04c4_429e_a26e_0265cf50c8fa);
/// GUID_DEVCLASS_DISPLAY
pub const DISPLAY_CLASS_GUID: GUID = GUID::from_u128(0x4d36e968_e325_11ce_bfc1_08002be10318);
/// EDID id of the monitors created by the driver (appears in monitor device paths).
pub const VDD_DISPLAY_ID: &str = "PSCCDD0";
pub const VDD_DISPLAY_NAME: &str = "ParsecVDA";
pub const VDD_ADAPTER_NAME: &str = "Parsec Virtual Display Adapter";
/// The adapter supports 16, upstream recommends using at most 8 to avoid plug lag.
pub const VDD_MAX_DISPLAYS: usize = 8;

const IOCTL_ADD: u32 = 0x0022_e004;
const IOCTL_REMOVE: u32 = 0x0022_a008;
const IOCTL_UPDATE: u32 = 0x0022_a00c;
const IOCTL_VERSION: u32 = 0x0022_e010;
const IOCTL_TIMEOUT_MS: u32 = 5000;

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_SHARE_RW: u32 = 0x1 | 0x2;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAGS: u32 = 0x80 /*NORMAL*/ | 0x2000_0000 /*NO_BUFFERING*/ | 0x4000_0000 /*OVERLAPPED*/ | 0x8000_0000 /*WRITE_THROUGH*/;
const CM_PROB_NEED_RESTART: u32 = 14;

/// Device-manager view of the adapter.
#[derive(Debug, Clone)]
pub struct AdapterInfo {
    pub status: DeviceStatus,
    pub description: String,
    pub hardware_ids: Vec<String>,
    pub interface_path: Option<String>,
}

unsafe fn reg_prop_strings(set: HDEVINFO, data: &SP_DEVINFO_DATA, prop: u32) -> Vec<String> {
    let mut buf = [0u16; 1024];
    let mut needed = 0u32;
    let ok = unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            set,
            data,
            prop,
            ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            mem::size_of_val(&buf) as u32,
            &mut needed,
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    // REG_SZ or REG_MULTI_SZ: split on NUL, drop empties.
    let len = (needed as usize / 2).min(buf.len());
    buf[..len]
        .split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

fn is_parsec_adapter(desc: &str, hwids: &[String]) -> bool {
    hwids.iter().any(|h| h.to_ascii_lowercase().contains("parsec")) || desc.contains(VDD_ADAPTER_NAME)
}

/// Locate the adapter device node and its status via SetupAPI / CfgMgr.
pub fn query_adapter() -> AdapterInfo {
    let mut info = AdapterInfo {
        status: DeviceStatus::NotInstalled,
        description: String::new(),
        hardware_ids: Vec::new(),
        interface_path: find_interface_path(),
    };
    unsafe {
        let Some(set) = DevInfoList::from_raw(SetupDiGetClassDevsW(
            &DISPLAY_CLASS_GUID,
            ptr::null(),
            ptr::null_mut(),
            DIGCF_PRESENT,
        )) else {
            return info;
        };
        let mut index = 0u32;
        loop {
            let mut data: SP_DEVINFO_DATA = mem::zeroed();
            data.cbSize = mem::size_of::<SP_DEVINFO_DATA>() as u32;
            if SetupDiEnumDeviceInfo(set.raw(), index, &mut data) == 0 {
                break;
            }
            index += 1;
            let desc = reg_prop_strings(set.raw(), &data, SPDRP_DEVICEDESC).into_iter().next().unwrap_or_default();
            let hwids = reg_prop_strings(set.raw(), &data, SPDRP_HARDWAREID);
            if !is_parsec_adapter(&desc, &hwids) {
                continue;
            }
            let mut status = 0u32;
            let mut problem = 0u32;
            let cr = CM_Get_DevNode_Status(&mut status, &mut problem, data.DevInst, 0);
            info.status = if cr != CR_SUCCESS {
                DeviceStatus::Problem(cr)
            } else if status & DN_HAS_PROBLEM != 0 {
                match problem {
                    CM_PROB_DISABLED => DeviceStatus::Disabled,
                    CM_PROB_NEED_RESTART => DeviceStatus::RestartRequired,
                    p => DeviceStatus::Problem(p),
                }
            } else if status & DN_STARTED != 0 {
                DeviceStatus::Ok
            } else {
                DeviceStatus::NotStarted
            };
            info.description = desc;
            info.hardware_ids = hwids;
            break;
        }
    }
    info
}

/// `\\?\root#display#0000#{00b41627-...}` style path of the first present adapter interface.
pub fn find_interface_path() -> Option<String> {
    unsafe {
        let set = DevInfoList::from_raw(SetupDiGetClassDevsW(
            &VDD_ADAPTER_GUID,
            ptr::null(),
            ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        ))?;
        let mut iface: SP_DEVICE_INTERFACE_DATA = mem::zeroed();
        iface.cbSize = mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
        if SetupDiEnumDeviceInterfaces(set.raw(), ptr::null(), &VDD_ADAPTER_GUID, 0, &mut iface) == 0 {
            return None;
        }
        let mut needed = 0u32;
        SetupDiGetDeviceInterfaceDetailW(set.raw(), &iface, ptr::null_mut(), 0, &mut needed, ptr::null_mut());
        if needed == 0 {
            return None;
        }
        // u64 storage keeps the struct properly aligned.
        let mut storage = vec![0u64; (needed as usize).div_ceil(8)];
        let detail = storage.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        (*detail).cbSize = mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        if SetupDiGetDeviceInterfaceDetailW(set.raw(), &iface, detail, needed, ptr::null_mut(), ptr::null_mut()) == 0 {
            return None;
        }
        let path_ptr = ptr::addr_of!((*detail).DevicePath) as *const u16;
        let max_chars = (needed as usize - mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath)) / 2;
        Some(from_wide(std::slice::from_raw_parts(path_ptr, max_chars)))
    }
}

fn map_io_error(code: u32) -> DriverError {
    match code {
        ERROR_GEN_FAILURE | ERROR_DEVICE_NOT_CONNECTED | ERROR_INVALID_HANDLE | ERROR_FILE_NOT_FOUND
        | ERROR_DEVICE_REMOVED | ERROR_OPERATION_ABORTED | ERROR_BAD_COMMAND => DriverError::Disconnected(code),
        ERROR_ACCESS_DENIED => DriverError::AccessDenied,
        _ => DriverError::Io(code),
    }
}

#[derive(Default)]
pub struct ParsecVdd {
    device: Option<OwnedHandle>,
    event: Option<OwnedHandle>,
}

impl ParsecVdd {
    pub fn new() -> Self {
        Self::default()
    }

    fn ioctl(&mut self, code: u32, input: &[u8]) -> Result<u32, DriverError> {
        let dev = self.device.as_ref().ok_or(DriverError::NotOpen)?.raw();
        let event = self.event.as_ref().ok_or(DriverError::NotOpen)?.raw();
        let mut in_buf = [0u8; 32];
        let n = input.len().min(in_buf.len());
        in_buf[..n].copy_from_slice(&input[..n]);
        let mut out: u32 = 0;
        let mut transferred = 0u32;
        unsafe {
            let mut ov: OVERLAPPED = mem::zeroed();
            ov.hEvent = event;
            ResetEvent(event);
            let ok = DeviceIoControl(
                dev,
                code,
                in_buf.as_ptr().cast(),
                in_buf.len() as u32,
                (&mut out as *mut u32).cast(),
                mem::size_of::<u32>() as u32,
                ptr::null_mut(),
                &mut ov,
            );
            if ok == 0 {
                let err = last_error();
                if err != ERROR_IO_PENDING {
                    return Err(map_io_error(err));
                }
            }
            if GetOverlappedResultEx(dev, &ov, &mut transferred, IOCTL_TIMEOUT_MS, 0) == 0 {
                let err = last_error();
                if err == WAIT_TIMEOUT {
                    // The buffers live on this stack frame: make sure the kernel is done with them.
                    CancelIoEx(dev, &ov);
                    GetOverlappedResult(dev, &ov, &mut transferred, 1);
                    return Err(DriverError::Timeout);
                }
                return Err(map_io_error(err));
            }
        }
        Ok(out)
    }
}

impl DisplayDriver for ParsecVdd {
    fn name(&self) -> &'static str {
        "parsec-vdd"
    }

    fn open(&mut self) -> Result<(), DriverError> {
        self.close();
        let Some(path) = find_interface_path() else {
            return Err(match query_adapter().status {
                DeviceStatus::NotInstalled => DriverError::NotInstalled,
                s => DriverError::DeviceProblem(s),
            });
        };
        let wpath = crate::win::wide(&path);
        let h = unsafe {
            CreateFileW(wpath.as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_RW, ptr::null(), OPEN_EXISTING, FILE_FLAGS, ptr::null_mut())
        };
        let Some(device) = OwnedHandle::from_raw(h) else {
            let err = last_error();
            return Err(match err {
                ERROR_ACCESS_DENIED => DriverError::AccessDenied,
                ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => DriverError::NotInstalled,
                e => DriverError::Io(e),
            });
        };
        let event = new_event(true).ok_or_else(|| DriverError::Io(last_error()))?;
        self.device = Some(device);
        self.event = Some(event);
        Ok(())
    }

    fn close(&mut self) {
        self.device = None;
        self.event = None;
    }

    fn is_open(&self) -> bool {
        self.device.is_some()
    }

    fn check_health(&self) -> DeviceStatus {
        query_adapter().status
    }

    fn version(&mut self) -> Result<String, DriverError> {
        let minor = self.ioctl(IOCTL_VERSION, &[])?;
        Ok(format!("0.{minor}"))
    }

    fn add_display(&mut self) -> Result<i32, DriverError> {
        let index = self.ioctl(IOCTL_ADD, &[])? as i32;
        self.ping()?;
        Ok(index)
    }

    fn remove_display(&mut self, index: i32) -> Result<(), DriverError> {
        let idx = index as u16;
        self.ioctl(IOCTL_REMOVE, &idx.to_be_bytes())?;
        self.ping()
    }

    fn ping(&mut self) -> Result<(), DriverError> {
        self.ioctl(IOCTL_UPDATE, &[]).map(|_| ())
    }

    fn max_displays(&self) -> usize {
        VDD_MAX_DISPLAYS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_index_is_big_endian() {
        // Matches upstream: ((index & 0xFF) << 8) | ((index >> 8) & 0xFF) stored little-endian.
        for index in [0i32, 1, 7, 255, 258] {
            let up = (((index & 0xFF) << 8) | ((index >> 8) & 0xFF)) as u16;
            assert_eq!(up.to_le_bytes(), (index as u16).to_be_bytes());
        }
    }

    #[test]
    fn adapter_matching() {
        assert!(is_parsec_adapter("x", &["Root\\Parsec\\VDA".into()]));
        assert!(is_parsec_adapter(VDD_ADAPTER_NAME, &[]));
        assert!(!is_parsec_adapter("NVIDIA GeForce", &["PCI\\VEN_10DE".into()]));
    }
}
