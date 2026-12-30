// Lucian UX/UI Prompt #013 · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/#013
// Lucian UX/UI Prompt #015 · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/#015
// Lucian UX/UI Prompt #238 · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/#238
// Lucian UX/UI Prompt #416 · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/#416
// Lucian UX/UI Prompt #435 · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/#435
// Lucian UX/UI Prompt #447 · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/#447
//!
//! Native Win32 GDI+ ports of the six selected Lucian UX/UI elements, preserving each element's
//! geometry, radii, animation durations, easing curves (`--ux-ease` / `--ux-spring`), and
//! reduced-motion behavior, mapped onto `vdisplay-lite`'s Industrial/Utilitarian theme tokens.

use windows_sys::Win32::Graphics::Gdi::{DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, HFONT};
use windows_sys::Win32::Graphics::GdiPlus::{LinearGradientModeHorizontal, LinearGradientModeVertical};

use crate::ui::gfx::{Canvas, Icon, Rect, draw_icon};
use crate::ui::theme::{Argb, Theme, clamp01, lerp_color, lerp_f32, ux_ease, ux_spring};

// ================================================================ #447 Day-night dark mode toggle

pub struct DayNightToggle {
    pub dark: bool,
    /// Animation progress 0.0 (day) -> 1.0 (night), duration 0.65s.
    t: f32,
    twinkle_phase: f32,
}

impl DayNightToggle {
    pub fn new(dark: bool) -> Self {
        Self { dark, t: if dark { 1.0 } else { 0.0 }, twinkle_phase: 0.0 }
    }

    pub fn set(&mut self, dark: bool, reduced_motion: bool) {
        self.dark = dark;
        if reduced_motion {
            self.t = if dark { 1.0 } else { 0.0 };
        }
    }

    pub fn tick(&mut self, dt: f32, reduced_motion: bool) -> bool {
        let target = if self.dark { 1.0 } else { 0.0 };
        let mut active = false;
        if reduced_motion {
            if (self.t - target).abs() > 0.001 {
                self.t = target;
                active = true;
            }
            return active;
        }
        let speed = 1.0 / 0.65; // matches .u447 600-750ms sky/thumb transition
        if (self.t - target).abs() > 0.002 {
            if self.t < target {
                self.t = (self.t + dt * speed).min(target);
            } else {
                self.t = (self.t - dt * speed).max(target);
            }
            active = true;
        } else {
            self.t = target;
        }
        if self.dark {
            self.twinkle_phase = (self.twinkle_phase + dt * 2.6) % (std::f32::consts::TAU);
            active = true;
        }
        active
    }

