//! Lucian UX/UI `--ux-*` theme tokens mapped to vdisplay-lite's Industrial/Utilitarian
//! Light (Warm Alabaster Lab) and Dark (Obsidian Studio Console) palettes, plus motion curves.
//!
//! /* Lucian UX/UI Prompt theme tokens · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/ */

use std::mem;

use windows_sys::Win32::Foundation::{COLORREF, HWND};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};

/// ARGB color (0xAA_RR_GG_BB) for GDI+ and helper conversions to Win32 COLORREF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Argb(pub u32);

impl Argb {
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self(((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32))
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::rgba(r, g, b, 255)
    }

    pub const fn with_alpha(self, a: u8) -> Self {
        Self((self.0 & 0x00FF_FFFF) | ((a as u32) << 24))
    }

    pub const fn r(self) -> u8 {
        ((self.0 >> 16) & 0xFF) as u8
    }
    pub const fn g(self) -> u8 {
        ((self.0 >> 8) & 0xFF) as u8
    }
    pub const fn b(self) -> u8 {
        (self.0 & 0xFF) as u8
    }
    pub const fn a(self) -> u8 {
        ((self.0 >> 24) & 0xFF) as u8
    }

    /// Win32 GDI `COLORREF` (`0x00_BB_GG_RR`).
    pub const fn to_colorref(self) -> COLORREF {
        (self.r() as u32) | ((self.g() as u32) << 8) | ((self.b() as u32) << 16)
    }
}

pub fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub fn clamp01(t: f32) -> f32 {
    t.clamp(0.0, 1.0)
}

pub fn lerp_color(a: Argb, b: Argb, t: f32) -> Argb {
    let t = clamp01(t);
    let mix = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8 };
    Argb::rgba(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()), mix(a.a(), b.a()))
}

/// Approximation of Lucian `--ux-ease: cubic-bezier(.2, .8, .2, 1)`.
pub fn ux_ease(t: f32) -> f32 {
    let t = clamp01(t);
    1.0 - (1.0 - t).powi(3)
}

/// Approximation of Lucian `--ux-spring: cubic-bezier(.34, 1.45, .64, 1)` (subtle overshoot).
pub fn ux_spring(t: f32) -> f32 {
    let t = clamp01(t);
    let c1 = 1.65;
    let c3 = c1 + 1.0;
    1.0 + c3 * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)
}

/// Check Windows "Show animations in Windows" preference (`prefers-reduced-motion`).
pub fn prefers_reduced_motion() -> bool {
    let mut enabled: i32 = 1;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut enabled as *mut i32).cast(),
            0,
        )
    };
    ok != 0 && enabled == 0
}

/// Sync the Win11/10 DWM titlebar dark mode attribute with the active theme.
pub fn apply_dwm_dark_mode(hwnd: HWND, dark: bool) {
    let val: i32 = if dark { 1 } else { 0 };
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&val as *const i32).cast(),
            mem::size_of::<i32>() as u32,
        );
    }
}

/// Complete mapped `--ux-*` palette for one theme polarity.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub page: Argb,
    pub surface: Argb,
    pub surface_2: Argb,
    pub surface_3: Argb,
    pub ink: Argb,
    pub ink_2: Argb,
    pub ink_3: Argb,
    pub line: Argb,
    pub line_2: Argb,
    pub accent: Argb,
    pub accent_2: Argb,
    pub accent_soft: Argb,
    pub accent_ink: Argb,
    pub mint: Argb,
    pub mint_soft: Argb,
    pub warn: Argb,
    pub warn_soft: Argb,
    pub danger: Argb,
    pub danger_soft: Argb,
    pub shadow: Argb,
    pub phys_bg: Argb,
    pub phys_border: Argb,
    pub virt_bg: Argb,
    pub virt_border: Argb,
    pub canvas_grid: Argb,
}

