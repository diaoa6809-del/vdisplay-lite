//! Native Win32 system tray icon, popup menu, power/device recovery, and message loop.
//!
//! Supports two runtime modes automatically:
//! * **Embedded mode**: owns `Controller` + Parsec VDD heartbeat + Named Pipe server directly.
//! * **Service-client mode**: when the Session 0 Windows Service is already running on
//!   `\\.\pipe\vdisplay-lite`, Tray acts as a lightweight Session 1 UI & topology client
//!   without contending for the Parsec VDD driver handle.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{mem, ptr};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW, ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::daemon::controller::Controller;
use crate::daemon::service::{self, ServiceState};
use crate::ipc::{self, DaemonStatus, IpcRequest, PipeServer};
use crate::log;
use crate::profile::{self, ProfileConfig};
use crate::topology::{self, TopologySnapshot};
use crate::ui::{autostart, hotkey::HotkeyManager, icon};
use crate::win::{OwnedIcon, OwnedMenu, last_error, shell_elevate_self, wide, write_wide_fixed};

const WINDOW_CLASS: &str = "vdisplay_lite_tray_wnd";
const TRAY_ICON_ID: u32 = 1;

const WM_TRAY_CALLBACK: u32 = WM_USER + 1;
const WM_APP_REFRESH: u32 = WM_USER + 10;
const WM_APP_SHUTDOWN: u32 = WM_USER + 11;
const WM_APP_NOTIFY: u32 = WM_USER + 12;

const TIMER_RECONCILE: usize = 1;
const TIMER_DEVCHANGE_DEBOUNCE: usize = 2;

const ID_PROFILE_BASE: usize = 1000;
const ID_ADD_VIRTUAL: usize = 2001;
const ID_REMOVE_VIRTUAL: usize = 2002;
const ID_RESTORE_DESKTOP: usize = 2003;
const ID_SAVE_LAYOUT: usize = 2004;
const ID_OPEN_CONFIG: usize = 2005;
const ID_OPEN_LOG: usize = 2006;
const ID_RELOAD_CONFIG: usize = 2007;
const ID_AUTOSTART: usize = 2008;
const ID_SERVICE_TOGGLE: usize = 2009;
const ID_SHOW_STATUS: usize = 2010;
const ID_EXIT: usize = 2099;

struct NotifyPayload {
    title: String,
    body: String,
    is_error: bool,
}

/// Backend abstraction so the exact same Tray UI works in Embedded or Service-Client mode.
enum Backend {
    Embedded(Arc<Mutex<Controller>>),
    ServiceClient(Arc<Mutex<ServiceClientState>>),
}

struct ServiceClientState {
    config_path: PathBuf,
    config: ProfileConfig,
    pre_virtual_snapshot: Option<TopologySnapshot>,
    active_profile: Option<String>,
}

impl ServiceClientState {
    fn new(config_path: PathBuf) -> Result<Self, String> {
        let config = profile::load_or_init(&config_path).map_err(|e| e.to_string())?;
        let active_profile = ipc::send(&IpcRequest::Status, 500)
            .ok()
            .and_then(|r| r.status)
            .and_then(|s| s.active_profile)
            .or_else(|| config.active_profile.clone());
        Ok(Self { config_path, config, pre_virtual_snapshot: None, active_profile })
    }

    fn status(&self) -> DaemonStatus {
        match ipc::send(&IpcRequest::Status, 1000) {
            Ok(r) if r.ok => {
                if let Some(mut st) = r.status {
                    st.config_path = self.config_path.display().to_string();
                    return st;
                }
            }
            _ => {}
        }
        DaemonStatus {
            version: env!("CARGO_PKG_VERSION").into(),
            mode: "service (disconnected)".into(),
            driver_status: "service unreachable".into(),
            driver_version: None,
            active_profile: self.active_profile.clone(),
            virtual_count: 0,
            max_displays: 8,
            pings: 0,
            ping_failures: 0,
            reconnects: 0,
            config_path: self.config_path.display().to_string(),
        }
    }