    pub fn draw(&self, c: &Canvas, r: Rect, focused: bool, theme: &Theme) {
        let radius = r.h * 0.5;
        let ease = ux_ease(self.t);
        let spring = ux_spring(self.t).clamp(0.0, 1.08);

        // Sky gradient: day (#3E97EC -> #86C8FF) blended to obsidian night (#121928 -> #1F2D46)
        let top_col = lerp_color(Argb::rgb(62, 151, 236), Argb::rgb(18, 25, 40), ease);
        let bot_col = lerp_color(Argb::rgb(134, 200, 255), Argb::rgb(31, 45, 70), ease);

        c.clip_rounded(r, radius);
        c.fill_rounded_gradient(r, radius, top_col, bot_col, LinearGradientModeVertical);

        let pad = r.h * 0.11;
        let knob_d = r.h - pad * 2.0;
        let travel = r.w - pad * 2.0 - knob_d;
        let knob_cx = r.x + pad + knob_d * 0.5 + travel * spring.min(1.03);
        let knob_cy = r.y + r.h * 0.5;

        // Concentric soft halo rings around sun/moon
        c.fill_circle(knob_cx, knob_cy, knob_d * 0.85, Argb::rgba(255, 255, 255, 24));
        c.fill_circle(knob_cx, knob_cy, knob_d * 1.15, Argb::rgba(255, 255, 255, 14));

        // Daytime clouds sinking downward as night falls
        if ease < 0.98 {
            let cy_off = ease * r.h * 0.9;
            let cloud_a = ((1.0 - ease) * 235.0) as u8;
            let c_back = Argb::rgba(207, 231, 255, cloud_a);
            let c_front = Argb::rgba(255, 255, 255, cloud_a);
            c.fill_circle(r.x + r.w * 0.62, r.y + r.h * 0.84 + cy_off, r.h * 0.28, c_back);
            c.fill_circle(r.x + r.w * 0.80, r.y + r.h * 0.72 + cy_off, r.h * 0.30, c_back);
            c.fill_circle(r.x + r.w * 0.54, r.y + r.h * 0.98 + cy_off, r.h * 0.26, c_front);
            c.fill_circle(r.x + r.w * 0.74, r.y + r.h * 0.92 + cy_off, r.h * 0.28, c_front);
            c.fill_circle(r.x + r.w * 0.92, r.y + r.h * 0.86 + cy_off, r.h * 0.26, c_front);
        }

        // Night stars dropping in & gently twinkling
        if ease > 0.05 {
            let sy_off = -(1.0 - ease) * r.h * 0.7;
            let stars: [(f32, f32, f32, f32); 5] = [
                (0.18, 0.28, 1.5, 0.0),
                (0.36, 0.22, 1.2, 1.2),
                (0.28, 0.62, 1.4, 2.4),
                (0.46, 0.48, 1.1, 3.6),
                (0.15, 0.74, 1.0, 4.8),
            ];
            for (fx, fy, sr, ph) in stars {
                let tw = 0.65 + 0.35 * (self.twinkle_phase + ph).sin();
                let a = (ease * tw * 255.0).clamp(0.0, 255.0) as u8;
                c.fill_circle(r.x + r.w * fx, r.y + r.h * fy + sy_off, sr, Argb::rgba(255, 255, 255, a));
            }
        }

        // Sun -> Cratered Moon knob
        let sun_col = Argb::rgb(255, 198, 42);
        let moon_col = Argb::rgb(220, 224, 232);
        let knob_col = lerp_color(sun_col, moon_col, ease);
        c.fill_circle(knob_cx, knob_cy + 1.0, knob_d * 0.5, Argb::rgba(0, 0, 0, 56));
        c.fill_circle(knob_cx, knob_cy, knob_d * 0.5, knob_col);

        // Moon craters fade & spring in
        if ease > 0.2 {
            let ca = (((ease - 0.2) / 0.8).clamp(0.0, 1.0) * 210.0) as u8;
            let crater = Argb::rgba(156, 163, 178, ca);
            let kr = knob_d * 0.5;
            c.fill_circle(knob_cx - kr * 0.26, knob_cy - kr * 0.16, kr * 0.20, crater);
            c.fill_circle(knob_cx + kr * 0.24, knob_cy + kr * 0.24, kr * 0.24, crater);
            c.fill_circle(knob_cx + kr * 0.20, knob_cy - kr * 0.32, kr * 0.12, crater);
        }

        c.reset_clip();
        c.stroke_rounded(r, radius, 1.0, Argb::rgba(0, 0, 0, 42));
        if focused {
            c.draw_focus_ring(r, radius, theme.accent);
        }
    }
}

// ================================================================ #416 Jelly Segmented Tabs

