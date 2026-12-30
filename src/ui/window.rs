//! Light-only, calm, high-legibility Chinese GUI console for vdisplay-lite.
//!
//! Design priorities:
//! * Clear visual center: spacious proportional Multi-Monitor Topology view at top-center.
//! * Zero distracting animations or background timers (instant crisp repaints, 0% idle CPU).
//! * 100% Simplified Chinese copy with readable typography (`Microsoft YaHei UI` + `Cascadia Mono`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::{mem, ptr};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT,
    VK_SPACE, VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::daemon::service::{self, ServiceState};
use crate::driver::custom_modes::{self, CustomMode, CustomModeError};
use crate::ipc::DaemonStatus;
use crate::topology::{self, DisplayInfo, desktop_size};
use crate::ui::autostart;
use crate::ui::backend::Backend;
use crate::ui::gfx::{Canvas, GdiPlusGuard, Icon, Rect, draw_icon};
use crate::ui::lucian_widgets::{
    BtnStyle, ProfileCardItem, ProfileRadioDeck, SegmentedTabs, StatusUptimeCard, ToggleSwitch, draw_button,
};
use crate::ui::theme::{Argb, LIGHT, Theme};
use crate::win::{OwnedIcon, last_error, shell_elevate_self, wide};

const MAIN_WND_CLASS: &str = "vdisplay_lite_main_gui";

pub const WM_GUI_REFRESH: u32 = WM_USER + 40;
const WM_GUI_FEEDBACK: u32 = WM_USER + 41;
pub const WM_GUI_SELECT_TAB: u32 = WM_USER + 43;

const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const CF_UNICODETEXT: u32 = 13;

const BASE_CLIENT_W: i32 = 840;
const BASE_CLIENT_H: i32 = 640;

const IDC_EDT_SAVE_NAME: usize = 4001;
const IDC_EDT_W: usize = 4002;
const IDC_EDT_H: usize = 4003;
const IDC_EDT_HZ: usize = 4004;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitId {
    Tab(usize),
    RefreshTop,
    ProfileCard(usize),
    ApplyProfile,
    AddVirtual,
    RemoveVirtual,
    RestoreDesktop,
    SaveProfile,
    DeleteProfile,
    OpenConfig,
    ReloadConfig,
    ModeSlot(u8),
    ModePreset(usize),
    ModeSet,
    ModeRemove,
    SwitchAutostart,
    SwitchService,
    CopyDoCmd,
    CopyUndoCmd,
    OpenLog,
    HideTray,
    QuitApp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusZone {
    None,
    Tabs,
    Profiles,
    PrimaryAction,
    SwitchAutostart,
    SwitchService,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoticeKind {
    Neutral,
    Success,
    Error,
}

struct Fonts {
    brand: HFONT,
    section: HFONT,
    body: HFONT,
    body_bold: HFONT,
    small: HFONT,
    mono: HFONT,
    mono_bold: HFONT,
    edit_bg: HBRUSH,
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            for f in [self.brand, self.section, self.body, self.body_bold, self.small, self.mono, self.mono_bold] {
                if !f.is_null() {
                    DeleteObject(f);
                }
            }
            if !self.edit_bg.is_null() {
                DeleteObject(self.edit_bg);
            }
        }
    }
}

fn make_font(dpi: i32, face: &str, px: i32, weight: u32) -> HFONT {
    let w = wide(face);
    let h = -((px * dpi + 48) / 96);
    unsafe {
        CreateFontW(h, 0, 0, 0, weight as i32, 0, 0, 0, 1, 0, 0, CLEARTYPE_QUALITY as u32, 0, w.as_ptr())
    }
}

struct EditControls {
    save_name: HWND,
    width: HWND,
    height: HWND,
    hz: HWND,
}

const MODE_PRESETS: [(&str, u32, u32, u32); 4] = [
    ("平板 16:10", 2560, 1600, 120),
    ("4K 高清", 3840, 2160, 60),
    ("副屏 1200p", 1920, 1200, 60),
    ("带鱼屏 144Hz", 2560, 1080, 144),
];

/// Map built-in profile keys to clean Chinese display names while preserving user custom names.
fn chinese_profile_title(key: &str) -> String {
    match key {
        "desktop" => "纯物理桌面".into(),
        "tablet-ext" => "扩展副屏".into(),
        "debug-dual" => "多屏调试".into(),
        "stream-only" => "串流专用".into(),
        other => other.to_string(),
    }
}

struct GuiState {
    _gdiplus: Option<GdiPlusGuard>,
    hwnd: HWND,
    tray_hwnd: HWND,
    tray_refresh_msg: u32,
    tray_shutdown_msg: u32,
    backend: Backend,
    busy: Arc<AtomicBool>,
    log_path: PathBuf,
    dpi: i32,
    fonts: Fonts,
    edits: EditControls,

    // Cached state
    status: DaemonStatus,
    displays: Vec<DisplayInfo>,
    service_state: ServiceState,
    custom_modes: [Option<CustomMode>; 5],
    selected_slot: u8,
    config_path: PathBuf,

    // Static widgets
    tabs: SegmentedTabs,
    profiles: ProfileRadioDeck,
    uptime: StatusUptimeCard,
    sw_autostart: ToggleSwitch,
    sw_service: ToggleSwitch,

    // Static footer notice (replaces animated floating toast)
    notice_text: String,
    notice_kind: NoticeKind,
    pending_notice: Arc<Mutex<Option<(String, NoticeKind)>>>,

    // Interaction state
    hover: Option<HitId>,
    pressed: Option<HitId>,
    focus: FocusZone,
    tracking_mouse: bool,
    hit_rects: Vec<(HitId, Rect)>,
}

impl GuiState {
    fn set_notice(&mut self, text: impl Into<String>, kind: NoticeKind) {
        self.notice_text = text.into();
        self.notice_kind = kind;
        unsafe { InvalidateRect(self.hwnd, ptr::null(), 0) };
    }

    fn sync_edit_visibility(&self) {
        let t = self.tabs.selected;
        unsafe {
            ShowWindow(self.edits.save_name, if t == 0 { SW_SHOW } else { SW_HIDE });
            let show_m = if t == 1 { SW_SHOW } else { SW_HIDE };
            ShowWindow(self.edits.width, show_m);
            ShowWindow(self.edits.height, show_m);
            ShowWindow(self.edits.hz, show_m);
        }
    }
}

