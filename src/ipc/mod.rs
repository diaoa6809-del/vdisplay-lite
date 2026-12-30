//! Local Named Pipe IPC (`\\.\pipe\vdisplay-lite`) between CLI/Tray clients and the
//! resident daemon core (embedded in Tray or running as Windows Service).
//!
//! Framing: one UTF-8 JSON line (`\n`-terminated) per request and one JSON line per response.

use std::sync::Arc;
use std::thread::JoinHandle;
use std::{mem, ptr};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::{
    InitializeSecurityDescriptor, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR,
    SetSecurityDescriptorDacl,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::{INFINITE, ResetEvent, WaitForMultipleObjects};

use crate::win::{OwnedHandle, error_text, last_error, new_event, set_event, wide};

pub const PIPE_NAME: &str = r"\\.\pipe\vdisplay-lite";
const PIPE_BUF_SIZE: u32 = 16 * 1024;
const IO_TIMEOUT_MS: u32 = 15_000;
const SECURITY_DESCRIPTOR_REVISION: u32 = 1;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    Ping,
    Status,
    ShowWindow,
    ApplyProfile { name: String },
    SaveProfile { name: String, description: Option<String> },
    DeleteProfile { name: String },
    /// Set exact virtual display count (used by Session 1 Tray/CLI talking to Session 0 Service).
    SetVirtualCount { count: usize },
    /// Record active profile label in Session 0 Service after Session 1 applied topology.
    SetActiveProfile { name: Option<String> },
    AddVirtual,
    RemoveVirtual,
    RestoreDesktop,
    ReloadConfig,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub version: String,
    pub mode: String,
    pub driver_status: String,
    pub driver_version: Option<String>,
    pub active_profile: Option<String>,
    pub virtual_count: usize,
    pub max_displays: usize,
    pub pings: u64,
    pub ping_failures: u64,
    pub reconnects: u64,
    pub config_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<DaemonStatus>,
}

impl IpcResponse {
    pub fn ok(msg: impl Into<String>) -> Self {
        Self { ok: true, message: msg.into(), status: None }
    }
    pub fn err(msg: impl Into<String>) -> Self {
        Self { ok: false, message: msg.into(), status: None }
    }
    pub fn with_status(msg: impl Into<String>, status: DaemonStatus) -> Self {
        Self { ok: true, message: msg.into(), status: Some(status) }
    }
}

/// Client error distinguishing "no daemon listening" from real transport/protocol failures.
#[derive(Debug)]
pub enum ClientError {
    NotRunning,
    Io(String),
    Protocol(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::NotRunning => f.write_str("daemon is not running"),
            ClientError::Io(s) => write!(f, "IPC I/O error: {s}"),
            ClientError::Protocol(s) => write!(f, "IPC protocol error: {s}"),
        }
    }
}

/// Send one request to the default pipe (`\\.\pipe\vdisplay-lite`).
pub fn send(req: &IpcRequest, connect_timeout_ms: u32) -> Result<IpcResponse, ClientError> {
    send_to(PIPE_NAME, req, connect_timeout_ms)
}

