//! Native Win32 Chinese GUI main window with real-time GDI multi-monitor topology canvas,
//! profile management, quick virtual display controls, and HKLM custom resolution editor.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::{mem, ptr};

use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::daemon::service::{self, ServiceState};
use crate::driver::custom_modes::{self, CustomMode, CustomModeError};
use crate::topology::{self, DisplayInfo, desktop_size};
use crate::ui::autostart;
use crate::ui::backend::Backend;
use crate::win::{OwnedIcon, last_error, shell_elevate_self, wide};

const MAIN_WND_CLASS: &str = "vdisplay_lite_main_gui";

pub const WM_GUI_REFRESH: u32 = WM_USER + 40;
const WM_GUI_STATUS_MSG: u32 = WM_USER + 41;

const BASE_CLIENT_W: i32 = 800;
const BASE_CLIENT_H: i32 = 600;

// Control IDs
const IDC_CHK_AUTOSTART: usize = 3001;
const IDC_BTN_SERVICE: usize = 3002;
const IDC_BTN_REFRESH: usize = 3003;
const IDC_LST_PROFILES: usize = 3010;
const IDC_BTN_APPLY_PROFILE: usize = 3011;
const IDC_BTN_DELETE_PROFILE: usize = 3012;
const IDC_BTN_OPEN_CONFIG: usize = 3013;
const IDC_BTN_RELOAD_CONFIG: usize = 3014;
const IDC_EDT_SAVE_NAME: usize = 3015;
const IDC_BTN_SAVE_PROFILE: usize = 3016;
const IDC_BTN_ADD_VIRTUAL: usize = 3020;
const IDC_BTN_REMOVE_VIRTUAL: usize = 3021;
const IDC_BTN_RESTORE_DESKTOP: usize = 3022;
const IDC_CMB_SLOT: usize = 3030;
const IDC_EDT_WIDTH: usize = 3031;
const IDC_EDT_HEIGHT: usize = 3032;
const IDC_EDT_HZ: usize = 3033;
const IDC_BTN_MODE_SET: usize = 3034;
const IDC_BTN_MODE_REMOVE: usize = 3035;
const IDC_BTN_OPEN_LOG: usize = 3040;
const IDC_BTN_HIDE_TRAY: usize = 3041;
const IDC_BTN_QUIT_APP: usize = 3042;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

const COL_BG: COLORREF = rgb(243, 246, 250);
const COL_CARD: COLORREF = rgb(255, 255, 255);
const COL_BORDER: COLORREF = rgb(218, 224, 232);
const COL_TEXT: COLORREF = rgb(24, 32, 44);
const COL_MUTED: COLORREF = rgb(100, 112, 128);
const COL_PHYS_BG: COLORREF = rgb(236, 244, 255);
const COL_PHYS_BORDER: COLORREF = rgb(37, 99, 235);
const COL_VIRT_BG: COLORREF = rgb(232, 250, 242);
const COL_VIRT_BORDER: COLORREF = rgb(16, 156, 102);
const COL_PRIMARY_TAG: COLORREF = rgb(217, 119, 6);
const COL_OK: COLORREF = rgb(16, 156, 102);
const COL_ERR: COLORREF = rgb(214, 48, 49);

struct GdiRes {
    font_title: HFONT,
    font_section: HFONT,
    font_body: HFONT,
    font_small: HFONT,
    brush_bg: HBRUSH,
    brush_card: HBRUSH,
}

impl Drop for GdiRes {
    fn drop(&mut self) {
        unsafe {
            for h in [self.font_title, self.font_section, self.font_body, self.font_small] {
                if !h.is_null() {
                    DeleteObject(h);
                }
            }
            for b in [self.brush_bg, self.brush_card] {
                if !b.is_null() {
                    DeleteObject(b);
                }
            }
        }
    }
}

struct Controls {
    chk_autostart: HWND,
    btn_service: HWND,
    lst_profiles: HWND,
    edt_save_name: HWND,
    btn_add_virt: HWND,
    btn_rem_virt: HWND,
    cmb_slot: HWND,
    edt_w: HWND,
    edt_h: HWND,
    edt_hz: HWND,
    lbl_custom_modes: HWND,
    lbl_footer: HWND,
}

struct GuiState {
    hwnd: HWND,
    tray_hwnd: HWND,
    tray_refresh_msg: u32,
    tray_shutdown_msg: u32,
    backend: Backend,
    busy: Arc<AtomicBool>,
    log_path: PathBuf,
    dpi: i32,
    gdi: GdiRes,
    ctrl: Controls,
    displays: Vec<DisplayInfo>,
    profile_keys: Vec<String>,
    status_line_1: String,
    status_line_2: String,
    driver_ok: bool,
    pending_footer: Arc<Mutex<Option<String>>>,
}

impl GuiState {
    fn s(&self, px: i32) -> i32 {
        (px * self.dpi + 48) / 96
    }
}

