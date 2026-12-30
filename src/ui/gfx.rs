//! Double-buffered GDI+ anti-aliased rendering engine & crisp vector icon primitives.
//!
//! Uses only built-in Windows system DLLs (`gdi32.dll`, `gdiplus.dll`, `user32.dll`).
//! All vector icons are drawn with rounded stroke caps — zero emoji characters.

use std::ptr;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Graphics::GdiPlus::*;

use crate::ui::theme::Argb;
use crate::win::wide;

/// RAII GDI+ session guard (`GdiplusStartup` / `GdiplusShutdown`).
pub struct GdiPlusGuard {
    token: usize,
}

impl GdiPlusGuard {
    pub fn start() -> Option<Self> {
        let mut token = 0usize;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: 0,
            SuppressExternalCodecs: 0,
        };
        let st = unsafe { GdiplusStartup(&mut token, &input, ptr::null_mut()) };
        if st == 0 { Some(Self { token }) } else { None }
    }
}

impl Drop for GdiPlusGuard {
    fn drop(&mut self) {
        if self.token != 0 {
            unsafe { GdiplusShutdown(self.token) };
        }
    }
}

/// Rectangular bounds in logical/device pixels.
#[derive(Debug, Clone, Copy, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }

    pub fn inset(&self, d: f32) -> Self {
        Self { x: self.x + d, y: self.y + d, w: (self.w - d * 2.0).max(0.0), h: (self.h - d * 2.0).max(0.0) }
    }

    pub fn to_win_rect(&self) -> RECT {
        RECT {
            left: self.x.round() as i32,
            top: self.y.round() as i32,
            right: (self.x + self.w).round() as i32,
            bottom: (self.y + self.h).round() as i32,
        }
    }
}

/// Double-buffered offscreen canvas pairing GDI+ (anti-aliased vector shapes) with GDI ClearType text.
pub struct Canvas {
    target_hdc: HDC,
    mem_dc: HDC,
    bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    gp: *mut GpGraphics,
    width: i32,
    height: i32,
}

impl Canvas {
    pub fn begin(target_hdc: HDC, width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        unsafe {
            let mem_dc = CreateCompatibleDC(target_hdc);
            if mem_dc.is_null() {
                return None;
            }
            let bmp = CreateCompatibleBitmap(target_hdc, width, height);
            if bmp.is_null() {
                DeleteDC(mem_dc);
                return None;
            }
            let old_bmp = SelectObject(mem_dc, bmp);
            SetBkMode(mem_dc, TRANSPARENT as i32);

            let mut gp: *mut GpGraphics = ptr::null_mut();
            if GdipCreateFromHDC(mem_dc, &mut gp) != 0 || gp.is_null() {
                SelectObject(mem_dc, old_bmp);
                DeleteObject(bmp);
                DeleteDC(mem_dc);
                return None;
            }
            GdipSetSmoothingMode(gp, SmoothingModeAntiAlias);
            Some(Self { target_hdc, mem_dc, bmp, old_bmp, gp, width, height })
        }
    }

    pub fn present(self) {
        unsafe {
            BitBlt(self.target_hdc, 0, 0, self.width, self.height, self.mem_dc, 0, 0, SRCCOPY);
        }
        drop(self);
    }

    pub fn fill_rect(&self, r: Rect, color: Argb) {
        unsafe {
            let mut br: *mut GpSolidFill = ptr::null_mut();
            if GdipCreateSolidFill(color.0, &mut br) == 0 && !br.is_null() {
                GdipFillRectangle(self.gp, br.cast(), r.x, r.y, r.w, r.h);
                GdipDeleteBrush(br.cast());
            }
        }
    }

    /// Clip both GDI+ vector primitives and GDI ClearType text to `r`.
    pub fn set_clip(&self, r: Rect) {
        unsafe {
            GdipSetClipRect(self.gp, r.x, r.y, r.w, r.h, CombineModeReplace);
            let rgn = CreateRectRgn(
                r.x.floor() as i32,
                r.y.floor() as i32,
                (r.x + r.w).ceil() as i32,
                (r.y + r.h).ceil() as i32,
            );
            if !rgn.is_null() {
                SelectClipRgn(self.mem_dc, rgn);
                DeleteObject(rgn as _);
            }
        }
    }

