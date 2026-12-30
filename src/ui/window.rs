//! Redesigned Industrial/Utilitarian Chinese GUI console built with double-buffered GDI+
//! and ported Lucian UX/UI elements (#013, #015, #238, #416, #435, #447).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use std::{mem, ptr};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Graphics::GdiPlus::LinearGradientModeVertical;
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RETURN,
    VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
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
    BtnStyle, DayNightToggle, ProfileCardItem, ProfileRadioDeck, SegmentedTabs, StatusUptimeCard, StretchySwitch,
    ToastStack, draw_button,
};
use crate::ui::theme::{Argb, Theme, apply_dwm_dark_mode, prefers_reduced_motion};
use crate::win::{OwnedIcon, last_error, shell_elevate_self, wide};

const MAIN_WND_CLASS: &str = "vdisplay_lite_main_gui";

pub const WM_GUI_REFRESH: u32 = WM_USER + 40;
const WM_GUI_TOAST: u32 = WM_USER + 41;
pub const WM_GUI_SET_THEME: u32 = WM_USER + 42;
pub const WM_GUI_SELECT_TAB: u32 = WM_USER + 43;

const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const TIMER_ANIM: usize = 101;
const CF_UNICODETEXT: u32 = 13;

const BASE_CLIENT_W: i32 = 840;
const BASE_CLIENT_H: i32 = 640;

const IDC_EDT_SAVE_NAME: usize = 4001;
const IDC_EDT_W: usize = 4002;
const IDC_EDT_H: usize = 4003;
const IDC_EDT_HZ: usize = 4004;

/// Interactive custom-drawn hit targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitId {
    Tab(usize),
    ThemeToggle,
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
    ToastDismiss,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusZone {
    None,
    Tabs,
    Theme,
    Profiles,
    PrimaryAction,
    SwitchAutostart,
    SwitchService,
}

struct Fonts {
    brand: HFONT,
    section: HFONT,
    body: HFONT,
    body_bold: HFONT,
    small: HFONT,
    mono: HFONT,
    mono_bold: HFONT,
    edit_bg_light: HBRUSH,
    edit_bg_dark: HBRUSH,
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            for f in [self.brand, self.section, self.body, self.body_bold, self.small, self.mono, self.mono_bold] {
                if !f.is_null() {
                    DeleteObject(f);
                }
            }
            for b in [self.edit_bg_light, self.edit_bg_dark] {
                if !b.is_null() {
                    DeleteObject(b);
                }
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
    ("4K HiDPI", 3840, 2160, 60),
    ("副屏 1200p", 1920, 1200, 60),
    ("带鱼屏 144Hz", 2560, 1080, 144),
];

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

    // Cached backend & OS data
    status: DaemonStatus,
    displays: Vec<DisplayInfo>,
    service_state: ServiceState,
    custom_modes: [Option<CustomMode>; 5],
    selected_slot: u8,
    config_path: PathBuf,

    // Ported Lucian UX/UI widget states
    theme_toggle: DayNightToggle,
    tabs: SegmentedTabs,
    profiles: ProfileRadioDeck,
    uptime: StatusUptimeCard,
    sw_autostart: StretchySwitch,
    sw_service: StretchySwitch,
    toasts: ToastStack,

    // Pointer, keyboard & animation state
    hover: Option<HitId>,
    pressed: Option<HitId>,
    focus: FocusZone,
    tracking_mouse: bool,
    anim_running: bool,
    last_frame: Instant,
    reduced_motion: bool,
    hit_rects: Vec<(HitId, Rect)>,
    pending_toast: Arc<Mutex<Option<(String, bool)>>>,
}

impl GuiState {
    fn theme(&self) -> Theme {
        Theme::for_dark(self.theme_toggle.dark)
    }

    fn ensure_anim(&mut self) {
        if !self.anim_running {
            self.anim_running = true;
            self.last_frame = Instant::now();
            unsafe { SetTimer(self.hwnd, TIMER_ANIM, 16, None) };
        }
    }

    fn stop_anim(&mut self) {
        if self.anim_running {
            self.anim_running = false;
            unsafe { KillTimer(self.hwnd, TIMER_ANIM) };
        }
    }

    fn push_toast(&mut self, msg: impl Into<String>, is_error: bool) {
        self.toasts.push(msg, is_error);
        self.ensure_anim();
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

    let title_w = wide("vdisplay-lite — 虚拟显示器与多屏场景控制台");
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

    // Exact DPI-scaled client size.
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
        brand: make_font(dpi, "Microsoft YaHei UI", 16, FW_BOLD),
        section: make_font(dpi, "Microsoft YaHei UI", 14, FW_SEMIBOLD),
        body: make_font(dpi, "Microsoft YaHei UI", 13, FW_NORMAL),
        body_bold: make_font(dpi, "Microsoft YaHei UI", 13, FW_SEMIBOLD),
        small: make_font(dpi, "Microsoft YaHei UI", 11, FW_NORMAL),
        mono: make_font(dpi, "Cascadia Mono", 11, FW_NORMAL),
        mono_bold: make_font(dpi, "Cascadia Mono", 12, FW_SEMIBOLD),
        edit_bg_light: unsafe { CreateSolidBrush(Theme::LIGHT.surface_2.to_colorref()) },
        edit_bg_dark: unsafe { CreateSolidBrush(Theme::DARK.surface_2.to_colorref()) },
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
        save_name: mk_edit("my-layout", false, 558, 468, 152, 22, IDC_EDT_SAVE_NAME, fonts.body),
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
        theme_toggle: DayNightToggle::new(false),
        tabs: SegmentedTabs::new(["场景工作台", "自定义分辨率", "服务与串流"]),
        profiles: ProfileRadioDeck::new(),
        uptime: StatusUptimeCard::new(),
        sw_autostart: StretchySwitch::new(init_auto),
        sw_service: StretchySwitch::new(init_svc == ServiceState::Running),
        toasts: ToastStack::new(),
        hover: None,
        pressed: None,
        focus: FocusZone::None,
        tracking_mouse: false,
        anim_running: false,
        last_frame: Instant::now(),
        reduced_motion: prefers_reduced_motion(),
        hit_rects: Vec::with_capacity(32),
        pending_toast: Arc::new(Mutex::new(None)),
    });

    apply_dwm_dark_mode(hwnd, state.theme_toggle.dark);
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
        if !ptr.is_null() {
            (*ptr).stop_anim();
        }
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
    state.reduced_motion = prefers_reduced_motion();

    state.sw_autostart.set(autostart::is_enabled(), state.reduced_motion);
    state.sw_service.set(state.service_state == ServiceState::Running, state.reduced_motion);

    let sample = if state.status.driver_version.is_none() {
        3
    } else if state.status.ping_failures > 0 {
        2
    } else {
        1
    };
    state.uptime.record_sample(sample);

    // Populate custom modes 0..5
    state.custom_modes = [None; 5];
    for (slot, mode) in custom_modes::list_modes() {
        if (slot as usize) < 5 {
            state.custom_modes[slot as usize] = Some(mode);
        }
    }

    // Build profile radio card items with Industrial/Utilitarian icon badges (zero purple/violet)
    let mut items = Vec::with_capacity(cfg.profiles.len());
    for (key, p) in &cfg.profiles {
        let (icon, c1, c2) = match key.as_str() {
            "desktop" => (Icon::Monitor, Argb::rgb(71, 85, 105), Argb::rgb(51, 65, 85)),
            "tablet-ext" => (Icon::Tablet, Argb::rgb(13, 148, 136), Argb::rgb(2, 132, 199)),
            "debug-dual" => (Icon::DualMonitor, Argb::rgb(2, 132, 199), Argb::rgb(14, 159, 110)),
            "stream-only" => (Icon::Stream, Argb::rgb(217, 119, 6), Argb::rgb(234, 88, 12)),
            _ => (Icon::Monitor, Argb::rgb(15, 118, 110), Argb::rgb(20, 184, 166)),
        };
        items.push(ProfileCardItem {
            key: key.clone(),
            description: p.description.clone(),
            virtual_count: p.virtual_displays.len(),
            hotkey: p.hotkey.clone(),
            icon,
            badge_c1: c1,
            badge_c2: c2,
        });
    }
    state.profiles.items = items;
    state.profiles.active_key = state.status.active_profile.clone();
    if snap_selection || state.profiles.selected >= state.profiles.items.len() {
        state.profiles.snap_to_active();
    }

    unsafe { InvalidateRect(state.hwnd, ptr::null(), 0) };
}

