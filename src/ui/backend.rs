//! Shared backend abstraction used by both the system tray and the native GUI window.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::daemon::controller::Controller;
use crate::ipc::{self, DaemonStatus, IpcRequest};
use crate::profile::{self, ProfileConfig};
use crate::topology::{self, TopologySnapshot};

/// Unified handle over either an in-process `Controller` (Embedded mode) or the
/// Session 0 Windows Service over Named Pipe IPC (ServiceClient mode).
#[derive(Clone)]
pub enum Backend {
    Embedded(Arc<Mutex<Controller>>),
    ServiceClient(Arc<Mutex<ServiceClientState>>),
}

pub struct ServiceClientState {
    pub config_path: PathBuf,
    pub config: ProfileConfig,
    pub pre_virtual_snapshot: Option<TopologySnapshot>,
    pub active_profile: Option<String>,
}

impl ServiceClientState {
    pub fn new(config_path: PathBuf) -> Result<Self, String> {
        let config = profile::load_or_init(&config_path).map_err(|e| e.to_string())?;
        let active_profile = ipc::send(&IpcRequest::Status, 500)
            .ok()
            .and_then(|r| r.status)
            .and_then(|s| s.active_profile)
            .or_else(|| config.active_profile.clone());
        Ok(Self { config_path, config, pre_virtual_snapshot: None, active_profile })
    }

    pub fn status(&self) -> DaemonStatus {
        match ipc::send(&IpcRequest::Status, 1000) {
            Ok(r) if r.ok => {
                if let Some(mut st) = r.status {
                    st.config_path = self.config_path.display().to_string();
                    return st;
                }
            }
            _ => {}
        }
        DaemonStatus {
            version: env!("CARGO_PKG_VERSION").into(),
            mode: "service (未连接)".into(),
            driver_status: "无法连接后台服务".into(),
            driver_version: None,
            active_profile: self.active_profile.clone(),
            virtual_count: 0,
            max_displays: 8,
            pings: 0,
            ping_failures: 0,
            reconnects: 0,
            config_path: self.config_path.display().to_string(),
        }
    }

    pub fn apply_profile(&mut self, name: &str) -> Result<String, String> {
        let msg = profile::engine::apply_via_service(&self.config_path, name, Some(&mut self.pre_virtual_snapshot))?;
        self.active_profile = Some(name.to_string());
        if let Ok(c) = profile::load_or_init(&self.config_path) {
            self.config = c;
        }
        Ok(msg)
    }

    pub fn add_virtual(&mut self) -> Result<String, String> {
        let cur = self.status().virtual_count;
        if cur == 0 {
            self.pre_virtual_snapshot = TopologySnapshot::capture().ok();
        }
        let r = ipc::send(&IpcRequest::AddVirtual, 10_000).map_err(|e| e.to_string())?;
        if r.ok {
            self.active_profile = None;
            let target = cur + 1;
            profile::engine::activate_virtual_displays(target, std::time::Duration::from_secs(8))?;
            Ok(format!("已添加并启用虚拟屏（当前 {target} 块）· 点击上方拓扑图中的虚拟屏可调参数"))
        } else {
            Err(r.message)
        }
    }

    pub fn remove_virtual(&mut self) -> Result<String, String> {
        let cur = self.status().virtual_count;
        if cur <= 1 {
            if let Some(snap) = &self.pre_virtual_snapshot {
                let _ = snap.restore();
            }
        }
        let r = ipc::send(&IpcRequest::RemoveVirtual, 10_000).map_err(|e| e.to_string())?;
        if r.ok {
            let target = cur.saturating_sub(1);
            profile::engine::wait_for_virtual_unplug(target, std::time::Duration::from_secs(3));
            if cur <= 1 {
                self.pre_virtual_snapshot = None;
            }
            Ok(r.message)
        } else {
            Err(r.message)
        }
    }

    pub fn restore_desktop(&mut self) -> Result<String, String> {
        self.apply_profile("desktop")
    }

    pub fn save_current_profile(&mut self, name: &str) -> Result<String, String> {
        let displays = topology::all_available_displays().map_err(|e| format!("QueryDisplayConfig 失败 ({e})"))?;
        let act = displays.iter().filter(|d| d.active).count();
        let virt = displays.iter().filter(|d| d.active && d.is_parsec).count();
        let captured = profile::capture_profile(format!("已保存布局（{act} 块活动屏，其中 {virt} 块虚拟屏）"), &displays);
        captured.validate().map_err(|e| e.to_string())?;
        self.config.profiles.insert(name.to_string(), captured);
        self.config.active_profile = Some(name.to_string());
        self.active_profile = Some(name.to_string());
        profile::save_atomic(&self.config_path, &self.config).map_err(|e| e.to_string())?;
        Ok(format!("已保存场景预设「{name}」"))
    }

