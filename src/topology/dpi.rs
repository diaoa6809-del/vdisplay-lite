//! Per-display DPI scaling via DisplayConfigGetDeviceInfo / DisplayConfigSetDeviceInfo.
//!
//! Windows exposes DPI scaling through semi-documented negative device-info types:
//! * GET_DPI_SCALE = -3  -> returns (min, cur, max) relative to the recommended scale
//! * SET_DPI_SCALE = -4  -> sets scale relative to the recommended scale

use std::mem;

use windows_sys::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo,
};
use windows_sys::Win32::Foundation::LUID;

const DISPLAYCONFIG_DEVICE_INFO_GET_DPI_SCALE: i32 = -3;
const DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE: i32 = -4;

pub const DPI_STEPS: &[u32] = &[100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

#[repr(C)]
struct GetDpiScalePacket {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    min_scale_rel: i32,
    cur_scale_rel: i32,
    max_scale_rel: i32,
}

#[repr(C)]
struct SetDpiScalePacket {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    scale_rel: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DpiScaleInfo {
    pub current: u32,
    pub recommended: u32,
    pub min: u32,
    pub max: u32,
    recommended_idx: usize,
    max_idx: usize,
}

impl DpiScaleInfo {
    fn from_relative(min_rel: i32, cur_rel: i32, max_rel: i32) -> Option<Self> {
        let rec_idx = (-min_rel).clamp(0, (DPI_STEPS.len() - 1) as i32) as usize;
        let cur_idx = (rec_idx as i32 + cur_rel).clamp(0, (DPI_STEPS.len() - 1) as i32) as usize;
        let max_idx = (rec_idx as i32 + max_rel).clamp(0, (DPI_STEPS.len() - 1) as i32) as usize;
        Some(Self {
            current: DPI_STEPS[cur_idx],
            recommended: DPI_STEPS[rec_idx],
            min: DPI_STEPS[0],
            max: DPI_STEPS[max_idx],
            recommended_idx: rec_idx,
            max_idx,
        })
    }

    /// Compute `(relative_offset, snapped_percent)` for a requested DPI percentage.
    pub fn relative_for(&self, requested_percent: u32) -> (i32, u32) {
        let allowed = &DPI_STEPS[..=self.max_idx];
        let mut best_idx = 0usize;
        let mut best_diff = u32::MAX;
        for (i, &v) in allowed.iter().enumerate() {
            let d = v.abs_diff(requested_percent);
            if d < best_diff {
                best_diff = d;
                best_idx = i;
            }
        }
        (best_idx as i32 - self.recommended_idx as i32, allowed[best_idx])
    }
}

pub fn get_dpi_scale(adapter_id: LUID, source_id: u32) -> Option<DpiScaleInfo> {
    let mut pkt = GetDpiScalePacket {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_DPI_SCALE,
            size: mem::size_of::<GetDpiScalePacket>() as u32,
            adapterId: adapter_id,
            id: source_id,
        },
        min_scale_rel: 0,
        cur_scale_rel: 0,
        max_scale_rel: 0,
    };
    let r = unsafe { DisplayConfigGetDeviceInfo(&mut pkt.header) };
    if r != 0 {
        return None;
    }
    DpiScaleInfo::from_relative(pkt.min_scale_rel, pkt.cur_scale_rel, pkt.max_scale_rel)
}

/// Set DPI scale (percentage like 100, 125, 150, ...). Returns the actual applied percentage.
pub fn set_dpi_scale(adapter_id: LUID, source_id: u32, requested_percent: u32) -> Result<u32, i32> {
    let info = get_dpi_scale(adapter_id, source_id).ok_or(-1)?;
    let (scale_rel, snapped) = info.relative_for(requested_percent);
    if snapped == info.current {
        return Ok(snapped);
    }
    let pkt = SetDpiScalePacket {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE,
            size: mem::size_of::<SetDpiScalePacket>() as u32,
            adapterId: adapter_id,
            id: source_id,
        },
        scale_rel,
    };
    let r = unsafe { DisplayConfigSetDeviceInfo(&pkt.header) };
    if r == 0 { Ok(snapped) } else { Err(r) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpi_relative_math() {
        // Recommended = 150% (index 2 -> min_rel = -2), max = 300% (index 7 -> max_rel = +5), cur = 125% (cur_rel = -1)
        let info = DpiScaleInfo::from_relative(-2, -1, 5).unwrap();
        assert_eq!(info.recommended, 150);
        assert_eq!(info.current, 125);
        assert_eq!(info.min, 100);
        assert_eq!(info.max, 300);

        assert_eq!(info.relative_for(100), (-2, 100));
        assert_eq!(info.relative_for(150), (0, 150));
        assert_eq!(info.relative_for(200), (2, 200));
        // Out of range snaps to max (300%)
        assert_eq!(info.relative_for(500), (5, 300));
        // Nearest step
        assert_eq!(info.relative_for(140), (0, 150));
    }
}