    fn apply_profile(&mut self, name: &str) -> Result<String, String> {
        let msg = profile::engine::apply_via_service(&self.config_path, name, Some(&mut self.pre_virtual_snapshot))?;
        self.active_profile = Some(name.to_string());
        if let Ok(c) = profile::load_or_init(&self.config_path) {
            self.config = c;
        }
        Ok(msg)
    }

    fn add_virtual(&mut self) -> Result<String, String> {
        let r = ipc::send(&IpcRequest::AddVirtual, 10_000).map_err(|e| e.to_string())?;
        if r.ok {
            self.active_profile = None;
            Ok(r.message)
        } else {
            Err(r.message)
        }
    }

    fn remove_virtual(&mut self) -> Result<String, String> {
        let cur = self.status().virtual_count;
        if cur <= 1 {
            if let Some(snap) = &self.pre_virtual_snapshot {
                let _ = snap.restore();
            }
        }
        let r = ipc::send(&IpcRequest::RemoveVirtual, 10_000).map_err(|e| e.to_string())?;
        if r.ok {
            if cur <= 1 {
                self.pre_virtual_snapshot = None;
            }
            Ok(r.message)
        } else {
            Err(r.message)
        }
    }

    fn restore_desktop(&mut self) -> Result<String, String> {
        self.apply_profile("desktop")
    }

    fn save_current_profile(&mut self, name: &str) -> Result<String, String> {
        let displays = topology::all_available_displays().map_err(|e| format!("QueryDisplayConfig failed ({e})"))?;
        let act = displays.iter().filter(|d| d.active).count();
        let virt = displays.iter().filter(|d| d.active && d.is_parsec).count();
        let captured = profile::capture_profile(format!("Saved layout ({act} active, {virt} virtual)"), &displays);
        captured.validate().map_err(|e| e.to_string())?;
        self.config.profiles.insert(name.to_string(), captured);
        self.config.active_profile = Some(name.to_string());
        self.active_profile = Some(name.to_string());
        profile::save_atomic(&self.config_path, &self.config).map_err(|e| e.to_string())?;
        Ok(format!("saved profile '{name}'"))
    }

    fn reload_config(&mut self) -> Result<String, String> {
        self.config = profile::load_or_init(&self.config_path).map_err(|e| e.to_string())?;
        Ok(format!("reloaded {} profile(s)", self.config.profiles.len()))
    }
}

impl Backend {
    fn clone_handle(&self) -> Self {
        match self {
            Backend::Embedded(c) => Backend::Embedded(c.clone()),
            Backend::ServiceClient(s) => Backend::ServiceClient(s.clone()),
        }
    }

    fn status(&self) -> DaemonStatus {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().status(),
            Backend::ServiceClient(s) => s.lock().unwrap().status(),
        }
    }

    fn config_snapshot(&self) -> (ProfileConfig, PathBuf) {
        match self {
            Backend::Embedded(c) => {
                let g = c.lock().unwrap();
                (g.config().clone(), g.config_path().clone())
            }
            Backend::ServiceClient(s) => {
                let g = s.lock().unwrap();
                (g.config.clone(), g.config_path.clone())
            }
        }
    }

    fn apply_profile(&self, name: &str) -> Result<String, String> {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().apply_profile(name),
            Backend::ServiceClient(s) => s.lock().unwrap().apply_profile(name),
        }
    }

    fn add_virtual(&self) -> Result<String, String> {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().add_virtual(),
            Backend::ServiceClient(s) => s.lock().unwrap().add_virtual(),
        }
    }

    fn remove_virtual(&self) -> Result<String, String> {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().remove_virtual(),
            Backend::ServiceClient(s) => s.lock().unwrap().remove_virtual(),
        }
    }

    fn restore_desktop(&self) -> Result<String, String> {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().restore_desktop(),
            Backend::ServiceClient(s) => s.lock().unwrap().restore_desktop(),
        }
    }

    fn save_current_profile(&self, name: &str) -> Result<String, String> {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().save_current_profile(name, None),
            Backend::ServiceClient(s) => s.lock().unwrap().save_current_profile(name),
        }
    }

    fn reload_config(&self) -> Result<String, String> {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().reload_config(),
            Backend::ServiceClient(s) => s.lock().unwrap().reload_config(),
        }
    }

    fn on_power_resume(&self) {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().on_power_resume(),
            Backend::ServiceClient(s) => {
                // Service handles driver handle recovery in Session 0; Tray reconciles Session 1 topology.
                let active = s.lock().unwrap().active_profile.clone();
                if let Some(name) = active {
                    if name != "desktop" {
                        let _ = s.lock().unwrap().apply_profile(&name);
                    }
                }
            }
        }
    }

    fn reconcile_if_needed(&self, reason: &str) {
        if let Backend::Embedded(c) = self {
            c.lock().unwrap().reconcile_active_profile(reason);
        }
    }

    fn poll_heartbeat_reconnected(&self) -> bool {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().take_needs_reapply(),
            Backend::ServiceClient(_) => false,
        }
    }

    fn shutdown(&self) {
        if let Backend::Embedded(c) = self {
            c.lock().unwrap().shutdown();
        }
        // In ServiceClient mode, intentionally leave the Session 0 Service & virtual displays running!
    }
}

