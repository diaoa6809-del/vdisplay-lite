//! Profile layout planner and runtime applier.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::ipc::{self, IpcRequest};
use crate::topology::{
    DisplayInfo, TargetKey, TargetLayout, TopologyError, TopologySnapshot, all_available_displays, apply_layout,
    desktop_size, normalize_positions,
};

use super::{PhysicalDisplaySpec, PhysicalMode, Placement, Profile, ProfileError, RelativeEdge};

/// Pure planner: turns a `Profile` + currently enumerated `available` displays into concrete
/// `TargetLayout` items ready for `topology::apply_layout`.
pub fn plan_layout(profile: &Profile, available: &[DisplayInfo]) -> Result<Vec<TargetLayout>, ProfileError> {
    profile.validate()?;

    let physicals: Vec<&DisplayInfo> = available.iter().filter(|d| !d.is_parsec && d.available).collect();
    let mut virtuals: Vec<&DisplayInfo> = available.iter().filter(|d| d.is_parsec && d.available).collect();
    virtuals.sort_by_key(|d| (d.adapter.high, d.adapter.low, d.target_id));

    if virtuals.len() < profile.virtual_displays.len() {
        return Err(ProfileError::Invalid(format!(
            "profile requires {} virtual display(s), only {} enumerated by Windows",
            profile.virtual_displays.len(),
            virtuals.len()
        )));
    }

    let mut out: Vec<TargetLayout> = Vec::new();
    let mut placed_bounds: Option<(i32, i32, i32, i32)> = None; // (min_x, max_x, min_y, max_y)
    let mut anchor: (i32, i32) = (0, 0);

    let push_box = |bounds: &mut Option<(i32, i32, i32, i32)>, x: i32, y: i32, w: u32, h: u32| {
        let (x2, y2) = (x + w as i32, y + h as i32);
        *bounds = Some(match *bounds {
            None => (x, x2, y, y2),
            Some((mnx, mxx, mny, mxy)) => (mnx.min(x), mxx.max(x2), mny.min(y), mxy.max(y2)),
        });
    };

    // 1. Place physical displays according to physical.mode.
    match profile.physical.mode {
        PhysicalMode::DisableAll => {}
        PhysicalMode::Keep => {
            for d in physicals.iter().filter(|d| d.active) {
                let (nw, nh) = d.native_size();
                let (dw, dh) = desktop_size(nw, nh, d.rotation);
                if d.primary {
                    anchor = (d.x, d.y);
                }
                push_box(&mut placed_bounds, d.x, d.y, dw, dh);
                out.push(TargetLayout {
                    key: d.target_key(),
                    width: if nw > 0 { Some(nw) } else { None },
                    height: if nh > 0 { Some(nh) } else { None },
                    refresh_hz: if d.refresh_hz >= 1.0 { Some(d.refresh_hz.round() as u32) } else { None },
                    rotation: d.rotation,
                    dpi_scale: d.dpi_scale,
                    x: d.x,
                    y: d.y,
                    primary: d.primary,
                });
            }
        }
        PhysicalMode::EnableAll => {
            // Place currently active physicals first, then place newly re-enabled ones to the right.
            let mut active_phys: Vec<&&DisplayInfo> = physicals.iter().filter(|d| d.active).collect();
            let inactive_phys: Vec<&&DisplayInfo> = physicals.iter().filter(|d| !d.active).collect();
            active_phys.sort_by_key(|d| (!d.primary, d.x, d.y));
            for d in active_phys {
                let (nw, nh) = d.native_size();
                let (dw, dh) = desktop_size(nw, nh, d.rotation);
                if d.primary {
                    anchor = (d.x, d.y);
                }
                push_box(&mut placed_bounds, d.x, d.y, dw, dh);
                out.push(TargetLayout {
                    key: d.target_key(),
                    width: if nw > 0 { Some(nw) } else { None },
                    height: if nh > 0 { Some(nh) } else { None },
                    refresh_hz: if d.refresh_hz >= 1.0 { Some(d.refresh_hz.round() as u32) } else { None },
                    rotation: d.rotation,
                    dpi_scale: d.dpi_scale,
                    x: d.x,
                    y: d.y,
                    primary: d.primary,
                });
            }
            for d in inactive_phys {
                let (nw, nh) = d.native_size();
                let (w, h) = if nw > 0 && nh > 0 { (nw, nh) } else { (1920, 1080) };
                let x = placed_bounds.map(|b| b.1).unwrap_or(0);
                let y = anchor.1;
                let primary = out.is_empty();
                push_box(&mut placed_bounds, x, y, w, h);
                out.push(TargetLayout {
                    key: d.target_key(),
                    width: Some(w),
                    height: Some(h),
                    refresh_hz: if d.refresh_hz >= 1.0 { Some(d.refresh_hz.round() as u32) } else { None },
                    rotation: 0,
                    dpi_scale: None,
                    x,
                    y,
                    primary,
                });
            }
        }
        PhysicalMode::Custom => {
            let mut matched_keys: HashSet<TargetKey> = HashSet::new();
            for spec in &profile.physical.displays {
                let Some(d) = match_physical(spec, &physicals, &matched_keys) else {
                    log_warn!("physical display '{}' in profile not currently connected", spec.name);
                    continue;
                };
                matched_keys.insert(d.target_key());
                if !spec.enabled {
                    continue;
                }
                let (cur_w, cur_h) = d.native_size();
                let nw = spec.width.or(if cur_w > 0 { Some(cur_w) } else { None }).unwrap_or(1920);
                let nh = spec.height.or(if cur_h > 0 { Some(cur_h) } else { None }).unwrap_or(1080);
                let (dw, dh) = desktop_size(nw, nh, spec.rotation);
                let x = spec.x.unwrap_or_else(|| placed_bounds.map(|b| b.1).unwrap_or(0));
                let y = spec.y.unwrap_or(anchor.1);
                if spec.primary {
                    anchor = (x, y);
                }
                push_box(&mut placed_bounds, x, y, dw, dh);
                out.push(TargetLayout {
                    key: d.target_key(),
                    width: Some(nw),
                    height: Some(nh),
                    refresh_hz: spec.refresh_hz,
                    rotation: spec.rotation,
                    dpi_scale: spec.dpi_scale,
                    x,
                    y,
                    primary: spec.primary,
                });
            }
        }
    }

    // 2. Place virtual displays.
    let virtual_wants_primary = profile.virtual_displays.iter().any(|v| v.primary);
    if virtual_wants_primary {
        for p in &mut out {
            p.primary = false;
        }
    }

    for (spec, disp) in profile.virtual_displays.iter().zip(virtuals.iter()) {
        let (dw, dh) = desktop_size(spec.width, spec.height, spec.rotation);
        let (x, y) = match spec.placement {
            Placement::Absolute { x, y } => (x, y),
            Placement::Relative { relative } => match placed_bounds {
                None => (0, 0),
                Some((min_x, max_x, min_y, max_y)) => match relative {
                    RelativeEdge::Right => (max_x, anchor.1),
                    RelativeEdge::Left => (min_x - dw as i32, anchor.1),
                    RelativeEdge::Below => (anchor.0, max_y),
                    RelativeEdge::Above => (anchor.0, min_y - dh as i32),
                },
            },
        };
        push_box(&mut placed_bounds, x, y, dw, dh);
        out.push(TargetLayout {
            key: disp.target_key(),
            width: Some(spec.width),
            height: Some(spec.height),
            refresh_hz: spec.refresh_hz,
            rotation: spec.rotation,
            dpi_scale: spec.dpi_scale,
            x,
            y,
            primary: spec.primary,
        });
    }

    if out.is_empty() {
        return Err(ProfileError::Topology(TopologyError::BlackoutPrevented(
            "resolved profile has 0 available active displays".into(),
        )));
    }

    normalize_positions(&mut out);
    Ok(out)
}