    /// Clear clipping on both GDI+ and GDI contexts.
    pub fn reset_clip(&self) {
        unsafe {
            GdipResetClip(self.gp);
            SelectClipRgn(self.mem_dc, ptr::null_mut());
        }
    }

    pub fn fill_rounded(&self, r: Rect, radius: f32, color: Argb) {
        let Some(path) = rounded_path(r, radius) else { return };
        unsafe {
            let mut br: *mut GpSolidFill = ptr::null_mut();
            if GdipCreateSolidFill(color.0, &mut br) == 0 && !br.is_null() {
                GdipFillPath(self.gp, br.cast(), path);
                GdipDeleteBrush(br.cast());
            }
            GdipDeletePath(path);
        }
    }

    pub fn stroke_rounded(&self, r: Rect, radius: f32, width: f32, color: Argb) {
        let Some(path) = rounded_path(r, radius) else { return };
        unsafe {
            let mut pen: *mut GpPen = ptr::null_mut();
            if GdipCreatePen1(color.0, width, UnitPixel, &mut pen) == 0 && !pen.is_null() {
                GdipDrawPath(self.gp, pen, path);
                GdipDeletePen(pen);
            }
            GdipDeletePath(path);
        }
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, radius: f32, color: Argb) {
        if radius <= 0.1 {
            return;
        }
        unsafe {
            let mut br: *mut GpSolidFill = ptr::null_mut();
            if GdipCreateSolidFill(color.0, &mut br) == 0 && !br.is_null() {
                GdipFillEllipse(self.gp, br.cast(), cx - radius, cy - radius, radius * 2.0, radius * 2.0);
                GdipDeleteBrush(br.cast());
            }
        }
    }

    pub fn stroke_circle(&self, cx: f32, cy: f32, radius: f32, width: f32, color: Argb) {
        if radius <= 0.1 {
            return;
        }
        unsafe {
            let mut pen: *mut GpPen = ptr::null_mut();
            if GdipCreatePen1(color.0, width, UnitPixel, &mut pen) == 0 && !pen.is_null() {
                GdipDrawEllipse(self.gp, pen, cx - radius, cy - radius, radius * 2.0, radius * 2.0);
                GdipDeletePen(pen);
            }
        }
    }

    pub fn draw_line(&self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, color: Argb) {
        unsafe {
            let mut pen: *mut GpPen = ptr::null_mut();
            if GdipCreatePen1(color.0, width, UnitPixel, &mut pen) == 0 && !pen.is_null() {
                GdipSetPenStartCap(pen, LineCapRound);
                GdipSetPenEndCap(pen, LineCapRound);
                GdipSetPenLineJoin(pen, LineJoinRound);
                GdipDrawLine(self.gp, pen, x1, y1, x2, y2);
                GdipDeletePen(pen);
            }
        }
    }

    /// Crisp ClearType text rendered via GDI onto the shared offscreen memory DC.
    pub fn draw_text(&self, text: &str, r: Rect, font: HFONT, color: Argb, flags: u32) {
        if text.is_empty() || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let w = wide(text);
        let mut rc = r.to_win_rect();
        unsafe {
            let old = SelectObject(self.mem_dc, font);
            SetTextColor(self.mem_dc, color.to_colorref());
            DrawTextW(self.mem_dc, w.as_ptr(), -1, &mut rc, flags);
            SelectObject(self.mem_dc, old);
        }
    }

