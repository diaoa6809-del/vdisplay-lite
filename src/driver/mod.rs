//! Driver abstraction layer. `ParsecVdd` is the first backend; the trait leaves room for
//! Virtual-Display-Driver / SudoVDA backends later.

pub mod custom_modes;
pub mod parsec_vdd;

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceStatus {
    /// Device present and started.
    Ok,
    /// No matching device node present.
    NotInstalled,
    /// Device disabled in Device Manager.
    Disabled,
    /// Driver requires a reboot.
    RestartRequired,
    /// Other device manager problem code.
    Problem(u32),
    /// Present but not started (no problem code reported).
    NotStarted,
}

impl fmt::Display for DeviceStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeviceStatus::Ok => f.write_str("运行正常"),
            DeviceStatus::NotInstalled => f.write_str("未安装"),
            DeviceStatus::Disabled => f.write_str("已在设备管理器中禁用"),
            DeviceStatus::RestartRequired => f.write_str("需要重启系统生效"),
            DeviceStatus::Problem(p) => write!(f, "设备异常（错误码 {p}）"),
            DeviceStatus::NotStarted => f.write_str("已检测到但未启动"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverError {
    NotInstalled,
    DeviceProblem(DeviceStatus),
    AccessDenied,
    NotOpen,
    /// Handle became invalid (driver reset, device removed, ...).
    Disconnected(u32),
    Timeout,
    Io(u32),
    LimitReached(usize),
}

impl DriverError {
    /// Errors worth retrying with a fresh handle (exponential backoff).
    pub fn is_recoverable(&self) -> bool {
        matches!(
            self,
            DriverError::Disconnected(_) | DriverError::Timeout | DriverError::NotOpen | DriverError::Io(_)
        )
    }
}

impl fmt::Display for DriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use crate::win::error_text;
        match self {
            DriverError::NotInstalled => f.write_str("Parsec Virtual Display Adapter is not installed"),
            DriverError::DeviceProblem(s) => write!(f, "Parsec Virtual Display Adapter: {s}"),
            DriverError::AccessDenied => f.write_str("access denied when opening the driver"),
            DriverError::NotOpen => f.write_str("driver handle is not open"),
            DriverError::Disconnected(c) => write!(f, "driver disconnected ({c}: {})", error_text(*c)),
            DriverError::Timeout => f.write_str("driver request timed out"),
            DriverError::Io(c) => write!(f, "driver I/O error ({c}: {})", error_text(*c)),
            DriverError::LimitReached(n) => write!(f, "virtual display limit reached ({n})"),
        }
    }
}

/// Virtual display driver backend.
pub trait DisplayDriver: Send {
    fn name(&self) -> &'static str;
    fn open(&mut self) -> Result<(), DriverError>;
    fn close(&mut self);
    fn is_open(&self) -> bool;
    /// Device-manager level health (works without an open handle).
    fn check_health(&self) -> DeviceStatus;
    fn version(&mut self) -> Result<String, DriverError>;
    /// Plug a new virtual display, returns the driver-assigned index.
    fn add_display(&mut self) -> Result<i32, DriverError>;
    fn remove_display(&mut self, index: i32) -> Result<(), DriverError>;
    /// Watchdog keep-alive. Must be called periodically (~100 ms).
    fn ping(&mut self) -> Result<(), DriverError>;
    fn max_displays(&self) -> usize;
}