struct TrayState {
    hwnd: HWND,
    backend: Backend,
    log_path: PathBuf,
    busy: Arc<AtomicBool>,
    hotkeys: HotkeyManager,
    icon_idle: Option<OwnedIcon>,
    icon_active: Option<OwnedIcon>,
    taskbar_created_msg: u32,
    pending_notify: Arc<Mutex<Option<NotifyPayload>>>,
    menu_profiles: Vec<String>,
}

fn detach_own_console() {
    let mut pids = [0u32; 4];
    let count = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) };
    if count == 1 {
        unsafe { FreeConsole() };
    }
}

/// Run the native tray app.
/// When `service_client` is `true`, connects to the running Session 0 Windows Service over IPC;
/// otherwise embeds `Controller` and hosts `\\.\pipe\vdisplay-lite`.
pub fn run(config_path: PathBuf, ping_ms: u32, keep_console: bool, service_client: bool) -> Result<(), String> {
    if !keep_console {
        detach_own_console();
    }

    let log_path = log::default_log_path(false);
    let _ = log::init_file_sink(&log_path, log::DEFAULT_MAX_LOG_BYTES);

    let (backend, embedded_ctrl) = if service_client {
        log_info!("detected running Windows Service; launching tray in service-client UI mode");
        (Backend::ServiceClient(Arc::new(Mutex::new(ServiceClientState::new(config_path)?))), None)
    } else {
        let ctrl = Arc::new(Mutex::new(Controller::new("tray", config_path, ping_ms)?));
        (Backend::Embedded(ctrl.clone()), Some(ctrl))
    };

    let busy = Arc::new(AtomicBool::new(false));
    let pending_notify: Arc<Mutex<Option<NotifyPayload>>> = Arc::new(Mutex::new(None));

    let hinst = unsafe { GetModuleHandleW(ptr::null()) };
    let class_w = wide(WINDOW_CLASS);
    let wc = WNDCLASSEXW {
        cbSize: mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: ptr::null_mut(),
        hCursor: ptr::null_mut(),
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class_w.as_ptr(),
        hIconSm: ptr::null_mut(),
    };
    unsafe { RegisterClassExW(&wc) };

    let title_w = wide("vdisplay-lite");
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_w.as_ptr(),
            title_w.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        return Err(format!("CreateWindowExW failed ({})", last_error()));
    }

    let taskbar_created_msg = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
    let mut state = Box::new(TrayState {
        hwnd,
        backend: backend.clone_handle(),
        log_path,
        busy: busy.clone(),
        hotkeys: HotkeyManager::new(hwnd),
        icon_idle: icon::create_monitor_icon(false),
        icon_active: icon::create_monitor_icon(true),
        taskbar_created_msg,
        pending_notify: pending_notify.clone(),
        menu_profiles: Vec::new(),
    });

    {
        let (cfg, _) = backend.config_snapshot();
        state.hotkeys.sync(&cfg);
    }
    add_tray_icon(&state);

    let state_ptr = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        // Lightweight 1s poll of a single AtomicBool to catch heartbeat-triggered driver reconnects.
        SetTimer(hwnd, TIMER_RECONCILE, 1000, None);
    }

    // Host Named Pipe server only in Embedded mode (Service already owns it in ServiceClient mode).
    let mut pipe_server = if let Some(ipc_ctrl) = embedded_ctrl {
        let hwnd_raw = hwnd as usize;
        let srv = PipeServer::spawn(ipc::PIPE_NAME, move |req| {
            let is_shutdown = matches!(req, IpcRequest::Shutdown);
            let needs_refresh = !matches!(req, IpcRequest::Ping | IpcRequest::Status);
            let resp = ipc_ctrl.lock().unwrap().handle_request(req);
            if is_shutdown {
                unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_SHUTDOWN, 0, 0) };
            } else if needs_refresh {
                unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0) };
            }
            resp
        })
        .map_err(|e| format!("failed to start IPC pipe server: {e}"))?;
        log_info!("tray ready (embedded mode, IPC pipe: {})", ipc::PIPE_NAME);
        Some(srv)
    } else {
        log_info!("tray ready (service-client mode)");
        None
    };

    unsafe {
        let mut msg: MSG = mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    if let Some(mut srv) = pipe_server.take() {
        srv.stop();
    }
    unsafe { KillTimer(hwnd, TIMER_RECONCILE) };
    let state = unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        Box::from_raw(state_ptr)
    };
    remove_tray_icon(state.hwnd);
    drop(state);
    unsafe { UnregisterClassW(class_w.as_ptr(), hinst) };

    backend.shutdown();
    Ok(())
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut TrayState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &mut *ptr };

    if state.taskbar_created_msg != 0 && msg == state.taskbar_created_msg {
        log_info!("Explorer taskbar recreated; re-adding tray icon");
        add_tray_icon(state);
        return 0;
    }

    match msg {
        WM_TRAY_CALLBACK => {
            let ev = (lparam & 0xFFFF) as u32;
            match ev {
                WM_RBUTTONUP | WM_CONTEXTMENU => show_context_menu(state),
                WM_LBUTTONDBLCLK => show_status_dialog(state),
                _ => {}
            }
            0
        }
        WM_HOTKEY => {
            let id = wparam as i32;
            if let Some(profile_name) = state.hotkeys.profile_for_id(id).map(str::to_string) {
                log_info!("hotkey triggered -> profile '{profile_name}'");
                spawn_action(state, format!("Profile: {profile_name}"), move |b| b.apply_profile(&profile_name));
            }
            0
        }
        WM_POWERBROADCAST => {
            let ev = wparam as u32;
            match ev {
                PBT_APMSUSPEND => log_info!("system suspending (WM_POWERBROADCAST)"),
                PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                    log_info!("system resumed (event {ev}); scheduling virtual display recovery in 1.5s");
                    spawn_background(state, |b| {
                        std::thread::sleep(Duration::from_millis(1500));
                        b.on_power_resume();
                    });
                }
                _ => {}
            }
            1
        }
        WM_DEVICECHANGE => {
            if wparam as u32 == DBT_DEVNODES_CHANGED {
                // Debounce bursts of PnP notifications (2s) before verifying virtual display health.
                unsafe { SetTimer(hwnd, TIMER_DEVCHANGE_DEBOUNCE, 2000, None) };
            }
            1
        }
        WM_TIMER => {
            match wparam {
                TIMER_RECONCILE => {
                    if state.backend.poll_heartbeat_reconnected() {
                        spawn_background(state, |b| {
                            std::thread::sleep(Duration::from_millis(1500));
                            b.reconcile_if_needed("driver reconnect");
                        });
                    }
                }
                TIMER_DEVCHANGE_DEBOUNCE => {
                    unsafe { KillTimer(hwnd, TIMER_DEVCHANGE_DEBOUNCE) };
                    spawn_background(state, |b| b.reconcile_if_needed("device change"));
                }
                _ => {}
            }
            0
        }
        WM_APP_REFRESH => {
            update_tray_icon(state);
            let (cfg, _) = state.backend.config_snapshot();
            state.hotkeys.sync(&cfg);
            0
        }
        WM_APP_NOTIFY => {
            let payload = state.pending_notify.lock().unwrap().take();
            if let Some(p) = payload {
                show_balloon(state, &p.title, &p.body, p.is_error);
            }
            0
        }
        WM_APP_SHUTDOWN | WM_CLOSE => {
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION => {
            if wparam != 0 {
                log_info!("Windows session ending; shutting down tray");
                state.backend.shutdown();
            }
            0
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn spawn_action<F>(state: &TrayState, title: String, op: F)
where
    F: FnOnce(&Backend) -> Result<String, String> + Send + 'static,
{
    if state.busy.swap(true, Ordering::AcqRel) {
        show_balloon(state, "vdisplay-lite", "Another display operation is already in progress", false);
        return;
    }
    let backend = state.backend.clone_handle();
    let busy = state.busy.clone();
    let notify = state.pending_notify.clone();
    let hwnd_raw = state.hwnd as usize;

    std::thread::spawn(move || {
        let res = op(&backend);
        busy.store(false, Ordering::Release);
        unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0) };
        match res {
            Ok(msg) => log_info!("{title}: {msg}"),
            Err(err) => {
                log_error!("{title} failed: {err}");
                *notify.lock().unwrap() = Some(NotifyPayload { title, body: err, is_error: true });
                unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_NOTIFY, 0, 0) };
            }
        }
    });
}