fn make_font(dpi: i32, px: i32, weight: u32) -> HFONT {
    let face = wide("Microsoft YaHei UI");
    let h = -((px * dpi + 48) / 96);
    unsafe {
        CreateFontW(
            h,
            0,
            0,
            0,
            weight as i32,
            0,
            0,
            0,
            1, // DEFAULT_CHARSET
            0,
            0,
            CLEARTYPE_QUALITY as u32,
            0,
            face.as_ptr(),
        )
    }
}

/// Create the native Chinese GUI main window (starts visible if `show_initially` is true).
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

    let title_w = wide("vdisplay-lite — 虚拟显示器与多屏场景管理器");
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
    let s = |px: i32| (px * dpi + 48) / 96;

    // Compute exact non-client frame delta so client area equals `s(BASE_CLIENT_W) x s(BASE_CLIENT_H)`.
    let (mut wr, mut cr): (RECT, RECT) = unsafe { (mem::zeroed(), mem::zeroed()) };
    unsafe {
        GetWindowRect(hwnd, &mut wr);
        GetClientRect(hwnd, &mut cr);
    }
    let frame_w = (wr.right - wr.left) - (cr.right - cr.left);
    let frame_h = (wr.bottom - wr.top) - (cr.bottom - cr.top);
    let win_w = s(BASE_CLIENT_W) + frame_w;
    let win_h = s(BASE_CLIENT_H) + frame_h;
    let scr_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let scr_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let x = ((scr_w - win_w) / 2).max(20);
    let y = ((scr_h - win_h) / 2).max(20);
    unsafe { MoveWindow(hwnd, x, y, win_w, win_h, 0) };

    let gdi = GdiRes {
        font_title: make_font(dpi, 15, FW_BOLD),
        font_section: make_font(dpi, 13, FW_SEMIBOLD),
        font_body: make_font(dpi, 13, FW_NORMAL),
        font_small: make_font(dpi, 12, FW_NORMAL),
        brush_bg: unsafe { CreateSolidBrush(COL_BG) },
        brush_card: unsafe { CreateSolidBrush(COL_CARD) },
    };

    let ctrl = build_controls(hwnd, hinst, &gdi, dpi);

    let state = Box::new(GuiState {
        hwnd,
        tray_hwnd,
        tray_refresh_msg,
        tray_shutdown_msg,
        backend,
        busy,
        log_path,
        dpi,
        gdi,
        ctrl,
        displays: Vec::new(),
        profile_keys: Vec::new(),
        status_line_1: String::new(),
        status_line_2: String::new(),
        driver_ok: true,
        pending_footer: Arc::new(Mutex::new(None)),
    });

    let ptr = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        refresh_gui(&mut *ptr);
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

fn create_child(
    parent: HWND,
    hinst: *mut core::ffi::c_void,
    class: &str,
    text: &str,
    ex_style: u32,
    style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: usize,
    font: HFONT,
) -> HWND {
    let cw = wide(class);
    let tw = wide(text);
    let child = unsafe {
        CreateWindowExW(
            ex_style,
            cw.as_ptr(),
            tw.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            x,
            y,
            w,
            h,
            parent,
            id as HMENU,
            hinst,
            ptr::null(),
        )
    };
    if !child.is_null() && !font.is_null() {
        unsafe { SendMessageW(child, WM_SETFONT, font as WPARAM, 1) };
    }
    child
}

