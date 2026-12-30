//! Native Win32 system tray icon, popup menu, and message loop.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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
use crate::ipc::{self, IpcRequest, PipeServer};
use crate::topology;
use crate::ui::{autostart, hotkey::HotkeyManager, icon};
use crate::win::{OwnedIcon, OwnedMenu, last_error, wide, write_wide_fixed};

const WINDOW_CLASS: &str = "vdisplay_lite_tray_wnd";
const TRAY_ICON_ID: u32 = 1;

const WM_TRAY_CALLBACK: u32 = WM_USER + 1;
const WM_APP_REFRESH: u32 = WM_USER + 10;
const WM_APP_SHUTDOWN: u32 = WM_USER + 11;
const WM_APP_NOTIFY: u32 = WM_USER + 12;

const ID_PROFILE_BASE: usize = 1000;
const ID_ADD_VIRTUAL: usize = 2001;
const ID_REMOVE_VIRTUAL: usize = 2002;
const ID_RESTORE_DESKTOP: usize = 2003;
const ID_SAVE_LAYOUT: usize = 2004;
const ID_OPEN_CONFIG: usize = 2005;
const ID_RELOAD_CONFIG: usize = 2006;
const ID_AUTOSTART: usize = 2007;
const ID_SHOW_STATUS: usize = 2008;
const ID_EXIT: usize = 2099;

struct NotifyPayload {
    title: String,
    body: String,
    is_error: bool,
}

struct TrayState {
    hwnd: HWND,
    controller: Arc<Mutex<Controller>>,
    busy: Arc<AtomicBool>,
    hotkeys: HotkeyManager,
    icon_idle: Option<OwnedIcon>,
    icon_active: Option<OwnedIcon>,
    taskbar_created_msg: u32,
    pending_notify: Arc<Mutex<Option<NotifyPayload>>>,
    menu_profiles: Vec<String>,
}

/// Detach from console ONLY if this process owns a freshly-spawned console window
/// (e.g. double-clicked in Explorer or launched from HKCU\Run). Keeps attached console
/// intact when invoked from an existing terminal like PowerShell/cmd.
fn detach_own_console() {
    let mut pids = [0u32; 4];
    let count = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) };
    if count == 1 {
        unsafe { FreeConsole() };
    }
}

/// Run the native tray app + embedded daemon controller + Named Pipe IPC server.
pub fn run(config_path: PathBuf, ping_ms: u32, keep_console: bool) -> Result<(), String> {
    if !keep_console {
        detach_own_console();
    }

    let controller = Arc::new(Mutex::new(Controller::new("tray", config_path, ping_ms)?));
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
    // Use a regular hidden top-level window (NOT HWND_MESSAGE) so we receive
    // TaskbarCreated, WM_POWERBROADCAST, WM_DEVICECHANGE, and WM_ENDSESSION.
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
        controller: controller.clone(),
        busy: busy.clone(),
        hotkeys: HotkeyManager::new(hwnd),
        icon_idle: icon::create_monitor_icon(false),
        icon_active: icon::create_monitor_icon(true),
        taskbar_created_msg,
        pending_notify: pending_notify.clone(),
        menu_profiles: Vec::new(),
    });

    {
        let c = controller.lock().unwrap();
        state.hotkeys.sync(c.config());
    }
    add_tray_icon(&state);

    let state_ptr = Box::into_raw(state);
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize) };

    // Start Named Pipe server forwarding requests to the same Controller.
    let ipc_ctrl = controller.clone();
    let hwnd_raw = hwnd as usize;
    let mut pipe_server = PipeServer::spawn(ipc::PIPE_NAME, move |req| {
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

    log_info!("tray ready (IPC pipe: {})", ipc::PIPE_NAME);

    unsafe {
        let mut msg: MSG = mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Clean teardown order: stop IPC -> remove tray icon & hotkeys -> shutdown controller.
    pipe_server.stop();
    let state = unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        Box::from_raw(state_ptr)
    };
    remove_tray_icon(state.hwnd);
    drop(state);
    unsafe { UnregisterClassW(class_w.as_ptr(), hinst) };

    controller.lock().unwrap().shutdown();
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
                spawn_action(state, format!("Profile: {profile_name}"), move |ctrl| ctrl.apply_profile(&profile_name));
            }
            0
        }
        WM_APP_REFRESH => {
            update_tray_icon(state);
            let cfg = state.controller.lock().unwrap().config().clone();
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
                log_info!("Windows session ending; restoring desktop and shutting down");
                state.controller.lock().unwrap().shutdown();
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
    F: FnOnce(&mut Controller) -> Result<String, String> + Send + 'static,
{
    if state.busy.swap(true, Ordering::AcqRel) {
        show_balloon(state, "vdisplay-lite", "Another display operation is already in progress", false);
        return;
    }
    let ctrl = state.controller.clone();
    let busy = state.busy.clone();
    let notify = state.pending_notify.clone();
    let hwnd_raw = state.hwnd as usize;

    std::thread::spawn(move || {
        let res = op(&mut ctrl.lock().unwrap());
        busy.store(false, Ordering::Release);
        unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0) };
        match res {
            Ok(msg) => {
                log_info!("{title}: {msg}");
            }
            Err(err) => {
                log_error!("{title} failed: {err}");
                *notify.lock().unwrap() = Some(NotifyPayload { title, body: err, is_error: true });
                unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_NOTIFY, 0, 0) };
            }
        }
    });
}