pub struct SegmentedTabs {
    pub labels: [&'static str; 3],
    pub selected: usize,
    /// Animated leading & trailing normalized positions [0.0..3.0] for jelly stretch effect.
    lead: f32,
    trail: f32,
    pub panel_offset: f32,
}

impl SegmentedTabs {
    pub fn new(labels: [&'static str; 3]) -> Self {
        Self { labels, selected: 0, lead: 0.0, trail: 1.0, panel_offset: 0.0 }
    }

    pub fn select(&mut self, idx: usize, reduced_motion: bool) {
        let idx = idx.min(self.labels.len() - 1);
        if idx == self.selected {
            return;
        }
        let dir = if idx > self.selected { 1.0 } else { -1.0 };
        self.selected = idx;
        if reduced_motion {
            self.lead = idx as f32;
            self.trail = (idx + 1) as f32;
            self.panel_offset = 0.0;
        } else {
            self.panel_offset = dir * 18.0;
        }
    }

    pub fn tick(&mut self, dt: f32, reduced_motion: bool) -> bool {
        let tgt_l = self.selected as f32;
        let tgt_r = (self.selected + 1) as f32;
        if reduced_motion {
            self.lead = tgt_l;
            self.trail = tgt_r;
            self.panel_offset = 0.0;
            return false;
        }
        // Asymmetric speeds replicate #416's leading-edge fast / trailing-edge catch-up jelly (.38s vs .62s).
        let moving_right = tgt_r > self.trail + 0.001 || tgt_l > self.lead + 0.001;
        let (k_l, k_r) = if moving_right { (8.5, 16.0) } else { (16.0, 8.5) };
        let a_l = 1.0 - (-k_l * dt).exp();
        let a_r = 1.0 - (-k_r * dt).exp();
        let a_p = 1.0 - (-14.0 * dt).exp();

        let mut active = false;
        if (self.lead - tgt_l).abs() > 0.002 {
            self.lead = lerp_f32(self.lead, tgt_l, a_l);
            active = true;
        } else {
            self.lead = tgt_l;
        }
        if (self.trail - tgt_r).abs() > 0.002 {
            self.trail = lerp_f32(self.trail, tgt_r, a_r);
            active = true;
        } else {
            self.trail = tgt_r;
        }
        if self.panel_offset.abs() > 0.25 {
            self.panel_offset = lerp_f32(self.panel_offset, 0.0, a_p);
            active = true;
        } else {
            self.panel_offset = 0.0;
        }
        active
    }

    pub fn draw(&self, c: &Canvas, r: Rect, hover: Option<usize>, focused: bool, font: HFONT, theme: &Theme) {
        let pad = 4.0;
        let n = self.labels.len() as f32;
        let tab_w = (r.w - pad * 2.0) / n;

        // Track (#416 .u416-tl: radius 14px, surface-2, inset 1px line)
        c.fill_rounded(r, 12.0, theme.surface_2);
        c.stroke_rounded(r, 12.0, 1.0, theme.line);

        // Jelly sliding thumb (.u416-th: radius 9px, surface, subtle shadow)
        let tl = r.x + pad + self.lead * tab_w;
        let tr = r.x + pad + self.trail * tab_w;
        let thumb = Rect::new(tl, r.y + pad, (tr - tl).max(tab_w * 0.5), r.h - pad * 2.0);
        c.draw_card_shadow(thumb, 9.0, theme.shadow);
        c.fill_rounded(thumb, 9.0, theme.surface);
        c.stroke_rounded(thumb, 9.0, 1.0, theme.line);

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
            c.draw_focus_ring(r, 12.0, theme.accent);
        }
    }
}

// ================================================================ #013 Stretchy Rubber Switch

pub struct StretchySwitch {
    pub on: bool,
    /// Position 0.0 (off) -> 1.0 (on)
    pos: f32,
    /// Remaining stretch pulse [0.0..1.0] (lasts ~170ms like .u013-sw)
    stretch: f32,
}

impl StretchySwitch {
    pub fn new(on: bool) -> Self {
        Self { on, pos: if on { 1.0 } else { 0.0 }, stretch: 0.0 }
    }

    pub fn set(&mut self, on: bool, reduced_motion: bool) {
        if self.on != on && !reduced_motion {
            self.stretch = 1.0;
        }
        self.on = on;
        if reduced_motion {
            self.pos = if on { 1.0 } else { 0.0 };
            self.stretch = 0.0;
        }
    }

    pub fn tick(&mut self, dt: f32, reduced_motion: bool) -> bool {
        let tgt = if self.on { 1.0 } else { 0.0 };
        if reduced_motion {
            self.pos = tgt;
            self.stretch = 0.0;
            return false;
        }
        let mut active = false;
        let a = 1.0 - (-14.0 * dt).exp();
        if (self.pos - tgt).abs() > 0.002 {
            self.pos = lerp_f32(self.pos, tgt, a);
            active = true;
        } else {
            self.pos = tgt;
        }
        if self.stretch > 0.005 {
            self.stretch = (self.stretch - dt / 0.19).max(0.0);
            active = true;
        } else {
            self.stretch = 0.0;
        }
        active
    }

