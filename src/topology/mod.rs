//! Windows display topology engine (CCD API: QueryDisplayConfig / SetDisplayConfig).
//!
//! Responsibilities:
//! * Enumerate active and all-available displays (distinguishing physical vs Parsec virtual).
//! * Capture and restore exact `TopologySnapshot` (paths, modes, DPI scales).
//! * Apply declarative `TargetLayout` specs with multi-layer anti-blackout protection.

pub mod dpi;

use std::collections::HashSet;
use std::fmt;
use std::{mem, ptr};

use windows_sys::Win32::Devices::Display::*;
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID, POINTL};
use windows_sys::Win32::Graphics::Gdi::{
    CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW, DEVMODEW, DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY,
    ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW,
};

use crate::driver::parsec_vdd::{VDD_DISPLAY_ID, VDD_DISPLAY_NAME};
use crate::win::{error_text, from_wide, wide};

const DISPLAYCONFIG_PATH_ACTIVE: u32 = 0x1;
const DISPLAYCONFIG_PATH_MODE_IDX_INVALID: u32 = 0xFFFF_FFFF;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AdapterLuid {
    pub low: u32,
    pub high: i32,
}

impl From<LUID> for AdapterLuid {
    fn from(v: LUID) -> Self {
        Self { low: v.LowPart, high: v.HighPart }
    }
}

impl From<AdapterLuid> for LUID {
    fn from(v: AdapterLuid) -> Self {
        LUID { LowPart: v.low, HighPart: v.high }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TargetKey {
    pub adapter: AdapterLuid,
    pub target_id: u32,
}

#[derive(Debug, Clone)]
pub struct DisplayInfo {
    pub adapter: AdapterLuid,
    pub target_id: u32,
    pub gdi_name: String,
    pub friendly_name: String,
    pub device_path: String,
    /// Native (unrotated) mode width & height reported by CCD sourceMode / preferredMode.
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
    pub refresh_hz: f64,
    pub rotation: u32,
    pub dpi_scale: Option<u32>,
    pub primary: bool,
    pub active: bool,
    pub available: bool,
    pub is_parsec: bool,
}

impl DisplayInfo {
    pub fn target_key(&self) -> TargetKey {
        TargetKey { adapter: self.adapter, target_id: self.target_id }
    }

    /// Native (unrotated) width & height. CCD `sourceMode` is always unrotated even at 90/270 deg.
    pub fn native_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

#[derive(Debug, Clone)]
pub enum TopologyError {
    QueryFailed(u32),
    BlackoutPrevented(String),
    ValidationFailed(u32),
    ApplyFailed(u32),
    TargetNotFound(String),
}

impl fmt::Display for TopologyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TopologyError::QueryFailed(c) => write!(f, "QueryDisplayConfig failed ({c}: {})", error_text(*c)),
            TopologyError::BlackoutPrevented(msg) => write!(f, "blackout protection triggered: {msg}"),
            TopologyError::ValidationFailed(c) => write!(f, "SetDisplayConfig validation failed ({c}: {})", error_text(*c)),
            TopologyError::ApplyFailed(c) => write!(f, "SetDisplayConfig apply failed ({c}: {})", error_text(*c)),
            TopologyError::TargetNotFound(msg) => write!(f, "display target not found: {msg}"),
        }
    }
}

/// Desired configuration for one active display target.
#[derive(Debug, Clone)]
pub struct TargetLayout {
    pub key: TargetKey,
    /// Native (unrotated) panel width & height. When `None`, preserves existing / preferred mode.
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub refresh_hz: Option<u32>,
    /// Degrees: 0, 90, 180, 270.
    pub rotation: u32,
    pub dpi_scale: Option<u32>,
    pub x: i32,
    pub y: i32,
    pub primary: bool,
}

fn luid_eq(a: &LUID, b: &LUID) -> bool {
    a.LowPart == b.LowPart && a.HighPart == b.HighPart
}

pub fn rotation_from_ccd(rot: DISPLAYCONFIG_ROTATION) -> u32 {
    match rot {
        DISPLAYCONFIG_ROTATION_ROTATE90 => 90,
        DISPLAYCONFIG_ROTATION_ROTATE180 => 180,
        DISPLAYCONFIG_ROTATION_ROTATE270 => 270,
        _ => 0,
    }
}