fn match_physical<'a>(
    spec: &PhysicalDisplaySpec,
    physicals: &[&'a DisplayInfo],
    used: &HashSet<TargetKey>,
) -> Option<&'a DisplayInfo> {
    if let Some(ref path) = spec.device_path {
        if let Some(&d) = physicals
            .iter()
            .find(|d| !used.contains(&d.target_key()) && !d.device_path.is_empty() && d.device_path.eq_ignore_ascii_case(path))
        {
            return Some(d);
        }
    }
    if !spec.name.is_empty() {
        if let Some(&d) = physicals
            .iter()
            .find(|d| !used.contains(&d.target_key()) && d.friendly_name.eq_ignore_ascii_case(&spec.name))
        {
            return Some(d);
        }
    }
    None
}

/// Apply a named profile in Session 1 while delegating Parsec VDD driver ownership &
/// heartbeat to the Session 0 Windows Service over Named Pipe IPC.
pub fn apply_via_service(
    cfg_path: &std::path::Path,
    name: &str,
    snapshot_slot: Option<&mut Option<TopologySnapshot>>,
) -> Result<String, String> {
    let mut cfg = super::load_or_init(cfg_path).map_err(|e| e.to_string())?;
    let prof = cfg
        .profiles
        .get(name)
        .cloned()
        .ok_or_else(|| format!("profile '{name}' not found"))?;
    prof.validate().map_err(|e| e.to_string())?;

    let prev_virt = match ipc::send(&IpcRequest::Status, 2000) {
        Ok(r) if r.ok => r.status.map(|s| s.virtual_count).unwrap_or(0),
        Ok(r) => return Err(r.message),
        Err(e) => return Err(e.to_string()),
    };
    let need_virt = prof.virtual_displays.len();

    let mut local_snap: Option<TopologySnapshot> = None;
    let snap_ref = match snapshot_slot {
        Some(s) => s,
        None => &mut local_snap,
    };

    if prev_virt == 0 && need_virt > 0 {
        *snap_ref = TopologySnapshot::capture().ok();
    }

    if need_virt == 0 {
        let restored_exact = if prof.physical.mode == PhysicalMode::EnableAll && prof.physical.displays.is_empty() {
            snap_ref.as_ref().and_then(|s| s.restore().ok()).is_some()
        } else {
            false
        };
        if !restored_exact {
            let avail = all_available_displays().map_err(|e| format!("QueryDisplayConfig failed ({e})"))?;
            let plan = plan_layout(&prof, &avail).map_err(|e| e.to_string())?;
            apply_layout(&plan).map_err(|e| e.to_string())?;
        }
        let resp = ipc::send(&IpcRequest::SetVirtualCount { count: 0 }, 5000).map_err(|e| e.to_string())?;
        if !resp.ok {
            return Err(resp.message);
        }
        *snap_ref = None;
    } else {
        let resp = ipc::send(&IpcRequest::SetVirtualCount { count: need_virt }, 15_000).map_err(|e| e.to_string())?;
        if !resp.ok {
            return Err(resp.message);
        }
        let avail = wait_for_virtual_displays(need_virt, Duration::from_secs(10)).map_err(|e| e.to_string())?;
        let plan = plan_layout(&prof, &avail).map_err(|e| e.to_string())?;
        if let Err(e) = apply_layout(&plan) {
            if prev_virt == 0 {
                if let Some(s) = snap_ref.take() {
                    let _ = s.restore();
                }
                let _ = ipc::send(&IpcRequest::SetVirtualCount { count: 0 }, 5000);
            }
            return Err(e.to_string());
        }
    }

    let _ = ipc::send(&IpcRequest::SetActiveProfile { name: Some(name.to_string()) }, 2000);
    cfg.active_profile = Some(name.to_string());
    let _ = super::save_atomic(cfg_path, &cfg);
    Ok(format!("applied profile '{name}' via service ({need_virt} virtual)"))
}