fn spawn_background<F>(state: &TrayState, op: F)
where
    F: FnOnce(&Backend) + Send + 'static,
{
    if state.busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let backend = state.backend.clone_handle();
    let busy = state.busy.clone();
    let hwnd_raw = state.hwnd as usize;
    std::thread::spawn(move || {
        op(&backend);
        busy.store(false, Ordering::Release);
        unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0) };
    });
}

fn show_context_menu(state: &mut TrayState) {
    let menu_raw = unsafe { CreatePopupMenu() };
    if menu_raw.is_null() {
        return;
    }
    let menu = OwnedMenu(menu_raw);

    let st = state.backend.status();
    let (cfg, cfg_path) = state.backend.config_snapshot();
    let drv = st.driver_version.as_deref().unwrap_or(&st.driver_status);
    let header = format!("vdisplay-lite {}  [{}]  (VDD {})", st.version, st.mode, drv);
    let profiles: Vec<(String, Option<String>)> =
        cfg.profiles.iter().map(|(k, p)| (k.clone(), p.hotkey.clone())).collect();
    state.menu_profiles = profiles.iter().map(|(n, _)| n.clone()).collect();

    append_item(menu.0, MF_STRING | MF_GRAYED, 0, &header);
    append_sep(menu.0);

    for (idx, (name, hk)) in profiles.iter().enumerate() {
        let mut flags = MF_STRING;
        if st.active_profile.as_deref() == Some(name.as_str()) {
            flags |= MF_CHECKED;
        }
        let label = match hk.as_deref().filter(|s| !s.is_empty()) {
            Some(k) => format!("{name}\t{k}"),
            None => name.clone(),
        };
        append_item(menu.0, flags, ID_PROFILE_BASE + idx, &label);
    }

    append_sep(menu.0);
    let add_flags = if st.virtual_count >= st.max_displays { MF_STRING | MF_GRAYED } else { MF_STRING };
    let rem_flags = if st.virtual_count == 0 { MF_STRING | MF_GRAYED } else { MF_STRING };
    append_item(
        menu.0,
        add_flags,
        ID_ADD_VIRTUAL,
        &format!("Add Virtual Display (+1)  [{}/{}]", st.virtual_count, st.max_displays),
    );
    append_item(menu.0, rem_flags, ID_REMOVE_VIRTUAL, "Remove Virtual Display (-1)");
    append_item(menu.0, MF_STRING, ID_RESTORE_DESKTOP, "Restore Physical Desktop");
    append_item(menu.0, MF_STRING, ID_SAVE_LAYOUT, "Save Current Layout as 'saved'");

    append_sep(menu.0);
    append_item(menu.0, MF_STRING, ID_OPEN_CONFIG, "Open profiles.json");
    append_item(menu.0, MF_STRING, ID_OPEN_LOG, "Open Log File");
    append_item(menu.0, MF_STRING, ID_RELOAD_CONFIG, "Reload Config && Hotkeys");
    let auto_flags = if autostart::is_enabled() { MF_STRING | MF_CHECKED } else { MF_STRING };
    append_item(menu.0, auto_flags, ID_AUTOSTART, "Start with Windows");

    let svc_state = service::query_status().unwrap_or(ServiceState::NotInstalled);
    let svc_label = match svc_state {
        ServiceState::NotInstalled => "Install Background Service (UAC)...",
        ServiceState::Running => "Uninstall Background Service (running)...",
        _ => "Uninstall Background Service...",
    };
    let svc_flags = if svc_state == ServiceState::Running { MF_STRING | MF_CHECKED } else { MF_STRING };
    append_item(menu.0, svc_flags, ID_SERVICE_TOGGLE, svc_label);
    append_item(menu.0, MF_STRING, ID_SHOW_STATUS, "Status...");

    append_sep(menu.0);
    append_item(menu.0, MF_STRING, ID_EXIT, "Exit");

    let mut pt = POINT { x: 0, y: 0 };
    unsafe {
        GetCursorPos(&mut pt);
        SetForegroundWindow(state.hwnd);
    }
    let cmd = unsafe {
        TrackPopupMenu(
            menu.0,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_NONOTIFY | TPM_RETURNCMD,
            pt.x,
            pt.y,
            0,
            state.hwnd,
            ptr::null(),
        )
    } as usize;
    unsafe { PostMessageW(state.hwnd, WM_NULL, 0, 0) };

    if cmd == 0 {
        return;
    }
    if cmd >= ID_PROFILE_BASE && cmd < ID_PROFILE_BASE + state.menu_profiles.len() {
        let name = state.menu_profiles[cmd - ID_PROFILE_BASE].clone();
        spawn_action(state, format!("Profile '{name}'"), move |b| b.apply_profile(&name));
        return;
    }
    match cmd {
        ID_ADD_VIRTUAL => spawn_action(state, "Add Virtual Display".into(), |b| b.add_virtual()),
        ID_REMOVE_VIRTUAL => spawn_action(state, "Remove Virtual Display".into(), |b| b.remove_virtual()),
        ID_RESTORE_DESKTOP => spawn_action(state, "Restore Desktop".into(), |b| b.restore_desktop()),
        ID_SAVE_LAYOUT => spawn_action(state, "Save Layout".into(), |b| b.save_current_profile("saved")),
        ID_OPEN_CONFIG => open_shell_path(&cfg_path),
        ID_OPEN_LOG => open_shell_path(&state.log_path),
        ID_RELOAD_CONFIG => spawn_action(state, "Reload Config".into(), |b| b.reload_config()),
        ID_AUTOSTART => {
            let next = !autostart::is_enabled();
            if let Err(e) = autostart::set_enabled(next) {
                show_balloon(state, "Start with Windows", &e, true);
            }
        }
        ID_SERVICE_TOGGLE => {
            let args = if svc_state == ServiceState::NotInstalled {
                "service install --start"
            } else {
                "service uninstall"
            };
            if let Err(e) = shell_elevate_self(args) {
                show_balloon(state, "Windows Service", &e, true);
            }
        }
        ID_SHOW_STATUS => show_status_dialog(state),
        ID_EXIT => {
            unsafe { DestroyWindow(state.hwnd) };
        }
        _ => {}
    }
}