pub fn rotation_to_ccd(deg: u32) -> DISPLAYCONFIG_ROTATION {
    match deg % 360 {
        90 => DISPLAYCONFIG_ROTATION_ROTATE90,
        180 => DISPLAYCONFIG_ROTATION_ROTATE180,
        270 => DISPLAYCONFIG_ROTATION_ROTATE270,
        _ => DISPLAYCONFIG_ROTATION_IDENTITY,
    }
}

/// Convert native (unrotated) panel dimensions into oriented desktop dimensions.
pub fn desktop_size(native_w: u32, native_h: u32, rotation_deg: u32) -> (u32, u32) {
    match rotation_deg % 360 {
        90 | 270 => (native_h, native_w),
        _ => (native_w, native_h),
    }
}

/// Shift coordinates so the primary display sits at `(0, 0)`.
/// If no entry has `primary == true`, the first entry becomes primary.
pub fn normalize_positions(items: &mut [TargetLayout]) {
    if items.is_empty() {
        return;
    }
    let primary_idx = items.iter().position(|d| d.primary).unwrap_or(0);
    items[primary_idx].primary = true;
    let (ox, oy) = (items[primary_idx].x, items[primary_idx].y);
    if ox != 0 || oy != 0 {
        for d in items.iter_mut() {
            d.x -= ox;
            d.y -= oy;
        }
    }
}

/// Raw CCD query (retries if topology changes mid-call).
pub fn query_config(flags: u32) -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>), u32> {
    unsafe {
        for _ in 0..5 {
            let (mut np, mut nm) = (0u32, 0u32);
            let r = GetDisplayConfigBufferSizes(flags, &mut np, &mut nm);
            if r != ERROR_SUCCESS {
                return Err(r);
            }
            let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![mem::zeroed(); np as usize];
            let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![mem::zeroed(); nm as usize];
            let r = QueryDisplayConfig(flags, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), ptr::null_mut());
            if r == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            if r != ERROR_SUCCESS {
                return Err(r);
            }
            paths.truncate(np as usize);
            modes.truncate(nm as usize);
            return Ok((paths, modes));
        }
        Err(ERROR_INSUFFICIENT_BUFFER)
    }
}

fn target_name(adapter: LUID, id: u32) -> (String, String) {
    unsafe {
        let mut req: DISPLAYCONFIG_TARGET_DEVICE_NAME = mem::zeroed();
        req.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
        req.header.size = mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
        req.header.adapterId = adapter;
        req.header.id = id;
        if DisplayConfigGetDeviceInfo(&mut req.header) != 0 {
            return (String::new(), String::new());
        }
        (from_wide(&req.monitorFriendlyDeviceName), from_wide(&req.monitorDevicePath))
    }
}

fn source_name(adapter: LUID, id: u32) -> String {
    unsafe {
        let mut req: DISPLAYCONFIG_SOURCE_DEVICE_NAME = mem::zeroed();
        req.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        req.header.size = mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        req.header.adapterId = adapter;
        req.header.id = id;
        if DisplayConfigGetDeviceInfo(&mut req.header) != 0 {
            return String::new();
        }
        from_wide(&req.viewGdiDeviceName)
    }
}

fn target_preferred_mode(adapter: LUID, id: u32) -> Option<(u32, u32, DISPLAYCONFIG_RATIONAL)> {
    unsafe {
        let mut req: DISPLAYCONFIG_TARGET_PREFERRED_MODE = mem::zeroed();
        req.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_PREFERRED_MODE;
        req.header.size = mem::size_of::<DISPLAYCONFIG_TARGET_PREFERRED_MODE>() as u32;
        req.header.adapterId = adapter;
        req.header.id = id;
        if DisplayConfigGetDeviceInfo(&mut req.header) != 0 {
            return None;
        }
        if req.width == 0 || req.height == 0 {
            return None;
        }
        Some((req.width, req.height, req.targetMode.targetVideoSignalInfo.vSyncFreq))
    }
}

