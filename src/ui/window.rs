//! Light-only, calm, high-legibility Chinese GUI console for vdisplay-lite.
//!
//! Navigation structure:
//! * Tab 0 (`场景工作台`): Live proportional Multi-Monitor Topology (click any virtual display
//!   to live-tune its resolution/Hz/rotation/DPI/position), scrollable Profile Deck, and quick
//!   Add/Remove virtual display actions that auto-activate in Windows CCD.
//! * Tab 1 (`预设参数编辑`): Full visual GUI Profile Editor for all built-in and custom presets
//!   (description, hotkey, physical display policy, virtual displays, resolution/Hz/rotation/DPI/placement),
//!   plus a one-click helper to register non-standard resolutions into Parsec VDD registry.
//! * Tab 2 (`后台服务与串流`): Driver heartbeat health card, autostart & Session 0 service switches,
//!   and Sunshine/Moonlight hook commands.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::{mem, ptr};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::*;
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
use crate::profile::{PhysicalConfig, PhysicalMode, Placement, Profile, RelativeEdge, VirtualDisplaySpec};
use crate::topology::{self, DisplayInfo, TargetKey, desktop_size};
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

const MIN_CLIENT_W: i32 = 960;
const MIN_CLIENT_H: i32 = 640;
const INIT_CLIENT_W: i32 = 1040;
const INIT_CLIENT_H: i32 = 680;
const MAX_CONTAINER_W: f32 = 2400.0;

#[derive(Debug, Clone, Copy)]
struct ChromeMetrics {
    short: bool,
    header_h: f32,
    footer_h: f32,
    outer_pad: f32,
    card_pad: f32,
    gap: f32,
}