fn open_shell_path(path: &PathBuf) {
    let op = wide("open");
    let file = wide(&path.to_string_lossy());
    unsafe { ShellExecuteW(ptr::null_mut(), op.as_ptr(), file.as_ptr(), ptr::null(), ptr::null(), SW_SHOWNORMAL) };
}

fn show_status_dialog(state: &TrayState) {
    let st = state.backend.status();
    let svc = service::query_status().map(|s| s.to_string()).unwrap_or_else(|_| "unknown".into());
    let mut text = format!(
        "vdisplay-lite {} ({})\nDriver: {} (version {})\nWindows Service: {}\nActive profile: {}\nVirtual displays: {} / {}\nHeartbeat: {} pings, {} failures, {} reconnects\nConfig: {}\nLog: {}",
        st.version,
        st.mode,
        st.driver_status,
        st.driver_version.as_deref().unwrap_or("n/a"),
        svc,
        st.active_profile.as_deref().unwrap_or("(custom)"),
        st.virtual_count,
        st.max_displays,
        st.pings,
        st.ping_failures,
        st.reconnects,
        st.config_path,
        state.log_path.display()
    );
    if let Ok(displays) = topology::active_displays() {
        text.push_str("\n\nActive displays:");
        for d in displays {
            let kind = if d.is_parsec { "virtual" } else { "physical" };
            let dpi = d.dpi_scale.map(|v| format!(" {v}%")).unwrap_or_default();
            text.push_str(&format!(
                "\n- {} [{}] {}x{} @{:.0}Hz ({},{}){} rot={}",
                if d.friendly_name.is_empty() { &d.gdi_name } else { &d.friendly_name },
                kind,
                d.width,
                d.height,
                d.refresh_hz,
                d.x,
                d.y,
                dpi,
                d.rotation
            ));
        }
    }
    let body = wide(&text);
    let title = wide("vdisplay-lite Status");
    unsafe { MessageBoxW(state.hwnd, body.as_ptr(), title.as_ptr(), MB_OK | MB_ICONINFORMATION) };
}