pub fn is_parsec_monitor(friendly: &str, device_path: &str) -> bool {
    device_path.to_ascii_uppercase().contains(VDD_DISPLAY_ID) || friendly.contains(VDD_DISPLAY_NAME)
}

fn build_display_info(p: &DISPLAYCONFIG_PATH_INFO, modes: &[DISPLAYCONFIG_MODE_INFO]) -> DisplayInfo {
    let src = &p.sourceInfo;
    let tgt = &p.targetInfo;
    let active = p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0;
    let available = tgt.targetAvailable != 0;

    let source_mode = if active {
        modes.iter().find(|m| {
            m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE && m.id == src.id && luid_eq(&m.adapterId, &src.adapterId)
        })
    } else {
        None
    };

    let (width, height, x, y, pref_rate) = match source_mode {
        Some(m) => unsafe {
            let s = m.Anonymous.sourceMode;
            (s.width, s.height, s.position.x, s.position.y, None)
        },
        None => match target_preferred_mode(tgt.adapterId, tgt.id) {
            Some((w, h, r)) => (w, h, 0, 0, Some(r)),
            None => (0, 0, 0, 0, None),
        },
    };

    let (friendly_name, device_path) = target_name(tgt.adapterId, tgt.id);
    let rate = if tgt.refreshRate.Denominator != 0 {
        tgt.refreshRate
    } else {
        pref_rate.unwrap_or(DISPLAYCONFIG_RATIONAL { Numerator: 0, Denominator: 0 })
    };
    let refresh_hz = if rate.Denominator != 0 {
        rate.Numerator as f64 / rate.Denominator as f64
    } else {
        0.0
    };
    let dpi_scale = if active {
        dpi::get_dpi_scale(src.adapterId, src.id).map(|d| d.current)
    } else {
        None
    };

    DisplayInfo {
        adapter: tgt.adapterId.into(),
        target_id: tgt.id,
        gdi_name: if active { source_name(src.adapterId, src.id) } else { String::new() },
        is_parsec: is_parsec_monitor(&friendly_name, &device_path),
        friendly_name,
        device_path,
        width,
        height,
        x,
        y,
        refresh_hz,
        rotation: if active { rotation_from_ccd(tgt.rotation) } else { 0 },
        dpi_scale,
        primary: active && source_mode.is_some() && x == 0 && y == 0,
        active,
        available,
    }
}

/// Enumerate currently active displays.
pub fn active_displays() -> Result<Vec<DisplayInfo>, u32> {
    let (paths, modes) = query_config(QDC_ONLY_ACTIVE_PATHS)?;
    let out = paths
        .iter()
        .filter(|p| p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0)
        .map(|p| build_display_info(p, &modes))
        .collect();
    Ok(out)
}

/// Enumerate all connected/available displays (both active and currently disabled targets),
/// deduplicated by `(adapterId, targetId)`.
pub fn all_available_displays() -> Result<Vec<DisplayInfo>, u32> {
    let (paths, modes) = query_config(QDC_ALL_PATHS)?;
    let mut seen: HashSet<TargetKey> = HashSet::new();
    let mut out = Vec::new();

    for p in paths.iter().filter(|p| p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0) {
        let key = TargetKey { adapter: p.targetInfo.adapterId.into(), target_id: p.targetInfo.id };
        if seen.insert(key) {
            out.push(build_display_info(p, &modes));
        }
    }
    for p in paths.iter().filter(|p| p.flags & DISPLAYCONFIG_PATH_ACTIVE == 0 && p.targetInfo.targetAvailable != 0) {
        let key = TargetKey { adapter: p.targetInfo.adapterId.into(), target_id: p.targetInfo.id };
        if seen.insert(key) {
            out.push(build_display_info(p, &modes));
        }
    }
    Ok(out)
}

/// Exact CCD + DPI snapshot for rollback or restore.
#[derive(Clone)]
pub struct TopologySnapshot {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
    dpi: Vec<(AdapterLuid, u32, u32)>,
}