/// Wait until Windows CCD enumerates `expected_count` Parsec virtual displays, and if any
/// of them remain inactive (e.g. previously disabled in Windows display memory), explicitly
/// activate and place them to the right of the current desktop at 1920x1080@60.
pub fn activate_virtual_displays(expected_count: usize, timeout: Duration) -> Result<usize, String> {
    if expected_count == 0 {
        return Ok(0);
    }
    let avail = wait_for_virtual_displays(expected_count, timeout).map_err(|e| e.to_string())?;
    let mut virtuals: Vec<&DisplayInfo> = avail.iter().filter(|d| d.is_parsec && d.available).collect();
    virtuals.sort_by_key(|d| (d.adapter.high, d.adapter.low, d.target_id));

    let active_v = virtuals.iter().filter(|d| d.active).count();
    if active_v >= expected_count {
        return Ok(active_v);
    }

    // Build a layout preserving all currently active displays untouched, plus activating
    // the newly plugged inactive virtual display(s) to the right.
    let mut out: Vec<TargetLayout> = Vec::new();
    let mut max_x: i32 = 0;
    let mut anchor_y: i32 = 0;

    for d in avail.iter().filter(|d| d.active) {
        let (nw, nh) = d.native_size();
        let (dw, _) = desktop_size(nw.max(640), nh.max(480), d.rotation);
        if d.primary {
            anchor_y = d.y;
        }
        max_x = max_x.max(d.x + dw as i32);
        out.push(TargetLayout {
            key: d.target_key(),
            width: if nw > 0 { Some(nw) } else { None },
            height: if nh > 0 { Some(nh) } else { None },
            refresh_hz: if d.refresh_hz >= 1.0 { Some(d.refresh_hz.round() as u32) } else { None },
            rotation: d.rotation,
            dpi_scale: d.dpi_scale,
            x: d.x,
            y: d.y,
            primary: d.primary,
        });
    }

    let mut need_to_activate = expected_count.saturating_sub(active_v);
    for d in virtuals.iter().filter(|d| !d.active) {
        if need_to_activate == 0 {
            break;
        }
        let (nw, nh) = d.native_size();
        let (w, h) = if nw >= 640 && nh >= 480 { (nw, nh) } else { (1920, 1080) };
        let hz = if d.refresh_hz >= 24.0 { Some(d.refresh_hz.round() as u32) } else { Some(60) };
        let primary = out.is_empty();
        out.push(TargetLayout {
            key: d.target_key(),
            width: Some(w),
            height: Some(h),
            refresh_hz: hz,
            rotation: 0,
            dpi_scale: None,
            x: max_x,
            y: anchor_y,
            primary,
        });
        max_x += w as i32;
        need_to_activate -= 1;
    }

    normalize_positions(&mut out);
    apply_layout(&out).map_err(|e| format!("启用虚拟屏失败：{e}"))?;

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(list) = crate::topology::active_displays() {
            let cnt = list.iter().filter(|d| d.is_parsec).count();
            if cnt >= expected_count {
                return Ok(cnt);
            }
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    Ok(expected_count)
}

/// Wait briefly after unplugging a virtual display so CCD reflects the removal before GUI refresh.
pub fn wait_for_virtual_unplug(expected_count: usize, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(list) = crate::topology::active_displays() {
            let cnt = list.iter().filter(|d| d.is_parsec).count();
            if cnt <= expected_count {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(80));
    }
}

/// Live-update one active display's resolution, Hz, rotation, DPI, placement, and primary flag
/// without disturbing any other active display.
pub fn update_live_display(key: TargetKey, spec: &super::VirtualDisplaySpec) -> Result<String, String> {
    if spec.width < 320 || spec.height < 240 {
        return Err("分辨率宽或高过小".into());
    }
    if !matches!(spec.rotation, 0 | 90 | 180 | 270) {
        return Err("旋转角度必须为 0/90/180/270".into());
    }
    let active = crate::topology::active_displays().map_err(|e| format!("查询显示器失败：{e}"))?;
    if !active.iter().any(|d| d.target_key() == key) {
        return Err("未找到目标活动虚拟屏，可能已被移除".into());
    }

    let mut out: Vec<TargetLayout> = Vec::new();
    let mut other_bounds: Option<(i32, i32, i32, i32)> = None;
    let mut anchor: (i32, i32) = (0, 0);

    for d in &active {
        if d.target_key() == key {
            continue;
        }
        let (nw, nh) = d.native_size();
        let (dw, dh) = desktop_size(nw.max(640), nh.max(480), d.rotation);
        if d.primary {
            anchor = (d.x, d.y);
        }
        let (x2, y2) = (d.x + dw as i32, d.y + dh as i32);
        other_bounds = Some(match other_bounds {
            None => (d.x, x2, d.y, y2),
            Some((mnx, mxx, mny, mxy)) => (mnx.min(d.x), mxx.max(x2), mny.min(d.y), mxy.max(y2)),
        });
        out.push(TargetLayout {
            key: d.target_key(),
            width: if nw > 0 { Some(nw) } else { None },
            height: if nh > 0 { Some(nh) } else { None },
            refresh_hz: if d.refresh_hz >= 1.0 { Some(d.refresh_hz.round() as u32) } else { None },
            rotation: d.rotation,
            dpi_scale: d.dpi_scale,
            x: d.x,
            y: d.y,
            primary: if spec.primary { false } else { d.primary },
        });
    }

    let (dw, dh) = desktop_size(spec.width, spec.height, spec.rotation);
    let (x, y) = match spec.placement {
        Placement::Absolute { x, y } => (x, y),
        Placement::Relative { relative } => match other_bounds {
            None => (0, 0),
            Some((min_x, max_x, min_y, max_y)) => match relative {
                RelativeEdge::Right => (max_x, anchor.1),
                RelativeEdge::Left => (min_x - dw as i32, anchor.1),
                RelativeEdge::Below => (anchor.0, max_y),
                RelativeEdge::Above => (anchor.0, min_y - dh as i32),
            },
        },
    };

    out.push(TargetLayout {
        key,
        width: Some(spec.width),
        height: Some(spec.height),
        refresh_hz: spec.refresh_hz,
        rotation: spec.rotation,
        dpi_scale: spec.dpi_scale,
        x,
        y,
        primary: spec.primary || out.is_empty(),
    });

    normalize_positions(&mut out);
    apply_layout(&out).map_err(|e| format!("应用虚拟屏参数失败：{e}"))?;
    Ok(format!(
        "已更新虚拟屏：{}×{} @ {}Hz",
        spec.width,
        spec.height,
        spec.refresh_hz.unwrap_or(60)
    ))
}

/// Poll Windows CCD until at least `expected_virtual` Parsec monitors are enumerated and available.
pub fn wait_for_virtual_displays(expected_virtual: usize, timeout: Duration) -> Result<Vec<DisplayInfo>, ProfileError> {
    let deadline = Instant::now() + timeout;
    loop {
        let all = all_available_displays().map_err(TopologyError::QueryFailed)?;
        let vcount = all.iter().filter(|d| d.is_parsec && d.available).count();
        if vcount >= expected_virtual {
            return Ok(all);
        }
        if Instant::now() >= deadline {
            return Err(ProfileError::Timeout(format!(
                "expected {expected_virtual} Parsec virtual display(s), Windows only reported {vcount}"
            )));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{ProfileConfig, VirtualDisplaySpec};
    use crate::topology::AdapterLuid;

    fn mock_disp(adapter: u32, tid: u32, name: &str, w: u32, h: u32, x: i32, y: i32, active: bool, is_parsec: bool) -> DisplayInfo {
        DisplayInfo {
            adapter: AdapterLuid { low: adapter, high: 0 },
            target_id: tid,
            gdi_name: format!(r"\\.\DISPLAY{tid}"),
            friendly_name: name.into(),
            device_path: if is_parsec { format!("PSCCDD0#{tid}") } else { format!("PHYS#{tid}") },
            width: w,
            height: h,
            x,
            y,
            refresh_hz: if is_parsec { 60.0 } else { 100.0 },
            rotation: 0,
            dpi_scale: Some(100),
            primary: active && x == 0 && y == 0,
            active,
            available: true,
            is_parsec,
        }
    }

    #[test]
    fn plan_debug_dual_positions_left_portrait_and_right_qhd() {
        let cfg = ProfileConfig::default_presets();
        let avail = vec![
            mock_disp(1, 1, "OF24Q", 2560, 1440, 0, 0, true, false),
            mock_disp(2, 10, "ParsecVDA", 1920, 1080, 2560, 0, true, true),
            mock_disp(2, 11, "ParsecVDA", 1920, 1080, 4480, 0, true, true),
        ];
        let plan = plan_layout(&cfg.profiles["debug-dual"], &avail).unwrap();
        assert_eq!(plan.len(), 3);
        // Physical primary stays at (0, 0)
        assert_eq!((plan[0].x, plan[0].y, plan[0].primary), (0, 0, true));
        // Virtual 0: 1920x1080 rotated 90 -> desktop width 1080 -> placed left at x = -1080
        assert_eq!((plan[1].x, plan[1].y, plan[1].rotation), (-1080, 0, 90));
        // Virtual 1: 2560x1440 placed right at x = 2560
        assert_eq!((plan[2].x, plan[2].y, plan[2].dpi_scale), (2560, 0, Some(150)));
    }

    #[test]
    fn plan_stream_only_disables_physical_and_sets_virtual_primary() {
        let cfg = ProfileConfig::default_presets();
        let avail = vec![
            mock_disp(1, 1, "OF24Q", 2560, 1440, 0, 0, true, false),
            mock_disp(2, 10, "ParsecVDA", 1920, 1080, 2560, 0, true, true),
        ];
        let plan = plan_layout(&cfg.profiles["stream-only"], &avail).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].key.target_id, 10);
        assert!(plan[0].primary);
        assert_eq!((plan[0].x, plan[0].y), (0, 0));
    }

    #[test]
    fn plan_desktop_reenables_disabled_physical() {
        let cfg = ProfileConfig::default_presets();
        let avail = vec![
            mock_disp(1, 1, "OF24Q", 2560, 1440, 0, 0, false, false),
            mock_disp(2, 10, "ParsecVDA", 1920, 1080, 0, 0, true, true),
        ];
        let plan = plan_layout(&cfg.profiles["desktop"], &avail).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].key.target_id, 1);
        assert!(plan[0].primary);
    }

    #[test]
    fn plan_refuses_when_no_available_displays_left() {
        let p = Profile {
            description: "custom".into(),
            hotkey: None,
            physical: crate::profile::PhysicalConfig {
                mode: PhysicalMode::Custom,
                displays: vec![PhysicalDisplaySpec {
                    name: "MissingMonitor".into(),
                    device_path: None,
                    enabled: true,
                    width: None,
                    height: None,
                    refresh_hz: None,
                    rotation: 0,
                    dpi_scale: None,
                    primary: true,
                    x: Some(0),
                    y: Some(0),
                }],
            },
            virtual_displays: Vec::<VirtualDisplaySpec>::new(),
        };
        let avail = vec![mock_disp(1, 1, "OF24Q", 2560, 1440, 0, 0, true, false)];
        let err = plan_layout(&p, &avail).unwrap_err();
        assert!(matches!(err, ProfileError::Topology(TopologyError::BlackoutPrevented(_))));
    }
}