fn spawn_action<F>(state: &mut GuiState, start_toast: &str, op: F)
where
    F: FnOnce(&Backend) -> Result<String, String> + Send + 'static,
{
    if state.busy.swap(true, Ordering::AcqRel) {
        state.push_toast("另一个显示切换操作正在执行，请稍候", false);
        return;
    }
    state.push_toast(start_toast, false);
    let backend = state.backend.clone();
    let busy = state.busy.clone();
    let pending_toast = state.pending_toast.clone();
    let gui_hwnd = state.hwnd as usize;
    let tray_hwnd = state.tray_hwnd as usize;
    let tray_msg = state.tray_refresh_msg;

    std::thread::spawn(move || {
        let outcome = match op(&backend) {
            Ok(msg) => (msg, false),
            Err(err) => (err, true),
        };
        busy.store(false, Ordering::Release);
        *pending_toast.lock().unwrap() = Some(outcome);
        unsafe {
            PostMessageW(gui_hwnd as HWND, WM_GUI_TOAST, 0, 0);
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
        WM_ERASEBKGND => 1, // Double-buffered paint handles background completely (zero flicker)
        WM_PAINT => {
            paint_gui(state);
            0
        }
        WM_CTLCOLOREDIT => {
            let hdc = wparam as HDC;
            let theme = state.theme();
            unsafe {
                SetTextColor(hdc, theme.ink.to_colorref());
                SetBkColor(hdc, theme.surface_2.to_colorref());
            }
            if theme.dark {
                state.fonts.edit_bg_dark as LRESULT
            } else {
                state.fonts.edit_bg_light as LRESULT
            }
        }
        WM_TIMER if wparam == TIMER_ANIM => {
            let now = Instant::now();
            let dt = (now - state.last_frame).as_secs_f32().clamp(0.001, 0.05);
            state.last_frame = now;
            let rm = state.reduced_motion;

            let mut any = false;
            any |= state.theme_toggle.tick(dt, rm);
            any |= state.tabs.tick(dt, rm);
            any |= state.profiles.tick(dt, rm);
            any |= state.sw_autostart.tick(dt, rm);
            any |= state.sw_service.tick(dt, rm);
            any |= state.toasts.tick(dt);
            if state.tabs.selected == 2 {
                any |= state.uptime.tick(dt, rm);
            }

            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            if !any {
                state.stop_anim();
            }
            0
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
        WM_GUI_TOAST => {
            let next = state.pending_toast.lock().unwrap().take();
            if let Some((msg, is_err)) = next {
                state.push_toast(msg, is_err);
            }
            0
        }
        WM_GUI_SET_THEME => {
            let dark = wparam != 0;
            state.theme_toggle.set(dark, state.reduced_motion);
            apply_dwm_dark_mode(hwnd, dark);
            state.ensure_anim();
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            0
        }
        WM_GUI_SELECT_TAB => {
            let idx = (wparam as usize).min(2);
            state.tabs.select(idx, state.reduced_motion);
            state.sync_edit_visibility();
            state.ensure_anim();
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            0
        }
        WM_CLOSE => {
            state.stop_anim();
            unsafe { ShowWindow(hwnd, SW_HIDE) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn hit_test(state: &GuiState, px: f32, py: f32) -> Option<HitId> {
    // Check top-most hit targets first (toast sits above content).
    for &(id, r) in state.hit_rects.iter().rev() {
        if r.contains(px, py) {
            return Some(id);
        }
    }
    None
}

fn handle_keydown(state: &mut GuiState, vk: u16) {
    match vk {
        VK_ESCAPE => {
            state.toasts.dismiss_top();
            unsafe { InvalidateRect(state.hwnd, ptr::null(), 0) };
        }
        VK_TAB => {
            state.focus = match state.focus {
                FocusZone::None => FocusZone::Tabs,
                FocusZone::Tabs => FocusZone::Theme,
                FocusZone::Theme => match state.tabs.selected {
                    0 => FocusZone::Profiles,
                    2 => FocusZone::SwitchAutostart,
                    _ => FocusZone::Tabs,
                },
                FocusZone::Profiles => FocusZone::PrimaryAction,
                FocusZone::PrimaryAction => FocusZone::Tabs,
                FocusZone::SwitchAutostart => FocusZone::SwitchService,
                FocusZone::SwitchService => FocusZone::Tabs,
            };
            unsafe { InvalidateRect(state.hwnd, ptr::null(), 0) };
        }
        VK_LEFT => {
            let prev = (state.tabs.selected + 2) % 3;
            state.tabs.select(prev, state.reduced_motion);
            state.sync_edit_visibility();
            state.focus = FocusZone::Tabs;
            state.ensure_anim();
        }
        VK_RIGHT => {
            let next = (state.tabs.selected + 1) % 3;
            state.tabs.select(next, state.reduced_motion);
            state.sync_edit_visibility();
            state.focus = FocusZone::Tabs;
            state.ensure_anim();
        }
        VK_HOME => {
            state.tabs.select(0, state.reduced_motion);
            state.sync_edit_visibility();
            state.ensure_anim();
        }
        VK_END => {
            state.tabs.select(2, state.reduced_motion);
            state.sync_edit_visibility();
            state.ensure_anim();
        }
        VK_UP if state.tabs.selected == 0 && !state.profiles.items.is_empty() => {
            let n = state.profiles.items.len().min(5);
            let next = (state.profiles.selected + n - 1) % n;
            state.profiles.select(next, state.reduced_motion);
            state.focus = FocusZone::Profiles;
            state.ensure_anim();
        }
        VK_DOWN if state.tabs.selected == 0 && !state.profiles.items.is_empty() => {
            let n = state.profiles.items.len().min(5);
            let next = (state.profiles.selected + 1) % n;
            state.profiles.select(next, state.reduced_motion);
            state.focus = FocusZone::Profiles;
            state.ensure_anim();
        }
        VK_RETURN | VK_SPACE => match state.focus {
            FocusZone::Theme => on_click(state, HitId::ThemeToggle),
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
        HitId::ToastDismiss => {
            state.toasts.dismiss_top();
        }
        HitId::Tab(i) => {
            state.tabs.select(i, state.reduced_motion);
            state.sync_edit_visibility();
            state.focus = FocusZone::Tabs;
            state.ensure_anim();
        }
        HitId::ThemeToggle => {
            let next = !state.theme_toggle.dark;
            state.theme_toggle.set(next, state.reduced_motion);
            apply_dwm_dark_mode(state.hwnd, next);
            state.focus = FocusZone::Theme;
            state.ensure_anim();
        }
        HitId::RefreshTop => {
            refresh_data(state, false);
            state.push_toast("已刷新显示器拓扑与驱动状态", false);
        }
        HitId::ProfileCard(idx) => {
            let already = state.profiles.selected == idx;
            state.profiles.select(idx, state.reduced_motion);
            state.focus = FocusZone::Profiles;
            state.ensure_anim();
            if already {
                on_click(state, HitId::ApplyProfile);
            }
        }
        HitId::ApplyProfile => {
            if let Some(item) = state.profiles.items.get(state.profiles.selected) {
                let name = item.key.clone();
                spawn_action(state, &format!("正在切换到场景「{name}」..."), move |b| b.apply_profile(&name));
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
                state.push_toast("请输入预设名称", true);
                return;
            }
            spawn_action(state, &format!("正在保存布局「{name}」..."), move |b| b.save_current_profile(&name));
        }
        HitId::DeleteProfile => {
            if let Some(item) = state.profiles.items.get(state.profiles.selected) {
                let name = item.key.clone();
                spawn_action(state, &format!("正在删除预设「{name}」..."), move |b| b.delete_profile(&name));
            }
        }
        HitId::OpenConfig => open_path(&state.config_path),
        HitId::ReloadConfig => {
            spawn_action(state, "正在重载 profiles.json 与热键...", |b| b.reload_config());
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
                state.push_toast(format!("已填入模板：{label} ({w}×{h} @{hz}Hz)"), false);
            }
        }
        HitId::ModeSet => handle_mode_set(state),
        HitId::ModeRemove => handle_mode_remove(state),
        HitId::SwitchAutostart => {
            let next = !state.sw_autostart.on;
            match autostart::set_enabled(next) {
                Ok(()) => {
                    state.sw_autostart.set(next, state.reduced_motion);
                    state.push_toast(if next { "已开启开机自动启动" } else { "已关闭开机自动启动" }, false);
                }
                Err(e) => state.push_toast(format!("开机自启设置失败：{e}"), true),
            }
        }
        HitId::SwitchService => {
            let installed = state.service_state != ServiceState::NotInstalled;
            let args = if !installed { "service install --virtual 1 --start" } else { "service uninstall" };
            match shell_elevate_self(args) {
                Ok(()) => {
                    state.sw_service.set(!installed, state.reduced_motion);
                    state.push_toast("已呼出 UAC 执行后台服务操作，完成后请点右上角刷新", false);
                }
                Err(e) => state.push_toast(format!("服务操作取消或失败：{e}"), true),
            }
        }
        HitId::CopyDoCmd => {
            let cmd = format!("\"{}\" profile stream-only", exe_path_str());
            if copy_to_clipboard(state.hwnd, &cmd) {
                state.push_toast("已复制 Sunshine 启动钩子命令", false);
            }
        }
        HitId::CopyUndoCmd => {
            let cmd = format!("\"{}\" profile desktop", exe_path_str());
            if copy_to_clipboard(state.hwnd, &cmd) {
                state.push_toast("已复制 Sunshine 退出钩子命令", false);
            }
        }
        HitId::OpenLog => open_path(&state.log_path),
        HitId::HideTray => {
            state.stop_anim();
            unsafe { ShowWindow(state.hwnd, SW_HIDE) };
        }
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
        state.push_toast("宽度请输入有效整数", true);
        return;
    };
    let Ok(h) = get_edit_text(state.edits.height).parse::<u32>() else {
        state.push_toast("高度请输入有效整数", true);
        return;
    };
    let Ok(hz) = get_edit_text(state.edits.hz).parse::<u32>() else {
        state.push_toast("刷新率请输入有效整数", true);
        return;
    };
    let mode = CustomMode { width: w, height: h, hz };
    if let Err(e) = custom_modes::validate_slot_and_mode(slot, mode) {
        state.push_toast(format!("参数越界：{e}"), true);
        return;
    }
    match custom_modes::set_mode(slot, mode) {
        Ok(()) => {
            refresh_data(state, false);
            state.push_toast(format!("已写入槽位 {slot}：{w}×{h} @{hz}Hz（重插虚拟屏生效）"), false);
        }
        Err(CustomModeError::NeedElevation) => match shell_elevate_self(&format!("custom-mode set {slot} {w} {h} {hz}")) {
            Ok(()) => state.push_toast("已请求管理员 UAC 写入 HKLM，完成后点击刷新", false),
            Err(e) => state.push_toast(format!("提权失败：{e}"), true),
        },
        Err(e) => state.push_toast(format!("写入失败：{e}"), true),
    }
}

fn handle_mode_remove(state: &mut GuiState) {
    let slot = state.selected_slot;
    match custom_modes::remove_mode(slot) {
        Ok(()) => {
            refresh_data(state, false);
            state.push_toast(format!("已清除槽位 {slot}"), false);
        }
        Err(CustomModeError::NeedElevation) => match shell_elevate_self(&format!("custom-mode remove {slot}")) {
            Ok(()) => state.push_toast("已请求管理员 UAC 清除槽位，完成后点击刷新", false),
            Err(e) => state.push_toast(format!("提权失败：{e}"), true),
        },
        Err(e) => state.push_toast(format!("清除失败：{e}"), true),
    }
}

// ---------------------------------------------------------------- Double-Buffered GDI+ Rendering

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
    let theme = state.theme();
    let scale = state.dpi as f32 / 96.0;
    let s = |v: f32| v * scale;
    let r = |x: f32, y: f32, w: f32, h: f32| Rect::new(s(x), s(y), s(w), s(h));

    // Page canvas background
    c.fill_rect(Rect::new(0.0, 0.0, cw as f32, ch as f32), theme.page);

    // ======================== TOP UTILITY HEADER (y: 0..64)
    c.fill_rect(Rect::new(0.0, 0.0, cw as f32, s(64.0)), theme.surface);
    c.draw_line(0.0, s(64.0), cw as f32, s(64.0), 1.0, theme.line);

    // Brand emblem + title + live driver pill
    let brand_ic = r(20.0, 16.0, 32.0, 32.0);
    c.fill_rounded_gradient(brand_ic, s(9.0), theme.accent, theme.accent_2, LinearGradientModeVertical);
    draw_icon(&c, Icon::Monitor, brand_ic.x + brand_ic.w * 0.5, brand_ic.y + brand_ic.h * 0.5, s(18.0), 1.9, Argb::rgb(255, 255, 255));
    c.draw_text("vdisplay-lite", r(60.0, 12.0, 140.0, 22.0), state.fonts.brand, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let drv_ok = state.status.driver_version.is_some();
    let drv_txt = match &state.status.driver_version {
        Some(v) => format!("VDD {v} · 正常"),
        None => "驱动未就绪".into(),
    };
    let drv_col = if drv_ok { theme.mint } else { theme.danger };
    c.fill_circle(s(65.0), s(44.0), s(3.5), drv_col);
    c.draw_text(&drv_txt, r(74.0, 35.0, 140.0, 18.0), state.fonts.mono, drv_col, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    // #416 Jelly Segmented Tabs (centered)
    let tab_r = r(238.0, 13.0, 360.0, 38.0);
    let hover_tab = match state.hover {
        Some(HitId::Tab(i)) => Some(i),
        _ => None,
    };
    state.tabs.draw(&c, tab_r, hover_tab, state.focus == FocusZone::Tabs, state.fonts.body_bold, &theme);
    let tab_w = (tab_r.w - 8.0) / 3.0;
    for i in 0..3 {
        state.hit_rects.push((HitId::Tab(i), Rect::new(tab_r.x + 4.0 + i as f32 * tab_w, tab_r.y, tab_w, tab_r.h)));
    }

    // Refresh button + #447 Day-Night Dark Mode Toggle
    let ref_r = r(704.0, 17.0, 32.0, 30.0);
    draw_button(
        &c,
        ref_r,
        "",
        Some(Icon::Refresh),
        BtnStyle::Secondary,
        state.hover == Some(HitId::RefreshTop),
        state.pressed == Some(HitId::RefreshTop),
        false,
        false,
        state.fonts.body,
        &theme,
    );
    state.hit_rects.push((HitId::RefreshTop, ref_r));

    let dn_r = r(746.0, 17.0, 74.0, 30.0);
    state.theme_toggle.draw(&c, dn_r, state.focus == FocusZone::Theme, &theme);
    state.hit_rects.push((HitId::ThemeToggle, dn_r));

    // ======================== MAIN TAB CONTENT (y: 76..584)
    let dx = state.tabs.panel_offset;
    match state.tabs.selected {
        0 => paint_tab_workspace(state, &c, &theme, dx),
        1 => paint_tab_custom_modes(state, &c, &theme, dx),
        _ => paint_tab_service(state, &c, &theme, dx),
    }

    // ======================== BOTTOM FOOTER BAR (y: 592..640)
    c.fill_rect(Rect::new(0.0, s(592.0), cw as f32, s(48.0)), theme.surface);
    c.draw_line(0.0, s(592.0), cw as f32, s(592.0), 1.0, theme.line);

    let mode_cn = match state.status.mode.as_str() {
        "tray" => "托盘守护",
        "service" => "Session 0 服务",
        other => other,
    };
    let footer_txt = format!(
        "{mode_cn}  ·  虚拟屏 {}/{}  ·  ←/→ 切页  ↑/↓ 选场景  Enter 切换",
        state.status.virtual_count, state.status.max_displays
    );
    c.draw_text(&footer_txt, r(20.0, 602.0, 500.0, 28.0), state.fonts.small, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

    let log_r = r(540.0, 601.0, 88.0, 30.0);
    draw_button(&c, log_r, "运行日志", Some(Icon::Log), BtnStyle::Ghost, state.hover == Some(HitId::OpenLog), state.pressed == Some(HitId::OpenLog), false, false, state.fonts.small, &theme);
    state.hit_rects.push((HitId::OpenLog, log_r));

    let hide_r = r(634.0, 601.0, 94.0, 30.0);
    draw_button(&c, hide_r, "最小化托盘", Some(Icon::Minimize), BtnStyle::Secondary, state.hover == Some(HitId::HideTray), state.pressed == Some(HitId::HideTray), false, false, state.fonts.small, &theme);
    state.hit_rects.push((HitId::HideTray, hide_r));

    let quit_r = r(734.0, 601.0, 86.0, 30.0);
    draw_button(&c, quit_r, "彻底退出", Some(Icon::Power), BtnStyle::Danger, state.hover == Some(HitId::QuitApp), state.pressed == Some(HitId::QuitApp), false, false, state.fonts.small, &theme);
    state.hit_rects.push((HitId::QuitApp, quit_r));

    // ======================== #435 STACKING TOAST OVERLAY
    let toast_r = r(468.0, 526.0, 352.0, 50.0);
    state.toasts.draw(&c, toast_r, state.reduced_motion, state.fonts.body, &theme);
    if state.toasts.hit_test_top(toast_r, toast_r.x + 1.0, toast_r.y + 1.0) {
        state.hit_rects.push((HitId::ToastDismiss, toast_r));
    }

    c.present();
    unsafe { EndPaint(state.hwnd, &mut ps) };
}

// ---------------------------------------------------------------- Tab 0: 场景工作台

fn paint_tab_workspace(state: &mut GuiState, c: &Canvas, theme: &Theme, dx: f32) {
    let scale = state.dpi as f32 / 96.0;
    let s = |v: f32| v * scale;
    let r = |x: f32, y: f32, w: f32, h: f32| Rect::new(s(x + dx), s(y), s(w), s(h));

    // Top Card: Real-time Multi-Monitor Topology Canvas
    let top_card = r(20.0, 76.0, 800.0, 188.0);
    c.draw_card_shadow(top_card, s(16.0), theme.shadow);
    c.fill_rounded(top_card, s(16.0), theme.surface);
    c.stroke_rounded(top_card, s(16.0), 1.0, theme.line);

    c.draw_text("实时多屏拓扑预览", r(36.0, 86.0, 180.0, 22.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let summary = format!("活动 {} 块  ·  Parsec 虚拟 {}/{}", state.displays.len(), state.status.virtual_count, state.status.max_displays);
    c.draw_text(&summary, r(200.0, 87.0, 260.0, 20.0), state.fonts.mono, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    // Legend
    c.fill_circle(s(632.0 + dx), s(97.0), s(4.5), theme.phys_border);
    c.draw_text("物理屏", r(642.0, 87.0, 56.0, 20.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.fill_circle(s(706.0 + dx), s(97.0), s(4.5), theme.virt_border);
    c.draw_text("Parsec 虚拟屏", r(716.0, 87.0, 96.0, 20.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    draw_topology_blueprint(c, r(36.0, 114.0, 768.0, 136.0), &state.displays, &state.fonts, state.dpi, theme);

    // Lower Left: #015 Plan Radio Cards (Profile selector)
    let left_card = r(20.0, 276.0, 502.0, 304.0);
    c.draw_card_shadow(left_card, s(16.0), theme.shadow);
    c.fill_rounded(left_card, s(16.0), theme.surface);
    c.stroke_rounded(left_card, s(16.0), 1.0, theme.line);

    c.draw_text("场景预设", r(36.0, 286.0, 120.0, 22.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.draw_text("单击选中 · 再次点击或按 Enter 切换", r(120.0, 287.0, 380.0, 20.0), state.fonts.small, theme.ink_3, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);

    let deck_area = r(36.0, 316.0, 470.0, 250.0);
    let count = state.profiles.items.len().min(5).max(1);
    let gap = s(8.0);
    let card_h = ((deck_area.h - gap * (count - 1) as f32) / count as f32).clamp(s(44.0), s(56.0));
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
        state.fonts.mono,
        theme,
    );
    for i in 0..state.profiles.items.len().min(5) {
        state.hit_rects.push((HitId::ProfileCard(i), state.profiles.card_rect(deck_area, i, card_h, gap)));
    }

    // Lower Right: Quick Controls & Profile Actions Card
    let right_card = r(534.0, 276.0, 286.0, 304.0);
    c.draw_card_shadow(right_card, s(16.0), theme.shadow);
    c.fill_rounded(right_card, s(16.0), theme.surface);
    c.stroke_rounded(right_card, s(16.0), 1.0, theme.line);

    c.draw_text("快捷控制", r(550.0, 286.0, 140.0, 22.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let apply_r = r(550.0, 316.0, 254.0, 36.0);
    draw_button(c, apply_r, "应用选中场景", Some(Icon::Check), BtnStyle::Primary, state.hover == Some(HitId::ApplyProfile), state.pressed == Some(HitId::ApplyProfile), state.profiles.items.is_empty(), state.focus == FocusZone::PrimaryAction, state.fonts.body_bold, theme);
    state.hit_rects.push((HitId::ApplyProfile, apply_r));

    let add_r = r(550.0, 360.0, 123.0, 32.0);
    let can_add = state.status.virtual_count < state.status.max_displays;
    draw_button(c, add_r, "添加虚拟屏", Some(Icon::Plus), BtnStyle::Secondary, state.hover == Some(HitId::AddVirtual), state.pressed == Some(HitId::AddVirtual), !can_add, false, state.fonts.small, theme);
    if can_add {
        state.hit_rects.push((HitId::AddVirtual, add_r));
    }

    let rem_r = r(681.0, 360.0, 123.0, 32.0);
    let can_rem = state.status.virtual_count > 0;
    draw_button(c, rem_r, "移除虚拟屏", Some(Icon::Minus), BtnStyle::Secondary, state.hover == Some(HitId::RemoveVirtual), state.pressed == Some(HitId::RemoveVirtual), !can_rem, false, state.fonts.small, theme);
    if can_rem {
        state.hit_rects.push((HitId::RemoveVirtual, rem_r));
    }

    let desk_r = r(550.0, 398.0, 254.0, 32.0);
    draw_button(c, desk_r, "恢复纯物理桌面（防黑屏）", Some(Icon::Shield), BtnStyle::Secondary, state.hover == Some(HitId::RestoreDesktop), state.pressed == Some(HitId::RestoreDesktop), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::RestoreDesktop, desk_r));

    // Save current layout block
    c.draw_line(s(550.0 + dx), s(436.0), s(804.0 + dx), s(436.0), 1.0, theme.line);
    c.draw_text("另存当前多屏布局为预设", r(550.0, 442.0, 220.0, 16.0), state.fonts.small, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    // Rounded frame around native EDIT `save_name`
    let edt_frame = r(550.0, 462.0, 168.0, 32.0);
    c.fill_rounded(edt_frame, s(8.0), theme.surface_2);
    c.stroke_rounded(edt_frame, s(8.0), 1.0, theme.line_2);
    let save_r = r(724.0, 462.0, 80.0, 32.0);
    draw_button(c, save_r, "保存", Some(Icon::Save), BtnStyle::Secondary, state.hover == Some(HitId::SaveProfile), state.pressed == Some(HitId::SaveProfile), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::SaveProfile, save_r));

    // Secondary tools row
    let del_r = r(550.0, 504.0, 82.0, 30.0);
    draw_button(c, del_r, "删除", Some(Icon::Trash), BtnStyle::Danger, state.hover == Some(HitId::DeleteProfile), state.pressed == Some(HitId::DeleteProfile), state.profiles.items.is_empty(), false, state.fonts.small, theme);
    state.hit_rects.push((HitId::DeleteProfile, del_r));

    let cfg_r = r(638.0, 504.0, 88.0, 30.0);
    draw_button(c, cfg_r, "配置", Some(Icon::Folder), BtnStyle::Secondary, state.hover == Some(HitId::OpenConfig), state.pressed == Some(HitId::OpenConfig), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::OpenConfig, cfg_r));

    let rel_r = r(732.0, 504.0, 72.0, 30.0);
    draw_button(c, rel_r, "重载", Some(Icon::Refresh), BtnStyle::Secondary, state.hover == Some(HitId::ReloadConfig), state.pressed == Some(HitId::ReloadConfig), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::ReloadConfig, rel_r));

    // Hint at bottom of right card
    c.draw_text("热键可在 profiles.json 中配置", r(550.0, 544.0, 254.0, 24.0), state.fonts.small, theme.ink_3, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
}

fn draw_topology_blueprint(c: &Canvas, area: Rect, displays: &[DisplayInfo], fonts: &Fonts, dpi: i32, theme: &Theme) {
    let s = |v: f32| v * dpi as f32 / 96.0;
    c.fill_rounded(area, s(12.0), theme.surface_2);
    c.stroke_rounded(area, s(12.0), 1.0, theme.line);

    // Subtle precision blueprint dot-grid
    let step = s(18.0).max(12.0);
    let mut gy = area.y + step;
    while gy < area.bottom() - s(6.0) {
        let mut gx = area.x + step;
        while gx < area.right() - s(6.0) {
            c.fill_circle(gx, gy, 1.0, theme.canvas_grid);
            gx += step;
        }
        gy += step;
    }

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

    let pad = s(14.0);
    let aw = (area.w - pad * 2.0).max(1.0);
    let ah = (area.h - pad * 2.0).max(1.0);
    let sw = (max_x - min_x).max(1) as f32;
    let sh = (max_y - min_y).max(1) as f32;
    let scale = (aw / sw).min(ah / sh);

    let ox = area.x + pad + (aw - sw * scale) * 0.5;
    let oy = area.y + pad + (ah - sh * scale) * 0.5;

    for (d, x1, y1, x2, y2) in boxes {
        let mr = Rect::new(
            ox + (x1 - min_x) as f32 * scale + 2.0,
            oy + (y1 - min_y) as f32 * scale + 2.0,
            ((x2 - x1) as f32 * scale - 4.0).max(s(48.0)),
            ((y2 - y1) as f32 * scale - 4.0).max(s(36.0)),
        );
        let (fill, border) = if d.is_parsec { (theme.virt_bg, theme.virt_border) } else { (theme.phys_bg, theme.phys_border) };

        c.draw_card_shadow(mr, s(9.0), theme.shadow);
        c.fill_rounded(mr, s(9.0), fill);
        c.stroke_rounded(mr, s(9.0), if d.primary { 2.0 } else { 1.4 }, border);

        // Primary amber badge pill
        if d.primary && mr.w > s(76.0) {
            let pr = Rect::new(mr.right() - s(40.0), mr.y + s(6.0), s(34.0), s(16.0));
            c.fill_rounded(pr, s(8.0), theme.warn_soft);
            c.draw_text("主屏", pr, fonts.small, theme.warn, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }

        let name = if d.friendly_name.is_empty() { &d.gdi_name } else { &d.friendly_name };
        let dpi_s = d.dpi_scale.map(|v| format!("{v}%")).unwrap_or_else(|| "-".into());
        let rot_s = if d.rotation == 0 { String::new() } else { format!(" · {}°", d.rotation) };
        let mid = mr.y + mr.h * 0.5;

        if mr.w < s(104.0) {
            // Compact portrait-aware stacked readout so narrow vertical screens never clip to "..."
            let short_name = if d.is_parsec { "虚拟屏" } else { name };
            let dim_top = format!("{}", d.width);
            let dim_bot = format!("×{}", d.height);
            let meta = if d.rotation != 0 { format!("{}° {}", d.rotation, dpi_s) } else { format!("{:.0}Hz {}", d.refresh_hz, dpi_s) };
            c.draw_text(short_name, Rect::new(mr.x + 2.0, mid - s(32.0), mr.w - 4.0, s(15.0)), fonts.small, theme.ink, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            c.draw_text(&dim_top, Rect::new(mr.x + 2.0, mid - s(16.0), mr.w - 4.0, s(15.0)), fonts.mono_bold, border, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            c.draw_text(&dim_bot, Rect::new(mr.x + 2.0, mid - s(1.0), mr.w - 4.0, s(15.0)), fonts.mono_bold, border, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            c.draw_text(&meta, Rect::new(mr.x + 2.0, mid + s(15.0), mr.w - 4.0, s(15.0)), fonts.small, theme.ink_3, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        } else {
            let line1 = if d.is_parsec { format!("{name} (虚拟)") } else { name.to_string() };
            let line2 = format!("{}×{} @{:.0}Hz", d.width, d.height, d.refresh_hz);
            let line3 = format!("{dpi_s}{rot_s}  ({},{})", d.x, d.y);
            c.draw_text(&line1, Rect::new(mr.x + 4.0, mid - s(24.0), mr.w - 8.0, s(16.0)), fonts.body_bold, theme.ink, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            c.draw_text(&line2, Rect::new(mr.x + 4.0, mid - s(7.0), mr.w - 8.0, s(16.0)), fonts.mono_bold, border, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            c.draw_text(&line3, Rect::new(mr.x + 4.0, mid + s(10.0), mr.w - 8.0, s(15.0)), fonts.mono, theme.ink_3, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        }
    }
}

// ---------------------------------------------------------------- Tab 1: 自定义分辨率

fn paint_tab_custom_modes(state: &mut GuiState, c: &Canvas, theme: &Theme, dx: f32) {
    let scale = state.dpi as f32 / 96.0;
    let s = |v: f32| v * scale;
    let r = |x: f32, y: f32, w: f32, h: f32| Rect::new(s(x + dx), s(y), s(w), s(h));

    // Left Card: 5-slot registry matrix
    let left_card = r(20.0, 76.0, 444.0, 504.0);
    c.draw_card_shadow(left_card, s(16.0), theme.shadow);
    c.fill_rounded(left_card, s(16.0), theme.surface);
    c.stroke_rounded(left_card, s(16.0), 1.0, theme.line);

    c.draw_text("自定义分辨率槽位 (0 ~ 4)", r(36.0, 90.0, 260.0, 24.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.draw_text(r"HKLM\SOFTWARE\Parsec\vdd", r(36.0, 114.0, 380.0, 18.0), state.fonts.mono, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    for slot in 0..5u8 {
        let row = r(36.0, 146.0 + slot as f32 * 80.0, 412.0, 68.0);
        let selected = state.selected_slot == slot;
        let hovered = state.hover == Some(HitId::ModeSlot(slot));
        let mode = state.custom_modes[slot as usize];

        c.fill_rounded(row, s(14.0), if selected { theme.accent_soft } else { theme.surface_2 });
        c.stroke_rounded(
            row,
            s(14.0),
            if selected { 2.0 } else { 1.0 },
            if selected { theme.accent } else if hovered { theme.line_2 } else { theme.line },
        );

        let pill = Rect::new(row.x + s(14.0), row.y + (row.h - s(28.0)) * 0.5, s(66.0), s(28.0));
        c.fill_rounded(pill, s(8.0), if mode.is_some() { theme.mint_soft } else { theme.surface });
        c.draw_text(&format!("槽位 {slot}"), pill, state.fonts.mono_bold, if mode.is_some() { theme.mint } else { theme.ink_3 }, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

        match mode {
            Some(m) => {
                c.draw_text(&format!("{} × {}", m.width, m.height), Rect::new(pill.right() + s(14.0), row.y + s(12.0), s(190.0), s(22.0)), state.fonts.mono_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                c.draw_text(&format!("刷新率 {} Hz · 已写入注册表", m.hz), Rect::new(pill.right() + s(14.0), row.y + s(36.0), s(240.0), s(18.0)), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            }
            None => {
                c.draw_text("空闲槽位", Rect::new(pill.right() + s(14.0), row.y + s(12.0), s(160.0), s(22.0)), state.fonts.body_bold, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                c.draw_text("点击选中后可在右侧写入自定义模式", Rect::new(pill.right() + s(14.0), row.y + s(36.0), s(270.0), s(18.0)), state.fonts.small, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            }
        }
        state.hit_rects.push((HitId::ModeSlot(slot), row));
    }

    // Right Card: Editor & Quick Presets
    let right_card = r(478.0, 76.0, 342.0, 504.0);
    c.draw_card_shadow(right_card, s(16.0), theme.shadow);
    c.fill_rounded(right_card, s(16.0), theme.surface);
    c.stroke_rounded(right_card, s(16.0), 1.0, theme.line);

    c.draw_text(&format!("编辑槽位 {}", state.selected_slot), r(498.0, 90.0, 200.0, 24.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.draw_text("常用分辨率快捷模板（点击自动填充）", r(498.0, 124.0, 300.0, 18.0), state.fonts.small, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    for (i, &(label, w, h, hz)) in MODE_PRESETS.iter().enumerate() {
        let col = (i % 2) as f32;
        let row_i = (i / 2) as f32;
        let pr = r(498.0 + col * 154.0, 150.0 + row_i * 64.0, 146.0, 54.0);
        let hov = state.hover == Some(HitId::ModePreset(i));
        c.fill_rounded(pr, s(12.0), if hov { theme.accent_soft } else { theme.surface_2 });
        c.stroke_rounded(pr, s(12.0), 1.0, if hov { theme.accent } else { theme.line });
        c.draw_text(label, Rect::new(pr.x + s(10.0), pr.y + s(7.0), pr.w - s(20.0), s(18.0)), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        c.draw_text(&format!("{w}×{h} @{hz}Hz"), Rect::new(pr.x + s(10.0), pr.y + s(27.0), pr.w - s(20.0), s(18.0)), state.fonts.mono, theme.accent, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        state.hit_rects.push((HitId::ModePreset(i), pr));
    }

    c.draw_line(s(498.0 + dx), s(294.0), s(800.0 + dx), s(294.0), 1.0, theme.line);
    c.draw_text("宽 (Width)", r(504.0, 310.0, 96.0, 18.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.draw_text("高 (Height)", r(606.0, 310.0, 96.0, 18.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.draw_text("刷新率 (Hz)", r(708.0, 310.0, 96.0, 18.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    for (x, w) in [(504.0, 96.0), (606.0, 96.0), (708.0, 88.0)] {
        let fr = r(x, 336.0, w, 36.0);
        c.fill_rounded(fr, s(9.0), theme.surface_2);
        c.stroke_rounded(fr, s(9.0), 1.0, theme.line_2);
    }

    let set_r = r(498.0, 394.0, 302.0, 38.0);
    draw_button(c, set_r, "写入当前槽位（需管理员 UAC）", Some(Icon::Save), BtnStyle::Primary, state.hover == Some(HitId::ModeSet), state.pressed == Some(HitId::ModeSet), false, false, state.fonts.body_bold, theme);
    state.hit_rects.push((HitId::ModeSet, set_r));

    let rm_r = r(498.0, 442.0, 302.0, 34.0);
    draw_button(c, rm_r, "清除当前槽位（需管理员 UAC）", Some(Icon::Trash), BtnStyle::Danger, state.hover == Some(HitId::ModeRemove), state.pressed == Some(HitId::ModeRemove), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::ModeRemove, rm_r));

    let tip_r = r(498.0, 496.0, 302.0, 68.0);
    c.fill_rounded(tip_r, s(12.0), theme.surface_2);
    c.draw_text(
        "说明：Parsec VDD 支持最多 5 组自定义模式。\n修改写入 HKLM 注册表后，重新插拔虚拟屏\n或在系统显示设置中即可选择新分辨率。",
        tip_r.inset(s(10.0)),
        state.fonts.small,
        theme.ink_2,
        DT_LEFT | DT_WORDBREAK,
    );
}

// ---------------------------------------------------------------- Tab 2: 服务与串流

fn paint_tab_service(state: &mut GuiState, c: &Canvas, theme: &Theme, dx: f32) {
    let scale = state.dpi as f32 / 96.0;
    let s = |v: f32| v * scale;
    let r = |x: f32, y: f32, w: f32, h: f32| Rect::new(s(x + dx), s(y), s(w), s(h));

    // Top Card: #238 Status & 30-Segment Live Heartbeat Bar
    let drv_ok = state.status.driver_version.is_some();
    let headline = match &state.status.driver_version {
        Some(v) => format!("Parsec VDD {v} · 系统运行正常"),
        None => format!("Parsec VDD 异常：{}", state.status.driver_status),
    };
    let subline = format!(
        "心跳 {} 次 · 失败 {} 次 · 断连自愈 {} 次 · 管道 \\\\.\\pipe\\vdisplay-lite",
        state.status.pings, state.status.ping_failures, state.status.reconnects
    );
    let tag = if state.status.virtual_count > 0 {
        format!("活动 {} 屏", state.status.virtual_count)
    } else {
        "低功耗待机".into()
    };
    state.uptime.draw(
        c,
        r(20.0, 76.0, 800.0, 174.0),
        drv_ok,
        &headline,
        &subline,
        &tag,
        state.fonts.section,
        state.fonts.small,
        state.fonts.mono_bold,
        theme,
    );

    // Lower Left: #013 Stretchy Rubber Switches (Autostart + Session 0 Windows Service)
    let sw_card = r(20.0, 266.0, 392.0, 314.0);
    c.draw_card_shadow(sw_card, s(16.0), theme.shadow);
    c.fill_rounded(sw_card, s(16.0), theme.surface);
    c.stroke_rounded(sw_card, s(16.0), 1.0, theme.line);

    c.draw_text("系统驻留与后台保活", r(36.0, 280.0, 240.0, 24.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    // Row 1: Autostart (#013)
    let row1 = r(36.0, 316.0, 360.0, 108.0);
    c.fill_rounded(row1, s(14.0), theme.surface_2);
    c.stroke_rounded(row1, s(14.0), 1.0, theme.line);
    c.draw_text("开机自动启动", Rect::new(row1.x + s(16.0), row1.y + s(18.0), s(210.0), s(22.0)), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let auto_sub = if state.sw_autostart.on {
        "已开启 · 登录时静默驻留托盘 (--tray)"
    } else {
        "未开启 · 写入 HKCU\\...\\Run 无需管理员"
    };
    c.draw_text(auto_sub, Rect::new(row1.x + s(16.0), row1.y + s(46.0), s(240.0), s(38.0)), state.fonts.small, if state.sw_autostart.on { theme.mint } else { theme.ink_3 }, DT_LEFT | DT_WORDBREAK);
    let sw1_r = Rect::new(row1.right() - s(86.0), row1.y + (row1.h - s(36.0)) * 0.5, s(70.0), s(36.0));
    state.sw_autostart.draw(c, sw1_r, state.focus == FocusZone::SwitchAutostart, theme);
    state.hit_rects.push((HitId::SwitchAutostart, sw1_r));

    // Row 2: Windows Service (#013)
    let row2 = r(36.0, 440.0, 360.0, 122.0);
    c.fill_rounded(row2, s(14.0), theme.surface_2);
    c.stroke_rounded(row2, s(14.0), 1.0, theme.line);
    c.draw_text("Session 0 后台保活服务", Rect::new(row2.x + s(16.0), row2.y + s(16.0), s(220.0), s(22.0)), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let svc_sub = format!(
        "当前状态：{}\n锁屏 / 注销 / 关闭托盘时虚拟屏不掉线\n（切换开关将呼出 UAC 安装或卸载服务）",
        state.service_state
    );
    c.draw_text(&svc_sub, Rect::new(row2.x + s(16.0), row2.y + s(42.0), s(244.0), s(68.0)), state.fonts.small, if state.sw_service.on { theme.mint } else { theme.ink_3 }, DT_LEFT | DT_WORDBREAK);
    let sw2_r = Rect::new(row2.right() - s(86.0), row2.y + (row2.h - s(36.0)) * 0.5, s(70.0), s(36.0));
    state.sw_service.draw(c, sw2_r, state.focus == FocusZone::SwitchService, theme);
    state.hit_rects.push((HitId::SwitchService, sw2_r));

    // Lower Right: Sunshine / Moonlight Stream Hook Generator
    let hook_card = r(426.0, 266.0, 394.0, 314.0);
    c.draw_card_shadow(hook_card, s(16.0), theme.shadow);
    c.fill_rounded(hook_card, s(16.0), theme.surface);
    c.stroke_rounded(hook_card, s(16.0), 1.0, theme.line);

    c.draw_text("Sunshine / Moonlight 串流钩子", r(444.0, 280.0, 340.0, 24.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.draw_text("复制到 Sunshine 应用配置，串流时自动关物理屏并切虚拟屏：", r(444.0, 306.0, 360.0, 18.0), state.fonts.small, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    // Do Command
    c.draw_text("启动前命令（Do Command）", r(444.0, 330.0, 240.0, 18.0), state.fonts.body_bold, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let do_box = r(444.0, 352.0, 276.0, 38.0);
    c.fill_rounded(do_box, s(10.0), theme.surface_2);
    c.stroke_rounded(do_box, s(10.0), 1.0, theme.line);
    c.draw_text("vdisplay-lite.exe profile stream-only", do_box.inset(s(10.0)), state.fonts.mono, theme.accent, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    let copy1 = r(726.0, 352.0, 76.0, 38.0);
    draw_button(c, copy1, "复制", Some(Icon::Copy), BtnStyle::Secondary, state.hover == Some(HitId::CopyDoCmd), state.pressed == Some(HitId::CopyDoCmd), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::CopyDoCmd, copy1));

    // Undo Command
    c.draw_text("退出后命令（Undo Command）", r(444.0, 404.0, 240.0, 18.0), state.fonts.body_bold, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let undo_box = r(444.0, 426.0, 276.0, 38.0);
    c.fill_rounded(undo_box, s(10.0), theme.surface_2);
    c.stroke_rounded(undo_box, s(10.0), 1.0, theme.line);
    c.draw_text("vdisplay-lite.exe profile desktop", undo_box.inset(s(10.0)), state.fonts.mono, theme.mint, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    let copy2 = r(726.0, 426.0, 76.0, 38.0);
    draw_button(c, copy2, "复制", Some(Icon::Copy), BtnStyle::Secondary, state.hover == Some(HitId::CopyUndoCmd), state.pressed == Some(HitId::CopyUndoCmd), false, false, state.fonts.small, theme);
    state.hit_rects.push((HitId::CopyUndoCmd, copy2));

    let note = r(444.0, 478.0, 358.0, 86.0);
    c.fill_rounded(note, s(12.0), theme.surface_2);
    c.draw_text(
        "提示：点击「复制」会自动带上当前 EXE 完整路径。\n托盘或后台服务运行时，钩子经本地管道瞬时生效并返回 0，\n退出串流后自动无损还原物理显示器高刷与缩放。",
        note.inset(s(11.0)),
        state.fonts.small,
        theme.ink_2,
        DT_LEFT | DT_WORDBREAK,
    );
}
