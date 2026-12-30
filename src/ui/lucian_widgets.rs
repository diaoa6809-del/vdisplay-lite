// Lucian UX/UI Prompt #013 · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/#013
// Lucian UX/UI Prompt #015 · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/#015
// Lucian UX/UI Prompt #238 · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/#238
// Lucian UX/UI Prompt #416 · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/#416
//!
//! Static, DPI-scaled light-theme GDI+ UI components adapted from Lucian UX/UI geometry.
//! Every internal dimension is multiplied by `scale` (`dpi / 96.0`) so text and cards
//! never clip or overflow at 125% / 150% / 200% scaling.

use windows_sys::Win32::Graphics::Gdi::{DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, HFONT};

use crate::ui::gfx::{Canvas, Icon, Rect, draw_icon};
use crate::ui::theme::{Argb, Theme};

// ================================================================ #416 Segmented Tabs (Static)

pub struct SegmentedTabs {
    pub labels: [&'static str; 3],
    pub selected: usize,
}

impl SegmentedTabs {
    pub fn new(labels: [&'static str; 3]) -> Self {
        Self { labels, selected: 0 }
    }

    pub fn select(&mut self, idx: usize) {
        self.selected = idx.min(self.labels.len() - 1);
    }

    pub fn draw(&self, c: &Canvas, r: Rect, hover: Option<usize>, focused: bool, font: HFONT, scale: f32, theme: &Theme) {
        let pad = 4.0 * scale;
        let rad = 10.0 * scale;
        let tab_w = (r.w - pad * 2.0) / self.labels.len() as f32;

        c.fill_rounded(r, rad, theme.surface_2);
        c.stroke_rounded(r, rad, 1.0, theme.line);

        let thumb = Rect::new(r.x + pad + self.selected as f32 * tab_w, r.y + pad, tab_w, r.h - pad * 2.0);
        c.draw_card_shadow(thumb, 7.0 * scale, theme.shadow);
        c.fill_rounded(thumb, 7.0 * scale, theme.surface);
        c.stroke_rounded(thumb, 7.0 * scale, 1.0, theme.line);

        for (i, label) in self.labels.iter().enumerate() {
            let trc = Rect::new(r.x + pad + i as f32 * tab_w, r.y + pad, tab_w, r.h - pad * 2.0);
            let col = if i == self.selected {
                theme.ink
            } else if hover == Some(i) {
                theme.ink_2
            } else {
                theme.ink_3
            };
            c.draw_text(label, trc, font, col, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }

        if focused {
            c.draw_focus_ring(r, rad, theme.accent);
        }
    }
}

// ================================================================ #013 Toggle Switch (Static)

pub struct ToggleSwitch {
    pub on: bool,
}

impl ToggleSwitch {
    pub fn new(on: bool) -> Self {
        Self { on }
    }

    pub fn draw(&self, c: &Canvas, r: Rect, focused: bool, scale: f32, theme: &Theme) {
        let rad = r.h * 0.5;
        let track_col = if self.on { theme.accent } else { theme.surface_3 };
        c.fill_rounded(r, rad, track_col);
        c.stroke_rounded(r, rad, 1.0, if self.on { theme.accent } else { theme.line_2 });

        let pad = r.h * 0.12;
        let d = r.h - pad * 2.0;
        let knob_x = if self.on { r.right() - pad - d } else { r.x + pad };
        let knob = Rect::new(knob_x, r.y + pad, d, d);

        c.fill_rounded(Rect::new(knob.x, knob.y + scale, knob.w, knob.h), d * 0.5, Argb::rgba(0, 0, 0, 36));
        c.fill_rounded(knob, d * 0.5, Argb::rgb(255, 255, 255));

        let cx = knob.x + d * 0.5;
        let cy = knob.y + d * 0.5;
        if self.on {
            draw_icon(c, Icon::Check, cx, cy, d * 0.58, 1.8 * scale, theme.accent);
        } else {
            draw_icon(c, Icon::Cross, cx, cy, d * 0.52, 1.6 * scale, theme.ink_3);
        }

        if focused {
            c.draw_focus_ring(r, rad, theme.accent);
        }
    }
}

// ================================================================ #015 Profile Radio Cards (Scrollable)

pub struct ProfileCardItem {
    pub key: String,
    pub display_title: String,
    pub description: String,
    pub virtual_count: usize,
    pub hotkey: Option<String>,
    pub icon: Icon,
}

pub struct ProfileRadioDeck {
    pub items: Vec<ProfileCardItem>,
    pub selected: usize,
    pub scroll: usize,
    pub visible_count: usize,
    pub active_key: Option<String>,
}

pub const VISIBLE_PROFILES: usize = 4;

impl ProfileRadioDeck {
    pub fn new() -> Self {
        Self { items: Vec::new(), selected: 0, scroll: 0, visible_count: VISIBLE_PROFILES, active_key: None }
    }

    pub fn set_visible_count(&mut self, count: usize) {
        self.visible_count = count.max(1);
        let max_scroll = self.items.len().saturating_sub(self.visible_count);
        self.scroll = self.scroll.min(max_scroll);
    }

    pub fn is_scrollable(&self) -> bool {
        self.items.len() > self.visible_count
    }

    pub fn select(&mut self, idx: usize) {
        if self.items.is_empty() {
            return;
        }
        self.selected = idx.min(self.items.len() - 1);
        self.ensure_selected_visible();
    }

    pub fn scroll_by(&mut self, delta: isize) {
        if self.items.len() <= self.visible_count {
            self.scroll = 0;
            return;
        }
        let max_scroll = self.items.len() - self.visible_count;
        self.scroll = (self.scroll as isize + delta).clamp(0, max_scroll as isize) as usize;
    }

    pub fn ensure_selected_visible(&mut self) {
        if self.items.len() <= self.visible_count {
            self.scroll = 0;
            return;
        }
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + self.visible_count {
            self.scroll = self.selected + 1 - self.visible_count;
        }
        let max_scroll = self.items.len().saturating_sub(self.visible_count);
        self.scroll = self.scroll.min(max_scroll);
    }

    pub fn snap_to_active(&mut self) {
        if let Some(ref key) = self.active_key {
            if let Some(pos) = self.items.iter().position(|it| &it.key == key) {
                self.selected = pos;
            }
        }
        self.ensure_selected_visible();
    }

    pub fn visible_range(&self) -> std::ops::Range<usize> {
        let start = self.scroll.min(self.items.len());
        let end = (start + self.visible_count).min(self.items.len());
        start..end
    }

    pub fn card_rect(&self, area: Rect, vis_row: usize, card_h: f32, gap: f32, has_scrollbar: bool, scale: f32) -> Rect {
        let w = if has_scrollbar { area.w - 10.0 * scale } else { area.w };
        Rect::new(area.x, area.y + vis_row as f32 * (card_h + gap), w, card_h)
    }

    pub fn draw(
        &self,
        c: &Canvas,
        area: Rect,
        card_h: f32,
        gap: f32,
        hover: Option<usize>,
        focused: bool,
        font_title: HFONT,
        font_sub: HFONT,
        scale: f32,
        theme: &Theme,
    ) {
        let range = self.visible_range();
        let has_scroll = self.is_scrollable();

        for (vis_row, i) in range.enumerate() {
            let item = &self.items[i];
            let r = self.card_rect(area, vis_row, card_h, gap, has_scroll, scale);
            let is_sel = i == self.selected;
            let is_active = self.active_key.as_deref() == Some(item.key.as_str());
            let is_hov = hover == Some(i);

            let bg = if is_sel {
                theme.accent_soft
            } else if is_hov {
                theme.surface_2
            } else {
                theme.surface
            };
            let border = if is_sel {
                theme.accent
            } else if is_hov {
                theme.line_2
            } else {
                theme.line
            };

            let rad = 10.0 * scale;
            c.fill_rounded(r, rad, bg);
            c.stroke_rounded(r, rad, if is_sel { 1.8 } else { 1.0 }, border);

            // Radio dot (fully DPI-scaled)
            let dot_cx = r.x + 18.0 * scale;
            let dot_cy = r.y + r.h * 0.5;
            c.stroke_circle(dot_cx, dot_cy, 6.5 * scale, 1.5 * scale, if is_sel { theme.accent } else { theme.line_2 });
            if is_sel {
                c.fill_circle(dot_cx, dot_cy, 3.5 * scale, theme.accent);
            }

            // Quiet neutral icon tile
            let ic_sz = (card_h - 14.0 * scale).clamp(24.0 * scale, 32.0 * scale);
            let ic_r = Rect::new(r.x + 33.0 * scale, r.y + (r.h - ic_sz) * 0.5, ic_sz, ic_sz);
            let ic_bg = if is_sel { theme.surface } else { theme.surface_2 };
            let ic_fg = if is_sel { theme.accent } else { theme.ink_2 };
            c.fill_rounded(ic_r, 8.0 * scale, ic_bg);
            c.stroke_rounded(ic_r, 8.0 * scale, 1.0, theme.line);
            draw_icon(c, item.icon, ic_r.x + ic_r.w * 0.5, ic_r.y + ic_r.h * 0.5, ic_sz * 0.55, 1.6 * scale, ic_fg);

            // Text block
            let tx_x = ic_r.right() + 10.0 * scale;
            let badge_w = 72.0 * scale;
            let tx_w = (r.right() - tx_x - badge_w - 14.0 * scale).max(60.0 * scale);
            let title_r = Rect::new(tx_x, r.y + 4.0 * scale, tx_w, card_h * 0.44);
            let sub_r = Rect::new(tx_x, r.y + card_h * 0.48, tx_w + 6.0 * scale, card_h * 0.44);

            let title_txt = match item.hotkey.as_deref().filter(|s| !s.is_empty()) {
                Some(hk) => format!("{}  [{}]", item.display_title, hk),
                None => item.display_title.clone(),
            };
            c.draw_text(&title_txt, title_r, font_title, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            c.draw_text(&item.description, sub_r, font_sub, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

            // Status pill
            let badge_h = 22.0 * scale;
            let badge_r = Rect::new(r.right() - badge_w - 10.0 * scale, r.y + (r.h - badge_h) * 0.5, badge_w, badge_h);
            if is_active {
                c.fill_rounded(badge_r, badge_h * 0.5, theme.mint_soft);
                c.draw_text("当前生效", badge_r, font_sub, theme.mint, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            } else {
                let vtxt = if item.virtual_count == 0 {
                    "纯物理".to_string()
                } else {
                    format!("{} 虚拟屏", item.virtual_count)
                };
                c.fill_rounded(badge_r, badge_h * 0.5, theme.surface_2);
                c.draw_text(&vtxt, badge_r, font_sub, theme.ink_3, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }

            if is_sel && focused {
                c.draw_focus_ring(r, rad, theme.accent);
            }
        }

        // Clean vertical scrollbar track + thumb when items exceed visible slots
        if has_scroll {
            let vis = self.visible_count.max(1);
            let total_h = (vis as f32 * card_h + (vis - 1) as f32 * gap).min(area.h);
            let track = Rect::new(area.right() - 5.0 * scale, area.y, 4.0 * scale, total_h);
            c.fill_rounded(track, 2.0 * scale, theme.surface_3);
            let frac = vis as f32 / self.items.len() as f32;
            let thumb_h = (total_h * frac).max(24.0 * scale);
            let max_scroll = (self.items.len() - vis).max(1) as f32;
            let thumb_y = track.y + (total_h - thumb_h) * (self.scroll as f32 / max_scroll);
            c.fill_rounded(Rect::new(track.x, thumb_y, track.w, thumb_h), 2.0 * scale, theme.ink_3);
        }
    }
}

// ================================================================ #238 Status & Uptime Bars (DPI-Scaled)

pub struct StatusUptimeCard {
    pub history: [u8; 30],
}

impl StatusUptimeCard {
    pub fn new() -> Self {
        Self { history: [1; 30] }
    }

    pub fn record_sample(&mut self, state: u8) {
        self.history.rotate_left(1);
        self.history[29] = state;
    }

    pub fn draw(
        &self,
        c: &Canvas,
        r: Rect,
        driver_ok: bool,
        headline: &str,
        subline: &str,
        status_pill: &str,
        font_title: HFONT,
        font_sub: HFONT,
        font_mono: HFONT,
        scale: f32,
        theme: &Theme,
    ) {
        let s = |v: f32| v * scale;
        c.draw_card_shadow(r, s(14.0), theme.shadow);
        c.fill_rounded(r, s(14.0), theme.surface);
        c.stroke_rounded(r, s(14.0), 1.0, theme.line);

        let hd = Rect::new(r.x + s(16.0), r.y + s(14.0), r.w - s(32.0), s(54.0));
        let pill_bg = if driver_ok { theme.mint_soft } else { theme.danger_soft };
        let dot_col = if driver_ok { theme.mint } else { theme.danger };
        c.fill_rounded(hd, s(11.0), pill_bg);

        c.fill_circle(hd.x + s(20.0), hd.y + hd.h * 0.5, s(5.0), dot_col);

        let tag_w = s(106.0);
        let tag_h = s(28.0);
        c.draw_text(
            headline,
            Rect::new(hd.x + s(34.0), hd.y + s(6.0), hd.w - tag_w - s(52.0), s(22.0)),
            font_title,
            dot_col,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        c.draw_text(
            subline,
            Rect::new(hd.x + s(34.0), hd.y + s(29.0), hd.w - tag_w - s(52.0), s(19.0)),
            font_sub,
            theme.ink_2,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );

        let tag_r = Rect::new(hd.right() - tag_w - s(12.0), hd.y + (hd.h - tag_h) * 0.5, tag_w, tag_h);
        c.fill_rounded(tag_r, tag_h * 0.5, theme.surface);
        c.stroke_rounded(tag_r, tag_h * 0.5, 1.0, theme.line);
        c.draw_text(status_pill, tag_r, font_sub, theme.ink, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

        let bar_top = hd.bottom() + s(14.0);
        c.draw_text(
            "驱动心跳健康记录（近 30 次采样）",
            Rect::new(r.x + s(16.0), bar_top, r.w - s(120.0), s(20.0)),
            font_sub,
            theme.ink_2,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
        let healthy = self.history.iter().filter(|&&v| v <= 1).count();
        let pct = format!("{:.1}%", healthy as f32 / 30.0 * 100.0);
        c.draw_text(&pct, Rect::new(r.right() - s(92.0), bar_top, s(76.0), s(20.0)), font_mono, dot_col, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);

        let bars_area = Rect::new(r.x + s(16.0), bar_top + s(24.0), r.w - s(32.0), s(24.0));
        let gap = s(3.0);
        let bw = (bars_area.w - gap * 29.0) / 30.0;
        for (i, &st) in self.history.iter().enumerate() {
            let br = Rect::new(bars_area.x + i as f32 * (bw + gap), bars_area.y, bw, bars_area.h);
            let col = match st {
                3 => theme.danger,
                2 => theme.warn,
                1 => theme.mint,
                _ => theme.surface_3,
            };
            c.fill_rounded(br, s(2.5), col);
        }

        // Properly DPI-scaled bottom axis labels (never clipped!)
        let ax_y = bars_area.bottom() + s(6.0);
        let ax_h = s(18.0);
        c.draw_text("较早", Rect::new(bars_area.x, ax_y, s(60.0), ax_h), font_sub, theme.ink_3, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        c.draw_text("最新", Rect::new(bars_area.right() - s(60.0), ax_y, s(60.0), ax_h), font_sub, theme.ink_3, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);
    }
}

// ================================================================ Clean Tactile Button (DPI-Scaled)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BtnStyle {
    Primary,
    Secondary,
    Danger,
    Ghost,
    PillSelected,
}

pub fn draw_button(
    c: &Canvas,
    r: Rect,
    label: &str,
    icon: Option<Icon>,
    style: BtnStyle,
    hovered: bool,
    pressed: bool,
    disabled: bool,
    focused: bool,
    font: HFONT,
    scale: f32,
    theme: &Theme,
) {
    let dr = if pressed && !disabled { r.inset(0.5 * scale) } else { r };
    let rad = 8.5 * scale;

    let (bg, border, fg) = if disabled {
        (theme.surface_2, theme.line, theme.ink_3)
    } else {
        match style {
            BtnStyle::Primary => {
                let bg = if hovered { theme.accent_hover } else { theme.accent };
                (bg, bg, theme.accent_ink)
            }
            BtnStyle::Secondary => {
                let bg = if hovered { theme.surface_2 } else { theme.surface };
                let bd = if hovered { theme.line_2 } else { theme.line };
                (bg, bd, theme.ink)
            }
            BtnStyle::PillSelected => (theme.accent_soft, theme.accent, theme.accent),
            BtnStyle::Danger => {
                let bg = if hovered { theme.danger } else { theme.danger_soft };
                let fg = if hovered { Argb::rgb(255, 255, 255) } else { theme.danger };
                (bg, theme.danger.with_alpha(90), fg)
            }
            BtnStyle::Ghost => {
                let bg = if hovered { theme.surface_2 } else { Argb::rgba(0, 0, 0, 0) };
                (bg, if hovered { theme.line } else { Argb::rgba(0, 0, 0, 0) }, theme.ink_2)
            }
        }
    };

    if bg.a() > 0 {
        c.fill_rounded(dr, rad, bg);
    }
    if border.a() > 0 {
        c.stroke_rounded(dr, rad, if style == BtnStyle::PillSelected { 1.5 } else { 1.0 }, border);
    }

    if let Some(ic) = icon {
        if label.is_empty() {
            draw_icon(c, ic, dr.x + dr.w * 0.5, dr.y + dr.h * 0.5, 14.0 * scale, 1.6 * scale, fg);
        } else {
            let ic_sz = 13.5 * scale;
            let gap = 5.5 * scale;
            let tw = c.measure_text_width(label, font).min((dr.w - ic_sz - gap - 12.0 * scale).max(16.0 * scale));
            let total = ic_sz + gap + tw;
            let start_x = dr.x + ((dr.w - total) * 0.5).max(6.0 * scale);
            draw_icon(c, ic, start_x + ic_sz * 0.5, dr.y + dr.h * 0.5, ic_sz, 1.6 * scale, fg);
            let tr = Rect::new(start_x + ic_sz + gap, dr.y, (dr.right() - (start_x + ic_sz + gap) - 4.0 * scale).max(12.0 * scale), dr.h);
            c.draw_text(label, tr, font, fg, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        }
    } else {
        c.draw_text(label, dr, font, fg, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    }

    if focused && !disabled {
        c.draw_focus_ring(dr, rad, theme.accent);
    }
}
