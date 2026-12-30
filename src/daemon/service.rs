//! Optional Windows Service mode (`--service`) for Session 0 keep-alive across
//! lock screen, user logoff, and headless remote desktop sessions, plus SCM management.

use std::ffi::c_void;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use std::{mem, ptr};

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_EXISTS, ERROR_SERVICE_NOT_ACTIVE,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::Threading::{INFINITE, SetEvent, WaitForSingleObject};
use windows_sys::Win32::UI::WindowsAndMessaging::{PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND};

use crate::daemon::controller::Controller;
use crate::ipc::{self, IpcRequest, PipeServer};
use crate::log;
use crate::win::{OwnedScHandle, last_error, new_event, wide};

pub const SERVICE_NAME: &str = "vdisplay-lite";
pub const SERVICE_DISPLAY_NAME: &str = "vdisplay-lite Virtual Display Service";
const SERVICE_DESCRIPTION: &str =
    "Maintains Parsec Virtual Display Driver keep-alive heartbeat in Session 0 across lock screen and logoff.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    NotInstalled,
    Stopped,
    StartPending,
    StopPending,
    Running,
    Other(u32),
}

impl fmt::Display for ServiceState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServiceState::NotInstalled => f.write_str("not installed"),
            ServiceState::Stopped => f.write_str("stopped"),
            ServiceState::StartPending => f.write_str("starting"),
            ServiceState::StopPending => f.write_str("stopping"),
            ServiceState::Running => f.write_str("running"),
            ServiceState::Other(s) => write!(f, "state {s}"),
        }
    }
}

#[derive(Debug)]
pub enum ServiceError {
    NeedElevation,
    AlreadyInstalled,
    NotInstalled,
    Win32(&'static str, u32),
    Other(String),
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServiceError::NeedElevation => {
                f.write_str("Administrator privileges required for Windows Service management (rerun elevated or pass --elevate)")
            }
            ServiceError::AlreadyInstalled => f.write_str("service 'vdisplay-lite' is already installed"),
            ServiceError::NotInstalled => f.write_str("service 'vdisplay-lite' is not installed"),
            ServiceError::Win32(op, code) => write!(f, "{op} failed (win32 {code})"),
            ServiceError::Other(s) => f.write_str(s),
        }
    }
}

/// Query service installation/running state (works as standard user!).
pub fn query_status() -> Result<ServiceState, ServiceError> {
    let Some(scm) = OwnedScHandle::from_raw(unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) }) else {
        let e = last_error();
        return Err(if e == ERROR_ACCESS_DENIED { ServiceError::NeedElevation } else { ServiceError::Win32("OpenSCManagerW", e) });
    };
    let name = wide(SERVICE_NAME);
    let Some(svc) = OwnedScHandle::from_raw(unsafe { OpenServiceW(scm.0, name.as_ptr(), SERVICE_QUERY_STATUS) }) else {
        let e = last_error();
        return match e {
            ERROR_SERVICE_DOES_NOT_EXIST => Ok(ServiceState::NotInstalled),
            ERROR_ACCESS_DENIED => Err(ServiceError::NeedElevation),
            _ => Err(ServiceError::Win32("OpenServiceW", e)),
        };
    };
    let mut ssp: SERVICE_STATUS_PROCESS = unsafe { mem::zeroed() };
    let mut needed = 0u32;
    let ok = unsafe {
        QueryServiceStatusEx(
            svc.0,
            SC_STATUS_PROCESS_INFO,
            (&mut ssp as *mut SERVICE_STATUS_PROCESS).cast(),
            mem::size_of::<SERVICE_STATUS_PROCESS>() as u32,
            &mut needed,
        )
    };
    if ok == 0 {
        return Err(ServiceError::Win32("QueryServiceStatusEx", last_error()));
    }
    Ok(match ssp.dwCurrentState {
        SERVICE_STOPPED => ServiceState::Stopped,
        SERVICE_START_PENDING => ServiceState::StartPending,
        SERVICE_STOP_PENDING => ServiceState::StopPending,
        SERVICE_RUNNING => ServiceState::Running,
        other => ServiceState::Other(other),
    })
}

