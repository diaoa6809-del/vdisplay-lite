// Lucian UX/UI Prompt #013 · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/#013
// Lucian UX/UI Prompt #015 · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/#015
// Lucian UX/UI Prompt #238 · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/#238
// Lucian UX/UI Prompt #416 · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/#416
//!
//! Static, crisp, light-theme GDI+ UI components adapted from Lucian UX/UI geometry
//! (#013 switch, #015 radio cards, #238 status & uptime bars, #416 segmented tabs).
//! Unnecessary continuous/spring animations are intentionally omitted for instant response
//! and maximum readability.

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

    pub fn draw(&self, c: &Canvas, r: Rect, hover: Option<usize>, focused: bool, font: HFONT, theme: &Theme) {
        let pad = 4.0;
        let tab_w = (r.w - pad * 2.0) / self.labels.len() as f32;

        c.fill_rounded(r, 11.0, theme.surface_2);
        c.stroke_rounded(r, 11.0, 1.0, theme.line);

        let thumb = Rect::new(r.x + pad + self.selected as f32 * tab_w, r.y + pad, tab_w, r.h - pad * 2.0);
        c.draw_card_shadow(thumb, 8.0, theme.shadow);
        c.fill_rounded(thumb, 8.0, theme.surface);
        c.stroke_rounded(thumb, 8.0, 1.0, theme.line);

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
            c.draw_focus_ring(r, 11.0, theme.accent);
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

    pub fn draw(&self, c: &Canvas, r: Rect, focused: bool, theme: &Theme) {
        let rad = r.h * 0.5;
        let track_col = if self.on { theme.accent } else { theme.surface_3 };
        c.fill_rounded(r, rad, track_col);
        c.stroke_rounded(r, rad, 1.0, if self.on { theme.accent } else { theme.line_2 });

        let pad = r.h * 0.12;
        let d = r.h - pad * 2.0;
        let knob_x = if self.on { r.right() - pad - d } else { r.x + pad };
        let knob = Rect::new(knob_x, r.y + pad, d, d);

        c.fill_rounded(Rect::new(knob.x, knob.y + 1.0, knob.w, knob.h), d * 0.5, Argb::rgba(0, 0, 0, 36));
        c.fill_rounded(knob, d * 0.5, Argb::rgb(255, 255, 255));

        let cx = knob.x + d * 0.5;
        let cy = knob.y + d * 0.5;
        if self.on {
            draw_icon(c, Icon::Check, cx, cy, d * 0.58, 2.0, theme.accent);
        } else {
            draw_icon(c, Icon::Cross, cx, cy, d * 0.52, 1.8, theme.ink_3);
        }

        if focused {
            c.draw_focus_ring(r, rad, theme.accent);
        }
    }
}

// ================================================================ #015 Profile Radio Cards (Calm)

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
    pub active_key: Option<String>,
}

impl ProfileRadioDeck {
    pub fn new() -> Self {
        Self { items: Vec::new(), selected: 0, active_key: None }
    }

    pub fn select(&mut self, idx: usize) {
        if !self.items.is_empty() {
            self.selected = idx.min(self.items.len() - 1);
        }
    }

    pub fn snap_to_active(&mut self) {
        if let Some(ref key) = self.active_key {
            if let Some(pos) = self.items.iter().position(|it| &it.key == key) {
                self.selected = pos;
            }
        }
    }

