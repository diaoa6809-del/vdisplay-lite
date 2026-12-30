//! Low-power periodic heartbeat thread driven by a waitable timer.

use std::ptr;
use std::sync::Arc;
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, HANDLE};
use windows_sys::Win32::System::Threading::{CreateWaitableTimerExW, INFINITE, SetWaitableTimer, WaitForMultipleObjects};

use crate::win::{OwnedHandle, new_event, set_event};

const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x2;
const TIMER_ALL_ACCESS: u32 = 0x1F_0003;

fn create_periodic_timer(period_ms: u32) -> Option<OwnedHandle> {
    unsafe {
        // High-resolution timers need Win10 1803+; fall back to a regular one.
        let timer = OwnedHandle::from_raw(CreateWaitableTimerExW(
            ptr::null(),
            ptr::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        ))
        .or_else(|| OwnedHandle::from_raw(CreateWaitableTimerExW(ptr::null(), ptr::null(), 0, TIMER_ALL_ACCESS)))?;
        let due: i64 = -(period_ms as i64) * 10_000; // relative, 100 ns units
        if SetWaitableTimer(timer.raw(), &due, period_ms as i32, None, ptr::null(), 0) == 0 {
            return None;
        }
        Some(timer)
    }
}

pub struct Heartbeat {
    stop: Arc<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
}

impl Heartbeat {
    /// Calls `tick` every `period_ms` on a dedicated thread until stopped.
    pub fn spawn<F>(period_ms: u32, mut tick: F) -> std::io::Result<Self>
    where
        F: FnMut() + Send + 'static,
    {
        let stop = Arc::new(new_event(true).ok_or_else(std::io::Error::last_os_error)?);
        let timer = create_periodic_timer(period_ms).ok_or_else(std::io::Error::last_os_error)?;
        let stop_t = stop.clone();
        let thread = std::thread::Builder::new()
            .name("heartbeat".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                let handles: [HANDLE; 2] = [stop_t.raw(), timer.raw()];
                loop {
                    let r = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                    if r == WAIT_OBJECT_0 + 1 {
                        tick();
                    } else {
                        break; // stop requested or wait failure
                    }
                }
            })?;
        Ok(Self { stop, thread: Some(thread) })
    }

    pub fn stop(&mut self) {
        set_event(&self.stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.stop();
    }
}