/// Install `vdisplay-lite` as an auto-start Windows Service. Requires Administrator privileges.
pub fn install(initial_virtual: usize, ping_ms: u32) -> Result<(), ServiceError> {
    let exe = std::env::current_exe().map_err(|e| ServiceError::Other(e.to_string()))?;
    let bin_path = format!("\"{}\" --service --virtual {} --ping-ms {}", exe.display(), initial_virtual, ping_ms);

    let Some(scm) = OwnedScHandle::from_raw(unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_ALL_ACCESS) }) else {
        let e = last_error();
        return Err(if e == ERROR_ACCESS_DENIED { ServiceError::NeedElevation } else { ServiceError::Win32("OpenSCManagerW", e) });
    };

    let w_name = wide(SERVICE_NAME);
    let w_disp = wide(SERVICE_DISPLAY_NAME);
    let w_bin = wide(&bin_path);
    let Some(svc) = OwnedScHandle::from_raw(unsafe {
        CreateServiceW(
            scm.0,
            w_name.as_ptr(),
            w_disp.as_ptr(),
            SERVICE_ALL_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            w_bin.as_ptr(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            ptr::null(), // LocalSystem
            ptr::null(),
        )
    }) else {
        let e = last_error();
        return Err(match e {
            ERROR_ACCESS_DENIED => ServiceError::NeedElevation,
            ERROR_SERVICE_EXISTS => ServiceError::AlreadyInstalled,
            _ => ServiceError::Win32("CreateServiceW", e),
        });
    };

    let mut w_desc = wide(SERVICE_DESCRIPTION);
    let desc = SERVICE_DESCRIPTIONW { lpDescription: w_desc.as_mut_ptr() };
    unsafe { ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_DESCRIPTION, (&desc as *const SERVICE_DESCRIPTIONW).cast()) };
    Ok(())
}

pub fn start() -> Result<(), ServiceError> {
    let Some(scm) = OwnedScHandle::from_raw(unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) }) else {
        let e = last_error();
        return Err(if e == ERROR_ACCESS_DENIED { ServiceError::NeedElevation } else { ServiceError::Win32("OpenSCManagerW", e) });
    };
    let w_name = wide(SERVICE_NAME);
    let Some(svc) = OwnedScHandle::from_raw(unsafe { OpenServiceW(scm.0, w_name.as_ptr(), SERVICE_START) }) else {
        let e = last_error();
        return Err(match e {
            ERROR_ACCESS_DENIED => ServiceError::NeedElevation,
            ERROR_SERVICE_DOES_NOT_EXIST => ServiceError::NotInstalled,
            _ => ServiceError::Win32("OpenServiceW", e),
        });
    };
    if unsafe { StartServiceW(svc.0, 0, ptr::null()) } == 0 {
        let e = last_error();
        return Err(if e == ERROR_ACCESS_DENIED { ServiceError::NeedElevation } else { ServiceError::Win32("StartServiceW", e) });
    }
    Ok(())
}

pub fn stop() -> Result<(), ServiceError> {
    let Some(scm) = OwnedScHandle::from_raw(unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) }) else {
        let e = last_error();
        return Err(if e == ERROR_ACCESS_DENIED { ServiceError::NeedElevation } else { ServiceError::Win32("OpenSCManagerW", e) });
    };
    let w_name = wide(SERVICE_NAME);
    let Some(svc) = OwnedScHandle::from_raw(unsafe { OpenServiceW(scm.0, w_name.as_ptr(), SERVICE_STOP | SERVICE_QUERY_STATUS) }) else {
        let e = last_error();
        return Err(match e {
            ERROR_ACCESS_DENIED => ServiceError::NeedElevation,
            ERROR_SERVICE_DOES_NOT_EXIST => ServiceError::NotInstalled,
            _ => ServiceError::Win32("OpenServiceW", e),
        });
    };
    let mut status: SERVICE_STATUS = unsafe { mem::zeroed() };
    if unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) } == 0 {
        let e = last_error();
        if e == ERROR_SERVICE_NOT_ACTIVE {
            return Ok(());
        }
        return Err(if e == ERROR_ACCESS_DENIED { ServiceError::NeedElevation } else { ServiceError::Win32("ControlService", e) });
    }
    Ok(())
}