impl Theme {
    /// Warm Alabaster Lab (Light mode) — zero violet/indigo/fuchsia.
    pub const LIGHT: Self = Self {
        dark: false,
        page: Argb::rgb(242, 239, 233),        // #F2EFE9
        surface: Argb::rgb(255, 255, 255),     // #FFFFFF
        surface_2: Argb::rgb(247, 245, 240),   // #F7F5F0
        surface_3: Argb::rgb(230, 226, 217),   // #E6E2D9
        ink: Argb::rgb(20, 22, 25),            // #141619
        ink_2: Argb::rgb(74, 80, 89),          // #4A5059
        ink_3: Argb::rgb(119, 126, 137),       // #777E89
        line: Argb::rgba(20, 22, 25, 24),
        line_2: Argb::rgba(20, 22, 25, 46),
        accent: Argb::rgb(13, 148, 136),       // #0D9488 Precision Teal
        accent_2: Argb::rgb(2, 132, 199),      // #0284C7 Signal Blue
        accent_soft: Argb::rgba(13, 148, 136, 30),
        accent_ink: Argb::rgb(255, 255, 255),
        mint: Argb::rgb(14, 159, 110),         // #0E9F6E
        mint_soft: Argb::rgba(14, 159, 110, 30),
        warn: Argb::rgb(217, 119, 6),          // #D97706
        warn_soft: Argb::rgba(217, 119, 6, 30),
        danger: Argb::rgb(220, 38, 38),        // #DC2626
        danger_soft: Argb::rgba(220, 38, 38, 28),
        shadow: Argb::rgba(20, 22, 25, 22),
        phys_bg: Argb::rgb(237, 246, 252),
        phys_border: Argb::rgb(2, 132, 199),
        virt_bg: Argb::rgb(233, 250, 243),
        virt_border: Argb::rgb(13, 148, 136),
        canvas_grid: Argb::rgba(20, 22, 25, 22),
    };

    /// Obsidian Studio Console (Dark mode) — pure neutral obsidian, zero purple cast.
    pub const DARK: Self = Self {
        dark: true,
        page: Argb::rgb(13, 15, 18),           // #0D0F12
        surface: Argb::rgb(22, 25, 31),        // #16191F
        surface_2: Argb::rgb(30, 34, 42),      // #1E222A
        surface_3: Argb::rgb(40, 46, 56),      // #282E38
        ink: Argb::rgb(242, 239, 233),         // #F2EFE9
        ink_2: Argb::rgb(174, 181, 192),       // #AEB5C0
        ink_3: Argb::rgb(114, 123, 136),       // #727B88
        line: Argb::rgba(255, 255, 255, 22),
        line_2: Argb::rgba(255, 255, 255, 44),
        accent: Argb::rgb(45, 212, 191),       // #2DD4BF Luminous Teal
        accent_2: Argb::rgb(56, 189, 248),     // #38BDF8 Signal Sky
        accent_soft: Argb::rgba(45, 212, 191, 38),
        accent_ink: Argb::rgb(11, 15, 18),
        mint: Argb::rgb(52, 211, 153),         // #34D399
        mint_soft: Argb::rgba(52, 211, 153, 36),
        warn: Argb::rgb(245, 158, 11),         // #F59E0B
        warn_soft: Argb::rgba(245, 158, 11, 36),
        danger: Argb::rgb(248, 113, 113),      // #F87171
        danger_soft: Argb::rgba(248, 113, 113, 34),
        shadow: Argb::rgba(0, 0, 0, 96),
        phys_bg: Argb::rgba(56, 189, 248, 28),
        phys_border: Argb::rgb(56, 189, 248),
        virt_bg: Argb::rgba(45, 212, 191, 28),
        virt_border: Argb::rgb(45, 212, 191),
        canvas_grid: Argb::rgba(255, 255, 255, 20),
    };

    pub const fn for_dark(dark: bool) -> Self {
        if dark { Self::DARK } else { Self::LIGHT }
    }
}