fn append_item(menu: HMENU, flags: MENU_ITEM_FLAGS, id: usize, label: &str) {
    let w = wide(label);
    unsafe { AppendMenuW(menu, flags, id, w.as_ptr()) };
}

fn append_sep(menu: HMENU) {
    unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null()) };
}

fn build_nid(state: &TrayState) -> NOTIFYICONDATAW {
    let st = state.backend.status();
    let prof = st.active_profile.as_deref().unwrap_or("custom");
    let mut nid: NOTIFYICONDATAW = unsafe { mem::zeroed() };
    nid.cbSize = mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = state.hwnd;
    nid.uID = TRAY_ICON_ID;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY_CALLBACK;
    nid.hIcon = if st.virtual_count > 0 {
        state.icon_active.as_ref().map(|i| i.0).unwrap_or(ptr::null_mut())
    } else {
        state.icon_idle.as_ref().map(|i| i.0).unwrap_or(ptr::null_mut())
    };
    let tip = format!("vdisplay-lite — {prof} ({} virtual)", st.virtual_count);
    write_wide_fixed(&mut nid.szTip, &tip);
    nid
}

fn add_tray_icon(state: &TrayState) {
    let nid = build_nid(state);
    unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
}

fn update_tray_icon(state: &TrayState) {
    let nid = build_nid(state);
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
}

fn remove_tray_icon(hwnd: HWND) {
    let mut nid: NOTIFYICONDATAW = unsafe { mem::zeroed() };
    nid.cbSize = mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ICON_ID;
    unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
}

fn show_balloon(state: &TrayState, title: &str, body: &str, is_error: bool) {
    let mut nid = build_nid(state);
    nid.uFlags |= NIF_INFO;
    write_wide_fixed(&mut nid.szInfoTitle, title);
    write_wide_fixed(&mut nid.szInfo, body);
    nid.dwInfoFlags = if is_error { NIIF_ERROR } else { NIIF_INFO };
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
}