/// Send one request to a named pipe path (parameterized for unit tests).
pub fn send_to(pipe_name: &str, req: &IpcRequest, connect_timeout_ms: u32) -> Result<IpcResponse, ClientError> {
    let wname = wide(pipe_name);
    let handle = loop {
        let h = unsafe {
            CreateFileW(
                wname.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null(),
                OPEN_EXISTING,
                0,
                ptr::null_mut(),
            )
        };
        if let Some(owned) = OwnedHandle::from_raw(h) {
            break owned;
        }
        let err = last_error();
        if err == ERROR_FILE_NOT_FOUND {
            return Err(ClientError::NotRunning);
        }
        if err == ERROR_PIPE_BUSY {
            if unsafe { WaitNamedPipeW(wname.as_ptr(), connect_timeout_ms) } == 0 {
                return Err(ClientError::Io(format!("pipe busy / timed out ({})", last_error())));
            }
            continue;
        }
        return Err(ClientError::Io(format!("CreateFileW failed ({err}: {})", error_text(err))));
    };

    let mut payload = serde_json::to_vec(req).map_err(|e| ClientError::Protocol(e.to_string()))?;
    payload.push(b'\n');

    let mut written = 0usize;
    while written < payload.len() {
        let mut n = 0u32;
        let ok = unsafe {
            WriteFile(
                handle.raw(),
                payload[written..].as_ptr(),
                (payload.len() - written) as u32,
                &mut n,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            let err = last_error();
            return Err(ClientError::Io(format!("WriteFile failed ({err}: {})", error_text(err))));
        }
        written += n as usize;
    }

    let mut resp_buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    loop {
        let mut n = 0u32;
        let ok = unsafe { ReadFile(handle.raw(), chunk.as_mut_ptr(), chunk.len() as u32, &mut n, ptr::null_mut()) };
        if ok == 0 {
            let err = last_error();
            if err == ERROR_BROKEN_PIPE || err == ERROR_PIPE_NOT_CONNECTED {
                break;
            }
            return Err(ClientError::Io(format!("ReadFile failed ({err}: {})", error_text(err))));
        }
        if n == 0 {
            break;
        }
        resp_buf.extend_from_slice(&chunk[..n as usize]);
        if resp_buf.contains(&b'\n') || resp_buf.len() > 256 * 1024 {
            break;
        }
    }

    let line = std::str::from_utf8(&resp_buf)
        .map_err(|e| ClientError::Protocol(e.to_string()))?
        .lines()
        .next()
        .ok_or_else(|| ClientError::Protocol("empty response from daemon".into()))?;
    serde_json::from_str(line).map_err(|e| ClientError::Protocol(e.to_string()))
}

/// Overlapped Named Pipe server. Stops promptly when dropped or `stop()` is called.
pub struct PipeServer {
    stop: Arc<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
}

impl PipeServer {
    pub fn spawn<F>(pipe_name: &str, handler: F) -> std::io::Result<Self>
    where
        F: Fn(IpcRequest) -> IpcResponse + Send + 'static,
    {
        let stop = Arc::new(new_event(true).ok_or_else(std::io::Error::last_os_error)?);
        let io_event = new_event(true).ok_or_else(std::io::Error::last_os_error)?;
        let name = pipe_name.to_string();
        let stop_t = stop.clone();

        let thread = std::thread::Builder::new()
            .name("ipc-pipe".into())
            .stack_size(128 * 1024)
            .spawn(move || server_loop(&name, &stop_t, &io_event, handler))?;

        Ok(Self { stop, thread: Some(thread) })
    }

    pub fn stop(&mut self) {
        set_event(&self.stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for PipeServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn create_pipe_instance(wname: &[u16]) -> Option<OwnedHandle> {
    unsafe {
        // Local-only null DACL + PIPE_REJECT_REMOTE_CLIENTS so Session 1 CLI/Tray can talk to
        // a Session 0 service while strictly rejecting remote SMB clients.
        let mut sd: SECURITY_DESCRIPTOR = mem::zeroed();
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: ptr::null_mut(),
            bInheritHandle: 0,
        };
        let sa_ptr = if InitializeSecurityDescriptor(&mut sd as *mut _ as PSECURITY_DESCRIPTOR, SECURITY_DESCRIPTOR_REVISION) != 0
            && SetSecurityDescriptorDacl(&mut sd as *mut _ as PSECURITY_DESCRIPTOR, 1, ptr::null(), 0) != 0
        {
            sa.lpSecurityDescriptor = &mut sd as *mut _ as PSECURITY_DESCRIPTOR;
            &sa as *const SECURITY_ATTRIBUTES
        } else {
            ptr::null()
        };

        let h = CreateNamedPipeW(
            wname.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            PIPE_BUF_SIZE,
            PIPE_BUF_SIZE,
            0,
            sa_ptr,
        );
        OwnedHandle::from_raw(h)
    }
}

fn server_loop<F>(pipe_name: &str, stop: &OwnedHandle, io_event: &OwnedHandle, handler: F)
where
    F: Fn(IpcRequest) -> IpcResponse,
{
    let wname = wide(pipe_name);
    let Some(pipe) = create_pipe_instance(&wname) else {
        log_error!("CreateNamedPipeW('{pipe_name}') failed ({})", last_error());
        return;
    };
    log_debug!("IPC pipe listening on {pipe_name}");

    loop {
        unsafe { ResetEvent(io_event.raw()) };
        let mut ov: OVERLAPPED = unsafe { mem::zeroed() };
        ov.hEvent = io_event.raw();

        let connected = unsafe { ConnectNamedPipe(pipe.raw(), &mut ov) };
        if connected == 0 {
            let err = last_error();
            match err {
                ERROR_PIPE_CONNECTED => {}
                ERROR_IO_PENDING => {
                    let handles: [HANDLE; 2] = [stop.raw(), io_event.raw()];
                    let r = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                    if r == WAIT_OBJECT_0 {
                        unsafe {
                            CancelIoEx(pipe.raw(), &ov);
                            let mut n = 0u32;
                            GetOverlappedResult(pipe.raw(), &ov, &mut n, 1);
                        }
                        break;
                    }
                    if r != WAIT_OBJECT_0 + 1 {
                        break;
                    }
                    let mut n = 0u32;
                    if unsafe { GetOverlappedResult(pipe.raw(), &ov, &mut n, 0) } == 0 {
                        unsafe { DisconnectNamedPipe(pipe.raw()) };
                        continue;
                    }
                }
                _ => {
                    log_warn!("ConnectNamedPipe failed ({err}); retrying");
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    continue;
                }
            }
        }

        handle_client(pipe.raw(), io_event.raw(), &handler);
        unsafe {
            FlushFileBuffers(pipe.raw());
            DisconnectNamedPipe(pipe.raw());
        }
    }
    log_debug!("IPC pipe server stopped");
}

fn handle_client<F>(pipe: HANDLE, io_event: HANDLE, handler: &F)
where
    F: Fn(IpcRequest) -> IpcResponse,
{
    let resp = match read_line_overlapped(pipe, io_event, IO_TIMEOUT_MS) {
        Ok(line) => match serde_json::from_str::<IpcRequest>(&line) {
            Ok(req) => handler(req),
            Err(e) => IpcResponse::err(format!("bad request JSON: {e}")),
        },
        Err(e) => {
            log_debug!("IPC client read failed: {e}");
            return;
        }
    };
    if let Ok(mut bytes) = serde_json::to_vec(&resp) {
        bytes.push(b'\n');
        let _ = write_all_overlapped(pipe, io_event, &bytes, IO_TIMEOUT_MS);
    }
}

fn read_line_overlapped(pipe: HANDLE, event: HANDLE, timeout_ms: u32) -> Result<String, u32> {
    let mut out = Vec::with_capacity(512);
    let mut buf = [0u8; 1024];
    loop {
        unsafe { ResetEvent(event) };
        let mut ov: OVERLAPPED = unsafe { mem::zeroed() };
        ov.hEvent = event;
        let mut n = 0u32;
        let ok = unsafe { ReadFile(pipe, buf.as_mut_ptr(), buf.len() as u32, ptr::null_mut(), &mut ov) };
        if ok == 0 {
            let err = last_error();
            if err != ERROR_IO_PENDING {
                if err == ERROR_BROKEN_PIPE && !out.is_empty() {
                    break;
                }
                return Err(err);
            }
        }
        if unsafe { GetOverlappedResultEx(pipe, &ov, &mut n, timeout_ms, 0) } == 0 {
            let err = last_error();
            if err == WAIT_TIMEOUT {
                unsafe {
                    CancelIoEx(pipe, &ov);
                    GetOverlappedResult(pipe, &ov, &mut n, 1);
                }
            }
            if err == ERROR_BROKEN_PIPE && !out.is_empty() {
                break;
            }
            return Err(err);
        }
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
        if out.contains(&b'\n') || out.len() > 256 * 1024 {
            break;
        }
    }
    let s = String::from_utf8_lossy(&out);
    Ok(s.lines().next().unwrap_or("").to_string())
}

fn write_all_overlapped(pipe: HANDLE, event: HANDLE, data: &[u8], timeout_ms: u32) -> Result<(), u32> {
    let mut pos = 0;
    while pos < data.len() {
        unsafe { ResetEvent(event) };
        let mut ov: OVERLAPPED = unsafe { mem::zeroed() };
        ov.hEvent = event;
        let mut n = 0u32;
        let ok = unsafe {
            WriteFile(pipe, data[pos..].as_ptr(), (data.len() - pos) as u32, ptr::null_mut(), &mut ov)
        };
        if ok == 0 {
            let err = last_error();
            if err != ERROR_IO_PENDING {
                return Err(err);
            }
        }
        if unsafe { GetOverlappedResultEx(pipe, &ov, &mut n, timeout_ms, 0) } == 0 {
            let err = last_error();
            if err == WAIT_TIMEOUT {
                unsafe {
                    CancelIoEx(pipe, &ov);
                    GetOverlappedResult(pipe, &ov, &mut n, 1);
                }
            }
            return Err(err);
        }
        pos += n as usize;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_pipe_roundtrip_and_clean_stop() {
        let name = format!(r"\\.\pipe\vdisplay-lite-test-{}", std::process::id());
        let mut srv = PipeServer::spawn(&name, |req| match req {
            IpcRequest::Ping => IpcResponse::ok("pong"),
            IpcRequest::ApplyProfile { name } => IpcResponse::ok(format!("applied:{name}")),
            _ => IpcResponse::err("unsupported"),
        })
        .unwrap();

        // Give server thread a brief moment to create the pipe instance.
        std::thread::sleep(std::time::Duration::from_millis(50));

        let r1 = send_to(&name, &IpcRequest::Ping, 1000).unwrap();
        assert!(r1.ok);
        assert_eq!(r1.message, "pong");

        let r2 = send_to(&name, &IpcRequest::ApplyProfile { name: "stream-only".into() }, 1000).unwrap();
        assert!(r2.ok);
        assert_eq!(r2.message, "applied:stream-only");

        srv.stop();
        assert!(matches!(send_to(&name, &IpcRequest::Ping, 200), Err(ClientError::NotRunning)));
    }
}