pub fn create_main_window(
    tray_hwnd: HWND,
    tray_refresh_msg: u32,
    tray_shutdown_msg: u32,
    backend: Backend,
    busy: Arc<AtomicBool>,
    log_path: PathBuf,
    icon: Option<&OwnedIcon>,
    show_initially: bool,
) -> Option<HWND> {
    let gdiplus = GdiPlusGuard::start();
    let hinst = unsafe { GetModuleHandleW(ptr::null()) };
    let class_w = wide(MAIN_WND_CLASS);
    let hicon = icon.map(|i| i.0).unwrap_or(ptr::null_mut());

    let wc = WNDCLASSEXW {
        cbSize: mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(gui_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: hicon,
        hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class_w.as_ptr(),
        hIconSm: hicon,
    };
    unsafe { RegisterClassExW(&wc) };

    let title_w = wide("虚拟显示器控制台 · vdisplay-lite");
    let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_w.as_ptr(),
            title_w.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            BASE_CLIENT_W,
            BASE_CLIENT_H,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        log_error!("CreateWindowExW for main GUI failed ({})", last_error());
        return None;
    }

    let dpi = unsafe {
        let d = GetDpiForWindow(hwnd) as i32;
        if d > 0 { d } else { 96 }
    };
    let si = |px: i32| (px * dpi + 48) / 96;

    let (mut wr, mut cr): (RECT, RECT) = unsafe { (mem::zeroed(), mem::zeroed()) };
    unsafe {
        GetWindowRect(hwnd, &mut wr);
        GetClientRect(hwnd, &mut cr);
    }
    let win_w = si(BASE_CLIENT_W) + (wr.right - wr.left) - (cr.right - cr.left);
    let win_h = si(BASE_CLIENT_H) + (wr.bottom - wr.top) - (cr.bottom - cr.top);
    let scr_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let scr_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    unsafe { MoveWindow(hwnd, ((scr_w - win_w) / 2).max(20), ((scr_h - win_h) / 2).max(20), win_w, win_h, 0) };

    let fonts = Fonts {
        brand: make_font(dpi, "Microsoft YaHei UI", 15, FW_BOLD),
        section: make_font(dpi, "Microsoft YaHei UI", 14, FW_SEMIBOLD),
        body: make_font(dpi, "Microsoft YaHei UI", 13, FW_NORMAL),
        body_bold: make_font(dpi, "Microsoft YaHei UI", 13, FW_SEMIBOLD),
        small: make_font(dpi, "Microsoft YaHei UI", 12, FW_NORMAL),
        mono: make_font(dpi, "Cascadia Mono", 11, FW_NORMAL),
        mono_bold: make_font(dpi, "Cascadia Mono", 12, FW_SEMIBOLD),
        edit_bg: unsafe { CreateSolidBrush(LIGHT.surface_2.to_colorref()) },
    };

    let mk_edit = |text: &str, numeric: bool, x: i32, y: i32, w: i32, h: i32, id: usize, font: HFONT| -> HWND {
        let cw = wide("EDIT");
        let tw = wide(text);
        let extra = if numeric { ES_NUMBER as u32 } else { ES_AUTOHSCROLL as u32 };
        let e = unsafe {
            CreateWindowExW(
                0,
                cw.as_ptr(),
                tw.as_ptr(),
                WS_CHILD | WS_TABSTOP | extra,
                si(x),
                si(y),
                si(w),
                si(h),
                hwnd,
                id as HMENU,
                hinst,
                ptr::null(),
            )
        };
        if !e.is_null() {
            unsafe { SendMessageW(e, WM_SETFONT, font as WPARAM, 1) };
        }
        e
    };

    let edits = EditControls {
        save_name: mk_edit("我的布局", false, 578, 491, 142, 20, IDC_EDT_SAVE_NAME, fonts.body),
        width: mk_edit("2560", true, 512, 346, 80, 19, IDC_EDT_W, fonts.mono_bold),
        height: mk_edit("1600", true, 614, 346, 80, 19, IDC_EDT_H, fonts.mono_bold),
        hz: mk_edit("120", true, 716, 346, 72, 19, IDC_EDT_HZ, fonts.mono_bold),
    };

    let init_status = backend.status();
    let (_, config_path) = backend.config_snapshot();
    let init_auto = autostart::is_enabled();
    let init_svc = service::query_status().unwrap_or(ServiceState::NotInstalled);

    let mut state = Box::new(GuiState {
        _gdiplus: gdiplus,
        hwnd,
        tray_hwnd,
        tray_refresh_msg,
        tray_shutdown_msg,
        backend,
        busy,
        log_path,
        dpi,
        fonts,
        edits,
        status: init_status,
        displays: Vec::new(),
        service_state: init_svc,
        custom_modes: [None; 5],
        selected_slot: 0,
        config_path,
        tabs: SegmentedTabs::new(["场景工作台", "自定义分辨率", "后台服务与串流"]),
        profiles: ProfileRadioDeck::new(),
        uptime: StatusUptimeCard::new(),
        sw_autostart: ToggleSwitch::new(init_auto),
        sw_service: ToggleSwitch::new(init_svc == ServiceState::Running),
        notice_text: "就绪 · 关闭窗口将最小化到系统托盘，不影响虚拟显示器运行".into(),
        notice_kind: NoticeKind::Neutral,
        pending_notice: Arc::new(Mutex::new(None)),
        hover: None,
        pressed: None,
        focus: FocusZone::None,
        tracking_mouse: false,
        hit_rects: Vec::with_capacity(32),
    });

    refresh_data(&mut state, true);
    state.sync_edit_visibility();

    let ptr = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        if show_initially {
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
        }
    }
    Some(hwnd)
}

pub fn show_and_focus(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        ShowWindow(hwnd, SW_RESTORE);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        PostMessageW(hwnd, WM_GUI_REFRESH, 0, 0);
    }
}

pub fn destroy_main_window(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut GuiState;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        DestroyWindow(hwnd);
        if !ptr.is_null() {
            drop(Box::from_raw(ptr));
        }
    }
}

fn refresh_data(state: &mut GuiState, snap_selection: bool) {
    state.status = state.backend.status();
    let (cfg, cfg_path) = state.backend.config_snapshot();
    state.config_path = cfg_path;
    state.displays = topology::active_displays().unwrap_or_default();
    state.service_state = service::query_status().unwrap_or(ServiceState::NotInstalled);

    state.sw_autostart.on = autostart::is_enabled();
    state.sw_service.on = state.service_state == ServiceState::Running;

    let sample = if state.status.driver_version.is_none() {
        3
    } else if state.status.ping_failures > 0 {
        2
    } else {
        1
    };
    state.uptime.record_sample(sample);

    state.custom_modes = [None; 5];
    for (slot, mode) in custom_modes::list_modes() {
        if (slot as usize) < 5 {
            state.custom_modes[slot as usize] = Some(mode);
        }
    }

    let mut items = Vec::with_capacity(cfg.profiles.len());
    for (key, p) in &cfg.profiles {
        let icon = match key.as_str() {
            "desktop" => Icon::Monitor,
            "tablet-ext" => Icon::Tablet,
            "debug-dual" => Icon::DualMonitor,
            "stream-only" => Icon::Stream,
            _ => Icon::Monitor,
        };
        items.push(ProfileCardItem {
            display_title: chinese_profile_title(key),
            key: key.clone(),
            description: p.description.clone(),
            virtual_count: p.virtual_displays.len(),
            hotkey: p.hotkey.clone(),
            icon,
        });
    }
    state.profiles.items = items;
    state.profiles.active_key = state.status.active_profile.clone();
    if snap_selection || state.profiles.selected >= state.profiles.items.len() {
        state.profiles.snap_to_active();
    }

    unsafe { InvalidateRect(state.hwnd, ptr::null(), 0) };
}

fn spawn_action<F>(state: &mut GuiState, start_msg: &str, op: F)
where
    F: FnOnce(&Backend) -> Result<String, String> + Send + 'static,
{
    if state.busy.swap(true, Ordering::AcqRel) {
        state.set_notice("另一个显示切换操作正在执行，请稍候...", NoticeKind::Neutral);
        return;
    }
    state.set_notice(start_msg, NoticeKind::Neutral);
    let backend = state.backend.clone();
    let busy = state.busy.clone();
    let pending = state.pending_notice.clone();
    let gui_hwnd = state.hwnd as usize;
    let tray_hwnd = state.tray_hwnd as usize;
    let tray_msg = state.tray_refresh_msg;

    std::thread::spawn(move || {
        let outcome = match op(&backend) {
            Ok(msg) => (msg, NoticeKind::Success),
            Err(err) => (err, NoticeKind::Error),
        };
        busy.store(false, Ordering::Release);
        *pending.lock().unwrap() = Some(outcome);
        unsafe {
            PostMessageW(gui_hwnd as HWND, WM_GUI_FEEDBACK, 0, 0);
            PostMessageW(gui_hwnd as HWND, WM_GUI_REFRESH, 0, 0);
            if tray_hwnd != 0 {
                PostMessageW(tray_hwnd as HWND, tray_msg, 0, 0);
            }
        }
    });
}

