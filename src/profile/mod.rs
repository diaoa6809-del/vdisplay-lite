//! Profile schema, built-in presets, atomic JSON persistence, and layout planner.

pub mod engine;

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW};

use crate::driver::parsec_vdd::VDD_MAX_DISPLAYS;
use crate::topology::DisplayInfo;
use crate::win::{last_error, wide};

pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug)]
pub enum ProfileError {
    Io(String),
    Json(String),
    Invalid(String),
    Topology(crate::topology::TopologyError),
    Timeout(String),
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProfileError::Io(s) => write!(f, "config I/O error: {s}"),
            ProfileError::Json(s) => write!(f, "invalid profiles.json: {s}"),
            ProfileError::Invalid(s) => write!(f, "invalid profile: {s}"),
            ProfileError::Topology(e) => write!(f, "{e}"),
            ProfileError::Timeout(s) => write!(f, "timed out: {s}"),
        }
    }
}

impl From<crate::topology::TopologyError> for ProfileError {
    fn from(e: crate::topology::TopologyError) -> Self {
        ProfileError::Topology(e)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile: Option<String>,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
}

fn default_version() -> u32 {
    CONFIG_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    #[serde(default)]
    pub physical: PhysicalConfig,
    #[serde(default)]
    pub virtual_displays: Vec<VirtualDisplaySpec>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PhysicalConfig {
    #[serde(default)]
    pub mode: PhysicalMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub displays: Vec<PhysicalDisplaySpec>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhysicalMode {
    /// Keep currently active physical displays untouched.
    #[default]
    Keep,
    /// Enable all connected physical displays.
    EnableAll,
    /// Disable all physical displays (requires >= 1 virtual display).
    DisableAll,
    /// Match individual entries in `physical.displays`.
    Custom,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhysicalDisplaySpec {
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_path: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_hz: Option<u32>,
    #[serde(default)]
    pub rotation: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi_scale: Option<u32>,
    #[serde(default)]
    pub primary: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RelativeEdge {
    Right,
    Left,
    Above,
    Below,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Placement {
    Absolute { x: i32, y: i32 },
    Relative { relative: RelativeEdge },
}

impl Default for Placement {
    fn default() -> Self {
        Placement::Relative { relative: RelativeEdge::Right }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualDisplaySpec {
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_hz: Option<u32>,
    #[serde(default)]
    pub rotation: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi_scale: Option<u32>,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub placement: Placement,
}

impl Profile {
    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.virtual_displays.len() > VDD_MAX_DISPLAYS {
            return Err(ProfileError::Invalid(format!(
                "too many virtual displays ({}, max {VDD_MAX_DISPLAYS})",
                self.virtual_displays.len()
            )));
        }
        if self.physical.mode == PhysicalMode::DisableAll && self.virtual_displays.is_empty() {
            return Err(ProfileError::Invalid(
                "blackout prevented: physical.mode is disable_all with 0 virtual displays".into(),
            ));
        }
        if self.physical.mode == PhysicalMode::Custom
            && self.virtual_displays.is_empty()
            && !self.physical.displays.iter().any(|d| d.enabled)
        {
            return Err(ProfileError::Invalid(
                "blackout prevented: no enabled physical display and 0 virtual displays".into(),
            ));
        }
        for (i, v) in self.virtual_displays.iter().enumerate() {
            if v.width == 0 || v.height == 0 {
                return Err(ProfileError::Invalid(format!("virtual_displays[{i}] has 0 width or height")));
            }
            if !matches!(v.rotation, 0 | 90 | 180 | 270) {
                return Err(ProfileError::Invalid(format!(
                    "virtual_displays[{i}] rotation {} must be 0, 90, 180, or 270",
                    v.rotation
                )));
            }
        }
        for (i, p) in self.physical.displays.iter().enumerate() {
            if !matches!(p.rotation, 0 | 90 | 180 | 270) {
                return Err(ProfileError::Invalid(format!(
                    "physical.displays[{i}] rotation {} must be 0, 90, 180, or 270",
                    p.rotation
                )));
            }
        }
        Ok(())
    }
}

impl ProfileConfig {
    pub fn default_presets() -> Self {
        let mut profiles = BTreeMap::new();
        profiles.insert(
            "desktop".into(),
            Profile {
                description: "纯物理屏模式（关闭所有虚拟显示器）".into(),
                hotkey: None,
                physical: PhysicalConfig { mode: PhysicalMode::EnableAll, displays: Vec::new() },
                virtual_displays: Vec::new(),
            },
        );
        profiles.insert(
            "tablet-ext".into(),
            Profile {
                description: "扩展副屏：右侧 1920x1080@60 125% 缩放".into(),
                hotkey: None,
                physical: PhysicalConfig { mode: PhysicalMode::Keep, displays: Vec::new() },
                virtual_displays: vec![VirtualDisplaySpec {
                    width: 1920,
                    height: 1080,
                    refresh_hz: Some(60),
                    rotation: 0,
                    dpi_scale: Some(125),
                    primary: false,
                    placement: Placement::Relative { relative: RelativeEdge::Right },
                }],
            },
        );
        profiles.insert(
            "debug-dual".into(),
            Profile {
                description: "多屏调试：左 1080p 竖屏(90°) + 右 2560x1440 150%".into(),
                hotkey: None,
                physical: PhysicalConfig { mode: PhysicalMode::Keep, displays: Vec::new() },
                virtual_displays: vec![
                    VirtualDisplaySpec {
                        width: 1920,
                        height: 1080,
                        refresh_hz: Some(60),
                        rotation: 90,
                        dpi_scale: Some(100),
                        primary: false,
                        placement: Placement::Relative { relative: RelativeEdge::Left },
                    },
                    VirtualDisplaySpec {
                        width: 2560,
                        height: 1440,
                        refresh_hz: Some(60),
                        rotation: 0,
                        dpi_scale: Some(150),
                        primary: false,
                        placement: Placement::Relative { relative: RelativeEdge::Right },
                    },
                ],
            },
        );
        profiles.insert(
            "stream-only".into(),
            Profile {
                description: "串流专用：关闭物理屏，单虚拟屏 1920x1080@60 主屏".into(),
                hotkey: None,
                physical: PhysicalConfig { mode: PhysicalMode::DisableAll, displays: Vec::new() },
                virtual_displays: vec![VirtualDisplaySpec {
                    width: 1920,
                    height: 1080,
                    refresh_hz: Some(60),
                    rotation: 0,
                    dpi_scale: Some(100),
                    primary: true,
                    placement: Placement::Absolute { x: 0, y: 0 },
                }],
            },
        );
        Self { version: CONFIG_VERSION, active_profile: Some("desktop".into()), profiles }
    }
}

/// Default config file location: `%APPDATA%\vdisplay-lite\profiles.json`.
pub fn default_config_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            return PathBuf::from(appdata).join("vdisplay-lite").join("profiles.json");
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("profiles.json")))
        .unwrap_or_else(|| PathBuf::from("profiles.json"))
}

pub fn load_or_init(path: &Path) -> Result<ProfileConfig, ProfileError> {
    if !path.exists() {
        let cfg = ProfileConfig::default_presets();
        save_atomic(path, &cfg)?;
        log_info!("created default profiles at {}", path.display());
        return Ok(cfg);
    }
    let text = fs::read_to_string(path).map_err(|e| ProfileError::Io(format!("{}: {e}", path.display())))?;
    let mut cfg: ProfileConfig = serde_json::from_str(&text).map_err(|e| ProfileError::Json(e.to_string()))?;
    if migrate_legacy_english_descriptions(&mut cfg) {
        let _ = save_atomic(path, &cfg);
    }
    Ok(cfg)
}

/// Upgrade exact legacy English default descriptions to Chinese without altering custom user edits.
fn migrate_legacy_english_descriptions(cfg: &mut ProfileConfig) -> bool {
    let mapping = [
        ("desktop", "Physical monitor(s) only, no virtual displays", "纯物理屏模式（关闭所有虚拟显示器）"),
        (
            "tablet-ext",
            "Extend desktop with one 1920x1080@60 virtual display on the right",
            "扩展副屏：右侧 1920×1080@60 125% 缩放",
        ),
        (
            "debug-dual",
            "Multi-screen debug: 1080p portrait (left) + 2560x1440 150% (right)",
            "多屏调试：左 1080p 竖屏 + 右 2K 150%",
        ),
        (
            "stream-only",
            "Single 1920x1080@60 virtual display for streaming, physical screens off",
            "串流专用：关闭物理屏，单虚拟屏 1080p@60 主屏",
        ),
    ];
    let mut changed = false;
    for (key, old_en, new_zh) in mapping {
        if let Some(p) = cfg.profiles.get_mut(key) {
            if p.description == old_en {
                p.description = new_zh.into();
                changed = true;
            }
        }
    }
    changed
}

/// Atomically persist `profiles.json` using temp file + `MoveFileExW(REPLACE_EXISTING | WRITE_THROUGH)`.
pub fn save_atomic(path: &Path, cfg: &ProfileConfig) -> Result<(), ProfileError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| ProfileError::Io(format!("{}: {e}", parent.display())))?;
        }
    }
    let json = serde_json::to_string_pretty(cfg).map_err(|e| ProfileError::Json(e.to_string()))?;
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    {
        let mut f = File::create(&tmp).map_err(|e| ProfileError::Io(format!("{}: {e}", tmp.display())))?;
        f.write_all(json.as_bytes()).map_err(|e| ProfileError::Io(e.to_string()))?;
        f.write_all(b"\n").map_err(|e| ProfileError::Io(e.to_string()))?;
        f.sync_all().map_err(|e| ProfileError::Io(e.to_string()))?;
    }
    let src_w = wide(&tmp.to_string_lossy());
    let dst_w = wide(&path.to_string_lossy());
    let ok = unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) };
    if ok == 0 {
        let err = last_error();
        let _ = fs::remove_file(&tmp);
        return Err(ProfileError::Io(format!("MoveFileExW failed ({err})")));
    }
    Ok(())
}