    pub fn delete_profile(&mut self, name: &str) -> Result<String, String> {
        if self.config.profiles.remove(name).is_none() {
            return Err(format!("未找到场景预设「{name}」"));
        }
        if self.active_profile.as_deref() == Some(name) {
            self.active_profile = None;
        }
        if self.config.active_profile.as_deref() == Some(name) {
            self.config.active_profile = None;
        }
        profile::save_atomic(&self.config_path, &self.config).map_err(|e| e.to_string())?;
        Ok(format!("已删除场景预设「{name}」"))
    }

    pub fn upsert_profile(&mut self, name: &str, prof: profile::Profile) -> Result<String, String> {
        prof.validate().map_err(|e| e.to_string())?;
        self.config.profiles.insert(name.to_string(), prof);
        profile::save_atomic(&self.config_path, &self.config).map_err(|e| e.to_string())?;
        Ok(format!("已保存预设「{name}」"))
    }

    pub fn reload_config(&mut self) -> Result<String, String> {
        self.config = profile::load_or_init(&self.config_path).map_err(|e| e.to_string())?;
        Ok(format!("已重载 {} 个场景预设", self.config.profiles.len()))
    }
}

impl Backend {
    pub fn status(&self) -> DaemonStatus {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().status(),
            Backend::ServiceClient(s) => s.lock().unwrap().status(),
        }
    }

    pub fn config_snapshot(&self) -> (ProfileConfig, PathBuf) {
        match self {
            Backend::Embedded(c) => {
                let g = c.lock().unwrap();
                (g.config().clone(), g.config_path().clone())
            }
            Backend::ServiceClient(s) => {
                let g = s.lock().unwrap();
                (g.config.clone(), g.config_path.clone())
            }
        }
    }

    pub fn apply_profile(&self, name: &str) -> Result<String, String> {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().apply_profile(name),
            Backend::ServiceClient(s) => s.lock().unwrap().apply_profile(name),
        }
    }

    pub fn add_virtual(&self) -> Result<String, String> {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().add_virtual(),
            Backend::ServiceClient(s) => s.lock().unwrap().add_virtual(),
        }
    }

    pub fn remove_virtual(&self) -> Result<String, String> {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().remove_virtual(),
            Backend::ServiceClient(s) => s.lock().unwrap().remove_virtual(),
        }
    }

    pub fn restore_desktop(&self) -> Result<String, String> {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().restore_desktop(),
            Backend::ServiceClient(s) => s.lock().unwrap().restore_desktop(),
        }
    }

    pub fn save_current_profile(&self, name: &str) -> Result<String, String> {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().save_current_profile(name, None),
            Backend::ServiceClient(s) => s.lock().unwrap().save_current_profile(name),
        }
    }

    pub fn delete_profile(&self, name: &str) -> Result<String, String> {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().delete_profile(name),
            Backend::ServiceClient(s) => s.lock().unwrap().delete_profile(name),
        }
    }

    pub fn upsert_profile(&self, name: &str, prof: profile::Profile) -> Result<String, String> {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().upsert_profile(name, prof),
            Backend::ServiceClient(s) => s.lock().unwrap().upsert_profile(name, prof),
        }
    }

    pub fn reload_config(&self) -> Result<String, String> {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().reload_config(),
            Backend::ServiceClient(s) => s.lock().unwrap().reload_config(),
        }
    }

    pub fn update_live_virtual(&self, key: topology::TargetKey, spec: profile::VirtualDisplaySpec) -> Result<String, String> {
        profile::engine::update_live_display(key, &spec)
    }

    pub fn on_power_resume(&self) {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().on_power_resume(),
            Backend::ServiceClient(s) => {
                let active = s.lock().unwrap().active_profile.clone();
                if let Some(name) = active {
                    if name != "desktop" {
                        let _ = s.lock().unwrap().apply_profile(&name);
                    }
                }
            }
        }
    }

    pub fn reconcile_if_needed(&self, reason: &str) {
        if let Backend::Embedded(c) = self {
            c.lock().unwrap().reconcile_active_profile(reason);
        }
    }

    pub fn poll_heartbeat_reconnected(&self) -> bool {
        match self {
            Backend::Embedded(c) => c.lock().unwrap().take_needs_reapply(),
            Backend::ServiceClient(_) => false,
        }
    }

    pub fn shutdown(&self) {
        if let Backend::Embedded(c) = self {
            c.lock().unwrap().shutdown();
        }
    }
}