/// Height-adaptive chrome & spacing metrics (`lh < 760` compresses chrome for 720p/768p laptops).
fn chrome_metrics(lh: f32) -> ChromeMetrics {
    if lh < 760.0 {
        ChromeMetrics {
            short: true,
            header_h: 50.0,
            footer_h: 40.0,
            outer_pad: 16.0,
            card_pad: 14.0,
            gap: 12.0,
        }
    } else {
        ChromeMetrics {
            short: false,
            header_h: 58.0,
            footer_h: 46.0,
            outer_pad: 20.0,
            card_pad: 18.0,
            gap: 16.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkspaceMode {
    /// width < 1200: Top topology canvas + bottom profiles/actions (with vertical viewport scroll if needed)
    Compact,
    /// 1200 <= width < 1920: Left topology canvas + Right fixed control column (380..420px)
    TwoColumn,
    /// width >= 1920: Left topology canvas + Right widened control column (460..520px), outer max-w 2400px
    WideTwoColumn,
}

#[derive(Debug, Clone, Copy)]
struct WorkspaceLayout {
    mode: WorkspaceMode,
    chrome: ChromeMetrics,
    vp_top: f32,
    vp_bot: f32,
    hero_rect: Rect,
    profiles_rect: Rect,
    actions_rect: Rect,
    save_edit_rect: Rect,
    max_main_scroll: f32,
}

/// Single source of truth for Tab 0 (`场景工作台`) responsive layout in logical pixels (100%-200% DPI).
fn workspace_layout(lw: f32, lh: f32) -> WorkspaceLayout {
    let chrome = chrome_metrics(lh);
    let vp_top = chrome.header_h;
    let vp_bot = (lh - chrome.footer_h).max(vp_top + 200.0);
    let vp_h = vp_bot - vp_top;

    let cw = (lw - chrome.outer_pad * 2.0).min(MAX_CONTAINER_W).max(320.0);
    let cx = ((lw - cw) * 0.5).max(chrome.outer_pad);
    let cy = vp_top + chrome.outer_pad;
    let avail_h = (vp_h - chrome.outer_pad * 2.0).max(200.0);
    let actions_h = if chrome.short { 250.0 } else { 274.0 };

    let (mode, hero_rect, profiles_rect, actions_rect, max_main_scroll) = if lw < 1200.0 {
        // Breakpoint 1: Compact (< 1200px) — Top canvas + Bottom profiles & actions
        let hero_h = if chrome.short {
            (avail_h * 0.48).clamp(280.0, 300.0)
        } else {
            (avail_h * 0.48).clamp(290.0, 340.0)
        };
        let hero = Rect::new(cx, cy, cw, hero_h);
        let row2_y = cy + hero_h + chrome.gap;

        if lw >= 960.0 {
            let right_w = 280.0;
            let left_w = (cw - right_w - chrome.gap).max(300.0);
            let bottom_h = (avail_h - hero_h - chrome.gap).max(actions_h);
            let prof = Rect::new(cx, row2_y, left_w, bottom_h);
            let act = Rect::new(cx + left_w + chrome.gap, row2_y, right_w, bottom_h);
            let total_h = hero_h + chrome.gap + bottom_h;
            (WorkspaceMode::Compact, hero, prof, act, (total_h - avail_h).max(0.0))
        } else {
            // Defensive vertical stack if viewport is ever narrower than 960px
            let prof_h = 264.0;
            let prof = Rect::new(cx, row2_y, cw, prof_h);
            let act = Rect::new(cx, row2_y + prof_h + chrome.gap, cw, actions_h);
            let total_h = hero_h + chrome.gap + prof_h + chrome.gap + actions_h;
            (WorkspaceMode::Compact, hero, prof, act, (total_h - avail_h).max(0.0))
        }
    } else if lw < 1920.0 {
        // Breakpoint 2: Standard Widescreen (1200..1920px) — 2-column viewport-filling layout
        let right_w = (cw * 0.28).clamp(380.0, 420.0);
        let left_w = (cw - right_w - chrome.gap).max(400.0);
        let rx = cx + left_w + chrome.gap;
        let hero = Rect::new(cx, cy, left_w, avail_h);
        let act = Rect::new(rx, cy + avail_h - actions_h, right_w, actions_h);
        let prof_h = (avail_h - actions_h - chrome.gap).max(160.0);
        let prof = Rect::new(rx, cy, right_w, prof_h);
        (WorkspaceMode::TwoColumn, hero, prof, act, 0.0)
    } else {
        // Breakpoint 3: 2K / 4K / Ultrawide (>= 1920px) — Widened right column, outer max-w 2400px
        let right_w = (cw * 0.26).clamp(460.0, 520.0);
        let left_w = (cw - right_w - chrome.gap).max(600.0);
        let rx = cx + left_w + chrome.gap;
        let hero = Rect::new(cx, cy, left_w, avail_h);
        let act = Rect::new(rx, cy + avail_h - actions_h, right_w, actions_h);
        let prof_h = (avail_h - actions_h - chrome.gap).max(180.0);
        let prof = Rect::new(rx, cy, right_w, prof_h);
        (WorkspaceMode::WideTwoColumn, hero, prof, act, 0.0)
    };

    // Exact native EDIT position inside `actions_rect`
    let pad = chrome.card_pad;
    let inner_w = (actions_rect.w - pad * 2.0).max(180.0);
    let save_btn_w = 72.0;
    let edt_frame_w = (inner_w - save_btn_w - 6.0).max(80.0);
    let save_row_y = if chrome.short { actions_rect.y + 162.0 } else { actions_rect.y + 178.0 };
    let save_edit_rect = Rect::new(actions_rect.x + pad + 8.0, save_row_y + 4.0, (edt_frame_w - 14.0).max(60.0), 20.0);

    WorkspaceLayout {
        mode,
        chrome,
        vp_top,
        vp_bot,
        hero_rect,
        profiles_rect,
        actions_rect,
        save_edit_rect,
        max_main_scroll,
    }
}

/// Compute a top-aligned, full-width fluid page container `(cx, cy, cw, ch)` matching
/// `场景工作台` outer margins (`16px–20px`, capped at `max_w` centered on ultrawide screens).
fn full_page_rect(lw: f32, lh: f32, max_w: f32) -> (f32, f32, f32, f32, ChromeMetrics) {
    let chrome = chrome_metrics(lh);
    let cw = (lw - chrome.outer_pad * 2.0).min(max_w).max(800.0);
    let cx = ((lw - cw) * 0.5).max(chrome.outer_pad);
    let cy = chrome.header_h + chrome.outer_pad;
    let ch = (lh - chrome.header_h - chrome.footer_h - chrome.outer_pad * 2.0).max(460.0);
    (cx, cy, cw, ch, chrome)
}

const IDC_EDT_SAVE_NAME: usize = 4001;
const IDC_EDT_PROF_DESC: usize = 4005;
const IDC_EDT_ED_W: usize = 4006;
const IDC_EDT_ED_H: usize = 4007;
const IDC_EDT_LIVE_W: usize = 4008;
const IDC_EDT_LIVE_H: usize = 4009;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitId {
    // Integrated Titlebar
    Tab(usize),
    WinMinimize,
    WinMaximize,
    WinClose,
    // Tab 0: Workspace
    CanvasDisplay(usize),
    ProfileCard(usize),
    ApplyProfile,
    AddVirtual,
    RemoveVirtual,
    RestoreDesktop,
    SaveProfile,
    DeleteProfile,
    EditProfile,
    ReloadConfig,
    // Live Virtual Display Tuner (overlay on Tab 0 when clicking a virtual screen in topology)
    LiveBack,
    LiveRemove,
    LiveResPreset(usize),
    LiveHzPreset(usize),
    LiveRotPreset(usize),
    LiveDpiPreset(usize),
    LivePlacePreset(usize),
    LiveTogglePrimary,
    LiveApply,
    // Tab 1: Visual Profile Editor
    EdSelectProfile(usize),
    EdNewProfile,
    EdOpenJson,
    EdHotkey(usize),
    EdPhysMode(usize),
    EdVirtTab(usize),
    EdVirtAdd,
    EdVirtRemove,
    EdResPreset(usize),
    EdRegisterCustomMode,
    EdHzPreset(usize),
    EdRotPreset(usize),
    EdDpiPreset(usize),
    EdPlacePreset(usize),
    EdTogglePrimary,
    EdReset,
    EdSave,
    EdSaveAndApply,
    // Tab 2: Service & Stream
    SwitchAutostart,
    SwitchService,
    CopyDoCmd,
    CopyUndoCmd,
    // Footer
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
    prof_desc: HWND,
    ed_w: HWND,
    ed_h: HWND,
    live_w: HWND,
    live_h: HWND,
}

struct ProfileEditorState {
    key: String,
    draft: Profile,
    selected_virt: usize,
    sw_primary: ToggleSwitch,
}

struct LiveDisplayEditorState {
    key: TargetKey,
    title: String,
    spec: VirtualDisplaySpec,
    sw_primary: ToggleSwitch,
}

const ED_HOTKEYS: [(&str, Option<&str>); 5] = [
    ("无", None),
    ("Ctrl+Alt+1", Some("Ctrl+Alt+1")),
    ("Ctrl+Alt+2", Some("Ctrl+Alt+2")),
    ("Ctrl+Alt+3", Some("Ctrl+Alt+3")),
    ("Ctrl+Alt+4", Some("Ctrl+Alt+4")),
];

const ED_RES_PRESETS: [(&str, u32, u32); 4] = [
    ("1920×1080", 1920, 1080),
    ("2560×1440", 2560, 1440),
    ("2560×1600", 2560, 1600),
    ("3840×2160", 3840, 2160),
];

const ED_HZ_PRESETS: [u32; 4] = [60, 100, 120, 144];
const ED_ROT_PRESETS: [(&str, u32); 4] = [("0° 横屏", 0), ("90° 竖屏", 90), ("180°", 180), ("270°", 270)];
const ED_DPI_PRESETS: [(&str, Option<u32>); 6] = [
    ("自动", None),
    ("100%", Some(100)),
    ("125%", Some(125)),
    ("150%", Some(150)),
    ("175%", Some(175)),
    ("200%", Some(200)),
];
const ED_PLACE_PRESETS: [(&str, Placement); 5] = [
    ("右侧", Placement::Relative { relative: RelativeEdge::Right }),
    ("左侧", Placement::Relative { relative: RelativeEdge::Left }),
    ("上方", Placement::Relative { relative: RelativeEdge::Above }),
    ("下方", Placement::Relative { relative: RelativeEdge::Below }),
    ("坐标(0,0)", Placement::Absolute { x: 0, y: 0 }),
];

/// Map built-in profile keys to clean Chinese display names while preserving user custom names.
pub fn chinese_profile_title(key: &str) -> String {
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
    config_path: PathBuf,

    // Editors
    editor: Option<ProfileEditorState>,
    live_editor: Option<LiveDisplayEditorState>,

    // Static widgets
    tabs: SegmentedTabs,
    profiles: ProfileRadioDeck,
    uptime: StatusUptimeCard,
    sw_autostart: ToggleSwitch,
    sw_service: ToggleSwitch,

    // Static footer notice
    notice_text: String,
    notice_kind: NoticeKind,
    pending_notice: Arc<Mutex<Option<(String, NoticeKind)>>>,

    // Interaction state
    hover: Option<HitId>,
    pressed: Option<HitId>,
    focus: FocusZone,
    ws_scroll_y: f32,
    tracking_mouse: bool,
    hit_rects: Vec<(HitId, Rect)>,
}

impl GuiState {
    fn set_notice(&mut self, text: impl Into<String>, kind: NoticeKind) {
        self.notice_text = text.into();
        self.notice_kind = kind;
        unsafe { InvalidateRect(self.hwnd, ptr::null(), 0) };
    }

    fn reset_notice(&mut self) {
        self.notice_text = "就绪".into();
        self.notice_kind = NoticeKind::Neutral;
    }

    /// Reposition all native Win32 child `EDIT` controls to match current responsive layout (1x DPI).
    fn layout_edits(&mut self) {
        let mut cr: RECT = unsafe { mem::zeroed() };
        unsafe { GetClientRect(self.hwnd, &mut cr) };
        let cw_px = cr.right - cr.left;
        let ch_px = cr.bottom - cr.top;
        if cw_px <= 0 || ch_px <= 0 {
            return;
        }
        let scale = self.dpi as f32 / 96.0;
        let lw = (cw_px as f32 / scale).max(MIN_CLIENT_W as f32);
        let lh = (ch_px as f32 / scale).max(MIN_CLIENT_H as f32);
        let si = |v: f32| (v * scale).round() as i32;

        // Tab 0 responsive workspace (`save_name` inside `快捷操作` card, accounting for Compact scroll)
        let ws = workspace_layout(lw, lh);
        self.ws_scroll_y = self.ws_scroll_y.clamp(0.0, ws.max_main_scroll);
        let save_r = ws.save_edit_rect;
        let save_y_vis = save_r.y - self.ws_scroll_y;

        // Tab 1 Preset Editor: full-width top-aligned container (max 2400px)
        let (ed_cx, ed_cy, ed_cw, _, _) = full_page_rect(lw, lh, MAX_CONTAINER_W);
        let ed_ox = ed_cx - 20.0;
        let ed_oy = ed_cy - 72.0;
        let desc_w = (ed_cw - 558.0).max(226.0);

        // Tab 0 Live Virtual Display Tuner: full-width top-aligned container (max 1400px)
        let (lv_cx, lv_cy, _, _, _) = full_page_rect(lw, lh, 1400.0);
        let lv_ox = lv_cx - 20.0;
        let lv_oy = lv_cy - 72.0;

        unsafe {
            MoveWindow(self.edits.save_name, si(save_r.x), si(save_y_vis), si(save_r.w), si(save_r.h), 1);
            MoveWindow(self.edits.prof_desc, si(112.0 + ed_ox), si(145.0 + ed_oy), si(desc_w), si(20.0), 1);
            MoveWindow(self.edits.ed_w, si(512.0 + ed_ox), si(305.0 + ed_oy), si(58.0), si(19.0), 1);
            MoveWindow(self.edits.ed_h, si(601.0 + ed_ox), si(305.0 + ed_oy), si(58.0), si(19.0), 1);
            MoveWindow(self.edits.live_w, si(512.0 + lv_ox), si(191.0 + lv_oy), si(58.0), si(19.0), 1);
            MoveWindow(self.edits.live_h, si(601.0 + lv_ox), si(191.0 + lv_oy), si(58.0), si(19.0), 1);
        }
        self.sync_edit_visibility();
    }

    fn sync_edit_visibility(&self) {
        let t = self.tabs.selected;
        let in_live = t == 0 && self.live_editor.is_some();
        let in_ed = t == 1 && self.editor.is_some();
        let has_virt = self
            .editor
            .as_ref()
            .map(|e| !e.draft.virtual_displays.is_empty())
            .unwrap_or(false);

        // Hide `save_name` if Compact vertical scroll pushes it past the header or footer clip band
        let save_in_view = if t == 0 && !in_live {
            let mut cr: RECT = unsafe { mem::zeroed() };
            unsafe { GetClientRect(self.hwnd, &mut cr) };
            let scale = self.dpi as f32 / 96.0;
            let lw = ((cr.right - cr.left) as f32 / scale).max(MIN_CLIENT_W as f32);
            let lh = ((cr.bottom - cr.top) as f32 / scale).max(MIN_CLIENT_H as f32);
            let ws = workspace_layout(lw, lh);
            let sy = ws.save_edit_rect.y - self.ws_scroll_y;
            sy >= ws.vp_top + 2.0 && (sy + ws.save_edit_rect.h) <= ws.vp_bot - 2.0
        } else {
            false
        };

        unsafe {
            ShowWindow(self.edits.save_name, if save_in_view { SW_SHOW } else { SW_HIDE });
            ShowWindow(self.edits.live_w, if in_live { SW_SHOW } else { SW_HIDE });
            ShowWindow(self.edits.live_h, if in_live { SW_SHOW } else { SW_HIDE });
            ShowWindow(self.edits.prof_desc, if in_ed { SW_SHOW } else { SW_HIDE });
            ShowWindow(self.edits.ed_w, if in_ed && has_virt { SW_SHOW } else { SW_HIDE });
            ShowWindow(self.edits.ed_h, if in_ed && has_virt { SW_SHOW } else { SW_HIDE });
        }
    }

    /// Sync current Tab 1 `EDIT` inputs into `editor.draft`.
    fn pull_editor_edits(&mut self) {
        if let Some(ed) = self.editor.as_mut() {
            ed.draft.description = get_edit_text(self.edits.prof_desc);
            if let Some(v) = ed.draft.virtual_displays.get_mut(ed.selected_virt) {
                if let Ok(w) = get_edit_text(self.edits.ed_w).parse::<u32>() {
                    if (320..=15360).contains(&w) {
                        v.width = w;
                    }
                }
                if let Ok(h) = get_edit_text(self.edits.ed_h).parse::<u32>() {
                    if (240..=8640).contains(&h) {
                        v.height = h;
                    }
                }
            }
        }
    }

    /// Push `editor.draft` fields into Tab 1 Win32 `EDIT` boxes.
    fn push_editor_edits(&mut self) {
        if let Some(ed) = self.editor.as_mut() {
            set_edit_text(self.edits.prof_desc, &ed.draft.description);
            if let Some(v) = ed.draft.virtual_displays.get(ed.selected_virt) {
                set_edit_text(self.edits.ed_w, &v.width.to_string());
                set_edit_text(self.edits.ed_h, &v.height.to_string());
                ed.sw_primary.on = v.primary;
            }
        }
        self.sync_edit_visibility();
    }

    fn pull_live_edits(&mut self) {
        if let Some(le) = self.live_editor.as_mut() {
            if let Ok(w) = get_edit_text(self.edits.live_w).parse::<u32>() {
                if (320..=15360).contains(&w) {
                    le.spec.width = w;
                }
            }
            if let Ok(h) = get_edit_text(self.edits.live_h).parse::<u32>() {
                if (240..=8640).contains(&h) {
                    le.spec.height = h;
                }
            }
        }
    }

    fn push_live_edits(&mut self) {
        if let Some(le) = self.live_editor.as_mut() {
            set_edit_text(self.edits.live_w, &le.spec.width.to_string());
            set_edit_text(self.edits.live_h, &le.spec.height.to_string());
            le.sw_primary.on = le.spec.primary;
        }
        self.sync_edit_visibility();
    }

    fn load_profile_into_editor(&mut self, key: &str) {
        let (cfg, _) = self.backend.config_snapshot();
        let Some(prof) = cfg.profiles.get(key).cloned() else {
            return;
        };
        let init_primary = prof.virtual_displays.first().map(|v| v.primary).unwrap_or(false);
        self.editor = Some(ProfileEditorState {
            key: key.to_string(),
            draft: prof,
            selected_virt: 0,
            sw_primary: ToggleSwitch::new(init_primary),
        });
        self.push_editor_edits();
    }

    fn ensure_editor_loaded(&mut self) {
        if self.editor.is_some() {
            return;
        }
        let target_key = self
            .profiles
            .items
            .get(self.profiles.selected)
            .or_else(|| self.profiles.items.first())
            .map(|it| it.key.clone());
        if let Some(key) = target_key {
            self.load_profile_into_editor(&key);
        }
    }

    fn open_live_editor(&mut self, disp_idx: usize) {
        let Some(d) = self.displays.get(disp_idx).cloned() else {
            return;
        };
        if !d.is_parsec {
            return;
        }
        let (nw, nh) = d.native_size();
        let hz = if d.refresh_hz >= 24.0 { Some(d.refresh_hz.round() as u32) } else { Some(60) };
        let placement = if d.primary {
            Placement::Absolute { x: 0, y: 0 }
        } else if d.x < 0 {
            Placement::Relative { relative: RelativeEdge::Left }
        } else if d.y < 0 {
            Placement::Relative { relative: RelativeEdge::Above }
        } else if d.y > 0 && d.x == 0 {
            Placement::Relative { relative: RelativeEdge::Below }
        } else {
            Placement::Relative { relative: RelativeEdge::Right }
        };
        let title = if d.friendly_name.is_empty() {
            format!("虚拟屏 ({})", d.gdi_name)
        } else {
            d.friendly_name.clone()
        };
        self.live_editor = Some(LiveDisplayEditorState {
            key: d.target_key(),
            title,
            spec: VirtualDisplaySpec {
                width: nw.max(640),
                height: nh.max(480),
                refresh_hz: hz,
                rotation: d.rotation,
                dpi_scale: d.dpi_scale,
                primary: d.primary,
                placement,
            },
            sw_primary: ToggleSwitch::new(d.primary),
        });
        self.tabs.select(0);
        self.push_live_edits();
        self.set_notice("实时调节当前虚拟屏参数，点击「立即应用」即时生效", NoticeKind::Neutral);
    }

    fn close_live_editor(&mut self) {
        self.live_editor = None;
        self.reset_notice();
        self.sync_edit_visibility();
        unsafe { InvalidateRect(self.hwnd, ptr::null(), 0) };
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
        hbrBackground: unsafe { CreateSolidBrush(LIGHT.page.to_colorref()) },
        lpszMenuName: ptr::null(),
        lpszClassName: class_w.as_ptr(),
        hIconSm: hicon,
    };
    unsafe { RegisterClassExW(&wc) };

    let title_w = wide("虚拟显示器控制台 · vdisplay-lite");
    // WS_THICKFRAME + WM_NCCALCSIZE(0) enables true native 8-direction drag-resize & Aero Snap
    // with zero OS titlebar or thick border artifacts.
    let style = WS_POPUP | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_SYSMENU | WS_CLIPCHILDREN;
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_w.as_ptr(),
            title_w.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            INIT_CLIENT_W,
            INIT_CLIENT_H,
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

    let corner_pref = DWMWCP_ROUND;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &corner_pref as *const _ as *const _,
            mem::size_of_val(&corner_pref) as u32,
        );
    }

    let dpi = unsafe {
        let d = GetDpiForWindow(hwnd) as i32;
        if d > 0 { d } else { 96 }
    };
    let si = |px: i32| (px * dpi + 48) / 96;

    let scr_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let scr_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let win_w = si(INIT_CLIENT_W).min((scr_w - 40).max(si(MIN_CLIENT_W)));
    let win_h = si(INIT_CLIENT_H).min((scr_h - 60).max(si(MIN_CLIENT_H)));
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
        // Tab 1 Preset Editor inputs
        prof_desc: mk_edit("", false, 112, 145, 226, 20, IDC_EDT_PROF_DESC, fonts.body),
        ed_w: mk_edit("1920", true, 512, 305, 58, 19, IDC_EDT_ED_W, fonts.mono_bold),
        ed_h: mk_edit("1080", true, 601, 305, 58, 19, IDC_EDT_ED_H, fonts.mono_bold),
        // Live Virtual Display Tuner inputs (Tab 0 overlay)
        live_w: mk_edit("1920", true, 512, 191, 58, 19, IDC_EDT_LIVE_W, fonts.mono_bold),
        live_h: mk_edit("1080", true, 601, 191, 58, 19, IDC_EDT_LIVE_H, fonts.mono_bold),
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
        config_path,
        editor: None,
        live_editor: None,
        tabs: SegmentedTabs::new(["场景工作台", "预设参数编辑", "后台服务与串流"]),
        profiles: ProfileRadioDeck::new(),
        uptime: StatusUptimeCard::new(),
        sw_autostart: ToggleSwitch::new(init_auto),
        sw_service: ToggleSwitch::new(init_svc == ServiceState::Running),
        notice_text: "就绪".into(),
        notice_kind: NoticeKind::Neutral,
        pending_notice: Arc::new(Mutex::new(None)),
        hover: None,
        pressed: None,
        focus: FocusZone::None,
        ws_scroll_y: 0.0,
        tracking_mouse: false,
        hit_rects: Vec::with_capacity(56),
    });

    refresh_data(&mut state, true);
    state.ensure_editor_loaded();
    state.layout_edits();
    state.sync_edit_visibility();

    let ptr = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        if show_initially {
            ShowWindow(hwnd, SW_SHOW);
            UpdateWindow(hwnd);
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
    } else {
        state.profiles.ensure_selected_visible();
    }

    // Close live editor if the virtual display it was editing was removed
    if let Some(ref le) = state.live_editor {
        if !state.displays.iter().any(|d| d.target_key() == le.key) {
            state.live_editor = None;
            state.sync_edit_visibility();
        }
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
        WM_NCCALCSIZE => {
            // Because WM_GETMINMAXINFO already bounds maximized windows strictly to rcWork,
            // returning 0 without frame-padding insets keeps client content 100% flush with
            // monitor edges (zero 8px black gap on left/right/bottom) while respecting the taskbar.
            0
        }
        WM_GETMINMAXINFO => {
            let mmi = unsafe { &mut *(lparam as *mut MINMAXINFO) };
            let si = |px: i32| (px * state.dpi + 48) / 96;
            mmi.ptMinTrackSize.x = si(MIN_CLIENT_W);
            mmi.ptMinTrackSize.y = si(MIN_CLIENT_H);
            let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            if !hmon.is_null() {
                let mut mi: MONITORINFO = unsafe { mem::zeroed() };
                mi.cbSize = mem::size_of::<MONITORINFO>() as u32;
                if unsafe { GetMonitorInfoW(hmon, &mut mi) } != 0 {
                    mmi.ptMaxPosition.x = mi.rcWork.left - mi.rcMonitor.left;
                    mmi.ptMaxPosition.y = mi.rcWork.top - mi.rcMonitor.top;
                    mmi.ptMaxSize.x = mi.rcWork.right - mi.rcWork.left;
                    mmi.ptMaxSize.y = mi.rcWork.bottom - mi.rcWork.top;
                }
            }
            0
        }
        WM_SIZE => {
            // Disable DWM rounded corners when maximized so all 4 edges sit 100% flush
            let corner_pref = if unsafe { IsZoomed(hwnd) } != 0 {
                DWMWCP_DONOTROUND
            } else {
                DWMWCP_ROUND
            };
            unsafe {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                    &corner_pref as *const _ as *const _,
                    mem::size_of_val(&corner_pref) as u32,
                );
            }
            state.layout_edits();
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            0
        }
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: (lparam & 0xFFFF) as i16 as i32,
                y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
            };
            unsafe { ScreenToClient(hwnd, &mut pt) };
            let mut cr: RECT = unsafe { mem::zeroed() };
            unsafe { GetClientRect(hwnd, &mut cr) };
            let cw = cr.right - cr.left;
            let ch = cr.bottom - cr.top;
            let scale = state.dpi as f32 / 96.0;

            // 8-direction border resize when not maximized
            if unsafe { IsZoomed(hwnd) } == 0 {
                let b = (8.0 * scale).round() as i32;
                let left = pt.x < b;
                let right = pt.x >= cw - b;
                let top = pt.y < b;
                let bottom = pt.y >= ch - b;
                if top && left { return HTTOPLEFT as LRESULT; }
                if top && right { return HTTOPRIGHT as LRESULT; }
                if bottom && left { return HTBOTTOMLEFT as LRESULT; }
                if bottom && right { return HTBOTTOMRIGHT as LRESULT; }
                if left { return HTLEFT as LRESULT; }
                if right { return HTRIGHT as LRESULT; }
                if top { return HTTOP as LRESULT; }
                if bottom { return HTBOTTOM as LRESULT; }
            }

            let lh = (ch as f32 / scale).max(MIN_CLIENT_H as f32);
            let header_h = chrome_metrics(lh).header_h * scale;
            if pt.y >= 0 && (pt.y as f32) < header_h && hit_test(state, pt.x as f32, pt.y as f32).is_none() {
                return HTCAPTION as LRESULT;
            }
            HTCLIENT as LRESULT
        }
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
        WM_MOUSEWHEEL => {
            if state.tabs.selected == 0 && state.live_editor.is_none() {
                let delta = ((wparam >> 16) as i16) as i32;
                let mut cr: RECT = unsafe { mem::zeroed() };
                unsafe { GetClientRect(hwnd, &mut cr) };
                let scale = state.dpi as f32 / 96.0;
                let lw = ((cr.right - cr.left) as f32 / scale).max(MIN_CLIENT_W as f32);
                let lh = ((cr.bottom - cr.top) as f32 / scale).max(MIN_CLIENT_H as f32);
                let ws = workspace_layout(lw, lh);

                let mut pt = POINT {
                    x: (lparam & 0xFFFF) as i16 as i32,
                    y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
                };
                unsafe { ScreenToClient(hwnd, &mut pt) };
                let mx = pt.x as f32 / scale;
                let my = pt.y as f32 / scale;

                let prof_vis = Rect::new(
                    ws.profiles_rect.x,
                    ws.profiles_rect.y - state.ws_scroll_y,
                    ws.profiles_rect.w,
                    ws.profiles_rect.h,
                );
                if prof_vis.contains(mx, my) && state.profiles.is_scrollable() {
                    state.profiles.scroll_by(if delta < 0 { 1 } else { -1 });
                } else if ws.max_main_scroll > 0.0 {
                    let step = if delta < 0 { 36.0 } else { -36.0 };
                    state.ws_scroll_y = (state.ws_scroll_y + step).clamp(0.0, ws.max_main_scroll);
                    state.layout_edits();
                } else if state.profiles.is_scrollable() {
                    state.profiles.scroll_by(if delta < 0 { 1 } else { -1 });
                }
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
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
            // Pointer interaction never triggers keyboard focus rings (:focus-visible behavior)
            state.focus = FocusZone::None;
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
            state.live_editor = None;
            state.tabs.select(idx);
            if idx == 1 {
                state.ensure_editor_loaded();
            }
            state.reset_notice();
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
    if state.live_editor.is_some() {
        if vk == VK_ESCAPE {
            state.close_live_editor();
        }
        return;
    }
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
            let next = (state.tabs.selected + 2) % 3;
            state.tabs.select(next);
            if next == 1 {
                state.ensure_editor_loaded();
            }
            state.sync_edit_visibility();
            state.focus = FocusZone::Tabs;
        }
        VK_RIGHT => {
            let next = (state.tabs.selected + 1) % 3;
            state.tabs.select(next);
            if next == 1 {
                state.ensure_editor_loaded();
            }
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
            let n = state.profiles.items.len();
            state.profiles.select((state.profiles.selected + n - 1) % n);
            state.focus = FocusZone::Profiles;
        }
        VK_DOWN if state.tabs.selected == 0 && !state.profiles.items.is_empty() => {
            let n = state.profiles.items.len();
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
            state.live_editor = None;
            state.tabs.select(i);
            if i == 1 {
                if let Some(item) = state.profiles.items.get(state.profiles.selected) {
                    let key = item.key.clone();
                    if state.editor.as_ref().map(|e| e.key.as_str()) != Some(key.as_str()) {
                        state.load_profile_into_editor(&key);
                    }
                } else {
                    state.ensure_editor_loaded();
                }
            }
            state.reset_notice();
            state.sync_edit_visibility();
        }
        HitId::WinMinimize => unsafe {
            ShowWindow(state.hwnd, SW_MINIMIZE);
        },
        HitId::WinMaximize => unsafe {
            let next = if IsZoomed(state.hwnd) != 0 { SW_RESTORE } else { SW_MAXIMIZE };
            ShowWindow(state.hwnd, next);
        },
        HitId::WinClose | HitId::HideTray => unsafe {
            ShowWindow(state.hwnd, SW_HIDE);
        },
        HitId::CanvasDisplay(disp_idx) => {
            state.open_live_editor(disp_idx);
        }
        HitId::ProfileCard(idx) => {
            let already = state.profiles.selected == idx;
            state.profiles.select(idx);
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
            spawn_action(state, "正在插入并启用 1 块虚拟显示器（请稍候 1~2 秒）...", |b| b.add_virtual());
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
        HitId::EditProfile => {
            if let Some(item) = state.profiles.items.get(state.profiles.selected) {
                let key = item.key.clone();
                state.load_profile_into_editor(&key);
                state.tabs.select(1);
                state.sync_edit_visibility();
                state.set_notice(format!("正在编辑预设「{}」参数", chinese_profile_title(&key)), NoticeKind::Neutral);
            }
        }
        HitId::ReloadConfig => {
            spawn_action(state, "正在重载配置文件与热键...", |b| b.reload_config());
        }

        // ---------------- Live Virtual Display Tuner actions (Tab 0)
        HitId::LiveBack => state.close_live_editor(),
        HitId::LiveRemove => {
            state.close_live_editor();
            spawn_action(state, "正在移除虚拟显示器...", |b| b.remove_virtual());
        }
        HitId::LiveResPreset(i) => {
            state.pull_live_edits();
            if let (Some(le), Some(&(_, w, h))) = (state.live_editor.as_mut(), ED_RES_PRESETS.get(i)) {
                le.spec.width = w;
                le.spec.height = h;
            }
            state.push_live_edits();
        }
        HitId::LiveHzPreset(i) => {
            state.pull_live_edits();
            if let (Some(le), Some(&hz)) = (state.live_editor.as_mut(), ED_HZ_PRESETS.get(i)) {
                le.spec.refresh_hz = Some(hz);
            }
        }
        HitId::LiveRotPreset(i) => {
            state.pull_live_edits();
            if let (Some(le), Some(&(_, rot))) = (state.live_editor.as_mut(), ED_ROT_PRESETS.get(i)) {
                le.spec.rotation = rot;
            }
        }
        HitId::LiveDpiPreset(i) => {
            state.pull_live_edits();
            if let (Some(le), Some(&(_, dpi))) = (state.live_editor.as_mut(), ED_DPI_PRESETS.get(i)) {
                le.spec.dpi_scale = dpi;
            }
        }
        HitId::LivePlacePreset(i) => {
            state.pull_live_edits();
            if let (Some(le), Some(&(_, pl))) = (state.live_editor.as_mut(), ED_PLACE_PRESETS.get(i)) {
                le.spec.placement = pl;
            }
        }
        HitId::LiveTogglePrimary => {
            state.pull_live_edits();
            if let Some(le) = state.live_editor.as_mut() {
                le.sw_primary.on = !le.sw_primary.on;
                le.spec.primary = le.sw_primary.on;
            }
        }
        HitId::LiveApply => {
            state.pull_live_edits();
            let Some((key, spec)) = state.live_editor.as_ref().map(|e| (e.key, e.spec.clone())) else {
                return;
            };
            state.close_live_editor();
            spawn_action(state, "正在应用虚拟屏参数...", move |b| b.update_live_virtual(key, spec));
        }

        // ---------------- Tab 1: Visual Profile Editor actions
        HitId::EdSelectProfile(idx) => {
            if let Some(item) = state.profiles.items.get(idx) {
                let key = item.key.clone();
                state.profiles.select(idx);
                state.load_profile_into_editor(&key);
                state.set_notice(format!("正在编辑预设「{}」参数", chinese_profile_title(&key)), NoticeKind::Neutral);
            }
        }
        HitId::EdNewProfile => {
            let mut n = 1usize;
            let key = loop {
                let cand = format!("自定义场景{n}");
                if !state.profiles.items.iter().any(|it| it.key == cand) {
                    break cand;
                }
                n += 1;
            };
            let draft = Profile {
                description: "自定义虚拟屏场景".into(),
                hotkey: None,
                physical: PhysicalConfig { mode: PhysicalMode::Keep, displays: Vec::new() },
                virtual_displays: vec![VirtualDisplaySpec {
                    width: 1920,
                    height: 1080,
                    refresh_hz: Some(60),
                    rotation: 0,
                    dpi_scale: Some(100),
                    primary: false,
                    placement: Placement::Relative { relative: RelativeEdge::Right },
                }],
            };
            state.editor = Some(ProfileEditorState {
                key: key.clone(),
                draft,
                selected_virt: 0,
                sw_primary: ToggleSwitch::new(false),
            });
            state.push_editor_edits();
            state.set_notice(format!("已新建空白预设「{key}」，调好参数后点击右下角「保存修改」"), NoticeKind::Neutral);
        }
        HitId::EdOpenJson => open_path(&state.config_path),
        HitId::EdHotkey(i) => {
            state.pull_editor_edits();
            if let (Some(ed), Some(&(_, hk))) = (state.editor.as_mut(), ED_HOTKEYS.get(i)) {
                ed.draft.hotkey = hk.map(String::from);
            }
            if let Some(&(_, Some(hk))) = ED_HOTKEYS.get(i) {
                state.set_notice(format!("已绑定全局快捷键 {hk}（点击右下角「保存修改」后生效）"), NoticeKind::Neutral);
            } else {
                state.set_notice("已清除该预设的全局快捷键（点击右下角「保存修改」后生效）", NoticeKind::Neutral);
            }
        }
        HitId::EdPhysMode(i) => {
            state.pull_editor_edits();
            if let Some(ed) = state.editor.as_mut() {
                ed.draft.physical.mode = match i {
                    0 => PhysicalMode::Keep,
                    1 => PhysicalMode::EnableAll,
                    _ => PhysicalMode::DisableAll,
                };
                if ed.draft.physical.mode != PhysicalMode::Custom {
                    ed.draft.physical.displays.clear();
                }
            }
        }
        HitId::EdVirtTab(i) => {
            state.pull_editor_edits();
            if let Some(ed) = state.editor.as_mut() {
                if i < ed.draft.virtual_displays.len() {
                    ed.selected_virt = i;
                }
            }
            state.push_editor_edits();
        }
        HitId::EdVirtAdd => {
            state.pull_editor_edits();
            if let Some(ed) = state.editor.as_mut() {
                if ed.draft.virtual_displays.len() < 4 {
                    ed.draft.virtual_displays.push(VirtualDisplaySpec {
                        width: 1920,
                        height: 1080,
                        refresh_hz: Some(60),
                        rotation: 0,
                        dpi_scale: Some(100),
                        primary: false,
                        placement: Placement::Relative { relative: RelativeEdge::Right },
                    });
                    ed.selected_virt = ed.draft.virtual_displays.len() - 1;
                }
            }
            state.push_editor_edits();
        }
        HitId::EdVirtRemove => {
            state.pull_editor_edits();
            if let Some(ed) = state.editor.as_mut() {
                if ed.selected_virt < ed.draft.virtual_displays.len() {
                    ed.draft.virtual_displays.remove(ed.selected_virt);
                    if ed.selected_virt >= ed.draft.virtual_displays.len() && ed.selected_virt > 0 {
                        ed.selected_virt -= 1;
                    }
                }
            }
            state.push_editor_edits();
        }
        HitId::EdResPreset(i) => {
            state.pull_editor_edits();
            if let (Some(ed), Some(&(_, w, h))) = (state.editor.as_mut(), ED_RES_PRESETS.get(i)) {
                if let Some(v) = ed.draft.virtual_displays.get_mut(ed.selected_virt) {
                    v.width = w;
                    v.height = h;
                }
            }
            state.push_editor_edits();
        }
        HitId::EdRegisterCustomMode => {
            state.pull_editor_edits();
            let Some(v) = state.editor.as_ref().and_then(|e| e.draft.virtual_displays.get(e.selected_virt)) else {
                return;
            };
            let mode = CustomMode { width: v.width, height: v.height, hz: v.refresh_hz.unwrap_or(60) };
            if let Err(e) = custom_modes::validate_slot_and_mode(0, mode) {
                state.set_notice(format!("分辨率参数无效：{e}"), NoticeKind::Error);
                return;
            }
            match custom_modes::set_mode(0, mode) {
                Ok(()) => state.set_notice(
                    format!("已写入驱动非标分辨率：{}×{} @{}Hz（重插虚拟屏生效）", mode.width, mode.height, mode.hz),
                    NoticeKind::Success,
                ),
                Err(CustomModeError::NeedElevation) => {
                    match shell_elevate_self(&format!("custom-mode set 0 {} {} {}", mode.width, mode.height, mode.hz)) {
                        Ok(()) => state.set_notice(
                            format!("已弹出管理员授权写入 {}×{} @{}Hz，授权后重新应用预设即可生效", mode.width, mode.height, mode.hz),
                            NoticeKind::Neutral,
                        ),
                        Err(e) => state.set_notice(format!("提权失败：{e}"), NoticeKind::Error),
                    }
                }
                Err(e) => state.set_notice(format!("写入驱动失败：{e}"), NoticeKind::Error),
            }
        }
        HitId::EdHzPreset(i) => {
            state.pull_editor_edits();
            if let (Some(ed), Some(&hz)) = (state.editor.as_mut(), ED_HZ_PRESETS.get(i)) {
                if let Some(v) = ed.draft.virtual_displays.get_mut(ed.selected_virt) {
                    v.refresh_hz = Some(hz);
                }
            }
        }
        HitId::EdRotPreset(i) => {
            state.pull_editor_edits();
            if let (Some(ed), Some(&(_, rot))) = (state.editor.as_mut(), ED_ROT_PRESETS.get(i)) {
                if let Some(v) = ed.draft.virtual_displays.get_mut(ed.selected_virt) {
                    v.rotation = rot;
                }
            }
        }
        HitId::EdDpiPreset(i) => {
            state.pull_editor_edits();
            if let (Some(ed), Some(&(_, dpi))) = (state.editor.as_mut(), ED_DPI_PRESETS.get(i)) {
                if let Some(v) = ed.draft.virtual_displays.get_mut(ed.selected_virt) {
                    v.dpi_scale = dpi;
                }
            }
        }
        HitId::EdPlacePreset(i) => {
            state.pull_editor_edits();
            if let (Some(ed), Some(&(_, pl))) = (state.editor.as_mut(), ED_PLACE_PRESETS.get(i)) {
                if let Some(v) = ed.draft.virtual_displays.get_mut(ed.selected_virt) {
                    v.placement = pl;
                }
            }
        }
        HitId::EdTogglePrimary => {
            state.pull_editor_edits();
            if let Some(ed) = state.editor.as_mut() {
                let next = !ed.sw_primary.on;
                ed.sw_primary.on = next;
                for (idx, v) in ed.draft.virtual_displays.iter_mut().enumerate() {
                    v.primary = if idx == ed.selected_virt { next } else if next { false } else { v.primary };
                }
            }
        }
        HitId::EdReset => {
            if let Some(key) = state.editor.as_ref().map(|e| e.key.clone()) {
                state.load_profile_into_editor(&key);
                state.set_notice("已恢复为上次保存的参数", NoticeKind::Neutral);
            }
        }
        HitId::EdSave | HitId::EdSaveAndApply => {
            let apply_after = hit == HitId::EdSaveAndApply;
            state.pull_editor_edits();
            let Some((key, draft)) = state.editor.as_ref().map(|e| (e.key.clone(), e.draft.clone())) else {
                return;
            };
            if let Err(e) = draft.validate() {
                state.set_notice(format!("校验未通过：{e}"), NoticeKind::Error);
                return;
            }
            let title = chinese_profile_title(&key);
            if apply_after {
                state.tabs.select(0);
                state.sync_edit_visibility();
                spawn_action(state, &format!("正在保存并应用「{title}」..."), move |b| {
                    b.upsert_profile(&key, draft)?;
                    b.apply_profile(&key)
                });
            } else {
                spawn_action(state, &format!("正在保存预设「{title}」..."), move |b| b.upsert_profile(&key, draft));
            }
        }

        // ---------------- Tab 2: Service & Stream actions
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
        HitId::QuitApp => unsafe {
            PostMessageW(state.tray_hwnd, state.tray_shutdown_msg, 0, 0);
        },
    }
}