impl TopologySnapshot {
    pub fn capture() -> Result<Self, TopologyError> {
        let (paths, modes) = query_config(QDC_ONLY_ACTIVE_PATHS).map_err(TopologyError::QueryFailed)?;
        let active_paths: Vec<DISPLAYCONFIG_PATH_INFO> = paths
            .into_iter()
            .filter(|p| p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0)
            .collect();
        let mut dpi = Vec::new();
        for p in &active_paths {
            if let Some(info) = dpi::get_dpi_scale(p.sourceInfo.adapterId, p.sourceInfo.id) {
                dpi.push((p.sourceInfo.adapterId.into(), p.sourceInfo.id, info.current));
            }
        }
        Ok(Self { paths: active_paths, modes, dpi })
    }

    pub fn active_count(&self) -> usize {
        self.paths.len()
    }

    /// Restore the captured layout. Falls back to relaxing target modes, and as an absolute
    /// last resort calls `SDC_TOPOLOGY_EXTEND` so the user is never left on a black screen.
    pub fn restore(&self) -> Result<(), TopologyError> {
        if self.paths.is_empty() {
            return Err(TopologyError::BlackoutPrevented("snapshot has 0 active displays".into()));
        }
        let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_SAVE_TO_DATABASE;
        let r = unsafe {
            SetDisplayConfig(
                self.paths.len() as u32,
                self.paths.as_ptr(),
                self.modes.len() as u32,
                self.modes.as_ptr(),
                flags,
            )
        };
        if r != ERROR_SUCCESS as i32 {
            log_warn!("exact snapshot restore returned {r}; retrying with relaxed target modes");
            let mut relaxed_paths = self.paths.clone();
            for p in &mut relaxed_paths {
                p.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
            }
            let r2 = unsafe {
                SetDisplayConfig(
                    relaxed_paths.len() as u32,
                    relaxed_paths.as_ptr(),
                    self.modes.len() as u32,
                    self.modes.as_ptr(),
                    SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
                )
            };
            if r2 != ERROR_SUCCESS as i32 {
                let active_now = active_displays().map(|v| v.len()).unwrap_or(0);
                if active_now == 0 {
                    log_error!("0 active displays after failed restore ({r2}); forcing SDC_TOPOLOGY_EXTEND");
                    unsafe { SetDisplayConfig(0, ptr::null(), 0, ptr::null(), SDC_APPLY | SDC_TOPOLOGY_EXTEND) };
                }
                return Err(TopologyError::ApplyFailed(r2 as u32));
            }
        }
        for &(adapter, source_id, scale) in &self.dpi {
            let _ = dpi::set_dpi_scale(adapter.into(), source_id, scale);
        }
        Ok(())
    }
}