    pub fn draw(&self, c: &Canvas, r: Rect, focused: bool, theme: &Theme) {
        let rad = r.h * 0.5;
        // Track off -> on gradient (#2FD8A8 -> #0EA5E9 from #013)
        c.fill_rounded(r, rad, theme.surface_3);
        if self.pos > 0.01 {
            let a = (clamp01(self.pos) * 255.0) as u8;
            c.fill_rounded_gradient(
                r,
                rad,
                Argb::rgba(16, 185, 129, a),
                Argb::rgba(2, 132, 199, a),
                LinearGradientModeHorizontal,
            );
        }
        c.stroke_rounded(r, rad, 1.0, theme.line);

        // Rubber-stretching knob (#013: width expands up to +38% mid-travel)
        let pad = r.h * 0.12;
        let base_d = r.h - pad * 2.0;
        let extra_w = base_d * 0.36 * ux_ease(self.stretch);
        let knob_w = base_d + extra_w;
        let travel = r.w - pad * 2.0 - knob_w;
        let knob_x = r.x + pad + travel * ux_spring(self.pos).clamp(0.0, 1.0);
        let knob = Rect::new(knob_x, r.y + pad, knob_w, base_d);

        c.fill_rounded(Rect::new(knob.x, knob.y + 1.5, knob.w, knob.h), base_d * 0.5, Argb::rgba(0, 0, 0, 52));
        c.fill_rounded(knob, base_d * 0.5, Argb::rgb(255, 255, 255));

        // Animated ✕ -> ✓ stroke inside knob
        let cx = knob.x + knob.w * 0.5;
        let cy = knob.y + knob.h * 0.5;
        let ic_sz = base_d * 0.62;
        if self.pos < 0.5 {
            let a = ((1.0 - self.pos * 2.0).clamp(0.0, 1.0) * 255.0) as u8;
            draw_icon(c, Icon::Cross, cx, cy, ic_sz, 2.0, Argb::rgba(130, 136, 148, a));
        } else {
            let a = (((self.pos - 0.5) * 2.0).clamp(0.0, 1.0) * 255.0) as u8;
            draw_icon(c, Icon::Check, cx, cy, ic_sz, 2.2, Argb::rgba(13, 148, 136, a));
        }

        if focused {
            c.draw_focus_ring(r, rad, theme.accent);
        }
    }
}

// ================================================================ #015 Plan Radio Cards (Profile Selector)

pub struct ProfileCardItem {
    pub key: String,
    pub description: String,
    pub virtual_count: usize,
    pub hotkey: Option<String>,
    pub icon: Icon,
    pub badge_c1: Argb,
    pub badge_c2: Argb,
}

pub struct ProfileRadioDeck {
    pub items: Vec<ProfileCardItem>,
    pub selected: usize,
    pub active_key: Option<String>,
    /// Animated sliding highlight frame top-Y in card-index coordinates.
    frame_idx: f32,
    dot_scale: f32,
}

impl ProfileRadioDeck {
    pub fn new() -> Self {
        Self { items: Vec::new(), selected: 0, active_key: None, frame_idx: 0.0, dot_scale: 1.0 }
    }

    pub fn select(&mut self, idx: usize, reduced_motion: bool) {
        if self.items.is_empty() {
            return;
        }
        let idx = idx.min(self.items.len() - 1);
        if idx != self.selected {
            self.selected = idx;
            self.dot_scale = if reduced_motion { 1.0 } else { 0.1 };
        }
        if reduced_motion {
            self.frame_idx = idx as f32;
        }
    }

    pub fn snap_to_active(&mut self) {
        if let Some(ref key) = self.active_key {
            if let Some(pos) = self.items.iter().position(|it| &it.key == key) {
                self.selected = pos;
                self.frame_idx = pos as f32;
                self.dot_scale = 1.0;
            }
        }
    }