/// Snapshot current live displays into a `Profile` (for `profile save <name>`).
pub fn capture_profile(description: String, displays: &[DisplayInfo]) -> Profile {
    let mut phys_specs = Vec::new();
    let mut virt_specs = Vec::new();

    for d in displays {
        let (nw, nh) = d.native_size();
        let hz = if d.refresh_hz >= 1.0 { Some(d.refresh_hz.round() as u32) } else { None };
        if d.is_parsec {
            if !d.active {
                continue;
            }
            virt_specs.push(VirtualDisplaySpec {
                width: nw,
                height: nh,
                refresh_hz: hz,
                rotation: d.rotation,
                dpi_scale: d.dpi_scale,
                primary: d.primary,
                placement: Placement::Absolute { x: d.x, y: d.y },
            });
        } else {
            phys_specs.push(PhysicalDisplaySpec {
                name: d.friendly_name.clone(),
                device_path: if d.device_path.is_empty() { None } else { Some(d.device_path.clone()) },
                enabled: d.active,
                width: if nw > 0 { Some(nw) } else { None },
                height: if nh > 0 { Some(nh) } else { None },
                refresh_hz: hz,
                rotation: d.rotation,
                dpi_scale: d.dpi_scale,
                primary: d.primary,
                x: if d.active { Some(d.x) } else { None },
                y: if d.active { Some(d.y) } else { None },
            });
        }
    }

    let mode = if phys_specs.is_empty() {
        PhysicalMode::Keep
    } else if phys_specs.iter().all(|p| !p.enabled) {
        PhysicalMode::DisableAll
    } else {
        PhysicalMode::Custom
    };

    let physical = match mode {
        PhysicalMode::DisableAll => PhysicalConfig { mode, displays: Vec::new() },
        _ => PhysicalConfig { mode, displays: phys_specs },
    };

    Profile { description, hotkey: None, physical, virtual_displays: virt_specs }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_presets_are_valid_and_roundtrip() {
        let cfg = ProfileConfig::default_presets();
        assert_eq!(cfg.profiles.len(), 4);
        for (name, p) in &cfg.profiles {
            p.validate().unwrap_or_else(|e| panic!("preset {name} invalid: {e}"));
        }
        let json = serde_json::to_string_pretty(&cfg).unwrap();
        let parsed: ProfileConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.profiles.len(), 4);
        assert_eq!(parsed.profiles["debug-dual"].virtual_displays.len(), 2);
        assert_eq!(parsed.profiles["debug-dual"].virtual_displays[0].rotation, 90);
        assert_eq!(parsed.profiles["stream-only"].physical.mode, PhysicalMode::DisableAll);
    }

    #[test]
    fn validate_blocks_blackout_profile() {
        let p = Profile {
            description: "bad".into(),
            hotkey: None,
            physical: PhysicalConfig { mode: PhysicalMode::DisableAll, displays: vec![] },
            virtual_displays: vec![],
        };
        assert!(p.validate().is_err());
    }

    #[test]
    fn atomic_save_and_reload() {
        let tmp = std::env::temp_dir().join(format!("vdl_test_{}.json", std::process::id()));
        let _ = fs::remove_file(&tmp);
        let cfg = load_or_init(&tmp).unwrap();
        assert!(tmp.exists());
        assert_eq!(cfg.profiles.len(), 4);
        save_atomic(&tmp, &cfg).unwrap();
        let _ = fs::remove_file(&tmp);
    }
}