/// Apply a declarative multi-monitor layout with multi-layer anti-blackout protection:
/// 1. Refuses empty layouts (0 active displays).
/// 2. Refuses layouts where no requested target is available.
/// 3. Validates via `SDC_VALIDATE` before applying.
/// 4. Post-apply check: rolls back to pre-call snapshot if 0 active displays remain.
pub fn apply_layout(specs: &[TargetLayout]) -> Result<(), TopologyError> {
    if specs.is_empty() {
        return Err(TopologyError::BlackoutPrevented(
            "refusing to apply layout with 0 active displays".into(),
        ));
    }

    let mut normalized = specs.to_vec();
    normalize_positions(&mut normalized);

    let pre_snapshot = TopologySnapshot::capture().ok();
    let (all_paths, all_modes) = query_config(QDC_ALL_PATHS).map_err(TopologyError::QueryFailed)?;

    let mut used_sources: HashSet<(AdapterLuid, u32)> = HashSet::new();
    let mut out_paths: Vec<DISPLAYCONFIG_PATH_INFO> = Vec::with_capacity(normalized.len());
    let mut out_modes: Vec<DISPLAYCONFIG_MODE_INFO> = Vec::with_capacity(normalized.len());
    let mut dpi_requests: Vec<(LUID, u32, u32)> = Vec::new();
    let mut hz_requests: Vec<(TargetKey, u32)> = Vec::new();

    for spec in &normalized {
        let chosen = all_paths
            .iter()
            .find(|p| {
                p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0
                    && AdapterLuid::from(p.targetInfo.adapterId) == spec.key.adapter
                    && p.targetInfo.id == spec.key.target_id
                    && !used_sources.contains(&(p.sourceInfo.adapterId.into(), p.sourceInfo.id))
            })
            .or_else(|| {
                all_paths.iter().find(|p| {
                    p.targetInfo.targetAvailable != 0
                        && AdapterLuid::from(p.targetInfo.adapterId) == spec.key.adapter
                        && p.targetInfo.id == spec.key.target_id
                        && !used_sources.contains(&(p.sourceInfo.adapterId.into(), p.sourceInfo.id))
                })
            });

        let Some(&base_path) = chosen else {
            return Err(TopologyError::TargetNotFound(format!(
                "adapter {:x}:{:x} target {} unavailable or no free source",
                spec.key.adapter.high, spec.key.adapter.low, spec.key.target_id
            )));
        };

        used_sources.insert((base_path.sourceInfo.adapterId.into(), base_path.sourceInfo.id));

        let existing_src_mode = if base_path.flags & DISPLAYCONFIG_PATH_ACTIVE != 0 {
            all_modes.iter().find(|m| {
                m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                    && m.id == base_path.sourceInfo.id
                    && luid_eq(&m.adapterId, &base_path.sourceInfo.adapterId)
            })
        } else {
            None
        };

        let (native_w, native_h) = match (spec.width, spec.height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
            _ => {
                if let Some(m) = existing_src_mode {
                    let s = unsafe { m.Anonymous.sourceMode };
                    (s.width, s.height)
                } else if let Some((w, h, _)) =
                    target_preferred_mode(base_path.targetInfo.adapterId, base_path.targetInfo.id)
                {
                    (w, h)
                } else {
                    (1920, 1080)
                }
            }
        };

        let src_mode_idx = out_modes.len() as u32;
        let mut src_mode: DISPLAYCONFIG_MODE_INFO = unsafe { mem::zeroed() };
        src_mode.infoType = DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE;
        src_mode.id = base_path.sourceInfo.id;
        src_mode.adapterId = base_path.sourceInfo.adapterId;
        src_mode.Anonymous.sourceMode = DISPLAYCONFIG_SOURCE_MODE {
            width: native_w,
            height: native_h,
            pixelFormat: DISPLAYCONFIG_PIXELFORMAT_32BPP,
            position: POINTL { x: spec.x, y: spec.y },
        };
        out_modes.push(src_mode);

        let mut path = base_path;
        path.flags = DISPLAYCONFIG_PATH_ACTIVE;
        path.sourceInfo.Anonymous.modeInfoIdx = src_mode_idx;
        path.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
        path.targetInfo.rotation = rotation_to_ccd(spec.rotation);
        path.targetInfo.scaling = DISPLAYCONFIG_SCALING_PREFERRED;
        path.targetInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_UNSPECIFIED;
        // Leave refreshRate unspecified during CCD topology switch (modeInfoIdx=INVALID);
        // explicit Hz requests are reconciled post-apply via ChangeDisplaySettingsExW.
        path.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL { Numerator: 0, Denominator: 0 };

        if let Some(hz) = spec.refresh_hz.filter(|&h| h > 0) {
            hz_requests.push((spec.key, hz));
        }
        if let Some(scale) = spec.dpi_scale {
            dpi_requests.push((path.sourceInfo.adapterId, path.sourceInfo.id, scale));
        }
        out_paths.push(path);
    }

    if out_paths.is_empty() {
        return Err(TopologyError::BlackoutPrevented("no available targets matched".into()));
    }

    let val_flags = SDC_VALIDATE | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES;
    let vr = unsafe {
        SetDisplayConfig(out_paths.len() as u32, out_paths.as_ptr(), out_modes.len() as u32, out_modes.as_ptr(), val_flags)
    };
    if vr != ERROR_SUCCESS as i32 {
        return Err(TopologyError::ValidationFailed(vr as u32));
    }

    let apply_flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_SAVE_TO_DATABASE;
    let ar = unsafe {
        SetDisplayConfig(
            out_paths.len() as u32,
            out_paths.as_ptr(),
            out_modes.len() as u32,
            out_modes.as_ptr(),
            apply_flags,
        )
    };
    if ar != ERROR_SUCCESS as i32 {
        return Err(TopologyError::ApplyFailed(ar as u32));
    }

    let active_after = active_displays().unwrap_or_default();
    if active_after.is_empty() {
        log_error!("0 active displays detected after SetDisplayConfig; rolling back immediately");
        if let Some(snap) = pre_snapshot {
            let _ = snap.restore();
        } else {
            unsafe { SetDisplayConfig(0, ptr::null(), 0, ptr::null(), SDC_APPLY | SDC_TOPOLOGY_EXTEND) };
        }
        return Err(TopologyError::BlackoutPrevented("0 active displays after apply (rolled back)".into()));
    }

    // Reconcile explicit refresh rates when the default selected by CCD differs.
    for (key, wanted_hz) in hz_requests {
        if let Some(d) = active_after.iter().find(|d| d.target_key() == key) {
            if (d.refresh_hz - wanted_hz as f64).abs() >= 1.0 && !d.gdi_name.is_empty() {
                if let Err(code) = apply_refresh_rate(&d.gdi_name, wanted_hz) {
                    log_warn!("{} could not switch to {wanted_hz} Hz (code {code}); keeping {:.0} Hz", d.gdi_name, d.refresh_hz);
                }
            }
        }
    }

    for (adapter, source_id, scale) in dpi_requests {
        match dpi::set_dpi_scale(adapter, source_id, scale) {
            Ok(actual) if actual != scale => {
                log_warn!("DPI {scale}% snapped to nearest supported {actual}% for source {source_id}");
            }
            Err(e) => log_warn!("failed to set DPI {scale}% for source {source_id} (code {e})"),
            Ok(_) => {}
        }
    }

    Ok(())
}