    /// Measure single-line text pixel width using the exact ClearType font metrics.
    pub fn measure_text_width(&self, text: &str, font: HFONT) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let w = wide(text);
        let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        unsafe {
            let old = SelectObject(self.mem_dc, font);
            DrawTextW(self.mem_dc, w.as_ptr(), -1, &mut rc, DT_CALCRECT | DT_SINGLELINE);
            SelectObject(self.mem_dc, old);
        }
        (rc.right - rc.left) as f32
    }

    /// Draw an anti-aliased open circular arc with rounded caps.
    pub fn draw_arc(&self, cx: f32, cy: f32, radius: f32, start_deg: f32, sweep_deg: f32, width: f32, color: Argb) {
        if radius <= 0.1 {
            return;
        }
        unsafe {
            let mut path: *mut GpPath = ptr::null_mut();
            if GdipCreatePath(FillModeAlternate, &mut path) != 0 || path.is_null() {
                return;
            }
            GdipAddPathArc(path, cx - radius, cy - radius, radius * 2.0, radius * 2.0, start_deg, sweep_deg);
            let mut pen: *mut GpPen = ptr::null_mut();
            if GdipCreatePen1(color.0, width, UnitPixel, &mut pen) == 0 && !pen.is_null() {
                GdipSetPenStartCap(pen, LineCapRound);
                GdipSetPenEndCap(pen, LineCapRound);
                GdipDrawPath(self.gp, pen, path);
                GdipDeletePen(pen);
            }
            GdipDeletePath(path);
        }
    }

    /// Soft 2-layer ambient card elevation shadow.
    pub fn draw_card_shadow(&self, r: Rect, radius: f32, shadow_col: Argb) {
        let a1 = (shadow_col.a() as f32 * 0.45) as u8;
        let a2 = (shadow_col.a() as f32 * 0.25) as u8;
        self.fill_rounded(Rect::new(r.x, r.y + 2.0, r.w, r.h), radius, shadow_col.with_alpha(a1));
        self.fill_rounded(Rect::new(r.x - 1.0, r.y + 5.0, r.w + 2.0, r.h), radius + 1.0, shadow_col.with_alpha(a2));
    }

    /// Visible keyboard focus ring (`2px solid var(--ux-accent)` with 3px offset).
    pub fn draw_focus_ring(&self, r: Rect, radius: f32, accent: Argb) {
        let out = Rect::new(r.x - 3.0, r.y - 3.0, r.w + 6.0, r.h + 6.0);
        self.stroke_rounded(out, radius + 3.0, 2.0, accent);
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            if !self.gp.is_null() {
                GdipDeleteGraphics(self.gp);
            }
            SelectObject(self.mem_dc, self.old_bmp);
            DeleteObject(self.bmp);
            DeleteDC(self.mem_dc);
        }
    }
}

fn rounded_path(r: Rect, radius: f32) -> Option<*mut GpPath> {
    if r.w <= 0.5 || r.h <= 0.5 {
        return None;
    }
    let rad = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
    let d = rad * 2.0;
    unsafe {
        let mut path: *mut GpPath = ptr::null_mut();
        if GdipCreatePath(FillModeAlternate, &mut path) != 0 || path.is_null() {
            return None;
        }
        if rad < 0.5 {
            GdipAddPathLine(path, r.x, r.y, r.x + r.w, r.y);
            GdipAddPathLine(path, r.x + r.w, r.y, r.x + r.w, r.y + r.h);
            GdipAddPathLine(path, r.x + r.w, r.y + r.h, r.x, r.y + r.h);
            GdipClosePathFigure(path);
        } else {
            GdipAddPathArc(path, r.x, r.y, d, d, 180.0, 90.0);
            GdipAddPathArc(path, r.x + r.w - d, r.y, d, d, 270.0, 90.0);
            GdipAddPathArc(path, r.x + r.w - d, r.y + r.h - d, d, d, 0.0, 90.0);
            GdipAddPathArc(path, r.x, r.y + r.h - d, d, d, 90.0, 90.0);
            GdipClosePathFigure(path);
        }
        Some(path)
    }
}

/// Vector stroke icons drawn via GDI+ (replaces all emoji/text symbols).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Monitor,
    DualMonitor,
    Tablet,
    Stream,
    Plus,
    Minus,
    Refresh,
    Shield,
    Save,
    Folder,
    Copy,
    Trash,
    Check,
    Cross,
    Log,
    Minimize,
    Power,
    Edit,
    Back,
    Maximize,
    Restore,
}