    pub fn card_rect(&self, area: Rect, idx: usize, card_h: f32, gap: f32) -> Rect {
        Rect::new(area.x, area.y + idx as f32 * (card_h + gap), area.w, card_h)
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
        font_mono: HFONT,
        theme: &Theme,
    ) {
        let max_show = self.items.len().min(5);
        for i in 0..max_show {
            let item = &self.items[i];
            let r = self.card_rect(area, i, card_h, gap);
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

            c.fill_rounded(r, 12.0, bg);
            c.stroke_rounded(r, 12.0, if is_sel { 1.8 } else { 1.0 }, border);

            // Radio indicator
            let dot_cx = r.x + 20.0;
            let dot_cy = r.y + r.h * 0.5;
            c.stroke_circle(dot_cx, dot_cy, 7.5, 1.6, if is_sel { theme.accent } else { theme.line_2 });
            if is_sel {
                c.fill_circle(dot_cx, dot_cy, 4.0, theme.accent);
            }

            // Quiet neutral icon tile so profile list stays visually calm below the topology center
            let ic_sz = (card_h - 18.0).clamp(28.0, 34.0);
            let ic_r = Rect::new(r.x + 36.0, r.y + (r.h - ic_sz) * 0.5, ic_sz, ic_sz);
            let ic_bg = if is_sel { theme.surface } else { theme.surface_2 };
            let ic_fg = if is_sel { theme.accent } else { theme.ink_2 };
            c.fill_rounded(ic_r, 9.0, ic_bg);
            c.stroke_rounded(ic_r, 9.0, 1.0, theme.line);
            draw_icon(c, item.icon, ic_r.x + ic_r.w * 0.5, ic_r.y + ic_r.h * 0.5, ic_sz * 0.55, 1.7, ic_fg);

            // Text block: crisp Chinese display name + full readable Chinese description
            let tx_x = ic_r.right() + 12.0;
            let badge_w = 78.0;
            let tx_w = (r.right() - tx_x - badge_w - 12.0).max(80.0);
            let title_r = Rect::new(tx_x, r.y + 6.0, tx_w, card_h * 0.44);
            let sub_r = Rect::new(tx_x, r.y + card_h * 0.48, tx_w + 10.0, card_h * 0.44);

            let title_txt = match item.hotkey.as_deref().filter(|s| !s.is_empty()) {
                Some(hk) => format!("{}  [{}]", item.display_title, hk),
                None => item.display_title.clone(),
            };
            c.draw_text(&title_txt, title_r, font_title, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            c.draw_text(&item.description, sub_r, font_sub, theme.ink_2, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

            // Right status badge
            let badge_r = Rect::new(r.right() - badge_w - 10.0, r.y + (r.h - 24.0) * 0.5, badge_w, 24.0);
            if is_active {
                c.fill_rounded(badge_r, 12.0, theme.mint_soft);
                c.draw_text("当前生效", badge_r, font_sub, theme.mint, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            } else {
                let vtxt = if item.virtual_count == 0 {
                    "纯物理".to_string()
                } else {
                    format!("{} 块虚拟屏", item.virtual_count)
                };
                c.fill_rounded(badge_r, 12.0, theme.surface_2);
                c.draw_text(&vtxt, badge_r, font_mono, theme.ink_3, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }

            if is_sel && focused {
                c.draw_focus_ring(r, 12.0, theme.accent);
            }
        }
    }
}

// ================================================================ #238 Status & Uptime Bars (Static)

pub struct StatusUptimeCard {
    /// Last 30 heartbeat samples: 0 = idle, 1 = healthy, 2 = warning/reconnect, 3 = error.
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
        theme: &Theme,
    ) {
        c.draw_card_shadow(r, 14.0, theme.shadow);
        c.fill_rounded(r, 14.0, theme.surface);
        c.stroke_rounded(r, 14.0, 1.0, theme.line);

        let hd = Rect::new(r.x + 16.0, r.y + 14.0, r.w - 32.0, 52.0);
        let pill_bg = if driver_ok { theme.mint_soft } else { theme.danger_soft };
        let dot_col = if driver_ok { theme.mint } else { theme.danger };
        c.fill_rounded(hd, 11.0, pill_bg);

        c.fill_circle(hd.x + 22.0, hd.y + hd.h * 0.5, 5.5, dot_col);

        let tag_w = 114.0;
        let tag_h = 30.0;
        c.draw_text(
            headline,
            Rect::new(hd.x + 38.0, hd.y + 6.0, hd.w - tag_w - 60.0, 20.0),
            font_title,
            dot_col,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        c.draw_text(
            subline,
            Rect::new(hd.x + 38.0, hd.y + 27.0, hd.w - tag_w - 60.0, 18.0),
            font_sub,
            theme.ink_2,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );

        let tag_r = Rect::new(hd.right() - tag_w - 10.0, hd.y + (hd.h - tag_h) * 0.5, tag_w, tag_h);
        c.fill_rounded(tag_r, 15.0, theme.surface);
        c.stroke_rounded(tag_r, 15.0, 1.0, theme.line);
        c.draw_text(status_pill, tag_r, font_sub, theme.ink, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

        let bar_top = hd.bottom() + 14.0;
        c.draw_text(
            "驱动心跳健康记录（近 30 次采样）",
            Rect::new(r.x + 16.0, bar_top, r.w - 120.0, 18.0),
            font_sub,
            theme.ink_2,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
        let healthy = self.history.iter().filter(|&&v| v <= 1).count();
        let pct = format!("{:.1}%", healthy as f32 / 30.0 * 100.0);
        c.draw_text(&pct, Rect::new(r.right() - 90.0, bar_top, 74.0, 18.0), font_mono, dot_col, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);

        let bars_area = Rect::new(r.x + 16.0, bar_top + 22.0, r.w - 32.0, 24.0);
        let gap = 3.0;
        let bw = (bars_area.w - gap * 29.0) / 30.0;
        for (i, &st) in self.history.iter().enumerate() {
            let br = Rect::new(bars_area.x + i as f32 * (bw + gap), bars_area.y, bw, bars_area.h);
            let col = match st {
                3 => theme.danger,
                2 => theme.warn,
                1 => theme.mint,
                _ => theme.surface_3,
            };
            c.fill_rounded(br, 2.5, col);
        }

        let ax_y = bars_area.bottom() + 5.0;
        c.draw_text("较早", Rect::new(bars_area.x, ax_y, 60.0, 14.0), font_sub, theme.ink_3, DT_LEFT | DT_SINGLELINE);
        c.draw_text("最新", Rect::new(bars_area.right() - 60.0, ax_y, 60.0, 14.0), font_sub, theme.ink_3, DT_RIGHT | DT_SINGLELINE);
    }
}

// ================================================================ Clean Tactile Button

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BtnStyle {
    Primary,
    Secondary,
    Danger,
    Ghost,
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
    theme: &Theme,
) {
    let dr = if pressed && !disabled { r.inset(0.5) } else { r };
    let rad = 9.0;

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
        c.stroke_rounded(dr, rad, 1.0, border);
    }

    if let Some(ic) = icon {
        if label.is_empty() {
            draw_icon(c, ic, dr.x + dr.w * 0.5, dr.y + dr.h * 0.5, 16.0, 1.8, fg);
        } else {
            let ic_sz = 14.5;
            let gap = 6.0;
            let tw = c.measure_text_width(label, font).min((dr.w - ic_sz - gap - 14.0).max(16.0));
            let total = ic_sz + gap + tw;
            let start_x = dr.x + ((dr.w - total) * 0.5).max(8.0);
            draw_icon(c, ic, start_x + ic_sz * 0.5, dr.y + dr.h * 0.5, ic_sz, 1.8, fg);
            let tr = Rect::new(start_x + ic_sz + gap, dr.y, (dr.right() - (start_x + ic_sz + gap) - 6.0).max(12.0), dr.h);
            c.draw_text(label, tr, font, fg, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        }
    } else {
        c.draw_text(label, dr, font, fg, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    }

    if focused && !disabled {
        c.draw_focus_ring(dr, rad, theme.accent);
    }
}