fn apply_refresh_rate(gdi_name: &str, hz: u32) -> Result<(), i32> {
    let dev = wide(gdi_name);
    unsafe {
        let mut dm: DEVMODEW = mem::zeroed();
        dm.dmSize = mem::size_of::<DEVMODEW>() as u16;
        if EnumDisplaySettingsW(dev.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) == 0 {
            return Err(-1);
        }
        dm.dmDisplayFrequency = hz;
        dm.dmFields = DM_DISPLAYFREQUENCY;
        let r = ChangeDisplaySettingsExW(dev.as_ptr(), &dm, ptr::null_mut(), CDS_UPDATEREGISTRY, ptr::null());
        if r == DISP_CHANGE_SUCCESSFUL { Ok(()) } else { Err(r) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsec_detection() {
        assert!(is_parsec_monitor("", r"\\?\DISPLAY#PSCCDD0#1&28a6823a&1&UID256#{e6f07b5f}"));
        assert!(is_parsec_monitor("ParsecVDA", ""));
        assert!(!is_parsec_monitor("DELL U2720Q", r"\\?\DISPLAY#DELA0F4#..."));
    }

    #[test]
    fn desktop_size_rotations() {
        assert_eq!(desktop_size(1920, 1080, 0), (1920, 1080));
        assert_eq!(desktop_size(1920, 1080, 90), (1080, 1920));
        assert_eq!(desktop_size(1920, 1080, 180), (1920, 1080));
        assert_eq!(desktop_size(1920, 1080, 270), (1080, 1920));
    }

    #[test]
    fn normalize_positions_shifts_primary_to_origin() {
        let k = TargetKey { adapter: AdapterLuid { low: 1, high: 0 }, target_id: 1 };
        let mut items = vec![
            TargetLayout { key: k, width: Some(1920), height: Some(1080), refresh_hz: None, rotation: 0, dpi_scale: None, x: -1920, y: 0, primary: false },
            TargetLayout { key: k, width: Some(2560), height: Some(1440), refresh_hz: None, rotation: 0, dpi_scale: None, x: 500, y: 200, primary: true },
        ];
        normalize_positions(&mut items);
        assert_eq!((items[1].x, items[1].y), (0, 0));
        assert_eq!((items[0].x, items[0].y), (-2420, -200));
    }

    #[test]
    fn blackout_guard_rejects_empty_layout() {
        let err = apply_layout(&[]).unwrap_err();
        assert!(matches!(err, TopologyError::BlackoutPrevented(_)));
    }
}