    pub fn tick(&mut self, dt: f32, reduced_motion: bool) -> bool {
        let tgt = self.selected as f32;
        if reduced_motion {
            self.frame_idx = tgt;
            self.dot_scale = 1.0;
            return false;
        }
        let mut active = false;
        let a = 1.0 - (-13.0 * dt).exp();
        if (self.frame_idx - tgt).abs() > 0.002 {
            self.frame_idx = lerp_f32(self.frame_idx, tgt, a);
            active = true;
        } else {
            self.frame_idx = tgt;
        }
        if (self.dot_scale - 1.0).abs() > 0.005 {
            self.dot_scale = (self.dot_scale + dt * 5.0).min(1.0);
            active = true;
        }
        active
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
        if max_show == 0 {
            return;
        }

        // Draw base cards
        for i in 0..max_show {
            let item = &self.items[i];
            let r = self.card_rect(area, i, card_h, gap);
            let is_sel = i == self.selected;
            let is_active = self.active_key.as_deref() == Some(item.key.as_str());
            let is_hov = hover == Some(i);

            c.fill_rounded(r, 14.0, theme.surface);
            c.stroke_rounded(r, 14.0, 1.0, if is_hov { theme.line_2 } else { theme.line });

            // Radio circle (.u015-dot)
            let dot_cx = r.x + 22.0;
            let dot_cy = r.y + r.h * 0.5;
            c.stroke_circle(dot_cx, dot_cy, 8.5, 1.8, if is_sel { theme.accent } else { theme.line_2 });
            if is_sel {
                let dr = 4.6 * ux_spring(self.dot_scale).clamp(0.0, 1.15);
                c.fill_circle(dot_cx, dot_cy, dr, theme.accent);
            }

            // Icon tile (.u015-ic)
            let ic_sz = (card_h - 18.0).clamp(28.0, 36.0);
            let ic_r = Rect::new(r.x + 40.0, r.y + (r.h - ic_sz) * 0.5, ic_sz, ic_sz);
            c.fill_rounded_gradient(ic_r, 10.0, item.badge_c1, item.badge_c2, LinearGradientModeVertical);
            draw_icon(
                c,
                item.icon,
                ic_r.x + ic_r.w * 0.5,
                ic_r.y + ic_r.h * 0.5,
                ic_sz * 0.56,
                1.8,
                Argb::rgb(255, 255, 255),
            );

            // Text block
            let tx_x = ic_r.right() + 12.0;
            let right_w = 82.0;
            let tx_w = (r.right() - tx_x - right_w).max(60.0);
            let title_r = Rect::new(tx_x, r.y + 7.0, tx_w, card_h * 0.44);
            let sub_r = Rect::new(tx_x, r.y + card_h * 0.48, tx_w + 18.0, card_h * 0.42);
            let label = match item.hotkey.as_deref().filter(|s| !s.is_empty()) {
                Some(hk) => format!("{}  [{}]", item.key, hk),
                None => item.key.clone(),
            };
            c.draw_text(&label, title_r, font_title, theme.ink, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            c.draw_text(
                &item.description,
                sub_r,
                font_sub,
                theme.ink_3,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );

            // Right telemetry badge (active pill or virtual count)
            let badge_r = Rect::new(r.right() - 78.0, r.y + (r.h - 22.0) * 0.5, 66.0, 22.0);
            if is_active {
                c.fill_rounded(badge_r, 11.0, theme.mint_soft);
                c.draw_text("运行中", badge_r, font_mono, theme.mint, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            } else {
                let vtxt = if item.virtual_count == 0 {
                    "纯物理".to_string()
                } else {
                    format!("{} 虚拟屏", item.virtual_count)
                };
                c.fill_rounded(badge_r, 11.0, theme.surface_2);
                c.draw_text(&vtxt, badge_r, font_mono, if is_sel { theme.ink } else { theme.ink_3 }, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }
        }

        // Animated spring-sliding accent selection frame (.u015-frame)
        let frame_y = area.y + self.frame_idx.clamp(0.0, (max_show - 1) as f32) * (card_h + gap);
        let frame = Rect::new(area.x, frame_y, area.w, card_h);
        c.fill_rounded(frame, 14.0, theme.accent.with_alpha(if theme.dark { 18 } else { 14 }));
        c.stroke_rounded(frame, 14.0, 2.0, theme.accent);

        if focused {
            c.draw_focus_ring(frame, 14.0, theme.accent);
        }
    }
}

// ================================================================ #238 Status & Uptime Bars

pub struct StatusUptimeCard {
    pulse: f32,
    reveal: f32,
    /// Last 30 heartbeat samples: 0 = idle/unused, 1 = healthy, 2 = warning/reconnect, 3 = error.
    pub history: [u8; 30],
}

impl StatusUptimeCard {
    pub fn new() -> Self {
        Self { pulse: 0.0, reveal: 0.0, history: [1; 30] }
    }

    pub fn record_sample(&mut self, state: u8) {
        self.history.rotate_left(1);
        self.history[29] = state;
    }

    pub fn tick(&mut self, dt: f32, reduced_motion: bool) -> bool {
        if reduced_motion {
            self.reveal = 1.0;
            self.pulse = 0.0;
            return false;
        }
        self.pulse = (self.pulse + dt / 1.8) % 1.0;
        if self.reveal < 1.0 {
            self.reveal = (self.reveal + dt / 0.55).min(1.0);
        }
        true // keeps emerald status pulse alive while Service tab is open
    }

    pub fn draw(
        &self,
        c: &Canvas,
        r: Rect,
        driver_ok: bool,
        headline: &str,
        subline: &str,
        uptime_label: &str,
        font_title: HFONT,
        font_sub: HFONT,
        font_mono: HFONT,
        theme: &Theme,
    ) {
        c.draw_card_shadow(r, 16.0, theme.shadow);
        c.fill_rounded(r, 16.0, theme.surface);
        c.stroke_rounded(r, 16.0, 1.0, theme.line);

        // Header banner (.u238-hd)
        let hd = Rect::new(r.x + 14.0, r.y + 14.0, r.w - 28.0, 50.0);
        let pill_bg = if driver_ok { theme.mint_soft } else { theme.danger_soft };
        let dot_col = if driver_ok { theme.mint } else { theme.danger };
        c.fill_rounded(hd, 12.0, pill_bg);

        // Pulsing status ring (.u238-pu)
        let px = hd.x + 22.0;
        let py = hd.y + hd.h * 0.5;
        let ring_r = 5.5 + 8.5 * ux_ease(self.pulse);
        let ring_a = ((1.0 - self.pulse) * 200.0).clamp(0.0, 200.0) as u8;
        c.stroke_circle(px, py, ring_r, 1.8, dot_col.with_alpha(ring_a));
        c.fill_circle(px, py, 5.5, dot_col);

        c.draw_text(
            headline,
            Rect::new(hd.x + 40.0, hd.y + 6.0, hd.w - 150.0, 20.0),
            font_title,
            dot_col,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        c.draw_text(
            subline,
            Rect::new(hd.x + 40.0, hd.y + 26.0, hd.w - 150.0, 18.0),
            font_sub,
            theme.ink_2,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );

        let tag_w = 114.0;
        let tag_h = 30.0;
        let tag_r = Rect::new(hd.right() - tag_w - 10.0, hd.y + (hd.h - tag_h) * 0.5, tag_w, tag_h);
        c.fill_rounded(tag_r, 15.0, theme.surface);
        c.stroke_rounded(tag_r, 15.0, 1.0, theme.line);
        c.draw_text(uptime_label, tag_r, font_sub, theme.ink, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

        // 30-segment heartbeat uptime bar (.u238-bar)
        let bar_top = hd.bottom() + 14.0;
        c.draw_text(
            "Parsec VDD 心跳与驱动健康度（近 30 次采样）",
            Rect::new(r.x + 16.0, bar_top, r.w - 110.0, 18.0),
            font_sub,
            theme.ink_2,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
        let healthy = self.history.iter().filter(|&&v| v <= 1).count();
        let pct = format!("{:.1}%", healthy as f32 / 30.0 * 100.0);
        c.draw_text(
            &pct,
            Rect::new(r.right() - 90.0, bar_top, 74.0, 18.0),
            font_mono,
            dot_col,
            DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
        );

        let bars_area = Rect::new(r.x + 16.0, bar_top + 22.0, r.w - 32.0, 26.0);
        let gap = 3.0;
        let bw = (bars_area.w - gap * 29.0) / 30.0;
        for (i, &st) in self.history.iter().enumerate() {
            let delay = i as f32 / 45.0;
            let prog = ux_spring(((self.reveal - delay) / 0.35).clamp(0.0, 1.0)).clamp(0.0, 1.0);
            let bh = (bars_area.h * prog).max(2.0);
            let br = Rect::new(bars_area.x + i as f32 * (bw + gap), bars_area.bottom() - bh, bw, bh);
            let col = match st {
                3 => theme.danger,
                2 => theme.warn,
                1 => theme.mint,
                _ => theme.surface_3,
            };
            c.fill_rounded(br, 2.5, col);
        }

        let ax_y = bars_area.bottom() + 4.0;
        c.draw_text("较早", Rect::new(bars_area.x, ax_y, 60.0, 14.0), font_sub, theme.ink_3, DT_LEFT | DT_SINGLELINE);
        c.draw_text("实时", Rect::new(bars_area.right() - 60.0, ax_y, 60.0, 14.0), font_sub, theme.ink_3, DT_RIGHT | DT_SINGLELINE);
    }
}

// ================================================================ #435 Stacking Toast Notification

pub struct ToastItem {
    pub message: String,
    pub is_error: bool,
    pub age: f32,
    pub life: f32,
}

pub struct ToastStack {
    items: Vec<ToastItem>,
}

impl ToastStack {
    pub fn new() -> Self {
        Self { items: Vec::new() }
    }

    pub fn push(&mut self, msg: impl Into<String>, is_error: bool) {
        self.items.push(ToastItem { message: msg.into(), is_error, age: 0.0, life: if is_error { 5.0 } else { 3.6 } });
        if self.items.len() > 3 {
            self.items.remove(0);
        }
    }

    pub fn dismiss_top(&mut self) {
        self.items.pop();
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        if self.items.is_empty() {
            return false;
        }
        for t in &mut self.items {
            t.age += dt;
        }
        self.items.retain(|t| t.age < t.life);
        !self.items.is_empty()
    }

    pub fn hit_test_top(&self, anchor: Rect, px: f32, py: f32) -> bool {
        if self.items.is_empty() {
            return false;
        }
        anchor.contains(px, py)
    }

    pub fn draw(&self, c: &Canvas, anchor: Rect, reduced_motion: bool, font: HFONT, theme: &Theme) {
        let n = self.items.len();
        if n == 0 {
            return;
        }
        // Draw back-to-front so newest toast sits on top (#435 deck stack)
        for (k, t) in self.items.iter().enumerate() {
            let depth = (n - 1 - k) as f32;
            let enter = if reduced_motion { 1.0 } else { ux_spring((t.age / 0.42).min(1.0)) };
            let exit = if t.life - t.age < 0.25 { ((t.life - t.age) / 0.25).clamp(0.0, 1.0) } else { 1.0 };

            let scale = 1.0 - depth * 0.05;
            let y_slide = (1.0 - enter) * 44.0 - depth * 9.0 + (1.0 - exit) * 14.0;
            let w = anchor.w * scale;
            let r = Rect::new(anchor.x + (anchor.w - w) * 0.5, anchor.y + y_slide, w, anchor.h);

            let alpha = (exit * 255.0).clamp(0.0, 255.0) as u8;
            let card_bg = if theme.dark { theme.surface_2 } else { theme.surface };
            c.draw_card_shadow(r, 14.0, theme.shadow.with_alpha((theme.shadow.a() as f32 * exit) as u8));
            c.fill_rounded(r, 14.0, card_bg.with_alpha(alpha));
            c.stroke_rounded(r, 14.0, 1.0, theme.line_2.with_alpha(alpha));

            if depth < 0.5 {
                let badge_col = if t.is_error { theme.danger } else { theme.mint };
                let ic_cx = r.x + 22.0;
                let ic_cy = r.y + r.h * 0.5;
                let pop = if reduced_motion { 1.0 } else { ux_spring(((t.age - 0.06) / 0.35).clamp(0.0, 1.0)) };
                c.fill_circle(ic_cx, ic_cy, 10.5 * pop.clamp(0.0, 1.15), badge_col.with_alpha(alpha));
                draw_icon(
                    c,
                    if t.is_error { Icon::Cross } else { Icon::Check },
                    ic_cx,
                    ic_cy,
                    12.0,
                    2.2,
                    Argb::rgba(255, 255, 255, alpha),
                );

                let tx_r = Rect::new(r.x + 40.0, r.y, r.w - 68.0, r.h - 4.0);
                c.draw_text(&t.message, tx_r, font, theme.ink.with_alpha(alpha), DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

                // Close × glyph
                draw_icon(c, Icon::Cross, r.right() - 18.0, ic_cy, 10.0, 1.8, theme.ink_3.with_alpha(alpha));

                // Countdown progress bar (.u435-pb)
                if !reduced_motion {
                    let frac = (1.0 - t.age / t.life).clamp(0.0, 1.0);
                    let pb_w = (r.w - 28.0) * frac;
                    let pb = Rect::new(r.x + 14.0, r.bottom() - 3.5, pb_w, 2.5);
                    c.fill_rounded(pb, 1.5, badge_col.with_alpha((alpha as f32 * 0.8) as u8));
                }
            }
        }
    }
}

// ================================================================ Tactile Action Button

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
    let dr = if pressed && !disabled { r.inset(1.0) } else { r };
    let rad = 10.0;

    let (bg, border, fg) = if disabled {
        (theme.surface_2, theme.line, theme.ink_3)
    } else {
        match style {
            BtnStyle::Primary => {
                let bg = if hovered { lerp_color(theme.accent, theme.accent_2, 0.25) } else { theme.accent };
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
            // Center [icon + gap + label] as one cohesive visual group inside any button width.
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