pub fn draw_icon(c: &Canvas, icon: Icon, cx: f32, cy: f32, size: f32, stroke: f32, color: Argb) {
    let u = size / 24.0;
    let x = |v: f32| cx + (v - 12.0) * u;
    let y = |v: f32| cy + (v - 12.0) * u;

    match icon {
        Icon::Monitor => {
            c.stroke_rounded(Rect::new(x(3.0), y(4.0), 18.0 * u, 12.0 * u), 2.5 * u, stroke, color);
            c.draw_line(x(9.0), y(20.0), x(15.0), y(20.0), stroke, color);
            c.draw_line(x(12.0), y(16.0), x(12.0), y(20.0), stroke, color);
        }
        Icon::DualMonitor => {
            c.stroke_rounded(Rect::new(x(2.0), y(4.5), 11.5 * u, 11.0 * u), 2.0 * u, stroke, color);
            c.stroke_rounded(Rect::new(x(15.5), y(3.0), 6.5 * u, 14.0 * u), 1.8 * u, stroke, color);
            c.draw_line(x(5.5), y(19.5), x(10.0), y(19.5), stroke, color);
        }
        Icon::Tablet => {
            c.stroke_rounded(Rect::new(x(3.5), y(5.0), 17.0 * u, 14.0 * u), 2.5 * u, stroke, color);
            c.fill_circle(x(17.5), y(12.0), 1.1 * u, color);
        }
        Icon::Stream => {
            // Play triangle inside monitor frame
            c.stroke_rounded(Rect::new(x(3.0), y(4.5), 18.0 * u, 13.5 * u), 2.5 * u, stroke, color);
            c.draw_line(x(10.0), y(8.5), x(15.5), y(11.2), stroke, color);
            c.draw_line(x(15.5), y(11.2), x(10.0), y(14.0), stroke, color);
            c.draw_line(x(10.0), y(8.5), x(10.0), y(14.0), stroke, color);
        }
        Icon::Plus => {
            c.draw_line(x(12.0), y(5.5), x(12.0), y(18.5), stroke, color);
            c.draw_line(x(5.5), y(12.0), x(18.5), y(12.0), stroke, color);
        }
        Icon::Minus => {
            c.draw_line(x(5.5), y(12.0), x(18.5), y(12.0), stroke, color);
        }
        Icon::Refresh => {
            // Open 275-deg circular arc + crisp top-right arrowhead (unmistakable refresh glyph)
            c.draw_arc(cx, cy, 6.8 * u, 20.0, 285.0, stroke, color);
            c.draw_line(x(16.6), y(5.0), x(17.8), y(9.2), stroke, color);
            c.draw_line(x(13.4), y(8.2), x(17.8), y(9.2), stroke, color);
        }
        Icon::Shield => {
            c.draw_line(x(12.0), y(3.0), x(19.0), y(6.0), stroke, color);
            c.draw_line(x(19.0), y(6.0), x(18.0), y(14.0), stroke, color);
            c.draw_line(x(18.0), y(14.0), x(12.0), y(20.5), stroke, color);
            c.draw_line(x(12.0), y(20.5), x(6.0), y(14.0), stroke, color);
            c.draw_line(x(6.0), y(14.0), x(5.0), y(6.0), stroke, color);
            c.draw_line(x(5.0), y(6.0), x(12.0), y(3.0), stroke, color);
        }
        Icon::Save => {
            c.stroke_rounded(Rect::new(x(4.0), y(4.0), 16.0 * u, 16.0 * u), 2.5 * u, stroke, color);
            c.stroke_rounded(Rect::new(x(7.5), y(4.0), 9.0 * u, 5.5 * u), 1.0 * u, stroke, color);
            c.stroke_rounded(Rect::new(x(7.0), y(13.5), 10.0 * u, 6.5 * u), 1.0 * u, stroke, color);
        }
        Icon::Folder => {
            c.stroke_rounded(Rect::new(x(3.0), y(6.0), 18.0 * u, 13.0 * u), 2.2 * u, stroke, color);
            c.draw_line(x(3.5), y(9.0), x(20.5), y(9.0), stroke, color);
        }
        Icon::Copy => {
            c.stroke_rounded(Rect::new(x(8.5), y(8.5), 11.5 * u, 11.5 * u), 2.0 * u, stroke, color);
            c.draw_line(x(15.5), y(8.0), x(15.5), y(4.5), stroke, color);
            c.draw_line(x(15.5), y(4.5), x(4.5), y(4.5), stroke, color);
            c.draw_line(x(4.5), y(4.5), x(4.5), y(15.5), stroke, color);
            c.draw_line(x(4.5), y(15.5), x(8.0), y(15.5), stroke, color);
        }
        Icon::Trash => {
            c.draw_line(x(4.5), y(7.0), x(19.5), y(7.0), stroke, color);
            c.draw_line(x(9.0), y(4.5), x(15.0), y(4.5), stroke, color);
            c.stroke_rounded(Rect::new(x(6.5), y(7.0), 11.0 * u, 13.0 * u), 2.0 * u, stroke, color);
            c.draw_line(x(10.0), y(10.5), x(10.0), y(16.5), stroke, color);
            c.draw_line(x(14.0), y(10.5), x(14.0), y(16.5), stroke, color);
        }
        Icon::Check => {
            c.draw_line(x(5.5), y(12.5), x(10.0), y(17.0), stroke, color);
            c.draw_line(x(10.0), y(17.0), x(18.5), y(7.5), stroke, color);
        }
        Icon::Cross => {
            c.draw_line(x(6.5), y(6.5), x(17.5), y(17.5), stroke, color);
            c.draw_line(x(17.5), y(6.5), x(6.5), y(17.5), stroke, color);
        }
        Icon::Log => {
            c.stroke_rounded(Rect::new(x(4.5), y(3.5), 15.0 * u, 17.0 * u), 2.2 * u, stroke, color);
            c.draw_line(x(8.0), y(8.5), x(16.0), y(8.5), stroke, color);
            c.draw_line(x(8.0), y(12.0), x(16.0), y(12.0), stroke, color);
            c.draw_line(x(8.0), y(15.5), x(13.0), y(15.5), stroke, color);
        }
        Icon::Minimize => {
            c.draw_line(x(5.0), y(16.5), x(19.0), y(16.5), stroke, color);
            c.draw_line(x(12.0), y(5.5), x(12.0), y(13.0), stroke, color);
            c.draw_line(x(8.5), y(9.8), x(12.0), y(13.3), stroke, color);
            c.draw_line(x(15.5), y(9.8), x(12.0), y(13.3), stroke, color);
        }
        Icon::Power => {
            c.draw_line(x(12.0), y(4.0), x(12.0), y(11.5), stroke, color);
            c.stroke_circle(cx, cy + 1.0 * u, 6.8 * u, stroke, color);
        }
        Icon::Edit => {
            c.draw_line(x(15.5), y(4.5), x(19.5), y(8.5), stroke, color);
            c.draw_line(x(15.5), y(4.5), x(5.5), y(14.5), stroke, color);
            c.draw_line(x(19.5), y(8.5), x(9.5), y(18.5), stroke, color);
            c.draw_line(x(5.5), y(14.5), x(4.5), y(19.5), stroke, color);
            c.draw_line(x(4.5), y(19.5), x(9.5), y(18.5), stroke, color);
        }
        Icon::Back => {
            c.draw_line(x(19.0), y(12.0), x(5.5), y(12.0), stroke, color);
            c.draw_line(x(11.0), y(6.5), x(5.5), y(12.0), stroke, color);
            c.draw_line(x(11.0), y(17.5), x(5.5), y(12.0), stroke, color);
        }
        Icon::Maximize => {
            c.stroke_rounded(Rect::new(x(5.5), y(5.5), 13.0 * u, 13.0 * u), 2.0 * u, stroke, color);
        }
        Icon::Restore => {
            c.stroke_rounded(Rect::new(x(5.0), y(8.5), 10.5 * u, 10.5 * u), 1.8 * u, stroke, color);
            c.draw_line(x(8.5), y(8.0), x(8.5), y(5.5), stroke, color);
            c.draw_line(x(8.5), y(5.5), x(18.5), y(5.5), stroke, color);
            c.draw_line(x(18.5), y(5.5), x(18.5), y(15.5), stroke, color);
            c.draw_line(x(18.5), y(15.5), x(16.0), y(15.5), stroke, color);
        }
    }
}