fn build_controls(parent: HWND, hinst: *mut core::ffi::c_void, gdi: &GdiRes, dpi: i32) -> Controls {
    let s = |px: i32| (px * dpi + 48) / 96;
    let f = gdi.font_body;
    let fs = gdi.font_small;

    // Top status card right-side controls (Card: x=16..784, y=12..84)
    let chk_autostart = create_child(
        parent,
        hinst,
        "BUTTON",
        "开机自启",
        0,
        (BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
        s(516),
        s(24),
        s(88),
        s(24),
        IDC_CHK_AUTOSTART,
        f,
    );
    let btn_service = create_child(
        parent,
        hinst,
        "BUTTON",
        "安装后台服务",
        0,
        (BS_PUSHBUTTON as u32) | WS_TABSTOP,
        s(608),
        s(22),
        s(108),
        s(28),
        IDC_BTN_SERVICE,
        fs,
    );
    let _btn_refresh = create_child(
        parent,
        hinst,
        "BUTTON",
        "刷新",
        0,
        (BS_PUSHBUTTON as u32) | WS_TABSTOP,
        s(722),
        s(22),
        s(48),
        s(28),
        IDC_BTN_REFRESH,
        fs,
    );

    // Lower Left Card: Profiles (x=16..456, y=286..544)
    let lst_profiles = create_child(
        parent,
        hinst,
        "LISTBOX",
        "",
        WS_EX_CLIENTEDGE,
        (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32 | WS_VSCROLL | WS_TABSTOP,
        s(30),
        s(320),
        s(412),
        s(138),
        IDC_LST_PROFILES,
        fs,
    );
    let _btn_apply = create_child(
        parent,
        hinst,
        "BUTTON",
        "切换选中场景",
        0,
        (BS_DEFPUSHBUTTON as u32) | WS_TABSTOP,
        s(30),
        s(466),
        s(112),
        s(30),
        IDC_BTN_APPLY_PROFILE,
        f,
    );
    let _btn_del = create_child(
        parent,
        hinst,
        "BUTTON",
        "删除预设",
        0,
        (BS_PUSHBUTTON as u32) | WS_TABSTOP,
        s(148),
        s(466),
        s(86),
        s(30),
        IDC_BTN_DELETE_PROFILE,
        fs,
    );
    let _btn_open_cfg = create_child(
        parent,
        hinst,
        "BUTTON",
        "打开配置",
        0,
        (BS_PUSHBUTTON as u32) | WS_TABSTOP,
        s(240),
        s(466),
        s(98),
        s(30),
        IDC_BTN_OPEN_CONFIG,
        fs,
    );
    let _btn_reload = create_child(
        parent,
        hinst,
        "BUTTON",
        "重载配置",
        0,
        (BS_PUSHBUTTON as u32) | WS_TABSTOP,
        s(344),
        s(466),
        s(98),
        s(30),
        IDC_BTN_RELOAD_CONFIG,
        fs,
    );

    let _lbl_save = create_child(parent, hinst, "STATIC", "另存当前布局：", 0, 0, s(30), s(508), s(100), s(22), 0, fs);
    let edt_save_name = create_child(
        parent,
        hinst,
        "EDIT",
        "my-layout",
        WS_EX_CLIENTEDGE,
        (ES_AUTOHSCROLL as u32) | WS_TABSTOP,
        s(132),
        s(504),
        s(206),
        s(26),
        IDC_EDT_SAVE_NAME,
        f,
    );
    let _btn_save = create_child(
        parent,
        hinst,
        "BUTTON",
        "保存为预设",
        0,
        (BS_PUSHBUTTON as u32) | WS_TABSTOP,
        s(344),
        s(503),
        s(98),
        s(28),
        IDC_BTN_SAVE_PROFILE,
        fs,
    );

    // Lower Right Card: Quick Controls + Custom Modes (x=470..784, y=286..544)
    let btn_add_virt = create_child(
        parent,
        hinst,
        "BUTTON",
        "+ 添加虚拟屏",
        0,
        (BS_PUSHBUTTON as u32) | WS_TABSTOP,
        s(484),
        s(320),
        s(144),
        s(30),
        IDC_BTN_ADD_VIRTUAL,
        f,
    );
    let btn_rem_virt = create_child(
        parent,
        hinst,
        "BUTTON",
        "- 移除虚拟屏",
        0,
        (BS_PUSHBUTTON as u32) | WS_TABSTOP,
        s(636),
        s(320),
        s(134),
        s(30),
        IDC_BTN_REMOVE_VIRTUAL,
        f,
    );
    let _btn_restore = create_child(
        parent,
        hinst,
        "BUTTON",
        "恢复纯物理桌面（防黑屏）",
        0,
        (BS_PUSHBUTTON as u32) | WS_TABSTOP,
        s(484),
        s(358),
        s(286),
        s(30),
        IDC_BTN_RESTORE_DESKTOP,
        f,
    );

    let lbl_custom_modes = create_child(
        parent,
        hinst,
        "STATIC",
        "自定义槽位：加载中...",
        0,
        0,
        s(484),
        s(422),
        s(286),
        s(38),
        0,
        fs,
    );

    let _l_slot = create_child(parent, hinst, "STATIC", "槽位", 0, 0, s(484), s(469), s(30), s(20), 0, fs);
    let cmb_slot = create_child(
        parent,
        hinst,
        "COMBOBOX",
        "",
        0,
        (CBS_DROPDOWNLIST as u32) | WS_VSCROLL | WS_TABSTOP,
        s(516),
        s(465),
        s(46),
        s(140),
        IDC_CMB_SLOT,
        fs,
    );
    for slot in 0..5 {
        let txt = wide(&slot.to_string());
        unsafe { SendMessageW(cmb_slot, CB_ADDSTRING, 0, txt.as_ptr() as LPARAM) };
    }
    unsafe { SendMessageW(cmb_slot, CB_SETCURSEL, 0, 0) };

    let edt_w = create_child(
        parent,
        hinst,
        "EDIT",
        "2560",
        WS_EX_CLIENTEDGE,
        (ES_NUMBER as u32) | WS_TABSTOP,
        s(568),
        s(465),
        s(58),
        s(25),
        IDC_EDT_WIDTH,
        fs,
    );
    let _l_x = create_child(parent, hinst, "STATIC", "×", 0, 0, s(629), s(468), s(12), s(20), 0, fs);
    let edt_h = create_child(
        parent,
        hinst,
        "EDIT",
        "1600",
        WS_EX_CLIENTEDGE,
        (ES_NUMBER as u32) | WS_TABSTOP,
        s(642),
        s(465),
        s(58),
        s(25),
        IDC_EDT_HEIGHT,
        fs,
    );
    let _l_at = create_child(parent, hinst, "STATIC", "@", 0, 0, s(703), s(468), s(14), s(20), 0, fs);
    let edt_hz = create_child(
        parent,
        hinst,
        "EDIT",
        "120",
        WS_EX_CLIENTEDGE,
        (ES_NUMBER as u32) | WS_TABSTOP,
        s(718),
        s(465),
        s(52),
        s(25),
        IDC_EDT_HZ,
        fs,
    );

    let _btn_set_mode = create_child(
        parent,
        hinst,
        "BUTTON",
        "写入槽位 (管理员)",
        0,
        (BS_PUSHBUTTON as u32) | WS_TABSTOP,
        s(484),
        s(502),
        s(140),
        s(28),
        IDC_BTN_MODE_SET,
        fs,
    );
    let _btn_rm_mode = create_child(
        parent,
        hinst,
        "BUTTON",
        "清除槽位 (管理员)",
        0,
        (BS_PUSHBUTTON as u32) | WS_TABSTOP,
        s(630),
        s(502),
        s(140),
        s(28),
        IDC_BTN_MODE_REMOVE,
        fs,
    );

    // Bottom footer bar (y=556..588)
    let lbl_footer = create_child(
        parent,
        hinst,
        "STATIC",
        "就绪 · 关闭窗口将最小化到系统托盘",
        0,
        0,
        s(18),
        s(562),
        s(494),
        s(22),
        0,
        fs,
    );
    let _btn_log = create_child(
        parent,
        hinst,
        "BUTTON",
        "打开日志",
        0,
        (BS_PUSHBUTTON as u32) | WS_TABSTOP,
        s(520),
        s(556),
        s(82),
        s(28),
        IDC_BTN_OPEN_LOG,
        fs,
    );
    let _btn_hide = create_child(
        parent,
        hinst,
        "BUTTON",
        "隐藏到托盘",
        0,
        (BS_PUSHBUTTON as u32) | WS_TABSTOP,
        s(608),
        s(556),
        s(86),
        s(28),
        IDC_BTN_HIDE_TRAY,
        fs,
    );
    let _btn_quit = create_child(
        parent,
        hinst,
        "BUTTON",
        "彻底退出",
        0,
        (BS_PUSHBUTTON as u32) | WS_TABSTOP,
        s(700),
        s(556),
        s(84),
        s(28),
        IDC_BTN_QUIT_APP,
        fs,
    );

    Controls {
        chk_autostart,
        btn_service,
        lst_profiles,
        edt_save_name,
        btn_add_virt,
        btn_rem_virt,
        cmb_slot,
        edt_w,
        edt_h,
        edt_hz,
        lbl_custom_modes,
        lbl_footer,
    }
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

fn set_text(hwnd: HWND, text: &str) {
    let w = wide(text);
    unsafe { SetWindowTextW(hwnd, w.as_ptr()) };
}

fn refresh_gui(state: &mut GuiState) {
    let st = state.backend.status();
    let (cfg, _) = state.backend.config_snapshot();
    state.displays = topology::active_displays().unwrap_or_default();

    let mode_cn = match st.mode.as_str() {
        "tray" => "托盘内嵌守护",
        "service" => "Session 0 后台服务",
        other => other,
    };
    state.driver_ok = st.driver_version.is_some();
    state.status_line_1 = match &st.driver_version {
        Some(v) => format!("Parsec VDD {v} · 驱动正常（{mode_cn}）"),
        None => format!("Parsec VDD 异常：{}（{mode_cn}）", st.driver_status),
    };
    let prof_label = st.active_profile.as_deref().unwrap_or("自定义布局");
    state.status_line_2 = format!(
        "当前场景：{prof_label}   |   虚拟屏：{} / {}   |   活动显示器：{} 块   |   心跳：{} 次",
        st.virtual_count,
        st.max_displays,
        state.displays.len(),
        st.pings
    );

    // Sync autostart checkbox
    let checked = if autostart::is_enabled() { 1usize } else { 0usize };
    unsafe { SendMessageW(state.ctrl.chk_autostart, BM_SETCHECK, checked, 0) };

    // Sync service button label
    let svc_label = match service::query_status().unwrap_or(ServiceState::NotInstalled) {
        ServiceState::NotInstalled => "安装后台服务",
        ServiceState::Running => "卸载服务(运行中)",
        _ => "卸载后台服务",
    };
    set_text(state.ctrl.btn_service, svc_label);

    // Sync virtual add/remove button text
    set_text(state.ctrl.btn_add_virt, &format!("+ 添加虚拟屏 ({}/{})", st.virtual_count, st.max_displays));
    set_text(state.ctrl.btn_rem_virt, "- 移除虚拟屏");

    // Populate profile list while keeping selection
    let prev_sel = unsafe { SendMessageW(state.ctrl.lst_profiles, LB_GETCURSEL, 0, 0) };
    let prev_key = if prev_sel >= 0 { state.profile_keys.get(prev_sel as usize).cloned() } else { None };
    unsafe { SendMessageW(state.ctrl.lst_profiles, LB_RESETCONTENT, 0, 0) };
    state.profile_keys.clear();

    let mut new_sel: isize = 0;
    for (idx, (name, p)) in cfg.profiles.iter().enumerate() {
        let active_mark = if st.active_profile.as_deref() == Some(name.as_str()) { "● " } else { "   " };
        let hk = p.hotkey.as_deref().filter(|s| !s.is_empty()).map(|k| format!(" [{k}]")).unwrap_or_default();
        let line = format!("{active_mark}{name}（{}虚拟屏）{hk} — {}", p.virtual_displays.len(), p.description);
        let w = wide(&line);
        unsafe { SendMessageW(state.ctrl.lst_profiles, LB_ADDSTRING, 0, w.as_ptr() as LPARAM) };
        if prev_key.as_deref() == Some(name.as_str())
            || (prev_key.is_none() && st.active_profile.as_deref() == Some(name.as_str()))
        {
            new_sel = idx as isize;
        }
        state.profile_keys.push(name.clone());
    }
    if !state.profile_keys.is_empty() {
        unsafe { SendMessageW(state.ctrl.lst_profiles, LB_SETCURSEL, new_sel as WPARAM, 0) };
    }

    // Refresh custom modes summary
    let modes = custom_modes::list_modes();
    let mode_text = if modes.is_empty() {
        "已配置槽位：无（共支持 0~4 共 5 组自定义分辨率，写入需管理员）".to_string()
    } else {
        let parts: Vec<String> = modes.iter().map(|(s, m)| format!("[{s}] {}×{}@{}Hz", m.width, m.height, m.hz)).collect();
        format!("已配置：{}", parts.join("  "))
    };
    set_text(state.ctrl.lbl_custom_modes, &mode_text);

    unsafe { InvalidateRect(state.hwnd, ptr::null(), 1) };
}

fn spawn_gui_action<F>(state: &GuiState, start_msg: &str, op: F)
where
    F: FnOnce(&Backend) -> Result<String, String> + Send + 'static,
{
    if state.busy.swap(true, Ordering::AcqRel) {
        set_text(state.ctrl.lbl_footer, "另一个显示切换操作正在执行，请稍候...");
        return;
    }
    set_text(state.ctrl.lbl_footer, start_msg);
    let backend = state.backend.clone();
    let busy = state.busy.clone();
    let footer = state.pending_footer.clone();
    let gui_hwnd = state.hwnd as usize;
    let tray_hwnd = state.tray_hwnd as usize;
    let tray_msg = state.tray_refresh_msg;

    std::thread::spawn(move || {
        let msg = match op(&backend) {
            Ok(ok) => format!("完成：{ok}"),
            Err(err) => format!("失败：{err}"),
        };
        busy.store(false, Ordering::Release);
        *footer.lock().unwrap() = Some(msg);
        unsafe {
            PostMessageW(gui_hwnd as HWND, WM_GUI_STATUS_MSG, 0, 0);
            PostMessageW(gui_hwnd as HWND, WM_GUI_REFRESH, 0, 0);
            if tray_hwnd != 0 {
                PostMessageW(tray_hwnd as HWND, tray_msg, 0, 0);
            }
        }
    });
}

fn selected_profile(state: &GuiState) -> Option<String> {
    let idx = unsafe { SendMessageW(state.ctrl.lst_profiles, LB_GETCURSEL, 0, 0) };
    if idx >= 0 { state.profile_keys.get(idx as usize).cloned() } else { None }
}

unsafe extern "system" fn gui_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut GuiState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &mut *ptr };

    match msg {
        WM_PAINT => {
            paint_window(state);
            0
        }
        WM_CTLCOLORSTATIC => {
            let hdc = wparam as HDC;
            let ctrl_hwnd = lparam as HWND;
            unsafe {
                SetBkMode(hdc, TRANSPARENT as i32);
                SetTextColor(hdc, COL_TEXT);
                if ctrl_hwnd == state.ctrl.lbl_footer {
                    SetTextColor(hdc, COL_MUTED);
                    return state.gdi.brush_bg as LRESULT;
                }
                if ctrl_hwnd == state.ctrl.lbl_custom_modes {
                    SetTextColor(hdc, COL_MUTED);
                }
            }
            state.gdi.brush_card as LRESULT
        }
        WM_GUI_REFRESH => {
            refresh_gui(state);
            0
        }
        WM_GUI_STATUS_MSG => {
            if let Some(m) = state.pending_footer.lock().unwrap().take() {
                set_text(state.ctrl.lbl_footer, &m);
            }
            0
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as usize;
            let code = ((wparam >> 16) & 0xFFFF) as u32;
            handle_command(state, id, code);
            0
        }
        WM_CLOSE => {
            // Closing the window hides it to the system tray instead of killing virtual displays.
            unsafe { ShowWindow(hwnd, SW_HIDE) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn handle_command(state: &mut GuiState, id: usize, code: u32) {
    match id {
        IDC_BTN_REFRESH => {
            refresh_gui(state);
            set_text(state.ctrl.lbl_footer, "已刷新显示器拓扑与状态");
        }
        IDC_CHK_AUTOSTART => {
            let checked = unsafe { SendMessageW(state.ctrl.chk_autostart, BM_GETCHECK, 0, 0) } != 0;
            match autostart::set_enabled(checked) {
                Ok(()) => set_text(state.ctrl.lbl_footer, if checked { "已开启开机自启" } else { "已关闭开机自启" }),
                Err(e) => {
                    set_text(state.ctrl.lbl_footer, &format!("设置开机自启失败：{e}"));
                    refresh_gui(state);
                }
            }
        }
        IDC_BTN_SERVICE => {
            let svc = service::query_status().unwrap_or(ServiceState::NotInstalled);
            let args = if svc == ServiceState::NotInstalled {
                "service install --virtual 1 --start"
            } else {
                "service uninstall"
            };
            match shell_elevate_self(args) {
                Ok(()) => set_text(state.ctrl.lbl_footer, "已请求 UAC 管理员权限执行服务操作，完成后请点击「刷新」"),
                Err(e) => set_text(state.ctrl.lbl_footer, &format!("服务操作取消或失败：{e}")),
            }
        }
        IDC_LST_PROFILES if code == LBN_DBLCLK => {
            if let Some(name) = selected_profile(state) {
                spawn_gui_action(state, &format!("正在切换到场景「{name}」..."), move |b| b.apply_profile(&name));
            }
        }
        IDC_BTN_APPLY_PROFILE => {
            if let Some(name) = selected_profile(state) {
                spawn_gui_action(state, &format!("正在切换到场景「{name}」..."), move |b| b.apply_profile(&name));
            }
        }
        IDC_BTN_DELETE_PROFILE => {
            if let Some(name) = selected_profile(state) {
                spawn_gui_action(state, &format!("正在删除预设「{name}」..."), move |b| b.delete_profile(&name));
            }
        }
        IDC_BTN_OPEN_CONFIG => {
            let (_, cfg_path) = state.backend.config_snapshot();
            open_path(&cfg_path);
        }
        IDC_BTN_RELOAD_CONFIG => {
            spawn_gui_action(state, "正在重载配置文件与全局热键...", |b| b.reload_config());
        }
        IDC_BTN_SAVE_PROFILE => {
            let name = get_edit_text(state.ctrl.edt_save_name);
            if name.is_empty() {
                set_text(state.ctrl.lbl_footer, "请输入要保存的场景预设名称");
                return;
            }
            spawn_gui_action(state, &format!("正在保存当前布局为「{name}」..."), move |b| {
                b.save_current_profile(&name)
            });
        }
        IDC_BTN_ADD_VIRTUAL => {
            spawn_gui_action(state, "正在插入 1 块虚拟显示器...", |b| b.add_virtual());
        }
        IDC_BTN_REMOVE_VIRTUAL => {
            spawn_gui_action(state, "正在移除 1 块虚拟显示器...", |b| b.remove_virtual());
        }
        IDC_BTN_RESTORE_DESKTOP => {
            spawn_gui_action(state, "正在恢复纯物理显示器桌面...", |b| b.restore_desktop());
        }
        IDC_BTN_MODE_SET => handle_custom_mode_set(state),
        IDC_BTN_MODE_REMOVE => handle_custom_mode_remove(state),
        IDC_BTN_OPEN_LOG => open_path(&state.log_path),
        IDC_BTN_HIDE_TRAY => unsafe {
            ShowWindow(state.hwnd, SW_HIDE);
        },
        IDC_BTN_QUIT_APP => unsafe {
            PostMessageW(state.tray_hwnd, state.tray_shutdown_msg, 0, 0);
        },
        _ => {}
    }
}

fn handle_custom_mode_set(state: &mut GuiState) {
    let slot = unsafe { SendMessageW(state.ctrl.cmb_slot, CB_GETCURSEL, 0, 0) }.clamp(0, 4) as u8;
    let Ok(w) = get_edit_text(state.ctrl.edt_w).parse::<u32>() else {
        set_text(state.ctrl.lbl_footer, "宽度请输入有效正整数");
        return;
    };
    let Ok(h) = get_edit_text(state.ctrl.edt_h).parse::<u32>() else {
        set_text(state.ctrl.lbl_footer, "高度请输入有效正整数");
        return;
    };
    let Ok(hz) = get_edit_text(state.ctrl.edt_hz).parse::<u32>() else {
        set_text(state.ctrl.lbl_footer, "刷新率请输入有效正整数");
        return;
    };
    let mode = CustomMode { width: w, height: h, hz };
    if let Err(e) = custom_modes::validate_slot_and_mode(slot, mode) {
        set_text(state.ctrl.lbl_footer, &format!("参数无效：{e}"));
        return;
    }
    match custom_modes::set_mode(slot, mode) {
        Ok(()) => {
            refresh_gui(state);
            set_text(state.ctrl.lbl_footer, &format!("已写入槽位 {slot}：{w}×{h} @{hz}Hz（重插虚拟屏生效）"));
        }
        Err(CustomModeError::NeedElevation) => {
            let args = format!("custom-mode set {slot} {w} {h} {hz}");
            match shell_elevate_self(&args) {
                Ok(()) => set_text(state.ctrl.lbl_footer, "已弹出 UAC 提权写入注册表，确认后点击「刷新」查看"),
                Err(e) => set_text(state.ctrl.lbl_footer, &format!("提权失败：{e}")),
            }
        }
        Err(e) => set_text(state.ctrl.lbl_footer, &format!("写入失败：{e}")),
    }
}

fn handle_custom_mode_remove(state: &mut GuiState) {
    let slot = unsafe { SendMessageW(state.ctrl.cmb_slot, CB_GETCURSEL, 0, 0) }.clamp(0, 4) as u8;
    match custom_modes::remove_mode(slot) {
        Ok(()) => {
            refresh_gui(state);
            set_text(state.ctrl.lbl_footer, &format!("已清除槽位 {slot}"));
        }
        Err(CustomModeError::NeedElevation) => {
            match shell_elevate_self(&format!("custom-mode remove {slot}")) {
                Ok(()) => set_text(state.ctrl.lbl_footer, "已弹出 UAC 提权清除槽位，确认后点击「刷新」查看"),
                Err(e) => set_text(state.ctrl.lbl_footer, &format!("提权失败：{e}")),
            }
        }
        Err(e) => set_text(state.ctrl.lbl_footer, &format!("清除失败：{e}")),
    }
}

fn open_path(path: &PathBuf) {
    let op = wide("open");
    let f = wide(&path.to_string_lossy());
    unsafe { ShellExecuteW(ptr::null_mut(), op.as_ptr(), f.as_ptr(), ptr::null(), ptr::null(), SW_SHOWNORMAL) };
}

// ---------------------------------------------------------------- GDI Card & Live Topology Renderer

fn paint_window(state: &GuiState) {
    let mut ps: PAINTSTRUCT = unsafe { mem::zeroed() };
    let hdc = unsafe { BeginPaint(state.hwnd, &mut ps) };
    if hdc.is_null() {
        return;
    }

    let mut client: RECT = unsafe { mem::zeroed() };
    unsafe {
        GetClientRect(state.hwnd, &mut client);
        FillRect(hdc, &client, state.gdi.brush_bg);
        SetBkMode(hdc, TRANSPARENT as i32);
    }

    let s = |px: i32| state.s(px);

    // Card 1: Top status header
    draw_card(hdc, s(16), s(12), s(784), s(84), state.gdi.brush_card, s(10));
    let dot_col = if state.driver_ok { COL_OK } else { COL_ERR };
    draw_dot(hdc, s(32), s(28), s(10), dot_col);
    draw_text_rect(hdc, &state.status_line_1, s(48), s(22), s(506), s(46), state.gdi.font_title, COL_TEXT, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
    draw_text_rect(hdc, &state.status_line_2, s(30), s(52), s(768), s(76), state.gdi.font_small, COL_MUTED, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);

    // Card 2: Real-time Multi-Monitor Topology Canvas
    draw_card(hdc, s(16), s(96), s(784), s(274), state.gdi.brush_card, s(10));
    draw_text_rect(hdc, "实时多屏拓扑预览", s(30), s(104), s(260), s(126), state.gdi.font_section, COL_TEXT, DT_LEFT | DT_SINGLELINE | DT_VCENTER);
    draw_legend(hdc, s(560), s(106), s(10), state.gdi.font_small);
    let canvas = RECT { left: s(30), top: s(132), right: s(770), bottom: s(262) };
    draw_topology_canvas(hdc, canvas, &state.displays, &state.gdi, state.dpi);

    // Card 3: Lower Left — Profiles
    draw_card(hdc, s(16), s(286), s(456), s(544), state.gdi.brush_card, s(10));
    draw_text_rect(hdc, "场景预设（双击即可切换）", s(30), s(294), s(440), s(316), state.gdi.font_section, COL_TEXT, DT_LEFT | DT_SINGLELINE | DT_VCENTER);

    // Card 4: Lower Right — Quick Controls + Custom Modes
    draw_card(hdc, s(470), s(286), s(784), s(544), state.gdi.brush_card, s(10));
    draw_text_rect(hdc, "虚拟屏快捷控制", s(484), s(294), s(770), s(316), state.gdi.font_section, COL_TEXT, DT_LEFT | DT_SINGLELINE | DT_VCENTER);
    draw_text_rect(hdc, "自定义分辨率（HKLM 0~4 槽位）", s(484), s(398), s(770), s(418), state.gdi.font_section, COL_TEXT, DT_LEFT | DT_SINGLELINE | DT_VCENTER);

    unsafe { EndPaint(state.hwnd, &ps) };
}

fn draw_card(hdc: HDC, l: i32, t: i32, r: i32, b: i32, fill: HBRUSH, radius: i32) {
    unsafe {
        let pen = CreatePen(PS_SOLID, 1, COL_BORDER);
        let old_p = SelectObject(hdc, pen);
        let old_b = SelectObject(hdc, fill);
        RoundRect(hdc, l, t, r, b, radius, radius);
        SelectObject(hdc, old_p);
        SelectObject(hdc, old_b);
        DeleteObject(pen);
    }
}

fn draw_dot(hdc: HDC, x: i32, y: i32, d: i32, col: COLORREF) {
    unsafe {
        let br = CreateSolidBrush(col);
        let pen = CreatePen(PS_SOLID, 1, col);
        let op = SelectObject(hdc, pen);
        let ob = SelectObject(hdc, br);
        RoundRect(hdc, x, y, x + d, y + d, d, d);
        SelectObject(hdc, op);
        SelectObject(hdc, ob);
        DeleteObject(br);
        DeleteObject(pen);
    }
}

fn draw_legend(hdc: HDC, x: i32, y: i32, d: i32, font: HFONT) {
    draw_dot(hdc, x, y + d / 2, d, COL_PHYS_BORDER);
    draw_text_rect(hdc, "物理屏", x + d + 6, y, x + d + 62, y + d * 2, font, COL_MUTED, DT_LEFT | DT_SINGLELINE | DT_VCENTER);
    draw_dot(hdc, x + 76, y + d / 2, d, COL_VIRT_BORDER);
    draw_text_rect(hdc, "Parsec 虚拟屏", x + 76 + d + 6, y, x + 230, y + d * 2, font, COL_MUTED, DT_LEFT | DT_SINGLELINE | DT_VCENTER);
}

fn draw_text_rect(hdc: HDC, text: &str, l: i32, t: i32, r: i32, b: i32, font: HFONT, col: COLORREF, flags: u32) {
    let w = wide(text);
    let mut rc = RECT { left: l, top: t, right: r, bottom: b };
    unsafe {
        let old_f = SelectObject(hdc, font);
        SetTextColor(hdc, col);
        DrawTextW(hdc, w.as_ptr(), -1, &mut rc, flags);
        SelectObject(hdc, old_f);
    }
}

fn draw_topology_canvas(hdc: HDC, area: RECT, displays: &[DisplayInfo], gdi: &GdiRes, dpi: i32) {
    // Subtle inner canvas backdrop
    unsafe {
        let bg = CreateSolidBrush(rgb(248, 250, 253));
        let pen = CreatePen(PS_SOLID, 1, rgb(228, 233, 240));
        let op = SelectObject(hdc, pen);
        let ob = SelectObject(hdc, bg);
        RoundRect(hdc, area.left, area.top, area.right, area.bottom, 8, 8);
        SelectObject(hdc, op);
        SelectObject(hdc, ob);
        DeleteObject(bg);
        DeleteObject(pen);
    }

    if displays.is_empty() {
        draw_text_rect(hdc, "未检测到活动显示器", area.left, area.top, area.right, area.bottom, gdi.font_body, COL_MUTED, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        return;
    }

    // Compute union bounding box of all active displays in desktop coordinates.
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

    let pad = (12 * dpi + 48) / 96;
    let avail_w = (area.right - area.left - pad * 2).max(1) as f64;
    let avail_h = (area.bottom - area.top - pad * 2).max(1) as f64;
    let span_w = (max_x - min_x).max(1) as f64;
    let span_h = (max_y - min_y).max(1) as f64;
    let scale = (avail_w / span_w).min(avail_h / span_h);

    let drawn_w = span_w * scale;
    let drawn_h = span_h * scale;
    let off_x = area.left as f64 + pad as f64 + (avail_w - drawn_w) / 2.0;
    let off_y = area.top as f64 + pad as f64 + (avail_h - drawn_h) / 2.0;

    for (d, x1, y1, x2, y2) in boxes {
        let rl = (off_x + (x1 - min_x) as f64 * scale).round() as i32 + 2;
        let rt = (off_y + (y1 - min_y) as f64 * scale).round() as i32 + 2;
        let rr = (off_x + (x2 - min_x) as f64 * scale).round() as i32 - 2;
        let rb = (off_y + (y2 - min_y) as f64 * scale).round() as i32 - 2;

        let (fill_col, border_col) = if d.is_parsec { (COL_VIRT_BG, COL_VIRT_BORDER) } else { (COL_PHYS_BG, COL_PHYS_BORDER) };
        unsafe {
            let br = CreateSolidBrush(fill_col);
            let pen = CreatePen(PS_SOLID, if d.primary { 2 } else { 1 }, border_col);
            let op = SelectObject(hdc, pen);
            let ob = SelectObject(hdc, br);
            RoundRect(hdc, rl, rt, rr, rb, 8, 8);
            SelectObject(hdc, op);
            SelectObject(hdc, ob);
            DeleteObject(br);
            DeleteObject(pen);
        }

        let name = if d.friendly_name.is_empty() { &d.gdi_name } else { &d.friendly_name };
        let title = if d.primary {
            format!("{name} [主屏]")
        } else if d.is_parsec {
            format!("{name} (虚拟)")
        } else {
            name.to_string()
        };
        let dpi_txt = d.dpi_scale.map(|v| format!("{v}%")).unwrap_or_else(|| "-".into());
        let rot_txt = if d.rotation == 0 { String::new() } else { format!(" · {}°", d.rotation) };
        let detail = format!("{title}\n{}×{} @{:.0}Hz\n{dpi_txt}{rot_txt}", d.width, d.height, d.refresh_hz);

        let text_col = if d.primary { COL_PRIMARY_TAG } else { COL_TEXT };
        let mid_y = (rt + rb) / 2;
        let box_h = (rb - rt).max(1);
        let pad_v = (box_h / 6).min(12);
        let _ = mid_y;
        draw_text_rect(
            hdc,
            &detail,
            rl + 4,
            rt + pad_v,
            rr - 4,
            rb - 4,
            gdi.font_small,
            text_col,
            DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS,
        );
    }
}
