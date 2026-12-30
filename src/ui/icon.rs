//! Procedural 16x16 ARGB monitor icon (zero external .ico resource dependency).

use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};

use crate::win::OwnedIcon;

/// Build a crisp 16x16 monitor icon.
/// `active = false`: idle slate-blue monitor; `active = true`: emerald active screen + badge.
pub fn create_monitor_icon(active: bool) -> Option<OwnedIcon> {
    const W: usize = 16;
    const H: usize = 16;

    // BGRA pixels (32-bit premultiplied alpha).
    let mut pixels = [0u32; W * H];
    let bgra = |r: u8, g: u8, b: u8, a: u8| -> u32 {
        (b as u32) | ((g as u32) << 8) | ((r as u32) << 16) | ((a as u32) << 24)
    };

    let frame = bgra(235, 240, 248, 255);
    let screen = if active { bgra(22, 198, 130, 255) } else { bgra(56, 74, 98, 255) };
    let shine = if active { bgra(130, 240, 195, 255) } else { bgra(96, 124, 158, 255) };
    let stand = bgra(200, 210, 224, 255);

    // Outer bezel: x in 1..=14, y in 2..=11
    for y in 2..=11 {
        for x in 1..=14 {
            let border = x == 1 || x == 14 || y == 2 || y == 11;
            pixels[y * W + x] = if border { frame } else { screen };
        }
    }
    // Subtle inner highlight top-left corner of screen
    pixels[4 * W + 3] = shine;
    pixels[4 * W + 4] = shine;
    pixels[5 * W + 3] = shine;

    // Active dual-screen indicator dot on bottom-right of screen
    if active {
        let dot = bgra(255, 255, 255, 255);
        pixels[9 * W + 11] = dot;
        pixels[9 * W + 12] = dot;
        pixels[8 * W + 12] = dot;
    }

    // Monitor neck & base
    for x in 6..=9 {
        pixels[12 * W + x] = stand;
    }
    for x in 4..=11 {
        pixels[13 * W + x] = frame;
    }

    // 1-bit AND mask (all 0 -> alpha channel governs transparency).
    let mask = [0u8; (W / 8) * H];

    unsafe {
        let color_bmp = CreateBitmap(W as i32, H as i32, 1, 32, pixels.as_ptr().cast());
        if color_bmp.is_null() {
            return None;
        }
        let mask_bmp = CreateBitmap(W as i32, H as i32, 1, 1, mask.as_ptr().cast());
        if mask_bmp.is_null() {
            DeleteObject(color_bmp);
            return None;
        }
        let info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask_bmp, hbmColor: color_bmp };
        let hicon = CreateIconIndirect(&info);
        DeleteObject(color_bmp);
        DeleteObject(mask_bmp);
        if hicon.is_null() { None } else { Some(OwnedIcon(hicon)) }
    }
}