pub fn uninstall() -> Result<(), ServiceError> {
    let _ = stop();
    std::thread::sleep(Duration::from_millis(300));
    let Some(scm) = OwnedScHandle::from_raw(unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) }) else {
        let e = last_error();
        return Err(if e == ERROR_ACCESS_DENIED { ServiceError::NeedElevation } else { ServiceError::Win32("OpenSCManagerW", e) });
    };
    let w_name = wide(SERVICE_NAME);
    let Some(svc) = OwnedScHandle::from_raw(unsafe { OpenServiceW(scm.0, w_name.as_ptr(), SERVICE_ALL_ACCESS) }) else {
        let e = last_error();
        return Err(match e {
            ERROR_ACCESS_DENIED => ServiceError::NeedElevation,
            ERROR_SERVICE_DOES_NOT_EXIST => ServiceError::NotInstalled,
            _ => ServiceError::Win32("OpenServiceW", e),
        });
    };
    if unsafe { DeleteService(svc.0) } == 0 {
        let e = last_error();
        return Err(if e == ERROR_ACCESS_DENIED { ServiceError::NeedElevation } else { ServiceError::Win32("DeleteService", e) });
    }
    Ok(())
}

// ---------------------------------------------------------------- SCM Runtime Entry (`--service`)

struct ServiceArgs {
    config_path: PathBuf,
    ping_ms: u32,
    initial_virtual: usize,
}

static SVC_ARGS: OnceLock<ServiceArgs> = OnceLock::new();
static SVC_STATUS_HANDLE: AtomicUsize = AtomicUsize::new(0);
static SVC_STOP_EVENT: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static SVC_RESUME_EVENT: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

/// Enter the Windows Service Control Dispatcher (called only when launched by SCM via `--service`).
pub fn run_dispatcher(config_path: PathBuf, ping_ms: u32, initial_virtual: usize) -> Result<(), String> {
    let _ = log::init_file_sink(&log::default_log_path(true), log::DEFAULT_MAX_LOG_BYTES);
    let _ = SVC_ARGS.set(ServiceArgs { config_path, ping_ms, initial_virtual });

    let mut name = wide(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW { lpServiceName: ptr::null_mut(), lpServiceProc: None },
    ];
    let ok = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
    if ok == 0 {
        let err = last_error();
        return Err(format!(
            "StartServiceCtrlDispatcherW failed (win32 {err}) — '--service' is intended to be started by Windows SCM"
        ));
    }
    Ok(())
}

fn set_scm_status(state: u32, controls: u32, exit_code: u32, wait_hint: u32) {
    let h = SVC_STATUS_HANDLE.load(Ordering::Acquire) as SERVICE_STATUS_HANDLE;
    if h.is_null() {
        return;
    }
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: controls,
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: wait_hint,
    };
    unsafe { SetServiceStatus(h, &st) };
}