fn exe_path_str() -> String {
    std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "vdisplay-lite.exe".into())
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
    let lw = (cw as f32 / scale).max(MIN_CLIENT_W as f32);
    let lh = (ch as f32 / scale).max(MIN_CLIENT_H as f32);
    let chrome = chrome_metrics(lh);
    let s = |v: f32| v * scale;
    let r = |x: f32, y: f32, w: f32, h: f32| Rect::new(s(x), s(y), s(w), s(h));
    let zoomed = unsafe { IsZoomed(state.hwnd) != 0 };

    // Warm alabaster page background
    c.fill_rect(Rect::new(0.0, 0.0, cw as f32, ch as f32), theme.page);

    // ======================== INTEGRATED BORDERLESS TITLEBAR (height: 50 or 58)
    let hh = chrome.header_h;
    c.fill_rect(Rect::new(0.0, 0.0, cw as f32, s(hh)), theme.surface);
    c.draw_line(0.0, s(hh), cw as f32, s(hh), 1.0, theme.line);

    let brand_y = (hh - 30.0) * 0.5;
    let brand_ic = r(18.0, brand_y, 30.0, 30.0);
    c.fill_rounded(brand_ic, s(8.0), theme.accent);
    draw_icon(&c, Icon::Monitor, brand_ic.x + brand_ic.w * 0.5, brand_ic.y + brand_ic.h * 0.5, s(17.0), 1.8 * scale, Argb::rgb(255, 255, 255));
    c.draw_text("虚拟显示器控制台", r(56.0, brand_y, 160.0, 30.0), state.fonts.brand, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    // Center: 3-tab navigation (centered across current window width)
    let tab_h = if chrome.short { 34.0 } else { 36.0 };
    let tab_x = ((lw - 360.0) * 0.5).max(230.0);
    let tab_r = r(tab_x, (hh - tab_h) * 0.5, 360.0, tab_h);
    let hover_tab = match state.hover {
        Some(HitId::Tab(i)) => Some(i),
        _ => None,
    };
    state.tabs.draw(&c, tab_r, hover_tab, state.focus == FocusZone::Tabs, state.fonts.body_bold, scale, theme);
    let tab_w = (tab_r.w - s(8.0)) / 3.0;
    for i in 0..3 {
        state.hit_rects.push((HitId::Tab(i), Rect::new(tab_r.x + s(4.0) + i as f32 * tab_w, tab_r.y, tab_w, tab_r.h)));
    }

    // Right: Native-feel Minimize (—), Maximize/Restore (□/❐), Close-to-tray (×)
    let ctl_y = (hh - 30.0) * 0.5;
    let min_r = r(lw - 110.0, ctl_y, 30.0, 30.0);
    draw_button(&c, min_r, "", Some(Icon::Minus), BtnStyle::Ghost, state.hover == Some(HitId::WinMinimize), state.pressed == Some(HitId::WinMinimize), false, false, state.fonts.small, scale, theme);
    state.hit_rects.push((HitId::WinMinimize, min_r));

    let max_r = r(lw - 76.0, ctl_y, 30.0, 30.0);
    draw_button(&c, max_r, "", Some(if zoomed { Icon::Restore } else { Icon::Maximize }), BtnStyle::Ghost, state.hover == Some(HitId::WinMaximize), state.pressed == Some(HitId::WinMaximize), false, false, state.fonts.small, scale, theme);
    state.hit_rects.push((HitId::WinMaximize, max_r));

    let cls_r = r(lw - 42.0, ctl_y, 30.0, 30.0);
    let cls_hov = state.hover == Some(HitId::WinClose);
    draw_button(&c, cls_r, "", Some(Icon::Cross), if cls_hov { BtnStyle::Danger } else { BtnStyle::Ghost }, cls_hov, state.pressed == Some(HitId::WinClose), false, false, state.fonts.small, scale, theme);
    state.hit_rects.push((HitId::WinClose, cls_r));

    // ======================== MAIN TAB CONTENT
    match state.tabs.selected {
        0 => {
            if state.live_editor.is_some() {
                paint_live_display_editor(state, &c, lw, lh, theme);
            } else {
                paint_tab_workspace(state, &c, lw, lh, theme);
            }
        }
        1 => paint_tab_preset_editor(state, &c, lw, lh, theme),
        _ => paint_tab_service(state, &c, lw, lh, theme),
    }

    // ======================== BOTTOM STATUS FOOTER (height: 40 or 46)
    let fh = chrome.footer_h;
    let foot_y = lh - fh;
    c.fill_rect(Rect::new(0.0, s(foot_y), cw as f32, s(fh)), theme.surface);
    c.draw_line(0.0, s(foot_y), cw as f32, s(foot_y), 1.0, theme.line);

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
    c.fill_circle(s(24.0), s(foot_y + fh * 0.5), s(3.5), dot_col);
    c.draw_text(&state.notice_text, r(34.0, foot_y + (fh - 26.0) * 0.5, (lw - 350.0).max(200.0), 26.0), state.fonts.small, notice_col, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

    let fbtn_h = if chrome.short { 28.0 } else { 30.0 };
    let fbtn_y = foot_y + (fh - fbtn_h) * 0.5;
    let log_r = r(lw - 304.0, fbtn_y, 88.0, fbtn_h);
    draw_button(&c, log_r, "运行日志", Some(Icon::Log), BtnStyle::Ghost, state.hover == Some(HitId::OpenLog), state.pressed == Some(HitId::OpenLog), false, false, state.fonts.small, scale, theme);
    state.hit_rects.push((HitId::OpenLog, log_r));

    let hide_r = r(lw - 210.0, fbtn_y, 98.0, fbtn_h);
    draw_button(&c, hide_r, "最小化托盘", Some(Icon::Minimize), BtnStyle::Secondary, state.hover == Some(HitId::HideTray), state.pressed == Some(HitId::HideTray), false, false, state.fonts.small, scale, theme);
    state.hit_rects.push((HitId::HideTray, hide_r));

    let quit_r = r(lw - 106.0, fbtn_y, 86.0, fbtn_h);
    draw_button(&c, quit_r, "彻底退出", Some(Icon::Power), BtnStyle::Danger, state.hover == Some(HitId::QuitApp), state.pressed == Some(HitId::QuitApp), false, false, state.fonts.small, scale, theme);
    state.hit_rects.push((HitId::QuitApp, quit_r));

    // Crisp 1px outer frame when windowed
    if !zoomed {
        c.stroke_rounded(Rect::new(0.5, 0.5, cw as f32 - 1.0, ch as f32 - 1.0), s(8.0), 1.0, theme.line_2);
    }

    c.present();
    unsafe { EndPaint(state.hwnd, &mut ps) };
}

// ---------------------------------------------------------------- Tab 0: 场景工作台

fn paint_tab_workspace(state: &mut GuiState, c: &Canvas, lw: f32, lh: f32, theme: &Theme) {
    let scale = state.dpi as f32 / 96.0;
    let s = |v: f32| v * scale;
    let ws = workspace_layout(lw, lh);
    state.ws_scroll_y = state.ws_scroll_y.clamp(0.0, ws.max_main_scroll);
    let sy = state.ws_scroll_y;
    let r = |x: f32, y: f32, w: f32, h: f32| Rect::new(s(x), s(y - sy), s(w), s(h));
    let pad = ws.chrome.card_pad;

    // Clip Tab 0 content strictly inside [vp_top, vp_bot] so Compact vertical scroll never bleeds into header/footer
    let vp_clip = Rect::new(0.0, s(ws.vp_top), s(lw), s(ws.vp_bot - ws.vp_top));
    c.set_clip(vp_clip);

    let push_hit = |hits: &mut Vec<(HitId, Rect)>, id: HitId, rect: Rect| {
        if rect.bottom() > vp_clip.y && rect.y < vp_clip.bottom() {
            hits.push((id, rect));
        }
    };

    // ===== VISUAL CENTER: Proportional Live Multi-Monitor Topology Card
    let hero = ws.hero_rect;
    let hero_card = r(hero.x, hero.y, hero.w, hero.h);
    c.draw_card_shadow(hero_card, s(14.0), theme.shadow);
    c.fill_rounded(hero_card, s(14.0), theme.surface);
    c.stroke_rounded(hero_card, s(14.0), 1.0, theme.line);

    let active_cn = state
        .status
        .active_profile
        .as_deref()
        .map(chinese_profile_title)
        .unwrap_or_else(|| "自定义布局".into());
    let head_y = hero.y + (if ws.chrome.short { 10.0 } else { 12.0 });
    c.draw_text("当前屏幕布局", r(hero.x + pad, head_y, 118.0, 24.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let has_virt_active = state.displays.iter().any(|d| d.is_parsec);
    let summary = if has_virt_active {
        format!(
            "场景：{active_cn} · 活动 {} 屏（点击绿色虚拟屏可实时调参）",
            state.displays.len()
        )
    } else {
        format!(
            "场景：{active_cn} · 活动 {} 屏（虚拟 {}/{}）",
            state.displays.len(),
            state.status.virtual_count,
            state.status.max_displays
        )
    };
    let summary_w = (hero.w - pad * 2.0 - 306.0).max(160.0);
    c.draw_text(&summary, r(hero.x + pad + 114.0, head_y + 1.0, summary_w, 22.0), state.fonts.small, if has_virt_active { theme.accent } else { theme.ink_2 }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

    c.fill_circle(s(hero.x + hero.w - pad - 166.0), s(head_y + 12.0 - sy), s(4.5), theme.phys_border);
    c.draw_text("物理显示器", r(hero.x + hero.w - pad - 156.0, head_y + 2.0, 72.0, 20.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.fill_circle(s(hero.x + hero.w - pad - 76.0), s(head_y + 12.0 - sy), s(4.5), theme.virt_border);
    c.draw_text("虚拟显示器", r(hero.x + hero.w - pad - 66.0, head_y + 2.0, 72.0, 20.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let canvas_top = if ws.chrome.short { 40.0 } else { 44.0 };
    let hover_disp = match state.hover {
        Some(HitId::CanvasDisplay(i)) => Some(i),
        _ => None,
    };
    let canvas_hits = draw_topology_canvas(
        c,
        r(hero.x + pad, hero.y + canvas_top, hero.w - pad * 2.0, (hero.h - canvas_top - pad).max(120.0)),
        &state.displays,
        hover_disp,
        &state.fonts,
        state.dpi,
        theme,
    );
    for (idx, rect) in canvas_hits {
        push_hit(&mut state.hit_rects, HitId::CanvasDisplay(idx), rect);
    }

    // ===== PROFILES CARD (adapts to Compact bottom-left OR TwoColumn right-top with internal scroll)
    let prof = ws.profiles_rect;
    let prof_card = r(prof.x, prof.y, prof.w, prof.h);
    c.draw_card_shadow(prof_card, s(14.0), theme.shadow);
    c.fill_rounded(prof_card, s(14.0), theme.surface);
    c.stroke_rounded(prof_card, s(14.0), 1.0, theme.line);

    let p_head_y = prof.y + (if ws.chrome.short { 10.0 } else { 12.0 });
    c.draw_text("场景预设", r(prof.x + pad, p_head_y, 92.0, 22.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let list_top_off = if ws.chrome.short { 38.0 } else { 42.0 };
    let deck_logical_h = (prof.h - list_top_off - pad).max(52.0);
    let item_h_log = if ws.chrome.short { 48.0 } else { 50.0 };
    let item_gap_log = 6.0;
    let vis_slots = (((deck_logical_h + item_gap_log) / (item_h_log + item_gap_log)).floor() as usize).max(1);
    state.profiles.set_visible_count(vis_slots);

    let total_p = state.profiles.items.len();
    let hint_txt = if state.profiles.is_scrollable() {
        format!("共 {total_p} 项 · 滚轮滚动 · 再次点击切换")
    } else if ws.mode == WorkspaceMode::TwoColumn {
        "单击选中，再次点击切换".into()
    } else {
        "单击选中，再次点击或按 Enter 立即切换".into()
    };
    c.draw_text(&hint_txt, r(prof.x + pad + 88.0, p_head_y + 1.0, (prof.w - pad * 2.0 - 88.0).max(120.0), 20.0), state.fonts.small, theme.ink_3, DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

    let deck_area = r(prof.x + pad, prof.y + list_top_off, prof.w - pad * 2.0, deck_logical_h);
    let gap = s(item_gap_log);
    let card_h = s(item_h_log);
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
        scale,
        theme,
    );
    let has_scroll = state.profiles.is_scrollable();
    for (vis_row, i) in state.profiles.visible_range().enumerate() {
        push_hit(
            &mut state.hit_rects,
            HitId::ProfileCard(i),
            state.profiles.card_rect(deck_area, vis_row, card_h, gap, has_scroll, scale),
        );
    }

    // ===== QUICK ACTIONS CARD (fluid width inside 280px..520px, pinned to bottom in 2-column modes)
    let act = ws.actions_rect;
    let rx = act.x + pad;
    let inner_w = (act.w - pad * 2.0).max(180.0);
    let act_card = r(act.x, act.y, act.w, act.h);
    c.draw_card_shadow(act_card, s(14.0), theme.shadow);
    c.fill_rounded(act_card, s(14.0), theme.surface);
    c.stroke_rounded(act_card, s(14.0), 1.0, theme.line);

    let short = ws.chrome.short;
    let y_title = if short { 10.0 } else { 12.0 };
    let (y_apply, h_apply) = if short { (34.0, 34.0) } else { (40.0, 36.0) };
    let (y_add, h_add) = if short { (74.0, 28.0) } else { (84.0, 30.0) };
    let (y_desk, h_desk) = if short { (108.0, 28.0) } else { (120.0, 30.0) };
    let y_div = if short { 143.0 } else { 158.0 };
    let y_lbl = if short { 146.0 } else { 162.0 };
    let (y_save, h_save) = if short { (162.0, 28.0) } else { (178.0, 30.0) };
    let (y_row5, h_row5) = if short { (196.0, 26.0) } else { (216.0, 28.0) };
    let y_hint = if short { 226.0 } else { 248.0 };

    c.draw_text("快捷操作", r(rx, act.y + y_title, 120.0, 20.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let apply_r = r(rx, act.y + y_apply, inner_w, h_apply);
    draw_button(c, apply_r, "应用选中场景", Some(Icon::Check), BtnStyle::Primary, state.hover == Some(HitId::ApplyProfile), state.pressed == Some(HitId::ApplyProfile), state.profiles.items.is_empty(), state.focus == FocusZone::PrimaryAction, state.fonts.body_bold, scale, theme);
    push_hit(&mut state.hit_rects, HitId::ApplyProfile, apply_r);

    let half_w = (inner_w - 8.0) * 0.5;
    let add_r = r(rx, act.y + y_add, half_w, h_add);
    let can_add = state.status.virtual_count < state.status.max_displays;
    draw_button(c, add_r, "添加虚拟屏", Some(Icon::Plus), BtnStyle::Secondary, state.hover == Some(HitId::AddVirtual), state.pressed == Some(HitId::AddVirtual), !can_add, false, state.fonts.small, scale, theme);
    if can_add {
        push_hit(&mut state.hit_rects, HitId::AddVirtual, add_r);
    }

    let rem_r = r(rx + half_w + 8.0, act.y + y_add, half_w, h_add);
    let can_rem = state.status.virtual_count > 0;
    draw_button(c, rem_r, "移除虚拟屏", Some(Icon::Minus), BtnStyle::Secondary, state.hover == Some(HitId::RemoveVirtual), state.pressed == Some(HitId::RemoveVirtual), !can_rem, false, state.fonts.small, scale, theme);
    if can_rem {
        push_hit(&mut state.hit_rects, HitId::RemoveVirtual, rem_r);
    }

    let desk_r = r(rx, act.y + y_desk, inner_w, h_desk);
    draw_button(c, desk_r, "恢复纯物理桌面（防黑屏）", Some(Icon::Shield), BtnStyle::Secondary, state.hover == Some(HitId::RestoreDesktop), state.pressed == Some(HitId::RestoreDesktop), false, false, state.fonts.small, scale, theme);
    push_hit(&mut state.hit_rects, HitId::RestoreDesktop, desk_r);

    c.draw_line(s(rx), s(act.y + y_div - sy), s(rx + inner_w), s(act.y + y_div - sy), 1.0, theme.line);
    c.draw_text("另存当前布局：", r(rx, act.y + y_lbl, 140.0, 14.0), state.fonts.small, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let save_btn_w = 72.0;
    let edt_frame_w = (inner_w - save_btn_w - 6.0).max(80.0);
    let edt_frame = r(rx, act.y + y_save, edt_frame_w, h_save);
    c.fill_rounded(edt_frame, s(8.0), theme.surface_2);
    c.stroke_rounded(edt_frame, s(8.0), 1.0, theme.line_2);
    let save_r = r(rx + edt_frame_w + 6.0, act.y + y_save, save_btn_w, h_save);
    draw_button(c, save_r, "保存", Some(Icon::Save), BtnStyle::Secondary, state.hover == Some(HitId::SaveProfile), state.pressed == Some(HitId::SaveProfile), false, false, state.fonts.small, scale, theme);
    push_hit(&mut state.hit_rects, HitId::SaveProfile, save_r);

    let edit_w = (inner_w * 0.40).max(86.0);
    let rem_btn_w = ((inner_w - edit_w - 12.0) * 0.5).max(58.0);
    let edit_r = r(rx, act.y + y_row5, edit_w, h_row5);
    draw_button(c, edit_r, "编辑参数", Some(Icon::Edit), BtnStyle::Secondary, state.hover == Some(HitId::EditProfile), state.pressed == Some(HitId::EditProfile), state.profiles.items.is_empty(), false, state.fonts.small, scale, theme);
    push_hit(&mut state.hit_rects, HitId::EditProfile, edit_r);

    let del_r = r(rx + edit_w + 6.0, act.y + y_row5, rem_btn_w, h_row5);
    draw_button(c, del_r, "删除", Some(Icon::Trash), BtnStyle::Danger, state.hover == Some(HitId::DeleteProfile), state.pressed == Some(HitId::DeleteProfile), state.profiles.items.is_empty(), false, state.fonts.small, scale, theme);
    push_hit(&mut state.hit_rects, HitId::DeleteProfile, del_r);

    let rel_r = r(rx + edit_w + rem_btn_w + 12.0, act.y + y_row5, inner_w - edit_w - rem_btn_w - 12.0, h_row5);
    draw_button(c, rel_r, "重载", Some(Icon::Refresh), BtnStyle::Secondary, state.hover == Some(HitId::ReloadConfig), state.pressed == Some(HitId::ReloadConfig), false, false, state.fonts.small, scale, theme);
    push_hit(&mut state.hit_rects, HitId::ReloadConfig, rel_r);

    c.draw_text("顶部「预设参数编辑」可自定义全部预设参数", r(rx, act.y + y_hint, inner_w, 16.0), state.fonts.small, theme.ink_3, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

    c.reset_clip();

    // Subtle viewport scrollbar indicator when Compact mode overflows vertically
    if ws.max_main_scroll > 0.0 {
        let vp_h = ws.vp_bot - ws.vp_top;
        let track_h = (vp_h - 16.0).max(40.0);
        let track = Rect::new(s(lw - 7.0), s(ws.vp_top + 8.0), s(4.0), s(track_h));
        c.fill_rounded(track, s(2.0), theme.surface_3);
        let total_h = vp_h + ws.max_main_scroll;
        let thumb_h = (track.h * (vp_h / total_h)).max(s(28.0));
        let thumb_y = track.y + (track.h - thumb_h) * (state.ws_scroll_y / ws.max_main_scroll);
        c.fill_rounded(Rect::new(track.x, thumb_y, track.w, thumb_h), s(2.0), theme.ink_3);
    }
}

// ---------------------------------------------------------------- Live Virtual Display Tuner (Tab 0 Overlay)

fn paint_live_display_editor(state: &mut GuiState, c: &Canvas, lw: f32, lh: f32, theme: &Theme) {
    let scale = state.dpi as f32 / 96.0;
    let (cx, cy, cw, ch, _) = full_page_rect(lw, lh, 1400.0);
    let ox = cx - 20.0;
    let oy = cy - 72.0;
    let ew = cw - 800.0;
    let s = |v: f32| v * scale;
    let r = |x: f32, y: f32, w: f32, h: f32| Rect::new(s(x + ox), s(y + oy), s(w), s(h));

    let card = r(20.0, 72.0, cw, ch);
    c.draw_card_shadow(card, s(14.0), theme.shadow);
    c.fill_rounded(card, s(14.0), theme.surface);
    c.stroke_rounded(card, s(14.0), 1.0, theme.line);

    let Some(le) = state.live_editor.as_ref() else {
        return;
    };
    let title = le.title.clone();
    let v = le.spec.clone();
    let sw_primary_on = le.sw_primary.on;

    let back_r = r(36.0, 86.0, 132.0, 30.0);
    draw_button(c, back_r, "返回场景工作台", Some(Icon::Back), BtnStyle::Secondary, state.hover == Some(HitId::LiveBack), state.pressed == Some(HitId::LiveBack), false, false, state.fonts.small, scale, theme);
    state.hit_rects.push((HitId::LiveBack, back_r));

    c.draw_text(&format!("实时调节虚拟屏：{title}"), r(182.0, 86.0, 460.0 + ew, 30.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

    let rm_r = r(680.0 + ew, 86.0, 124.0, 30.0);
    draw_button(c, rm_r, "移除此虚拟屏", Some(Icon::Minus), BtnStyle::Danger, state.hover == Some(HitId::LiveRemove), state.pressed == Some(HitId::LiveRemove), false, false, state.fonts.small, scale, theme);
    state.hit_rects.push((HitId::LiveRemove, rm_r));

    c.draw_line(s(36.0 + ox), s(126.0 + oy), s(804.0 + ox + ew), s(126.0 + oy), 1.0, theme.line);

    c.draw_text("直接修改当前活动虚拟屏的分辨率、刷新率、旋转角度、DPI 缩放与摆放位置，点击下方「立即应用」即时生效：", r(36.0, 138.0, 768.0 + ew, 22.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let footer_y = 72.0 + ch - 52.0;
    let panel_h = (footer_y - 14.0 - 168.0).max(296.0);
    let panel = r(36.0, 168.0, 768.0 + ew, panel_h);
    c.fill_rounded(panel, s(12.0), theme.surface_2);
    c.stroke_rounded(panel, s(12.0), 1.0, theme.line);

    // Row 1: Resolution
    c.draw_text("分辨率", r(52.0, 186.0, 60.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    for (i, &(label, pw, ph)) in ED_RES_PRESETS.iter().enumerate() {
        let pr = r(118.0 + i as f32 * 94.0, 183.0, 88.0, 30.0);
        let sel = v.width == pw && v.height == ph;
        draw_button(c, pr, label, None, if sel { BtnStyle::PillSelected } else { BtnStyle::Secondary }, state.hover == Some(HitId::LiveResPreset(i)), state.pressed == Some(HitId::LiveResPreset(i)), false, false, state.fonts.small, scale, theme);
        state.hit_rects.push((HitId::LiveResPreset(i), pr));
    }
    let wf = r(504.0, 183.0, 74.0, 30.0);
    c.fill_rounded(wf, s(8.0), theme.surface_2);
    c.stroke_rounded(wf, s(8.0), 1.0, theme.line_2);
    c.draw_text("×", r(579.0, 183.0, 14.0, 30.0), state.fonts.body_bold, theme.ink_3, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    let hf = r(593.0, 183.0, 74.0, 30.0);
    c.fill_rounded(hf, s(8.0), theme.surface_2);
    c.stroke_rounded(hf, s(8.0), 1.0, theme.line_2);
    c.draw_text("自定义像素", r(674.0, 186.0, 96.0, 24.0), state.fonts.small, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    // Row 2: Refresh rate + Rotation
    c.draw_text("刷新率", r(52.0, 236.0, 60.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    for (i, &hz) in ED_HZ_PRESETS.iter().enumerate() {
        let pr = r(118.0 + i as f32 * 64.0, 233.0, 58.0, 30.0);
        let sel = v.refresh_hz.unwrap_or(60) == hz;
        draw_button(c, pr, &format!("{hz}Hz"), None, if sel { BtnStyle::PillSelected } else { BtnStyle::Secondary }, state.hover == Some(HitId::LiveHzPreset(i)), state.pressed == Some(HitId::LiveHzPreset(i)), false, false, state.fonts.small, scale, theme);
        state.hit_rects.push((HitId::LiveHzPreset(i), pr));
    }

    c.draw_text("旋转", r(404.0, 236.0, 44.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let rot_widths = [76.0, 76.0, 58.0, 58.0];
    let mut rx = 452.0;
    for (i, &(label, rot)) in ED_ROT_PRESETS.iter().enumerate() {
        let rw = rot_widths[i];
        let pr = r(rx, 233.0, rw, 30.0);
        let sel = v.rotation == rot;
        draw_button(c, pr, label, None, if sel { BtnStyle::PillSelected } else { BtnStyle::Secondary }, state.hover == Some(HitId::LiveRotPreset(i)), state.pressed == Some(HitId::LiveRotPreset(i)), false, false, state.fonts.small, scale, theme);
        state.hit_rects.push((HitId::LiveRotPreset(i), pr));
        rx += rw + 6.0;
    }

    // Row 3: DPI Scale
    c.draw_text("DPI 缩放", r(52.0, 286.0, 62.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    for (i, &(label, dpi_val)) in ED_DPI_PRESETS.iter().enumerate() {
        let pr = r(118.0 + i as f32 * 68.0, 283.0, 62.0, 30.0);
        let sel = v.dpi_scale == dpi_val;
        draw_button(c, pr, label, None, if sel { BtnStyle::PillSelected } else { BtnStyle::Secondary }, state.hover == Some(HitId::LiveDpiPreset(i)), state.pressed == Some(HitId::LiveDpiPreset(i)), false, false, state.fonts.small, scale, theme);
        state.hit_rects.push((HitId::LiveDpiPreset(i), pr));
    }

    // Row 4: Placement + Primary
    c.draw_text("摆放位置", r(52.0, 336.0, 62.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let pl_widths = [60.0, 60.0, 60.0, 60.0, 82.0];
    let mut plx = 118.0;
    for (i, &(label, pl)) in ED_PLACE_PRESETS.iter().enumerate() {
        let pw = pl_widths[i];
        let pr = r(plx, 333.0, pw, 30.0);
        let sel = v.placement == pl;
        draw_button(c, pr, label, None, if sel { BtnStyle::PillSelected } else { BtnStyle::Secondary }, state.hover == Some(HitId::LivePlacePreset(i)), state.pressed == Some(HitId::LivePlacePreset(i)), false, false, state.fonts.small, scale, theme);
        state.hit_rects.push((HitId::LivePlacePreset(i), pr));
        plx += pw + 6.0;
    }

    c.draw_text("设为主屏", r(552.0, 336.0, 68.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let sw_r = r(626.0, 333.0, 56.0, 30.0);
    ToggleSwitch::new(sw_primary_on).draw(c, sw_r, false, scale, theme);
    state.hit_rects.push((HitId::LiveTogglePrimary, sw_r));

    // Summary line
    let pl_txt = match v.placement {
        Placement::Relative { relative: RelativeEdge::Right } => "主屏右侧",
        Placement::Relative { relative: RelativeEdge::Left } => "主屏左侧",
        Placement::Relative { relative: RelativeEdge::Above } => "主屏上方",
        Placement::Relative { relative: RelativeEdge::Below } => "主屏下方",
        Placement::Absolute { .. } => "坐标原点 (0,0)",
    };
    let dpi_txt = v.dpi_scale.map(|d| format!("{d}%")).unwrap_or_else(|| "自动".into());
    let sum = format!(
        "即将应用：{}×{} @ {}Hz · 旋转 {}° · 缩放 {} · 位置：{}{}",
        v.width,
        v.height,
        v.refresh_hz.unwrap_or(60),
        v.rotation,
        dpi_txt,
        pl_txt,
        if v.primary { " · 设为主屏" } else { "" }
    );
    c.draw_text(&sum, r(52.0, 392.0, 736.0, 24.0), state.fonts.body_bold, theme.accent, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    c.draw_text("提示：如需长期复用当前布局，应用后返回工作台右下角「另存当前布局」即可保存为预设。", r(52.0, 424.0, 736.0, 22.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    // Bottom action bar pinned to bottom of card
    let cancel_r = r(566.0 + ew, footer_y, 88.0, 36.0);
    draw_button(c, cancel_r, "取消返回", None, BtnStyle::Secondary, state.hover == Some(HitId::LiveBack), state.pressed == Some(HitId::LiveBack), false, false, state.fonts.body, scale, theme);
    state.hit_rects.push((HitId::LiveBack, cancel_r));

    let apply_r = r(664.0 + ew, footer_y, 140.0, 36.0);
    draw_button(c, apply_r, "立即应用到虚拟屏", Some(Icon::Check), BtnStyle::Primary, state.hover == Some(HitId::LiveApply), state.pressed == Some(HitId::LiveApply), false, false, state.fonts.body_bold, scale, theme);
    state.hit_rects.push((HitId::LiveApply, apply_r));
}

// ---------------------------------------------------------------- Tab 1: 预设参数编辑 (Full-Width, Full-Height Visual Editor)

fn paint_tab_preset_editor(state: &mut GuiState, c: &Canvas, lw: f32, lh: f32, theme: &Theme) {
    let scale = state.dpi as f32 / 96.0;
    let (cx, cy, cw, ch, _) = full_page_rect(lw, lh, MAX_CONTAINER_W);
    let ox = cx - 20.0;
    let oy = cy - 72.0;
    let ew = cw - 800.0;
    let s = |v: f32| v * scale;
    let r = |x: f32, y: f32, w: f32, h: f32| Rect::new(s(x + ox), s(y + oy), s(w), s(h));

    let card = r(20.0, 72.0, cw, ch);
    c.draw_card_shadow(card, s(14.0), theme.shadow);
    c.fill_rounded(card, s(14.0), theme.surface);
    c.stroke_rounded(card, s(14.0), 1.0, theme.line);

    let active_ed_key = state.editor.as_ref().map(|e| e.key.clone()).unwrap_or_default();

    // Top Preset Switcher Bar (y: 84..116)
    let mut px_tab = 36.0;
    let max_tab_x = 576.0 + ew;
    for (idx, it) in state.profiles.items.iter().enumerate() {
        let bw = (it.display_title.chars().count() as f32 * 14.0 + 24.0).clamp(72.0, 118.0);
        if px_tab + bw > max_tab_x {
            break;
        }
        let pr = r(px_tab, 86.0, bw, 30.0);
        let sel = it.key == active_ed_key;
        draw_button(c, pr, &it.display_title, None, if sel { BtnStyle::PillSelected } else { BtnStyle::Secondary }, state.hover == Some(HitId::EdSelectProfile(idx)), state.pressed == Some(HitId::EdSelectProfile(idx)), false, false, state.fonts.small, scale, theme);
        state.hit_rects.push((HitId::EdSelectProfile(idx), pr));
        px_tab += bw + 6.0;
    }

    let new_r = r(582.0 + ew, 86.0, 82.0, 30.0);
    draw_button(c, new_r, "新建预设", Some(Icon::Plus), BtnStyle::Secondary, state.hover == Some(HitId::EdNewProfile), state.pressed == Some(HitId::EdNewProfile), false, false, state.fonts.small, scale, theme);
    state.hit_rects.push((HitId::EdNewProfile, new_r));

    let json_r = r(670.0 + ew, 86.0, 134.0, 30.0);
    draw_button(c, json_r, "打开原始 JSON", Some(Icon::Folder), BtnStyle::Ghost, state.hover == Some(HitId::EdOpenJson), state.pressed == Some(HitId::EdOpenJson), false, false, state.fonts.small, scale, theme);
    state.hit_rects.push((HitId::EdOpenJson, json_r));

    c.draw_line(s(36.0 + ox), s(126.0 + oy), s(804.0 + ox + ew), s(126.0 + oy), 1.0, theme.line);

    let Some(ed) = state.editor.as_ref() else {
        return;
    };
    let hotkey = ed.draft.hotkey.clone();
    let phys_mode = ed.draft.physical.mode;
    let virt_len = ed.draft.virtual_displays.len();
    let sel_v = ed.selected_virt;
    let active_v = ed.draft.virtual_displays.get(sel_v).cloned();
    let sw_primary_on = ed.sw_primary.on;

    // Row 1: Description + Global Hotkey pills (full key names so there's zero ambiguity)
    c.draw_text("场景描述", r(36.0, 142.0, 66.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let desc_fr = r(104.0, 138.0, 242.0 + ew, 32.0);
    c.fill_rounded(desc_fr, s(8.0), theme.surface_2);
    c.stroke_rounded(desc_fr, s(8.0), 1.0, theme.line_2);

    c.draw_text("全局快捷键", r(356.0 + ew, 142.0, 74.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let hk_widths = [34.0, 78.0, 78.0, 78.0, 78.0];
    let mut hkx = 434.0 + ew;
    for (i, &(label, val)) in ED_HOTKEYS.iter().enumerate() {
        let hw = hk_widths[i];
        let pr = r(hkx, 139.0, hw, 30.0);
        let selected = hotkey.as_deref() == val;
        draw_button(c, pr, label, None, if selected { BtnStyle::PillSelected } else { BtnStyle::Secondary }, state.hover == Some(HitId::EdHotkey(i)), state.pressed == Some(HitId::EdHotkey(i)), false, false, state.fonts.small, scale, theme);
        state.hit_rects.push((HitId::EdHotkey(i), pr));
        hkx += hw + 6.0;
    }

    // Row 2: Physical Display Policy
    c.draw_text("物理屏策略", r(36.0, 186.0, 78.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let phys_opts = [
        ("保持物理屏不变", PhysicalMode::Keep, 128.0),
        ("启用全部物理屏", PhysicalMode::EnableAll, 128.0),
        ("关闭全部物理屏（仅虚拟屏）", PhysicalMode::DisableAll, 194.0),
    ];
    let mut px = 118.0;
    for (i, (label, mode, w)) in phys_opts.iter().enumerate() {
        let pr = r(px, 183.0, *w, 30.0);
        let selected = phys_mode == *mode;
        draw_button(c, pr, label, None, if selected { BtnStyle::PillSelected } else { BtnStyle::Secondary }, state.hover == Some(HitId::EdPhysMode(i)), state.pressed == Some(HitId::EdPhysMode(i)), false, false, state.fonts.small, scale, theme);
        state.hit_rects.push((HitId::EdPhysMode(i), pr));
        px += w + 8.0;
    }
    if phys_mode == PhysicalMode::Custom {
        let cr = r(px, 183.0, 152.0, 30.0);
        draw_button(c, cr, "保留自定义物理屏布局", None, BtnStyle::PillSelected, false, false, false, false, state.fonts.small, scale, theme);
    }

    c.draw_line(s(36.0 + ox), s(225.0 + oy), s(804.0 + ox + ew), s(225.0 + oy), 1.0, theme.line);

    // Section 2: Virtual Display Tabs + Add/Remove
    c.draw_text("虚拟显示器", r(36.0, 240.0, 82.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let mut vx = 118.0;
    for i in 0..virt_len {
        let tr = r(vx, 237.0, 84.0, 30.0);
        let sel = i == sel_v;
        draw_button(c, tr, &format!("虚拟屏 {}", i + 1), None, if sel { BtnStyle::PillSelected } else { BtnStyle::Secondary }, state.hover == Some(HitId::EdVirtTab(i)), state.pressed == Some(HitId::EdVirtTab(i)), false, false, state.fonts.small, scale, theme);
        state.hit_rects.push((HitId::EdVirtTab(i), tr));
        vx += 90.0;
    }
    let add_vr = r(vx, 237.0, 102.0, 30.0);
    let can_add_v = virt_len < 4;
    draw_button(c, add_vr, "添加虚拟屏", Some(Icon::Plus), BtnStyle::Secondary, state.hover == Some(HitId::EdVirtAdd), state.pressed == Some(HitId::EdVirtAdd), !can_add_v, false, state.fonts.small, scale, theme);
    if can_add_v {
        state.hit_rects.push((HitId::EdVirtAdd, add_vr));
    }
    if virt_len > 0 {
        let rm_vr = r(680.0 + ew, 237.0, 124.0, 30.0);
        draw_button(c, rm_vr, "删除此虚拟屏", Some(Icon::Minus), BtnStyle::Danger, state.hover == Some(HitId::EdVirtRemove), state.pressed == Some(HitId::EdVirtRemove), false, false, state.fonts.small, scale, theme);
        state.hit_rects.push((HitId::EdVirtRemove, rm_vr));
    }

    // Recessed flex: 1 parameter box stretching to pinned bottom action bar
    let footer_y = 72.0 + ch - 52.0;
    let panel_h = (footer_y - 16.0 - 279.0).max(220.0);
    let panel = r(36.0, 279.0, 768.0 + ew, panel_h);
    c.fill_rounded(panel, s(12.0), theme.surface_2);
    c.stroke_rounded(panel, s(12.0), 1.0, theme.line);

    if let Some(v) = active_v {
        // Row 1: Resolution presets + Custom W x H + Register non-standard mode helper
        c.draw_text("分辨率", r(52.0, 300.0, 60.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        for (i, &(label, pw, ph)) in ED_RES_PRESETS.iter().enumerate() {
            let pr = r(118.0 + i as f32 * 94.0, 297.0, 88.0, 30.0);
            let sel = v.width == pw && v.height == ph;
            draw_button(c, pr, label, None, if sel { BtnStyle::PillSelected } else { BtnStyle::Secondary }, state.hover == Some(HitId::EdResPreset(i)), state.pressed == Some(HitId::EdResPreset(i)), false, false, state.fonts.small, scale, theme);
            state.hit_rects.push((HitId::EdResPreset(i), pr));
        }
        let wf = r(504.0, 297.0, 74.0, 30.0);
        c.fill_rounded(wf, s(8.0), theme.surface_2);
        c.stroke_rounded(wf, s(8.0), 1.0, theme.line_2);
        c.draw_text("×", r(579.0, 297.0, 14.0, 30.0), state.fonts.body_bold, theme.ink_3, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        let hf = r(593.0, 297.0, 74.0, 30.0);
        c.fill_rounded(hf, s(8.0), theme.surface_2);
        c.stroke_rounded(hf, s(8.0), 1.0, theme.line_2);

        let reg_r = r(676.0, 297.0, 112.0, 30.0);
        draw_button(c, reg_r, "写入驱动非标", None, BtnStyle::Secondary, state.hover == Some(HitId::EdRegisterCustomMode), state.pressed == Some(HitId::EdRegisterCustomMode), false, false, state.fonts.small, scale, theme);
        state.hit_rects.push((HitId::EdRegisterCustomMode, reg_r));

        // Row 2: Refresh rate + Rotation
        c.draw_text("刷新率", r(52.0, 344.0, 60.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        for (i, &hz) in ED_HZ_PRESETS.iter().enumerate() {
            let pr = r(118.0 + i as f32 * 64.0, 341.0, 58.0, 30.0);
            let sel = v.refresh_hz.unwrap_or(60) == hz;
            draw_button(c, pr, &format!("{hz}Hz"), None, if sel { BtnStyle::PillSelected } else { BtnStyle::Secondary }, state.hover == Some(HitId::EdHzPreset(i)), state.pressed == Some(HitId::EdHzPreset(i)), false, false, state.fonts.small, scale, theme);
            state.hit_rects.push((HitId::EdHzPreset(i), pr));
        }

        c.draw_text("旋转", r(404.0, 344.0, 44.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        let rot_widths = [76.0, 76.0, 58.0, 58.0];
        let mut rx = 452.0;
        for (i, &(label, rot)) in ED_ROT_PRESETS.iter().enumerate() {
            let rw = rot_widths[i];
            let pr = r(rx, 341.0, rw, 30.0);
            let sel = v.rotation == rot;
            draw_button(c, pr, label, None, if sel { BtnStyle::PillSelected } else { BtnStyle::Secondary }, state.hover == Some(HitId::EdRotPreset(i)), state.pressed == Some(HitId::EdRotPreset(i)), false, false, state.fonts.small, scale, theme);
            state.hit_rects.push((HitId::EdRotPreset(i), pr));
            rx += rw + 6.0;
        }

        // Row 3: DPI Scale
        c.draw_text("DPI 缩放", r(52.0, 388.0, 62.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        for (i, &(label, dpi_val)) in ED_DPI_PRESETS.iter().enumerate() {
            let pr = r(118.0 + i as f32 * 68.0, 385.0, 62.0, 30.0);
            let sel = v.dpi_scale == dpi_val;
            draw_button(c, pr, label, None, if sel { BtnStyle::PillSelected } else { BtnStyle::Secondary }, state.hover == Some(HitId::EdDpiPreset(i)), state.pressed == Some(HitId::EdDpiPreset(i)), false, false, state.fonts.small, scale, theme);
            state.hit_rects.push((HitId::EdDpiPreset(i), pr));
        }

        // Row 4: Relative Placement + Primary Toggle
        c.draw_text("摆放位置", r(52.0, 432.0, 62.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        let pl_widths = [60.0, 60.0, 60.0, 60.0, 82.0];
        let mut plx = 118.0;
        for (i, &(label, pl)) in ED_PLACE_PRESETS.iter().enumerate() {
            let pw = pl_widths[i];
            let pr = r(plx, 429.0, pw, 30.0);
            let sel = v.placement == pl;
            draw_button(c, pr, label, None, if sel { BtnStyle::PillSelected } else { BtnStyle::Secondary }, state.hover == Some(HitId::EdPlacePreset(i)), state.pressed == Some(HitId::EdPlacePreset(i)), false, false, state.fonts.small, scale, theme);
            state.hit_rects.push((HitId::EdPlacePreset(i), pr));
            plx += pw + 6.0;
        }

        c.draw_text("设为主屏", r(552.0, 432.0, 68.0, 24.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        let sw_r = r(626.0, 429.0, 56.0, 30.0);
        ToggleSwitch::new(sw_primary_on).draw(c, sw_r, false, scale, theme);
        state.hit_rects.push((HitId::EdTogglePrimary, sw_r));

        // Row 5: Live readable summary
        let pl_txt = match v.placement {
            Placement::Relative { relative: RelativeEdge::Right } => "主屏右侧",
            Placement::Relative { relative: RelativeEdge::Left } => "主屏左侧",
            Placement::Relative { relative: RelativeEdge::Above } => "主屏上方",
            Placement::Relative { relative: RelativeEdge::Below } => "主屏下方",
            Placement::Absolute { .. } => "坐标原点 (0,0)",
        };
        let dpi_txt = v.dpi_scale.map(|d| format!("{d}%")).unwrap_or_else(|| "自动".into());
        let sum = format!(
            "当前虚拟屏 {} 预览：{}×{} @ {}Hz · 旋转 {}° · 缩放 {} · 位置：{}{}",
            sel_v + 1,
            v.width,
            v.height,
            v.refresh_hz.unwrap_or(60),
            v.rotation,
            dpi_txt,
            pl_txt,
            if v.primary { " · 设为主屏" } else { "" }
        );
        c.draw_text(&sum, r(52.0, 474.0, 736.0 + ew, 24.0), state.fonts.small, theme.accent, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

        // On tall/wide viewports, render a 2-column virtual display overview grid below the form
        if virt_len > 0 && panel_h >= 326.0 {
            let grid_y = 514.0;
            let grid_w = 736.0 + ew;
            c.draw_line(s(52.0 + ox), s(grid_y - 8.0 + oy), s(52.0 + grid_w + ox), s(grid_y - 8.0 + oy), 1.0, theme.line);
            c.draw_text("本预设虚拟显示器一览（点击卡片切换编辑）", r(52.0, grid_y, grid_w, 20.0), state.fonts.small, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            let cols = if cw >= 1100.0 { 2usize } else { 1usize };
            let col_gap = 12.0;
            let card_w = if cols == 2 { (grid_w - col_gap) * 0.5 } else { grid_w };
            let card_h = 54.0;
            let all_v = state.editor.as_ref().map(|e| e.draft.virtual_displays.clone()).unwrap_or_default();
            for (vi, vd) in all_v.iter().enumerate() {
                let row = vi / cols;
                let col = vi % cols;
                let cy_card = grid_y + 26.0 + row as f32 * (card_h + 10.0);
                if cy_card + card_h > 279.0 + panel_h - 12.0 {
                    break;
                }
                let cx_card = 52.0 + col as f32 * (card_w + col_gap);
                let vr = r(cx_card, cy_card, card_w, card_h);
                let is_sel = vi == sel_v;
                let is_hov = state.hover == Some(HitId::EdVirtTab(vi));
                c.fill_rounded(vr, s(10.0), if is_sel { theme.accent_soft } else if is_hov { theme.surface } else { theme.surface });
                c.stroke_rounded(vr, s(10.0), if is_sel { 1.8 } else { 1.0 }, if is_sel { theme.accent } else if is_hov { theme.line_2 } else { theme.line });
                let title_v = format!("虚拟屏 {}{}", vi + 1, if vd.primary { " · 主屏" } else { "" });
                let detail_v = format!(
                    "{}×{} @ {}Hz · 旋转 {}° · 缩放 {}",
                    vd.width,
                    vd.height,
                    vd.refresh_hz.unwrap_or(60),
                    vd.rotation,
                    vd.dpi_scale.map(|d| format!("{d}%")).unwrap_or_else(|| "自动".into())
                );
                c.draw_text(&title_v, r(cx_card + 14.0, cy_card + 6.0, card_w - 28.0, 20.0), state.fonts.body_bold, if is_sel { theme.accent } else { theme.ink }, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                c.draw_text(&detail_v, r(cx_card + 14.0, cy_card + 28.0, card_w - 28.0, 18.0), state.fonts.mono, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                state.hit_rects.push((HitId::EdVirtTab(vi), vr));
            }
        }
    } else {
        c.draw_text(
            "当前场景不含虚拟显示器（纯物理屏模式）。\n如需添加扩展屏或调试屏，请点击上方「+ 添加虚拟屏」。",
            panel.inset(s(24.0)),
            state.fonts.body,
            theme.ink_2,
            DT_CENTER | DT_VCENTER | DT_WORDBREAK,
        );
    }

    // Bottom action bar pinned to bottom of card
    c.draw_text("保存时自动校验防黑屏规则；特殊非标分辨率可点「写入驱动非标」", r(36.0, footer_y + 6.0, 440.0 + ew, 24.0), state.fonts.small, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let reset_r = r(492.0 + ew, footer_y, 76.0, 36.0);
    draw_button(c, reset_r, "重置", None, BtnStyle::Secondary, state.hover == Some(HitId::EdReset), state.pressed == Some(HitId::EdReset), false, false, state.fonts.body, scale, theme);
    state.hit_rects.push((HitId::EdReset, reset_r));

    let save_r = r(576.0 + ew, footer_y, 100.0, 36.0);
    draw_button(c, save_r, "保存修改", Some(Icon::Save), BtnStyle::Secondary, state.hover == Some(HitId::EdSave), state.pressed == Some(HitId::EdSave), false, false, state.fonts.body_bold, scale, theme);
    state.hit_rects.push((HitId::EdSave, save_r));

    let apply_r = r(684.0 + ew, footer_y, 120.0, 36.0);
    draw_button(c, apply_r, "保存并应用", Some(Icon::Check), BtnStyle::Primary, state.hover == Some(HitId::EdSaveAndApply), state.pressed == Some(HitId::EdSaveAndApply), false, false, state.fonts.body_bold, scale, theme);
    state.hit_rects.push((HitId::EdSaveAndApply, apply_r));
}

fn draw_topology_canvas(
    c: &Canvas,
    area: Rect,
    displays: &[DisplayInfo],
    hover_idx: Option<usize>,
    fonts: &Fonts,
    dpi: i32,
    theme: &Theme,
) -> Vec<(usize, Rect)> {
    let mut hits = Vec::new();
    let s = |v: f32| v * dpi as f32 / 96.0;
    c.fill_rounded(area, s(12.0), theme.surface_2);
    c.stroke_rounded(area, s(12.0), 1.0, theme.line);

    if displays.is_empty() {
        c.draw_text("未检测到活动显示器", area, fonts.body, theme.ink_3, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        return hits;
    }

    let mut min_x = i32::MAX;
    let mut max_x = i32::MIN;
    let mut min_y = i32::MAX;
    let mut max_y = i32::MIN;
    let boxes: Vec<(usize, &DisplayInfo, i32, i32, i32, i32)> = displays
        .iter()
        .enumerate()
        .map(|(idx, d)| {
            let (dw, dh) = desktop_size(d.width.max(640), d.height.max(480), d.rotation);
            let (x1, y1, x2, y2) = (d.x, d.y, d.x + dw as i32, d.y + dh as i32);
            min_x = min_x.min(x1);
            max_x = max_x.max(x2);
            min_y = min_y.min(y1);
            max_y = max_y.max(y2);
            (idx, d, x1, y1, x2, y2)
        })
        .collect();

    let pad = s(16.0);
    let aw = (area.w - pad * 2.0).max(1.0);
    let ah = (area.h - pad * 2.0).max(1.0);
    let sw = (max_x - min_x).max(1) as f32;
    let sh = (max_y - min_y).max(1) as f32;

    // Cap single-display card dimensions on large 2K/4K/ultrawide canvases so a lone monitor
    // is never stretched awkwardly huge while multi-monitor layouts still fill available space.
    let max_disp_w = boxes.iter().map(|b| (b.4 - b.2).max(1)).max().unwrap_or(1920) as f32;
    let max_disp_h = boxes.iter().map(|b| (b.5 - b.3).max(1)).max().unwrap_or(1080) as f32;
    let max_card_scale = (s(660.0) / max_disp_w).min(s(380.0) / max_disp_h);
    let scale = (aw / sw).min(ah / sh).min(max_card_scale);

    let ox = area.x + pad + (aw - sw * scale) * 0.5;
    let oy = area.y + pad + (ah - sh * scale) * 0.5;

    for (idx, d, x1, y1, x2, y2) in boxes {
        let mr = Rect::new(
            ox + (x1 - min_x) as f32 * scale + 3.0,
            oy + (y1 - min_y) as f32 * scale + 3.0,
            ((x2 - x1) as f32 * scale - 6.0).max(s(56.0)),
            ((y2 - y1) as f32 * scale - 6.0).max(s(44.0)),
        );
        let is_hov = d.is_parsec && hover_idx == Some(idx);
        let (fill, border) = if d.is_parsec {
            (if is_hov { theme.accent_soft } else { theme.virt_bg }, if is_hov { theme.accent } else { theme.virt_border })
        } else {
            (theme.phys_bg, theme.phys_border)
        };

        c.draw_card_shadow(mr, s(10.0), theme.shadow);
        c.fill_rounded(mr, s(10.0), fill);
        c.stroke_rounded(mr, s(10.0), if d.primary || is_hov { 2.2 } else { 1.4 }, border);

        if d.is_parsec {
            hits.push((idx, mr));
            if mr.w > s(96.0) {
                let badge = Rect::new(mr.x + s(7.0), mr.y + s(7.0), s(52.0), s(18.0));
                c.fill_rounded(badge, s(9.0), if is_hov { theme.accent } else { theme.surface });
                c.draw_text("点击调参", badge, fonts.small, if is_hov { Argb::rgb(255, 255, 255) } else { theme.accent }, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }
        }

        if d.primary && mr.w > s(86.0) {
            let pr = Rect::new(mr.right() - s(44.0), mr.y + s(7.0), s(36.0), s(18.0));
            c.fill_rounded(pr, s(9.0), theme.warn_soft);
            c.draw_text("主屏", pr, fonts.small, theme.warn, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }

        let name = if d.friendly_name.is_empty() { &d.gdi_name } else { &d.friendly_name };
        let dpi_s = d.dpi_scale.map(|v| format!("{v}%")).unwrap_or_else(|| "-".into());
        let rot_s = if d.rotation == 0 { String::new() } else { format!(" · 旋转{}°", d.rotation) };
        let has_top_badge = (d.is_parsec && mr.w > s(96.0)) || (d.primary && mr.w > s(86.0));
        let mid = if has_top_badge && mr.w >= s(112.0) {
            let top = mr.y + s(24.0);
            top + (mr.bottom() - top) * 0.5
        } else {
            mr.y + mr.h * 0.5
        };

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
    hits
}

// ---------------------------------------------------------------- Tab 2: 后台服务与串流

fn paint_tab_service(state: &mut GuiState, c: &Canvas, lw: f32, lh: f32, theme: &Theme) {
    let scale = state.dpi as f32 / 96.0;
    let s = |v: f32| v * scale;
    let r = |x: f32, y: f32, w: f32, h: f32| Rect::new(s(x), s(y), s(w), s(h));

    let (cx, cy, cw, ch, chrome) = full_page_rect(lw, lh, MAX_CONTAINER_W);
    let top_y = cy;
    let top_h = if chrome.short { 164.0 } else { 174.0 };
    let gap = chrome.gap;
    let half_w = (cw - gap) * 0.5;
    let lower_y = top_y + top_h + gap;
    let lower_h = (ch - top_h - gap).clamp(312.0, 380.0);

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
        r(cx, top_y, cw, top_h),
        drv_ok,
        &headline,
        &subline,
        &tag,
        state.fonts.section,
        state.fonts.small,
        state.fonts.mono_bold,
        scale,
        theme,
    );

    let pad = chrome.card_pad;
    let sw_card = r(cx, lower_y, half_w, lower_h);
    c.draw_card_shadow(sw_card, s(14.0), theme.shadow);
    c.fill_rounded(sw_card, s(14.0), theme.surface);
    c.stroke_rounded(sw_card, s(14.0), 1.0, theme.line);

    c.draw_text("系统驻留与后台保活", r(cx + pad, lower_y + 14.0, half_w - pad * 2.0, 24.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let row_w = half_w - pad * 2.0;
    let row1_h = 112.0;
    let row1 = r(cx + pad, lower_y + 50.0, row_w, row1_h);
    c.fill_rounded(row1, s(12.0), theme.surface_2);
    c.stroke_rounded(row1, s(12.0), 1.0, theme.line);
    c.draw_text("开机自动启动", Rect::new(row1.x + s(16.0), row1.y + s(18.0), row1.w - s(104.0), s(22.0)), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let auto_sub = if state.sw_autostart.on {
        "已开启 · 登录桌面后自动静默驻留托盘"
    } else {
        "未开启 · 开启后仅写入当前用户启动项，无需管理员"
    };
    c.draw_text(auto_sub, Rect::new(row1.x + s(16.0), row1.y + s(46.0), row1.w - s(104.0), s(46.0)), state.fonts.small, if state.sw_autostart.on { theme.mint } else { theme.ink_2 }, DT_LEFT | DT_WORDBREAK);
    let sw1_r = Rect::new(row1.right() - s(76.0), row1.y + (row1.h - s(32.0)) * 0.5, s(60.0), s(32.0));
    state.sw_autostart.draw(c, sw1_r, state.focus == FocusZone::SwitchAutostart, scale, theme);
    state.hit_rects.push((HitId::SwitchAutostart, sw1_r));

    let row2_y = lower_y + 50.0 + row1_h + 14.0;
    let row2_h = (lower_y + lower_h - pad - row2_y).max(122.0);
    let row2 = r(cx + pad, row2_y, row_w, row2_h);
    c.fill_rounded(row2, s(12.0), theme.surface_2);
    c.stroke_rounded(row2, s(12.0), 1.0, theme.line);
    c.draw_text("后台保活服务（锁屏不断屏）", Rect::new(row2.x + s(16.0), row2.y + s(16.0), row2.w - s(104.0), s(22.0)), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let svc_sub = format!(
        "当前状态：{}\n在系统会话 0 维持驱动心跳，锁屏或注销时远控不黑屏。\n切换开关将弹出管理员授权安装或卸载服务。",
        state.service_state
    );
    c.draw_text(&svc_sub, Rect::new(row2.x + s(16.0), row2.y + s(42.0), row2.w - s(104.0), (row2.h - s(52.0)).max(s(66.0))), state.fonts.small, if state.sw_service.on { theme.mint } else { theme.ink_2 }, DT_LEFT | DT_WORDBREAK);
    let sw2_r = Rect::new(row2.right() - s(76.0), row2.y + (row2.h - s(32.0)) * 0.5, s(60.0), s(32.0));
    state.sw_service.draw(c, sw2_r, state.focus == FocusZone::SwitchService, scale, theme);
    state.hit_rects.push((HitId::SwitchService, sw2_r));

    let hx = cx + half_w + gap;
    let hook_card = r(hx, lower_y, half_w, lower_h);
    c.draw_card_shadow(hook_card, s(14.0), theme.shadow);
    c.fill_rounded(hook_card, s(14.0), theme.surface);
    c.stroke_rounded(hook_card, s(14.0), 1.0, theme.line);

    let hi = hx + pad;
    let inner_w = half_w - pad * 2.0;
    let cmd_w = inner_w - 72.0;
    c.draw_text("Sunshine / Moonlight 串流联动", r(hi, lower_y + 14.0, inner_w, 24.0), state.fonts.section, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    c.draw_text("复制到串流软件的应用钩子中，自动切换单虚拟屏：", r(hi, lower_y + 40.0, inner_w, 18.0), state.fonts.small, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    c.draw_text("串流启动前执行（切单虚拟屏并关闭物理屏）", r(hi, lower_y + 66.0, inner_w, 18.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let do_box = r(hi, lower_y + 88.0, cmd_w, 38.0);
    c.fill_rounded(do_box, s(9.0), theme.surface_2);
    c.stroke_rounded(do_box, s(9.0), 1.0, theme.line);
    c.draw_text("vdisplay-lite.exe profile stream-only", Rect::new(do_box.x + s(10.0), do_box.y, do_box.w - s(20.0), do_box.h), state.fonts.mono, theme.accent, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    let copy1 = r(hi + cmd_w + 6.0, lower_y + 88.0, 66.0, 38.0);
    draw_button(c, copy1, "复制", Some(Icon::Copy), BtnStyle::Secondary, state.hover == Some(HitId::CopyDoCmd), state.pressed == Some(HitId::CopyDoCmd), false, false, state.fonts.small, scale, theme);
    state.hit_rects.push((HitId::CopyDoCmd, copy1));

    c.draw_text("串流退出后执行（无损恢复物理显示器）", r(hi, lower_y + 140.0, inner_w, 18.0), state.fonts.body_bold, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let undo_box = r(hi, lower_y + 162.0, cmd_w, 38.0);
    c.fill_rounded(undo_box, s(9.0), theme.surface_2);
    c.stroke_rounded(undo_box, s(9.0), 1.0, theme.line);
    c.draw_text("vdisplay-lite.exe profile desktop", Rect::new(undo_box.x + s(10.0), undo_box.y, undo_box.w - s(20.0), undo_box.h), state.fonts.mono, theme.mint, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    let copy2 = r(hi + cmd_w + 6.0, lower_y + 162.0, 66.0, 38.0);
    draw_button(c, copy2, "复制", Some(Icon::Copy), BtnStyle::Secondary, state.hover == Some(HitId::CopyUndoCmd), state.pressed == Some(HitId::CopyUndoCmd), false, false, state.fonts.small, scale, theme);
    state.hit_rects.push((HitId::CopyUndoCmd, copy2));

    let note_y = lower_y + 216.0;
    let note_h = (lower_y + lower_h - pad - note_y).max(76.0);
    let note = r(hi, note_y, inner_w, note_h);
    c.fill_rounded(note, s(10.0), theme.surface_2);
    c.draw_text(
        "说明：点击「复制」会自动填入本程序完整绝对路径。只要托盘或后台服务处于运行状态，串流钩子命令会通过本地管道即时切换并退出，结束串流后原样还原物理高刷。",
        note.inset(s(12.0)),
        state.fonts.small,
        theme.ink_2,
        DT_LEFT | DT_WORDBREAK,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responsive_compact_min_960x640() {
        let ws = workspace_layout(960.0, 640.0);
        assert_eq!(ws.mode, WorkspaceMode::Compact);
        assert!(ws.chrome.short);
        assert_eq!(ws.chrome.header_h, 50.0);
        assert_eq!(ws.chrome.footer_h, 40.0);
        assert!(ws.hero_rect.h >= 280.0 && ws.hero_rect.h <= 340.0);
        // Profiles and Actions sit side-by-side at 960px
        assert_eq!(ws.profiles_rect.y, ws.actions_rect.y);
        assert!(ws.actions_rect.right() <= 960.0 - 15.0);
        assert!(ws.max_main_scroll >= 0.0);
    }

    #[test]
    fn responsive_short_widescreen_1280x720() {
        let ws = workspace_layout(1280.0, 720.0);
        assert_eq!(ws.mode, WorkspaceMode::TwoColumn);
        assert!(ws.chrome.short);
        assert_eq!(ws.max_main_scroll, 0.0);
        assert!(ws.actions_rect.w >= 380.0 && ws.actions_rect.w <= 420.0);
        // Actions pinned to bottom of viewport inside outer padding
        assert!((ws.actions_rect.bottom() - (ws.vp_bot - ws.chrome.outer_pad)).abs() < 1.0);
        // Hero fills full available height
        assert!((ws.hero_rect.bottom() - ws.actions_rect.bottom()).abs() < 1.0);
    }

    #[test]
    fn responsive_standard_1080p_125dpi() {
        // 1920x1080 @ 125% DPI maximized -> ~1536x832 logical
        let ws = workspace_layout(1536.0, 832.0);
        assert_eq!(ws.mode, WorkspaceMode::TwoColumn);
        assert!(!ws.chrome.short);
        assert_eq!(ws.max_main_scroll, 0.0);
        assert!(ws.actions_rect.w >= 380.0 && ws.actions_rect.w <= 420.0);
        assert!(ws.profiles_rect.h > 350.0);
    }

    #[test]
    fn responsive_2k_125dpi_and_ultrawide_3440() {
        // 2560x1440 @ 125% DPI maximized -> ~2048x1112 logical
        let ws2k = workspace_layout(2048.0, 1112.0);
        assert_eq!(ws2k.mode, WorkspaceMode::WideTwoColumn);
        assert_eq!(ws2k.max_main_scroll, 0.0);
        assert!(ws2k.actions_rect.w >= 460.0 && ws2k.actions_rect.w <= 520.0);

        // 3440x1440 ultrawide @ 100% DPI -> outer container capped at 2400px centered
        let wsuw = workspace_layout(3440.0, 1400.0);
        assert_eq!(wsuw.mode, WorkspaceMode::WideTwoColumn);
        let total_w = wsuw.actions_rect.right() - wsuw.hero_rect.x;
        assert!((total_w - 2400.0).abs() < 1.0);
        assert!((wsuw.hero_rect.x - (3440.0 - 2400.0) * 0.5).abs() < 1.0);
    }
}