fn get_edit_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let got = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..got.max(0) as usize]).trim().to_string()
    }
}

fn set_edit_text(hwnd: HWND, text: &str) {
    let w = wide(text);
    unsafe { SetWindowTextW(hwnd, w.as_ptr()) };
}

fn copy_to_clipboard(hwnd: HWND, text: &str) -> bool {
    let w = wide(text);
    let bytes = w.len() * 2;
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return false;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if !hmem.is_null() {
            let p = GlobalLock(hmem);
            if !p.is_null() {
                ptr::copy_nonoverlapping(w.as_ptr().cast::<u8>(), p.cast::<u8>(), bytes);
                GlobalUnlock(hmem);
            }
            SetClipboardData(CF_UNICODETEXT, hmem);
        }
        CloseClipboard();
        !hmem.is_null()
    }
}

fn open_path(path: &PathBuf) {
    let op = wide("open");
    let f = wide(&path.to_string_lossy());
    unsafe { ShellExecuteW(ptr::null_mut(), op.as_ptr(), f.as_ptr(), ptr::null(), ptr::null(), SW_SHOWNORMAL) };
}

// ---------------------------------------------------------------- Window Procedure

unsafe extern "system" fn gui_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut GuiState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &mut *ptr };

    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint_gui(state);
            0
        }
        WM_CTLCOLOREDIT => {
            let hdc = wparam as HDC;
            unsafe {
                SetTextColor(hdc, LIGHT.ink.to_colorref());
                SetBkColor(hdc, LIGHT.surface_2.to_colorref());
            }
            state.fonts.edit_bg as LRESULT
        }
        WM_MOUSEMOVE => {
            let x = (lparam & 0xFFFF) as i16 as f32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as f32;
            if !state.tracking_mouse {
                state.tracking_mouse = true;
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe { TrackMouseEvent(&mut tme) };
            }
            let next = hit_test(state, x, y);
            let cur = if next.is_some() { IDC_HAND } else { IDC_ARROW };
            unsafe { SetCursor(LoadCursorW(ptr::null_mut(), cur)) };
            if next != state.hover {
                state.hover = next;
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            0
        }
        WM_MOUSELEAVE_MSG => {
            state.tracking_mouse = false;
            if state.hover.is_some() || state.pressed.is_some() {
                state.hover = None;
                state.pressed = None;
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            0
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xFFFF) as i16 as f32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as f32;
            state.pressed = hit_test(state, x, y);
            unsafe {
                SetFocus(hwnd);
                InvalidateRect(hwnd, ptr::null(), 0);
            }
            0
        }
        WM_LBUTTONUP => {
            let x = (lparam & 0xFFFF) as i16 as f32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as f32;
            let up = hit_test(state, x, y);
            let down = state.pressed.take();
            if let Some(hit) = up {
                if down == Some(hit) {
                    on_click(state, hit);
                }
            }
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            0
        }
        WM_KEYDOWN => {
            handle_keydown(state, wparam as u16);
            0
        }
        WM_GUI_REFRESH => {
            refresh_data(state, false);
            0
        }
        WM_GUI_FEEDBACK => {
            let next = state.pending_notice.lock().unwrap().take();
            if let Some((msg, kind)) = next {
                state.set_notice(msg, kind);
            }
            0
        }
        WM_GUI_SELECT_TAB => {
            let idx = (wparam as usize).min(2);
            state.tabs.select(idx);
            state.sync_edit_visibility();
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            0
        }
        WM_CLOSE => {
            unsafe { ShowWindow(hwnd, SW_HIDE) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn hit_test(state: &GuiState, px: f32, py: f32) -> Option<HitId> {
    for &(id, r) in state.hit_rects.iter().rev() {
        if r.contains(px, py) {
            return Some(id);
        }
    }
    None
}

fn handle_keydown(state: &mut GuiState, vk: u16) {
    match vk {
        VK_TAB => {
            state.focus = match state.focus {
                FocusZone::None => FocusZone::Tabs,
                FocusZone::Tabs => match state.tabs.selected {
                    0 => FocusZone::Profiles,
                    2 => FocusZone::SwitchAutostart,
                    _ => FocusZone::Tabs,
                },
                FocusZone::Profiles => FocusZone::PrimaryAction,
                FocusZone::PrimaryAction => FocusZone::Tabs,
                FocusZone::SwitchAutostart => FocusZone::SwitchService,
                FocusZone::SwitchService => FocusZone::Tabs,
            };
        }
        VK_LEFT => {
            state.tabs.select((state.tabs.selected + 2) % 3);
            state.sync_edit_visibility();
            state.focus = FocusZone::Tabs;
        }
        VK_RIGHT => {
            state.tabs.select((state.tabs.selected + 1) % 3);
            state.sync_edit_visibility();
            state.focus = FocusZone::Tabs;
        }
        VK_HOME => {
            state.tabs.select(0);
            state.sync_edit_visibility();
        }
        VK_END => {
            state.tabs.select(2);
            state.sync_edit_visibility();
        }
        VK_UP if state.tabs.selected == 0 && !state.profiles.items.is_empty() => {
            let n = state.profiles.items.len().min(5);
            state.profiles.select((state.profiles.selected + n - 1) % n);
            state.focus = FocusZone::Profiles;
        }
        VK_DOWN if state.tabs.selected == 0 && !state.profiles.items.is_empty() => {
            let n = state.profiles.items.len().min(5);
            state.profiles.select((state.profiles.selected + 1) % n);
            state.focus = FocusZone::Profiles;
        }
        VK_RETURN | VK_SPACE => match state.focus {
            FocusZone::Profiles | FocusZone::PrimaryAction if state.tabs.selected == 0 => {
                on_click(state, HitId::ApplyProfile);
            }
            FocusZone::SwitchAutostart => on_click(state, HitId::SwitchAutostart),
            FocusZone::SwitchService => on_click(state, HitId::SwitchService),
            _ if state.tabs.selected == 0 => on_click(state, HitId::ApplyProfile),
            _ => {}
        },
        _ => {}
    }
    unsafe { InvalidateRect(state.hwnd, ptr::null(), 0) };
}

fn on_click(state: &mut GuiState, hit: HitId) {
    match hit {
        HitId::Tab(i) => {
            state.tabs.select(i);
            state.sync_edit_visibility();
            state.focus = FocusZone::Tabs;
        }
        HitId::RefreshTop => {
            refresh_data(state, false);
            state.set_notice("已刷新显示器拓扑与驱动状态", NoticeKind::Success);
        }
        HitId::ProfileCard(idx) => {
            let already = state.profiles.selected == idx;
            state.profiles.select(idx);
            state.focus = FocusZone::Profiles;
            if already {
                on_click(state, HitId::ApplyProfile);
            }
        }
        HitId::ApplyProfile => {
            if let Some(item) = state.profiles.items.get(state.profiles.selected) {
                let key = item.key.clone();
                let title = item.display_title.clone();
                spawn_action(state, &format!("正在切换到「{title}」..."), move |b| b.apply_profile(&key));
            }
        }
        HitId::AddVirtual => {
            spawn_action(state, "正在插入 1 块虚拟显示器...", |b| b.add_virtual());
        }
        HitId::RemoveVirtual => {
            spawn_action(state, "正在移除 1 块虚拟显示器...", |b| b.remove_virtual());
        }
        HitId::RestoreDesktop => {
            spawn_action(state, "正在恢复纯物理桌面...", |b| b.restore_desktop());
        }
        HitId::SaveProfile => {
            let name = get_edit_text(state.edits.save_name);
            if name.is_empty() {
                state.set_notice("请先输入预设名称", NoticeKind::Error);
                return;
            }
            spawn_action(state, &format!("正在保存布局「{name}」..."), move |b| b.save_current_profile(&name));
        }
        HitId::DeleteProfile => {
            if let Some(item) = state.profiles.items.get(state.profiles.selected) {
                let key = item.key.clone();
                let title = item.display_title.clone();
                spawn_action(state, &format!("正在删除预设「{title}」..."), move |b| b.delete_profile(&key));
            }
        }
        HitId::OpenConfig => open_path(&state.config_path),
        HitId::ReloadConfig => {
            spawn_action(state, "正在重载配置文件与热键...", |b| b.reload_config());
        }
        HitId::ModeSlot(slot) => {
            state.selected_slot = slot;
            if let Some(m) = state.custom_modes[slot as usize] {
                set_edit_text(state.edits.width, &m.width.to_string());
                set_edit_text(state.edits.height, &m.height.to_string());
                set_edit_text(state.edits.hz, &m.hz.to_string());
            }
        }
        HitId::ModePreset(i) => {
            if let Some(&(label, w, h, hz)) = MODE_PRESETS.get(i) {
                set_edit_text(state.edits.width, &w.to_string());
                set_edit_text(state.edits.height, &h.to_string());
                set_edit_text(state.edits.hz, &hz.to_string());
                state.set_notice(format!("已填入预设：{label}（{w}×{h} @{hz}Hz）"), NoticeKind::Neutral);
            }
        }
        HitId::ModeSet => handle_mode_set(state),
        HitId::ModeRemove => handle_mode_remove(state),
        HitId::SwitchAutostart => {
            let next = !state.sw_autostart.on;
            match autostart::set_enabled(next) {
                Ok(()) => {
                    state.sw_autostart.on = next;
                    state.set_notice(if next { "已开启开机自动启动" } else { "已关闭开机自动启动" }, NoticeKind::Success);
                }
                Err(e) => state.set_notice(format!("开机自启设置失败：{e}"), NoticeKind::Error),
            }
        }
        HitId::SwitchService => {
            let installed = state.service_state != ServiceState::NotInstalled;
            let args = if !installed { "service install --virtual 1 --start" } else { "service uninstall" };
            match shell_elevate_self(args) {
                Ok(()) => state.set_notice("已呼出管理员授权执行服务操作，完成后请点右上角「刷新」", NoticeKind::Neutral),
                Err(e) => state.set_notice(format!("服务操作取消或失败：{e}"), NoticeKind::Error),
            }
        }
        HitId::CopyDoCmd => {
            let cmd = format!("\"{}\" profile stream-only", exe_path_str());
            if copy_to_clipboard(state.hwnd, &cmd) {
                state.set_notice("已复制串流启动前命令到剪贴板", NoticeKind::Success);
            }
        }
        HitId::CopyUndoCmd => {
            let cmd = format!("\"{}\" profile desktop", exe_path_str());
            if copy_to_clipboard(state.hwnd, &cmd) {
                state.set_notice("已复制串流退出后命令到剪贴板", NoticeKind::Success);
            }
        }
        HitId::OpenLog => open_path(&state.log_path),
        HitId::HideTray => unsafe {
            ShowWindow(state.hwnd, SW_HIDE);
        },
        HitId::QuitApp => unsafe {
            PostMessageW(state.tray_hwnd, state.tray_shutdown_msg, 0, 0);
        },
    }
}

fn exe_path_str() -> String {
    std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "vdisplay-lite.exe".into())
}

fn handle_mode_set(state: &mut GuiState) {
    let slot = state.selected_slot;
    let Ok(w) = get_edit_text(state.edits.width).parse::<u32>() else {
        state.set_notice("宽度请输入有效正整数", NoticeKind::Error);
        return;
    };
    let Ok(h) = get_edit_text(state.edits.height).parse::<u32>() else {
        state.set_notice("高度请输入有效正整数", NoticeKind::Error);
        return;
    };
    let Ok(hz) = get_edit_text(state.edits.hz).parse::<u32>() else {
        state.set_notice("刷新率请输入有效正整数", NoticeKind::Error);
        return;
    };
    let mode = CustomMode { width: w, height: h, hz };
    if let Err(e) = custom_modes::validate_slot_and_mode(slot, mode) {
        state.set_notice(format!("参数越界：{e}"), NoticeKind::Error);
        return;
    }
    match custom_modes::set_mode(slot, mode) {
        Ok(()) => {
            refresh_data(state, false);
            state.set_notice(format!("已写入槽位 {slot}：{w}×{h} @{hz}Hz（重插虚拟屏生效）"), NoticeKind::Success);
        }
        Err(CustomModeError::NeedElevation) => match shell_elevate_self(&format!("custom-mode set {slot} {w} {h} {hz}")) {
            Ok(()) => state.set_notice("已请求管理员授权写入注册表，完成后点击「刷新」", NoticeKind::Neutral),
            Err(e) => state.set_notice(format!("提权失败：{e}"), NoticeKind::Error),
        },
        Err(e) => state.set_notice(format!("写入失败：{e}"), NoticeKind::Error),
    }
}

fn handle_mode_remove(state: &mut GuiState) {
    let slot = state.selected_slot;
    match custom_modes::remove_mode(slot) {
        Ok(()) => {
            refresh_data(state, false);
            state.set_notice(format!("已清除槽位 {slot}"), NoticeKind::Success);
        }
        Err(CustomModeError::NeedElevation) => match shell_elevate_self(&format!("custom-mode remove {slot}")) {
            Ok(()) => state.set_notice("已请求管理员授权清除槽位，完成后点击「刷新」", NoticeKind::Neutral),
            Err(e) => state.set_notice(format!("提权失败：{e}"), NoticeKind::Error),
        },
        Err(e) => state.set_notice(format!("清除失败：{e}"), NoticeKind::Error),
    }
}

// ---------------------------------------------------------------- Double-Buffered Light Rendering

fn paint_gui(state: &mut GuiState) {
    let mut ps: PAINTSTRUCT = unsafe { mem::zeroed() };
    let hdc = unsafe { BeginPaint(state.hwnd, &mut ps) };
    if hdc.is_null() {
        return;
    }
    let mut cr: RECT = unsafe { mem::zeroed() };
    unsafe { GetClientRect(state.hwnd, &mut cr) };
    let cw = cr.right - cr.left;
    let ch = cr.bottom - cr.top;

    let Some(c) = Canvas::begin(hdc, cw, ch) else {
        unsafe { EndPaint(state.hwnd, &mut ps) };
        return;
    };

    state.hit_rects.clear();
    let theme = &LIGHT;
    let scale = state.dpi as f32 / 96.0;
    let s = |v: f32| v * scale;
    let r = |x: f32, y: f32, w: f32, h: f32| Rect::new(s(x), s(y), s(w), s(h));

    // Warm alabaster page background
    c.fill_rect(Rect::new(0.0, 0.0, cw as f32, ch as f32), theme.page);

    // ======================== TOP HEADER (y: 0..60)
    c.fill_rect(Rect::new(0.0, 0.0, cw as f32, s(60.0)), theme.surface);
    c.draw_line(0.0, s(60.0), cw as f32, s(60.0), 1.0, theme.line);

    // Brand mark + Chinese title + quiet driver pill
    let brand_ic = r(20.0, 15.0, 30.0, 30.0);
    c.fill_rounded(brand_ic, s(8.0), theme.accent);
    draw_icon(&c, Icon::Monitor, brand_ic.x + brand_ic.w * 0.5, brand_ic.y + brand_ic.h * 0.5, s(17.0), 1.8, Argb::rgb(255, 255, 255));
    c.draw_text("虚拟显示器控制台", r(58.0, 10.0, 156.0, 22.0), state.fonts.brand, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let drv_ok = state.status.driver_version.is_some();
    let drv_txt = match &state.status.driver_version {
        Some(v) => format!("Parsec 驱动 {v} · 正常"),
        None => "驱动未就绪".into(),
    };
    let drv_col = if drv_ok { theme.mint } else { theme.danger };
    c.fill_circle(s(63.0), s(42.0), s(3.5), drv_col);
    c.draw_text(&drv_txt, r(72.0, 33.0, 160.0, 18.0), state.fonts.small, drv_col, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    // 3-tab navigation bar (centered)
    let tab_r = r(252.0, 12.0, 376.0, 36.0);
    let hover_tab = match state.hover {
        Some(HitId::Tab(i)) => Some(i),
        _ => None,
    };
    state.tabs.draw(&c, tab_r, hover_tab, state.focus == FocusZone::Tabs, state.fonts.body_bold, theme);
    let tab_w = (tab_r.w - 8.0) / 3.0;
    for i in 0..3 {
        state.hit_rects.push((HitId::Tab(i), Rect::new(tab_r.x + 4.0 + i as f32 * tab_w, tab_r.y, tab_w, tab_r.h)));
    }

    // Single crisp Refresh button on top-right
    let ref_r = r(742.0, 15.0, 78.0, 30.0);
    draw_button(
        &c,
        ref_r,
        "刷新",
        Some(Icon::Refresh),
        BtnStyle::Secondary,
        state.hover == Some(HitId::RefreshTop),
        state.pressed == Some(HitId::RefreshTop),
        false,
        false,
        state.fonts.small,
        theme,
    );
    state.hit_rects.push((HitId::RefreshTop, ref_r));

    // ======================== MAIN TAB CONTENT (y: 74..582)
    match state.tabs.selected {
        0 => paint_tab_workspace(state, &c, theme),
        1 => paint_tab_custom_modes(state, &c, theme),
        _ => paint_tab_service(state, &c, theme),
    }

    // ======================== BOTTOM STATUS FOOTER (y: 594..640)
    c.fill_rect(Rect::new(0.0, s(594.0), cw as f32, s(46.0)), theme.surface);
    c.draw_line(0.0, s(594.0), cw as f32, s(594.0), 1.0, theme.line);

    let notice_col = match state.notice_kind {
        NoticeKind::Success => theme.mint,
        NoticeKind::Error => theme.danger,
        NoticeKind::Neutral => theme.ink_2,
    };
    let dot_col = match state.notice_kind {
        NoticeKind::Success => theme.mint,
        NoticeKind::Error => theme.danger,
        NoticeKind::Neutral => theme.ink_3,
    };
    c.fill_circle(s(24.0), s(617.0), s(3.5), dot_col);
    c.draw_text(&state.notice_text, r(34.0, 603.0, 490.0, 28.0), state.fonts.small, notice_col, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

    let log_r = r(536.0, 602.0, 88.0, 30.0);
    draw_button(&c, log_r, "运行日志", Some(Icon::Log), BtnStyle::Ghost, state.hover == Some(HitId::OpenLog), state.pressed == Some(HitId::OpenLog), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::OpenLog, log_r));

    let hide_r = r(630.0, 602.0, 98.0, 30.0);
    draw_button(&c, hide_r, "最小化托盘", Some(Icon::Minimize), BtnStyle::Secondary, state.hover == Some(HitId::HideTray), state.pressed == Some(HitId::HideTray), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::HideTray, hide_r));

    let quit_r = r(734.0, 602.0, 86.0, 30.0);
    draw_button(&c, quit_r, "彻底退出", Some(Icon::Power), BtnStyle::Danger, state.hover == Some(HitId::QuitApp), state.pressed == Some(HitId::QuitApp), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::QuitApp, quit_r));

    c.present();
    unsafe { EndPaint(state.hwnd, &mut ps) };
}

// ---------------------------------------------------------------- Tab 0: 场景工作台 (Clear Visual Center)

fn paint_tab_workspace(state: &mut GuiState, c: &Canvas, theme: &Theme) {
    let scale = state.dpi as f32 / 96.0;
    let s = |v: f32| v * scale;
    let r = |x: f32, y: f32, w: f32, h: f32| Rect::new(s(x), s(y), s(w), s(h));

    // ===== VISUAL CENTER: Spacious Live Multi-Monitor Topology Card (y: 74..294, h: 220)
    let hero_card = r(20.0, 74.0, 800.0, 220.0);
    c.draw_card_shadow(hero_card, s(14.0), theme.shadow);
    c.fill_rounded(hero_card, s(14.0), theme.surface);
    c.stroke_rounded(hero_card, s(14.0), 1.0, theme.line);

    let active_cn = state
        .status
        .active_profile
        .as_deref()
        .map(chinese_profile_title)
        .unwrap_or_else(|| "自定义布局".into());
    c.draw_text("当前屏幕布局", r(38.0, 86.0, 120.0, 24.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    // Clear active profile badge right beside the focal heading
    let prof_pill = r(150.0, 87.0, 240.0, 22.0);
    let summary = format!("场景：{active_cn}  ·  活动 {} 屏（虚拟 {}/{}）", state.displays.len(), state.status.virtual_count, state.status.max_displays);
    c.draw_text(&summary, Rect::new(prof_pill.x, prof_pill.y, s(380.0), prof_pill.h), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    // Clean legend
    c.fill_circle(s(636.0), s(98.0), s(4.5), theme.phys_border);
    c.draw_text("物理显示器", r(646.0, 88.0, 72.0, 20.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.fill_circle(s(726.0), s(98.0), s(4.5), theme.virt_border);
    c.draw_text("虚拟显示器", r(736.0, 88.0, 72.0, 20.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    draw_topology_canvas(c, r(38.0, 118.0, 764.0, 160.0), &state.displays, &state.fonts, state.dpi, theme);

    // ===== SECONDARY ZONE: Left Profile List (520px) + Right Action Column (266px)
    let left_card = r(20.0, 308.0, 520.0, 274.0);
    c.draw_card_shadow(left_card, s(14.0), theme.shadow);
    c.fill_rounded(left_card, s(14.0), theme.surface);
    c.stroke_rounded(left_card, s(14.0), 1.0, theme.line);

    c.draw_text("场景预设", r(36.0, 320.0, 100.0, 22.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.draw_text("单击选中，再次点击或按 Enter 立即切换", r(180.0, 321.0, 344.0, 20.0), state.fonts.small, theme.ink_3, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);

    let deck_area = r(36.0, 350.0, 488.0, 218.0);
    let count = state.profiles.items.len().min(5).max(1);
    let gap = s(7.0);
    let card_h = ((deck_area.h - gap * (count - 1) as f32) / count as f32).clamp(s(42.0), s(50.0));
    let hover_card = match state.hover {
        Some(HitId::ProfileCard(i)) => Some(i),
        _ => None,
    };
    state.profiles.draw(
        c,
        deck_area,
        card_h,
        gap,
        hover_card,
        state.focus == FocusZone::Profiles,
        state.fonts.body_bold,
        state.fonts.small,
        state.fonts.small,
        theme,
    );
    for i in 0..state.profiles.items.len().min(5) {
        state.hit_rects.push((HitId::ProfileCard(i), state.profiles.card_rect(deck_area, i, card_h, gap)));
    }

    // Right Action Panel
    let right_card = r(554.0, 308.0, 266.0, 274.0);
    c.draw_card_shadow(right_card, s(14.0), theme.shadow);
    c.fill_rounded(right_card, s(14.0), theme.surface);
    c.stroke_rounded(right_card, s(14.0), 1.0, theme.line);

    c.draw_text("快捷操作", r(570.0, 320.0, 120.0, 22.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    // ONE clear primary CTA button
    let apply_r = r(570.0, 350.0, 234.0, 36.0);
    draw_button(c, apply_r, "应用选中场景", Some(Icon::Check), BtnStyle::Primary, state.hover == Some(HitId::ApplyProfile), state.pressed == Some(HitId::ApplyProfile), state.profiles.items.is_empty(), state.focus == FocusZone::PrimaryAction, state.fonts.body_bold, theme);
    state.hit_rects.push((HitId::ApplyProfile, apply_r));

    let add_r = r(570.0, 394.0, 113.0, 30.0);
    let can_add = state.status.virtual_count < state.status.max_displays;
    draw_button(c, add_r, "添加虚拟屏", Some(Icon::Plus), BtnStyle::Secondary, state.hover == Some(HitId::AddVirtual), state.pressed == Some(HitId::AddVirtual), !can_add, false, state.fonts.small, theme);
    if can_add {
        state.hit_rects.push((HitId::AddVirtual, add_r));
    }

    let rem_r = r(691.0, 394.0, 113.0, 30.0);
    let can_rem = state.status.virtual_count > 0;
    draw_button(c, rem_r, "移除虚拟屏", Some(Icon::Minus), BtnStyle::Secondary, state.hover == Some(HitId::RemoveVirtual), state.pressed == Some(HitId::RemoveVirtual), !can_rem, false, state.fonts.small, theme);
    if can_rem {
        state.hit_rects.push((HitId::RemoveVirtual, rem_r));
    }

    let desk_r = r(570.0, 430.0, 234.0, 30.0);
    draw_button(c, desk_r, "恢复纯物理桌面（防黑屏）", Some(Icon::Shield), BtnStyle::Secondary, state.hover == Some(HitId::RestoreDesktop), state.pressed == Some(HitId::RestoreDesktop), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::RestoreDesktop, desk_r));

    // Save current layout row
    c.draw_line(s(570.0), s(469.0), s(804.0), s(469.0), 1.0, theme.line);
    c.draw_text("另存当前布局：", r(570.0, 472.0, 140.0, 14.0), state.fonts.small, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let edt_frame = r(570.0, 486.0, 156.0, 30.0);
    c.fill_rounded(edt_frame, s(8.0), theme.surface_2);
    c.stroke_rounded(edt_frame, s(8.0), 1.0, theme.line_2);
    let save_r = r(732.0, 486.0, 72.0, 30.0);
    draw_button(c, save_r, "保存", Some(Icon::Save), BtnStyle::Secondary, state.hover == Some(HitId::SaveProfile), state.pressed == Some(HitId::SaveProfile), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::SaveProfile, save_r));

    // Secondary management row
    let del_r = r(570.0, 526.0, 74.0, 28.0);
    draw_button(c, del_r, "删除", Some(Icon::Trash), BtnStyle::Danger, state.hover == Some(HitId::DeleteProfile), state.pressed == Some(HitId::DeleteProfile), state.profiles.items.is_empty(), false, state.fonts.small, theme);
    state.hit_rects.push((HitId::DeleteProfile, del_r));

    let cfg_r = r(650.0, 526.0, 74.0, 28.0);
    draw_button(c, cfg_r, "配置", Some(Icon::Folder), BtnStyle::Secondary, state.hover == Some(HitId::OpenConfig), state.pressed == Some(HitId::OpenConfig), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::OpenConfig, cfg_r));

    let rel_r = r(730.0, 526.0, 74.0, 28.0);
    draw_button(c, rel_r, "重载", Some(Icon::Refresh), BtnStyle::Secondary, state.hover == Some(HitId::ReloadConfig), state.pressed == Some(HitId::ReloadConfig), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::ReloadConfig, rel_r));

    c.draw_text("可在配置文件中设置全局快捷键", r(566.0, 558.0, 242.0, 18.0), state.fonts.small, theme.ink_3, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
}

fn draw_topology_canvas(c: &Canvas, area: Rect, displays: &[DisplayInfo], fonts: &Fonts, dpi: i32, theme: &Theme) {
    let s = |v: f32| v * dpi as f32 / 96.0;
    // Calm, clean recessed surface — no distracting dot grid noise
    c.fill_rounded(area, s(12.0), theme.surface_2);
    c.stroke_rounded(area, s(12.0), 1.0, theme.line);

    if displays.is_empty() {
        c.draw_text("未检测到活动显示器", area, fonts.body, theme.ink_3, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        return;
    }

    let mut min_x = i32::MAX;
    let mut max_x = i32::MIN;
    let mut min_y = i32::MAX;
    let mut max_y = i32::MIN;
    let boxes: Vec<(&DisplayInfo, i32, i32, i32, i32)> = displays
        .iter()
        .map(|d| {
            let (dw, dh) = desktop_size(d.width.max(640), d.height.max(480), d.rotation);
            let (x1, y1, x2, y2) = (d.x, d.y, d.x + dw as i32, d.y + dh as i32);
            min_x = min_x.min(x1);
            max_x = max_x.max(x2);
            min_y = min_y.min(y1);
            max_y = max_y.max(y2);
            (d, x1, y1, x2, y2)
        })
        .collect();

    let pad = s(16.0);
    let aw = (area.w - pad * 2.0).max(1.0);
    let ah = (area.h - pad * 2.0).max(1.0);
    let sw = (max_x - min_x).max(1) as f32;
    let sh = (max_y - min_y).max(1) as f32;
    let scale = (aw / sw).min(ah / sh);

    let ox = area.x + pad + (aw - sw * scale) * 0.5;
    let oy = area.y + pad + (ah - sh * scale) * 0.5;

    for (d, x1, y1, x2, y2) in boxes {
        let mr = Rect::new(
            ox + (x1 - min_x) as f32 * scale + 3.0,
            oy + (y1 - min_y) as f32 * scale + 3.0,
            ((x2 - x1) as f32 * scale - 6.0).max(s(56.0)),
            ((y2 - y1) as f32 * scale - 6.0).max(s(44.0)),
        );
        let (fill, border) = if d.is_parsec { (theme.virt_bg, theme.virt_border) } else { (theme.phys_bg, theme.phys_border) };

        c.draw_card_shadow(mr, s(10.0), theme.shadow);
        c.fill_rounded(mr, s(10.0), fill);
        c.stroke_rounded(mr, s(10.0), if d.primary { 2.0 } else { 1.4 }, border);

        if d.primary && mr.w > s(86.0) {
            let pr = Rect::new(mr.right() - s(44.0), mr.y + s(7.0), s(36.0), s(18.0));
            c.fill_rounded(pr, s(9.0), theme.warn_soft);
            c.draw_text("主屏", pr, fonts.small, theme.warn, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }

        let name = if d.friendly_name.is_empty() { &d.gdi_name } else { &d.friendly_name };
        let dpi_s = d.dpi_scale.map(|v| format!("{v}%")).unwrap_or_else(|| "-".into());
        let rot_s = if d.rotation == 0 { String::new() } else { format!(" · 旋转{}°", d.rotation) };
        let mid = mr.y + mr.h * 0.5;

        if mr.w < s(112.0) {
            let short_name = if d.is_parsec { "虚拟竖屏" } else { name };
            let dim_top = format!("{}", d.width);
            let dim_bot = format!("×{}", d.height);
            let meta = if d.rotation != 0 { format!("{}° · {dpi_s}", d.rotation) } else { format!("{:.0}Hz · {dpi_s}", d.refresh_hz) };
            c.draw_text(short_name, Rect::new(mr.x + 2.0, mid - s(35.0), mr.w - 4.0, s(16.0)), fonts.small, theme.ink, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            c.draw_text(&dim_top, Rect::new(mr.x + 2.0, mid - s(17.0), mr.w - 4.0, s(16.0)), fonts.mono_bold, border, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            c.draw_text(&dim_bot, Rect::new(mr.x + 2.0, mid, mr.w - 4.0, s(16.0)), fonts.mono_bold, border, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            c.draw_text(&meta, Rect::new(mr.x + 2.0, mid + s(18.0), mr.w - 4.0, s(16.0)), fonts.small, theme.ink_2, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        } else {
            let line1 = if d.is_parsec { format!("虚拟屏 · {name}") } else { format!("物理屏 · {name}") };
            let line2 = format!("{}×{} · {:.0}Hz", d.width, d.height, d.refresh_hz);
            let line3 = format!("{dpi_s}{rot_s} · ({},{})", d.x, d.y);
            c.draw_text(&line1, Rect::new(mr.x + 6.0, mid - s(27.0), mr.w - 12.0, s(18.0)), fonts.body_bold, theme.ink, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            c.draw_text(&line2, Rect::new(mr.x + 4.0, mid - s(7.0), mr.w - 8.0, s(18.0)), fonts.mono_bold, border, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            c.draw_text(&line3, Rect::new(mr.x + 6.0, mid + s(13.0), mr.w - 12.0, s(16.0)), fonts.small, theme.ink_2, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        }
    }
}

// ---------------------------------------------------------------- Tab 1: 自定义分辨率

fn paint_tab_custom_modes(state: &mut GuiState, c: &Canvas, theme: &Theme) {
    let scale = state.dpi as f32 / 96.0;
    let s = |v: f32| v * scale;
    let r = |x: f32, y: f32, w: f32, h: f32| Rect::new(s(x), s(y), s(w), s(h));

    let left_card = r(20.0, 74.0, 444.0, 508.0);
    c.draw_card_shadow(left_card, s(14.0), theme.shadow);
    c.fill_rounded(left_card, s(14.0), theme.surface);
    c.stroke_rounded(left_card, s(14.0), 1.0, theme.line);

    c.draw_text("自定义分辨率槽位（共 5 组）", r(36.0, 88.0, 280.0, 24.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.draw_text(r"注册表路径：HKLM\SOFTWARE\Parsec\vdd", r(36.0, 114.0, 400.0, 18.0), state.fonts.small, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    for slot in 0..5u8 {
        let row = r(36.0, 146.0 + slot as f32 * 82.0, 412.0, 70.0);
        let selected = state.selected_slot == slot;
        let hovered = state.hover == Some(HitId::ModeSlot(slot));
        let mode = state.custom_modes[slot as usize];

        c.fill_rounded(row, s(12.0), if selected { theme.accent_soft } else { theme.surface_2 });
        c.stroke_rounded(
            row,
            s(12.0),
            if selected { 1.8 } else { 1.0 },
            if selected { theme.accent } else if hovered { theme.line_2 } else { theme.line },
        );

        let pill = Rect::new(row.x + s(14.0), row.y + (row.h - s(28.0)) * 0.5, s(68.0), s(28.0));
        c.fill_rounded(pill, s(8.0), if mode.is_some() { theme.mint_soft } else { theme.surface });
        c.draw_text(&format!("槽位 {slot}"), pill, state.fonts.body_bold, if mode.is_some() { theme.mint } else { theme.ink_3 }, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

        match mode {
            Some(m) => {
                c.draw_text(&format!("{} × {}", m.width, m.height), Rect::new(pill.right() + s(14.0), row.y + s(12.0), s(200.0), s(22.0)), state.fonts.mono_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                c.draw_text(&format!("刷新率 {} Hz · 已写入注册表", m.hz), Rect::new(pill.right() + s(14.0), row.y + s(38.0), s(260.0), s(18.0)), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            }
            None => {
                c.draw_text("空闲槽位", Rect::new(pill.right() + s(14.0), row.y + s(12.0), s(160.0), s(22.0)), state.fonts.body_bold, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                c.draw_text("点击选中后，在右侧填入分辨率并写入", Rect::new(pill.right() + s(14.0), row.y + s(38.0), s(280.0), s(18.0)), state.fonts.small, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            }
        }
        state.hit_rects.push((HitId::ModeSlot(slot), row));
    }

    let right_card = r(478.0, 74.0, 342.0, 508.0);
    c.draw_card_shadow(right_card, s(14.0), theme.shadow);
    c.fill_rounded(right_card, s(14.0), theme.surface);
    c.stroke_rounded(right_card, s(14.0), 1.0, theme.line);

    c.draw_text(&format!("编辑槽位 {}", state.selected_slot), r(498.0, 88.0, 200.0, 24.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.draw_text("常用分辨率模板（点击一键填入）", r(498.0, 122.0, 300.0, 18.0), state.fonts.small, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    for (i, &(label, w, h, hz)) in MODE_PRESETS.iter().enumerate() {
        let col = (i % 2) as f32;
        let row_i = (i / 2) as f32;
        let pr = r(498.0 + col * 154.0, 148.0 + row_i * 64.0, 146.0, 54.0);
        let hov = state.hover == Some(HitId::ModePreset(i));
        c.fill_rounded(pr, s(10.0), if hov { theme.accent_soft } else { theme.surface_2 });
        c.stroke_rounded(pr, s(10.0), 1.0, if hov { theme.accent } else { theme.line });
        c.draw_text(label, Rect::new(pr.x + s(10.0), pr.y + s(7.0), pr.w - s(20.0), s(18.0)), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        c.draw_text(&format!("{w}×{h} @{hz}Hz"), Rect::new(pr.x + s(10.0), pr.y + s(28.0), pr.w - s(20.0), s(18.0)), state.fonts.mono, theme.accent, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        state.hit_rects.push((HitId::ModePreset(i), pr));
    }

    c.draw_line(s(498.0), s(292.0), s(800.0), s(292.0), 1.0, theme.line);
    c.draw_text("宽（像素）", r(504.0, 308.0, 96.0, 18.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.draw_text("高（像素）", r(606.0, 308.0, 96.0, 18.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.draw_text("刷新率 (Hz)", r(708.0, 308.0, 96.0, 18.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    for (x, w) in [(504.0, 96.0), (606.0, 96.0), (708.0, 88.0)] {
        let fr = r(x, 336.0, w, 36.0);
        c.fill_rounded(fr, s(8.0), theme.surface_2);
        c.stroke_rounded(fr, s(8.0), 1.0, theme.line_2);
    }

    let set_r = r(498.0, 394.0, 302.0, 38.0);
    draw_button(c, set_r, "写入当前槽位（需管理员权限）", Some(Icon::Save), BtnStyle::Primary, state.hover == Some(HitId::ModeSet), state.pressed == Some(HitId::ModeSet), false, false, state.fonts.body_bold, theme);
    state.hit_rects.push((HitId::ModeSet, set_r));

    let rm_r = r(498.0, 442.0, 302.0, 34.0);
    draw_button(c, rm_r, "清除当前槽位（需管理员权限）", Some(Icon::Trash), BtnStyle::Danger, state.hover == Some(HitId::ModeRemove), state.pressed == Some(HitId::ModeRemove), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::ModeRemove, rm_r));

    let tip_r = r(498.0, 492.0, 302.0, 74.0);
    c.fill_rounded(tip_r, s(10.0), theme.surface_2);
    c.draw_text(
        "说明：Parsec 驱动最多读取 5 组自定义分辨率。\n写入系统注册表需要管理员授权，修改完成后\n重新插拔虚拟屏即可在显示设置中选用。",
        tip_r.inset(s(10.0)),
        state.fonts.small,
        theme.ink_2,
        DT_LEFT | DT_WORDBREAK,
    );
}

// ---------------------------------------------------------------- Tab 2: 后台服务与串流

fn paint_tab_service(state: &mut GuiState, c: &Canvas, theme: &Theme) {
    let scale = state.dpi as f32 / 96.0;
    let s = |v: f32| v * scale;
    let r = |x: f32, y: f32, w: f32, h: f32| Rect::new(s(x), s(y), s(w), s(h));

    // Top Status & 30-Segment Health Bar Card
    let drv_ok = state.status.driver_version.is_some();
    let headline = match &state.status.driver_version {
        Some(v) => format!("Parsec 虚拟显示驱动 {v} · 运行正常"),
        None => format!("Parsec 虚拟显示驱动异常：{}", state.status.driver_status),
    };
    let subline = format!(
        "累计心跳 {} 次 · 异常 {} 次 · 自动重连 {} 次 · 本机管道已就绪",
        state.status.pings, state.status.ping_failures, state.status.reconnects
    );
    let tag = if state.status.virtual_count > 0 {
        format!("活动 {} 屏", state.status.virtual_count)
    } else {
        "低功耗待机".into()
    };
    state.uptime.draw(
        c,
        r(20.0, 74.0, 800.0, 174.0),
        drv_ok,
        &headline,
        &subline,
        &tag,
        state.fonts.section,
        state.fonts.small,
        state.fonts.mono_bold,
        theme,
    );

    // Lower Left: Autostart & Session 0 Service Switches
    let sw_card = r(20.0, 264.0, 392.0, 318.0);
    c.draw_card_shadow(sw_card, s(14.0), theme.shadow);
    c.fill_rounded(sw_card, s(14.0), theme.surface);
    c.stroke_rounded(sw_card, s(14.0), 1.0, theme.line);

    c.draw_text("系统驻留与后台保活", r(36.0, 278.0, 240.0, 24.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let row1 = r(36.0, 314.0, 360.0, 110.0);
    c.fill_rounded(row1, s(12.0), theme.surface_2);
    c.stroke_rounded(row1, s(12.0), 1.0, theme.line);
    c.draw_text("开机自动启动", Rect::new(row1.x + s(16.0), row1.y + s(18.0), s(210.0), s(22.0)), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let auto_sub = if state.sw_autostart.on {
        "已开启 · 登录桌面后自动静默驻留托盘"
    } else {
        "未开启 · 开启后仅写入当前用户启动项，无需管理员"
    };
    c.draw_text(auto_sub, Rect::new(row1.x + s(16.0), row1.y + s(46.0), s(242.0), s(46.0)), state.fonts.small, if state.sw_autostart.on { theme.mint } else { theme.ink_2 }, DT_LEFT | DT_WORDBREAK);
    let sw1_r = Rect::new(row1.right() - s(76.0), row1.y + (row1.h - s(32.0)) * 0.5, s(60.0), s(32.0));
    state.sw_autostart.draw(c, sw1_r, state.focus == FocusZone::SwitchAutostart, theme);
    state.hit_rects.push((HitId::SwitchAutostart, sw1_r));

    let row2 = r(36.0, 440.0, 360.0, 124.0);
    c.fill_rounded(row2, s(12.0), theme.surface_2);
    c.stroke_rounded(row2, s(12.0), 1.0, theme.line);
    c.draw_text("后台保活服务（锁屏不断屏）", Rect::new(row2.x + s(16.0), row2.y + s(16.0), s(230.0), s(22.0)), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let svc_sub = format!(
        "当前状态：{}\n在系统会话 0 维持驱动心跳，锁屏或注销时远控不黑屏。\n切换开关将弹出管理员授权安装或卸载服务。",
        state.service_state
    );
    c.draw_text(&svc_sub, Rect::new(row2.x + s(16.0), row2.y + s(42.0), s(246.0), s(72.0)), state.fonts.small, if state.sw_service.on { theme.mint } else { theme.ink_2 }, DT_LEFT | DT_WORDBREAK);
    let sw2_r = Rect::new(row2.right() - s(76.0), row2.y + (row2.h - s(32.0)) * 0.5, s(60.0), s(32.0));
    state.sw_service.draw(c, sw2_r, state.focus == FocusZone::SwitchService, theme);
    state.hit_rects.push((HitId::SwitchService, sw2_r));

    // Lower Right: Sunshine / Moonlight Stream Hook Commands
    let hook_card = r(426.0, 264.0, 394.0, 318.0);
    c.draw_card_shadow(hook_card, s(14.0), theme.shadow);
    c.fill_rounded(hook_card, s(14.0), theme.surface);
    c.stroke_rounded(hook_card, s(14.0), 1.0, theme.line);

    c.draw_text("Sunshine / Moonlight 串流联动", r(444.0, 278.0, 340.0, 24.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.draw_text("复制到串流软件的应用钩子中，自动切换单虚拟屏：", r(444.0, 304.0, 360.0, 18.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    c.draw_text("串流启动前执行（切单虚拟屏并关闭物理屏）", r(444.0, 330.0, 340.0, 18.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let do_box = r(444.0, 352.0, 290.0, 38.0);
    c.fill_rounded(do_box, s(9.0), theme.surface_2);
    c.stroke_rounded(do_box, s(9.0), 1.0, theme.line);
    c.draw_text("vdisplay-lite.exe profile stream-only", Rect::new(do_box.x + s(8.0), do_box.y, do_box.w - s(16.0), do_box.h), state.fonts.mono, theme.accent, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    let copy1 = r(740.0, 352.0, 62.0, 38.0);
    draw_button(c, copy1, "复制", Some(Icon::Copy), BtnStyle::Secondary, state.hover == Some(HitId::CopyDoCmd), state.pressed == Some(HitId::CopyDoCmd), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::CopyDoCmd, copy1));

    c.draw_text("串流退出后执行（无损恢复物理显示器）", r(444.0, 404.0, 340.0, 18.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let undo_box = r(444.0, 426.0, 290.0, 38.0);
    c.fill_rounded(undo_box, s(9.0), theme.surface_2);
    c.stroke_rounded(undo_box, s(9.0), 1.0, theme.line);
    c.draw_text("vdisplay-lite.exe profile desktop", Rect::new(undo_box.x + s(8.0), undo_box.y, undo_box.w - s(16.0), undo_box.h), state.fonts.mono, theme.mint, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    let copy2 = r(740.0, 426.0, 62.0, 38.0);
    draw_button(c, copy2, "复制", Some(Icon::Copy), BtnStyle::Secondary, state.hover == Some(HitId::CopyUndoCmd), state.pressed == Some(HitId::CopyUndoCmd), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::CopyUndoCmd, copy2));

    let note = r(444.0, 478.0, 358.0, 88.0);
    c.fill_rounded(note, s(10.0), theme.surface_2);
    c.draw_text(
        "说明：点击「复制」会自动填入本程序完整绝对路径。\n只要托盘或后台服务处于运行状态，串流钩子命令会通过\n本地管道即时切换并退出，结束串流后原样还原物理高刷。",
        note.inset(s(11.0)),
        state.fonts.small,
        theme.ink_2,
        DT_LEFT | DT_WORDBREAK,
    );
}
