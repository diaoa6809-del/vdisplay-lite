//! Light-only Industrial/Utilitarian theme tokens mapped from Lucian UX/UI `--ux-*`.
//!
//! /* Lucian UX/UI Prompt theme tokens · MIT License (c) 2026 Seokwoooo · https://lucianlabs.dev/uxui-prompt/ */

use windows_sys::Win32::Foundation::COLORREF;

/// ARGB color (`0xAA_RR_GG_BB`) for GDI+ with conversion to Win32 `COLORREF`.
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

    pub const fn to_colorref(self) -> COLORREF {
        (self.r() as u32) | ((self.g() as u32) << 8) | ((self.b() as u32) << 16)
    }
}

/// Light-only Warm Alabaster Lab palette (high legibility, zero purple/violet/indigo/fuchsia).
#[derive(Debug, Clone, Copy)]
pub struct Theme {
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
    pub accent_hover: Argb,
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
}

pub const LIGHT: Theme = Theme {
    page: Argb::rgb(245, 244, 240),        // #F5F4F0 Warm Alabaster
    surface: Argb::rgb(255, 255, 255),     // #FFFFFF Pure Card Surface
    surface_2: Argb::rgb(248, 247, 244),   // #F8F7F4 Subtle Recessed Surface
    surface_3: Argb::rgb(229, 226, 219),   // #E5E2DB Track / Hairline Fill
    ink: Argb::rgb(20, 23, 26),            // #14171A Primary Ink (contrast > 16:1)
    ink_2: Argb::rgb(72, 80, 90),          // #48505A Secondary Ink (contrast > 7.8:1)
    ink_3: Argb::rgb(112, 120, 130),       // #707882 Muted Metadata (contrast > 4.5:1)
    line: Argb::rgba(20, 23, 26, 22),
    line_2: Argb::rgba(20, 23, 26, 48),
    accent: Argb::rgb(13, 148, 136),       // #0D9488 Precision Teal
    accent_hover: Argb::rgb(15, 118, 110), // #0F766E Hover Deep Teal
    accent_soft: Argb::rgba(13, 148, 136, 22),
    accent_ink: Argb::rgb(255, 255, 255),
    mint: Argb::rgb(14, 159, 110),         // #0E9F6E Healthy Emerald
    mint_soft: Argb::rgba(14, 159, 110, 26),
    warn: Argb::rgb(180, 83, 9),           // #B45309 High-Contrast Amber
    warn_soft: Argb::rgba(217, 119, 6, 28),
    danger: Argb::rgb(200, 30, 30),        // #C81E1E Clear Danger Crimson
    danger_soft: Argb::rgba(220, 38, 38, 22),
    shadow: Argb::rgba(20, 23, 26, 16),
    phys_bg: Argb::rgb(239, 246, 252),     // Calm Signal Blue Tint
    phys_border: Argb::rgb(2, 132, 199),   // #0284C7 Signal Blue
    virt_bg: Argb::rgb(235, 249, 244),     // Calm Teal Tint
    virt_border: Argb::rgb(13, 148, 136),  // #0D9488 Precision Teal
};