fn show_context_menu(state: &mut TrayState) {
    let menu_raw = unsafe { CreatePopupMenu() };
    if menu_raw.is_null() {
        return;
    }
    let menu = OwnedMenu(menu_raw);

    let (header, active_profile, profiles, cfg_path, virt_count, max_disp) = {
        let mut c = state.controller.lock().unwrap();
        let st = c.status();
        let drv = st.driver_version.as_deref().unwrap_or(&st.driver_status);
        let header = format!("vdisplay-lite {}  (VDD {})", st.version, drv);
        let profiles: Vec<(String, Option<String>)> =
            c.config().profiles.iter().map(|(k, p)| (k.clone(), p.hotkey.clone())).collect();
        (header, st.active_profile, profiles, c.config_path().clone(), st.virtual_count, st.max_displays)
    };

    state.menu_profiles = profiles.iter().map(|(n, _)| n.clone()).collect();

    append_item(menu.0, MF_STRING | MF_GRAYED, 0, &header);
    append_sep(menu.0);

    for (idx, (name, hk)) in profiles.iter().enumerate() {
        let mut flags = MF_STRING;
        if active_profile.as_deref() == Some(name.as_str()) {
            flags |= MF_CHECKED;
        }
        let label = match hk.as_deref().filter(|s| !s.is_empty()) {
            Some(k) => format!("{name}\t{k}"),
            None => name.clone(),
        };
        append_item(menu.0, flags, ID_PROFILE_BASE + idx, &label);
    }

    append_sep(menu.0);
    let add_flags = if virt_count >= max_disp { MF_STRING | MF_GRAYED } else { MF_STRING };
    let rem_flags = if virt_count == 0 { MF_STRING | MF_GRAYED } else { MF_STRING };
    append_item(menu.0, add_flags, ID_ADD_VIRTUAL, &format!("Add Virtual Display (+1)  [{virt_count}/{max_disp}]"));
    append_item(menu.0, rem_flags, ID_REMOVE_VIRTUAL, "Remove Virtual Display (-1)");
    append_item(menu.0, MF_STRING, ID_RESTORE_DESKTOP, "Restore Physical Desktop");
    append_item(menu.0, MF_STRING, ID_SAVE_LAYOUT, "Save Current Layout as 'saved'");

    append_sep(menu.0);
    append_item(menu.0, MF_STRING, ID_OPEN_CONFIG, "Open profiles.json");
    append_item(menu.0, MF_STRING, ID_RELOAD_CONFIG, "Reload Config && Hotkeys");
    let auto_flags = if autostart::is_enabled() { MF_STRING | MF_CHECKED } else { MF_STRING };
    append_item(menu.0, auto_flags, ID_AUTOSTART, "Start with Windows");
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
    // Per MSDN: post a benign message so subsequent clicks dismiss cleanly.
    unsafe { PostMessageW(state.hwnd, WM_NULL, 0, 0) };

    if cmd == 0 {
        return;
    }
    if cmd >= ID_PROFILE_BASE && cmd < ID_PROFILE_BASE + state.menu_profiles.len() {
        let name = state.menu_profiles[cmd - ID_PROFILE_BASE].clone();
        spawn_action(state, format!("Profile '{name}'"), move |c| c.apply_profile(&name));
        return;
    }
    match cmd {
        ID_ADD_VIRTUAL => spawn_action(state, "Add Virtual Display".into(), |c| c.add_virtual()),
        ID_REMOVE_VIRTUAL => spawn_action(state, "Remove Virtual Display".into(), |c| c.remove_virtual()),
        ID_RESTORE_DESKTOP => spawn_action(state, "Restore Desktop".into(), |c| c.restore_desktop()),
        ID_SAVE_LAYOUT => spawn_action(state, "Save Layout".into(), |c| c.save_current_profile("saved", None)),
        ID_OPEN_CONFIG => {
            let op = wide("open");
            let file = wide(&cfg_path.to_string_lossy());
            unsafe { ShellExecuteW(ptr::null_mut(), op.as_ptr(), file.as_ptr(), ptr::null(), ptr::null(), SW_SHOWNORMAL) };
        }
        ID_RELOAD_CONFIG => spawn_action(state, "Reload Config".into(), |c| c.reload_config()),
        ID_AUTOSTART => {
            let next = !autostart::is_enabled();
            if let Err(e) = autostart::set_enabled(next) {
                show_balloon(state, "Start with Windows", &e, true);
            }
        }
        ID_SHOW_STATUS => show_status_dialog(state),
        ID_EXIT => {
            unsafe { DestroyWindow(state.hwnd) };
        }
        _ => {}
    }
}

fn show_status_dialog(state: &TrayState) {
    let st = state.controller.lock().unwrap().status();
    let mut text = format!(
        "vdisplay-lite {} ({})\nDriver: {} (version {})\nActive profile: {}\nVirtual displays: {} / {}\nHeartbeat: {} pings, {} failures, {} reconnects\nConfig: {}",
        st.version,
        st.mode,
        st.driver_status,
        st.driver_version.as_deref().unwrap_or("n/a"),
        st.active_profile.as_deref().unwrap_or("(custom)"),
        st.virtual_count,
        st.max_displays,
        st.pings,
        st.ping_failures,
        st.reconnects,
        st.config_path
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
    let (virt, prof) = {
        let c = state.controller.lock().unwrap();
        (c.virtual_count(), c.active_profile().unwrap_or("custom").to_string())
    };
    let mut nid: NOTIFYICONDATAW = unsafe { mem::zeroed() };
    nid.cbSize = mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = state.hwnd;
    nid.uID = TRAY_ICON_ID;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY_CALLBACK;
    nid.hIcon = if virt > 0 {
        state.icon_active.as_ref().map(|i| i.0).unwrap_or(ptr::null_mut())
    } else {
        state.icon_idle.as_ref().map(|i| i.0).unwrap_or(ptr::null_mut())
    };
    let tip = format!("vdisplay-lite — {prof} ({virt} virtual)");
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