unsafe extern "system" fn service_ctrl_handler(
    control: u32,
    event_type: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            log_info!("SCM requested service stop/shutdown ({control})");
            set_scm_status(SERVICE_STOP_PENDING, 0, 0, 5000);
            let ev = SVC_STOP_EVENT.load(Ordering::Acquire);
            if !ev.is_null() {
                unsafe { SetEvent(ev) };
            }
            0
        }
        SERVICE_CONTROL_POWEREVENT => {
            match event_type {
                PBT_APMSUSPEND => log_info!("service observed system suspend"),
                PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                    log_info!("service observed system resume ({event_type})");
                    let ev = SVC_RESUME_EVENT.load(Ordering::Acquire);
                    if !ev.is_null() {
                        unsafe { SetEvent(ev) };
                    }
                }
                _ => {}
            }
            0
        }
        SERVICE_CONTROL_INTERROGATE => 0,
        _ => 120, // ERROR_CALL_NOT_IMPLEMENTED
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut windows_sys::core::PWSTR) {
    let name = wide(SERVICE_NAME);
    let h = unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(service_ctrl_handler), ptr::null()) };
    if h.is_null() {
        log_error!("RegisterServiceCtrlHandlerExW failed ({})", last_error());
        return;
    }
    SVC_STATUS_HANDLE.store(h as usize, Ordering::Release);
    set_scm_status(SERVICE_START_PENDING, 0, 0, 5000);

    let Some(args) = SVC_ARGS.get() else {
        set_scm_status(SERVICE_STOPPED, 0, 1, 0);
        return;
    };
    let (Some(stop_ev), Some(resume_ev)) = (new_event(true), new_event(false)) else {
        set_scm_status(SERVICE_STOPPED, 0, 1, 0);
        return;
    };
    SVC_STOP_EVENT.store(stop_ev.raw(), Ordering::Release);
    SVC_RESUME_EVENT.store(resume_ev.raw(), Ordering::Release);

    let ctrl = match Controller::new("service", args.config_path.clone(), args.ping_ms) {
        Ok(c) => Arc::new(Mutex::new(c)),
        Err(e) => {
            log_error!("service controller init failed: {e}");
            set_scm_status(SERVICE_STOPPED, 0, 1, 0);
            return;
        }
    };

    if args.initial_virtual > 0 {
        log_info!("service startup: plugging {} initial virtual display(s)", args.initial_virtual);
        if let Err(e) = ctrl.lock().unwrap().set_virtual_count(args.initial_virtual) {
            log_warn!("initial virtual display plug failed: {e}");
        }
    }

    let ipc_ctrl = ctrl.clone();
    let stop_raw = stop_ev.raw() as usize;
    let mut pipe_server = match PipeServer::spawn(ipc::PIPE_NAME, move |req| {
        let is_shutdown = matches!(req, IpcRequest::Shutdown);
        let resp = ipc_ctrl.lock().unwrap().handle_request(req);
        if is_shutdown {
            unsafe { SetEvent(stop_raw as *mut c_void) };
        }
        resp
    }) {
        Ok(s) => s,
        Err(e) => {
            log_error!("service IPC pipe failed: {e}");
            ctrl.lock().unwrap().shutdown();
            set_scm_status(SERVICE_STOPPED, 0, 1, 0);
            return;
        }
    };

    set_scm_status(
        SERVICE_RUNNING,
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_POWEREVENT,
        0,
        0,
    );
    log_info!("vdisplay-lite Windows Service running (pipe: {})", ipc::PIPE_NAME);

    let handles = [stop_ev.raw(), resume_ev.raw()];
    loop {
        let r = unsafe { windows_sys::Win32::System::Threading::WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
        if r == WAIT_OBJECT_0 {
            break;
        }
        if r == WAIT_OBJECT_0 + 1 {
            // Wait 1.5s for Parsec VDD & display stack to settle after resume, then recover.
            if unsafe { WaitForSingleObject(stop_ev.raw(), 1500) } == WAIT_OBJECT_0 {
                break;
            }
            ctrl.lock().unwrap().on_power_resume();
        } else {
            break;
        }
    }

    set_scm_status(SERVICE_STOP_PENDING, 0, 0, 5000);
    pipe_server.stop();
    ctrl.lock().unwrap().shutdown();
    SVC_STOP_EVENT.store(ptr::null_mut(), Ordering::Release);
    SVC_RESUME_EVENT.store(ptr::null_mut(), Ordering::Release);
    set_scm_status(SERVICE_STOPPED, 0, 0, 0);
}
