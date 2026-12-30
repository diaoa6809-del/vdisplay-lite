//! Resident daemon controller shared by Tray mode (M3) and Windows Service mode (M4).
//!
//! Coordinates the `Session` (driver + heartbeat), `ProfileConfig` (`profiles.json`),
//! `TopologySnapshot` (restore-to-physical safety net), and IPC commands.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::daemon::heartbeat::Heartbeat;
use crate::daemon::session::Session;
use crate::driver::parsec_vdd::{self, ParsecVdd};
use crate::driver::{DeviceStatus, DisplayDriver};
use crate::ipc::{DaemonStatus, IpcRequest, IpcResponse};
use crate::profile::{self, ProfileConfig};
use crate::topology::{self, TopologySnapshot};

const VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct Controller {
    mode_label: &'static str,
    /// True in Session 0 Windows Service mode (driver + heartbeat only; CCD topology runs in Session 1).
    session0_only: bool,
    config_path: PathBuf,
    config: ProfileConfig,
    session: Arc<Mutex<Session>>,
    heartbeat: Heartbeat,
    /// Set by heartbeat thread when a driver disconnect -> reconnect occurred so topology can reconcile.
    needs_reapply: Arc<AtomicBool>,
    driver_version: Option<String>,
    /// Captured right before transitioning from 0 -> N virtual displays so returning to
    /// `desktop` / shutting down restores the exact physical layout & DPI.
    pre_virtual_snapshot: Option<TopologySnapshot>,
    active_profile: Option<String>,
    stopped: bool,
}

impl Controller {
    pub fn new(mode_label: &'static str, config_path: PathBuf, ping_ms: u32) -> Result<Self, String> {
        let session0_only = mode_label == "service";
        let config = profile::load_or_init(&config_path).map_err(|e| e.to_string())?;

        // Probe driver version once without failing startup if driver is missing/disabled.
        let mut probe = ParsecVdd::new();
        let driver_version = probe.open().and_then(|_| probe.version()).ok();
        probe.close();
        match &driver_version {
            Some(v) => log_info!("Parsec VDD {v} detected"),
            None => log_warn!("Parsec VDD unavailable at startup ({})", parsec_vdd::query_adapter().status),
        }

        let session = Arc::new(Mutex::new(Session::new(Box::new(ParsecVdd::new()))));
        let needs_reapply = Arc::new(AtomicBool::new(false));
        let hb_session = session.clone();
        let hb_flag = needs_reapply.clone();
        let heartbeat = Heartbeat::spawn(ping_ms, move || {
            if hb_session.lock().unwrap().tick() {
                hb_flag.store(true, Ordering::Release);
            }
        })
        .map_err(|e| format!("failed to start heartbeat thread: {e}"))?;

        let active_profile = if config.profiles.contains_key("desktop") {
            Some("desktop".into())
        } else {
            config.active_profile.clone()
        };

        Ok(Self {
            mode_label,
            session0_only,
            config_path,
            config,
            session,
            heartbeat,
            needs_reapply,
            driver_version,
            pre_virtual_snapshot: None,
            active_profile,
            stopped: false,
        })
    }

    /// Take and clear the flag set when heartbeat self-healed a driver disconnect.
    pub fn take_needs_reapply(&self) -> bool {
        self.needs_reapply.swap(false, Ordering::AcqRel)
    }

    /// Set exact virtual display count directly (used by Session 0 Service & remote Tray/CLI).
    pub fn set_virtual_count(&mut self, count: usize) -> Result<String, String> {
        self.session.lock().unwrap().set_desired(count).map_err(|e| e.to_string())?;
        Ok(format!("当前虚拟显示器数量：{count}"))
    }

    /// Re-verify driver handle and restore displays/profile after sleep/hibernate resume.
    pub fn on_power_resume(&mut self) {
        log_info!("system resumed from sleep/hibernate; verifying virtual displays...");
        match self.session.lock().unwrap().recover_after_resume() {
            Ok(replugged) => {
                if replugged {
                    log_info!("virtual displays re-plugged after resume");
                }
            }
            Err(e) => log_warn!("post-resume driver recovery failed: {e} (heartbeat backoff will keep retrying)"),
        }
        if !self.session0_only {
            self.reconcile_active_profile("power resume");
        }
    }

    /// Check health after WM_DEVICECHANGE or heartbeat driver reconnection.
    pub fn reconcile_active_profile(&mut self, reason: &str) {
        if self.session0_only {
            return;
        }
        let Some(name) = self.active_profile.clone() else { return };
        let desired = self.session.lock().unwrap().desired();
        if desired == 0 {
            return;
        }
        let actual_v = topology::active_displays()
            .map(|list| list.iter().filter(|d| d.is_parsec).count())
            .unwrap_or(0);
        if actual_v == desired && !self.take_needs_reapply() {
            return;
        }
        log_info!("re-applying profile '{name}' ({reason}; active virtual={actual_v}, desired={desired})");
        if let Err(e) = self.apply_profile(&name) {
            log_warn!("re-apply profile '{name}' after {reason} failed: {e}");
        }
    }

    pub fn config(&self) -> &ProfileConfig {
        &self.config
    }

    pub fn config_path(&self) -> &PathBuf {
        &self.config_path
    }

    pub fn status(&mut self) -> DaemonStatus {
        let adapter = parsec_vdd::query_adapter();
        if self.driver_version.is_none() && adapter.status == DeviceStatus::Ok {
            let mut probe = ParsecVdd::new();
            self.driver_version = probe.open().and_then(|_| probe.version()).ok();
        }
        let s = self.session.lock().unwrap();
        let st = s.stats();
        DaemonStatus {
            version: VERSION.into(),
            mode: self.mode_label.into(),
            driver_status: adapter.status.to_string(),
            driver_version: self.driver_version.clone(),
            active_profile: self.active_profile.clone(),
            virtual_count: s.active().len(),
            max_displays: s.max_displays(),
            pings: st.pings,
            ping_failures: st.ping_failures,
            reconnects: st.reconnects,
            config_path: self.config_path.display().to_string(),
        }
    }

    pub fn reload_config(&mut self) -> Result<String, String> {
        let cfg = profile::load_or_init(&self.config_path).map_err(|e| e.to_string())?;
        let n = cfg.profiles.len();
        self.config = cfg;
        log_info!("reloaded {} profile(s) from {}", n, self.config_path.display());
        Ok(format!("已重载 {n} 个场景预设"))
    }

    /// Apply a named profile from `profiles.json`.
    pub fn apply_profile(&mut self, name: &str) -> Result<String, String> {
        // Reload config on apply so manual edits to profiles.json take effect immediately.
        if let Ok(fresh) = profile::load_or_init(&self.config_path) {
            self.config = fresh;
        }
        let prof = self
            .config
            .profiles
            .get(name)
            .cloned()
            .ok_or_else(|| format!("profile '{name}' not found"))?;
        prof.validate().map_err(|e| e.to_string())?;

        let prev_virt = self.session.lock().unwrap().desired();
        let need_virt = prof.virtual_displays.len();

        // Capture physical baseline before entering any virtual-display mode.
        if prev_virt == 0 && need_virt > 0 {
            self.pre_virtual_snapshot = TopologySnapshot::capture().ok();
            log_debug!("saved physical baseline snapshot before entering '{name}'");
        }

        if need_virt == 0 {
            // Transitioning to physical-only: restore physical displays *before* unplugging virtuals
            // so Windows never drops to 0 active displays.
            // If this is an unconstrained `enable_all` profile (like built-in `desktop`) and we have
            // a captured pre-virtual snapshot, restore that exact snapshot first so refresh rates
            // (e.g. 100Hz / 144Hz), coordinates, and DPI come back identically!
            let restored_exact = if prof.physical.mode == profile::PhysicalMode::EnableAll
                && prof.physical.displays.is_empty()
            {
                if let Some(snap) = &self.pre_virtual_snapshot {
                    match snap.restore() {
                        Ok(()) => {
                            log_info!("restored exact physical baseline snapshot for '{name}'");
                            true
                        }
                        Err(e) => {
                            log_warn!("snapshot restore failed ({e}); falling back to profile planner");
                            false
                        }
                    }
                } else {
                    false
                }
            } else {
                false
            };

            if !restored_exact {
                let avail = topology::all_available_displays()
                    .map_err(|e| format!("QueryDisplayConfig failed ({e})"))?;
                match profile::engine::plan_layout(&prof, &avail).and_then(|plan| {
                    topology::apply_layout(&plan)?;
                    Ok(plan.len())
                }) {
                    Ok(n) => log_info!("switched to physical profile '{name}' ({n} active)"),
                    Err(e) => {
                        log_warn!("applying '{name}' failed ({e}); falling back to saved physical snapshot");
                        if let Some(snap) = &self.pre_virtual_snapshot {
                            let _ = snap.restore();
                        } else {
                            return Err(e.to_string());
                        }
                    }
                }
            }
            if prev_virt > 0 {
                let _ = self.session.lock().unwrap().set_desired(0);
            }
            self.pre_virtual_snapshot = None;
        } else {
            // Plug/unplug virtual displays to match `need_virt`.
            let set_res = self.session.lock().unwrap().set_desired(need_virt);
            if let Err(e) = set_res {
                return Err(format!("driver error: {e}"));
            }
            let avail = profile::engine::wait_for_virtual_displays(need_virt, Duration::from_secs(10))
                .map_err(|e| e.to_string())?;
            let plan = profile::engine::plan_layout(&prof, &avail).map_err(|e| e.to_string())?;
            if let Err(e) = topology::apply_layout(&plan) {
                if prev_virt == 0 {
                    if let Some(snap) = self.pre_virtual_snapshot.take() {
                        let _ = snap.restore();
                    }
                    let _ = self.session.lock().unwrap().set_desired(0);
                }
                return Err(e.to_string());
            }
            log_info!("applied profile '{name}' ({} active, {need_virt} virtual)", plan.len());
        }

        self.active_profile = Some(name.to_string());
        self.config.active_profile = Some(name.to_string());
        let _ = profile::save_atomic(&self.config_path, &self.config);
        Ok(format!("已切换到场景「{name}」（{need_virt} 块虚拟屏）"))
    }

    pub fn add_virtual(&mut self) -> Result<String, String> {
        let cur = self.session.lock().unwrap().desired();
        if cur == 0 && !self.session0_only {
            self.pre_virtual_snapshot = TopologySnapshot::capture().ok();
        }
        let target = cur + 1;
        self.session.lock().unwrap().set_desired(target).map_err(|e| e.to_string())?;
        self.active_profile = None;
        if !self.session0_only {
            if let Err(e) = profile::engine::activate_virtual_displays(target, Duration::from_secs(8)) {
                log_warn!("virtual display plugged but auto-activation failed: {e}");
                return Err(e);
            }
        }
        Ok(format!("已添加并启用虚拟屏（当前 {target} 块）· 点击上方拓扑图中的虚拟屏可调参数"))
    }

    pub fn remove_virtual(&mut self) -> Result<String, String> {
        let cur = self.session.lock().unwrap().desired();
        if cur == 0 {
            return Ok("当前没有活动的虚拟显示器".into());
        }
        if cur == 1 && !self.session0_only {
            // Ensure at least one physical display is active before unplugging the last virtual display!
            self.ensure_physical_active();
        }
        let target = cur - 1;
        self.session.lock().unwrap().set_desired(target).map_err(|e| e.to_string())?;
        if !self.session0_only {
            profile::engine::wait_for_virtual_unplug(target, Duration::from_secs(3));
        }
        if target == 0 {
            self.pre_virtual_snapshot = None;
            if self.config.profiles.contains_key("desktop") {
                self.active_profile = Some("desktop".into());
            }
        } else {
            self.active_profile = None;
        }
        Ok(format!("已移除虚拟屏（剩余 {target} 块）"))
    }

    pub fn restore_desktop(&mut self) -> Result<String, String> {
        if self.config.profiles.contains_key("desktop") {
            self.apply_profile("desktop")
        } else {
            self.ensure_physical_active();
            let _ = self.session.lock().unwrap().set_desired(0);
            self.pre_virtual_snapshot = None;
            self.active_profile = None;
            Ok("已恢复纯物理桌面".into())
        }
    }

    pub fn save_current_profile(&mut self, name: &str, description: Option<String>) -> Result<String, String> {
        let displays = topology::all_available_displays().map_err(|e| format!("QueryDisplayConfig failed ({e})"))?;
        let desc = description.unwrap_or_else(|| {
            let act = displays.iter().filter(|d| d.active).count();
            let virt = displays.iter().filter(|d| d.active && d.is_parsec).count();
            format!("已保存布局（{act} 块活动屏，其中 {virt} 块虚拟屏）")
        });
        let captured = profile::capture_profile(desc, &displays);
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

    /// Ensure at least one physical monitor is active (anti-blackout safety before unplugging all virtuals).
    fn ensure_physical_active(&self) {
        let has_active_phys = topology::active_displays()
            .map(|list| list.iter().any(|d| !d.is_parsec))
            .unwrap_or(false);
        if has_active_phys {
            return;
        }
        if let Some(snap) = &self.pre_virtual_snapshot {
            log_info!("restoring physical display snapshot before removing virtual displays");
            let _ = snap.restore();
        } else if let Ok(avail) = topology::all_available_displays() {
            let desk = profile::ProfileConfig::default_presets().profiles.remove("desktop").unwrap();
            if let Ok(plan) = profile::engine::plan_layout(&desk, &avail) {
                let _ = topology::apply_layout(&plan);
            }
        }
    }

    pub fn handle_request(&mut self, req: IpcRequest) -> IpcResponse {
        match req {
            IpcRequest::Ping => IpcResponse::ok("pong"),
            IpcRequest::ShowWindow => IpcResponse::ok("showing main window"),
            IpcRequest::Status => {
                let st = self.status();
                IpcResponse::with_status("ok", st)
            }
            IpcRequest::SetVirtualCount { count } => match self.set_virtual_count(count) {
                Ok(m) => IpcResponse::ok(m),
                Err(e) => IpcResponse::err(e),
            },
            IpcRequest::SetActiveProfile { name } => {
                self.active_profile = name;
                IpcResponse::ok("updated active profile")
            }
            IpcRequest::ApplyProfile { name } => {
                if self.session0_only {
                    // Session 0 cannot call CCD SetDisplayConfig; plug/unplug the right count and
                    // let the Session 1 caller apply topology.
                    if let Ok(fresh) = profile::load_or_init(&self.config_path) {
                        self.config = fresh;
                    }
                    let Some(prof) = self.config.profiles.get(&name).cloned() else {
                        return IpcResponse::err(format!("profile '{name}' not found"));
                    };
                    match self.set_virtual_count(prof.virtual_displays.len()) {
                        Ok(m) => {
                            self.active_profile = Some(name);
                            IpcResponse::ok(m)
                        }
                        Err(e) => IpcResponse::err(e),
                    }
                } else {
                    match self.apply_profile(&name) {
                        Ok(m) => IpcResponse::ok(m),
                        Err(e) => IpcResponse::err(e),
                    }
                }
            }
            IpcRequest::SaveProfile { name, description } => {
                if self.session0_only {
                    IpcResponse::err("保存布局需在交互式桌面会话中执行")
                } else {
                    match self.save_current_profile(&name, description) {
                        Ok(m) => IpcResponse::ok(m),
                        Err(e) => IpcResponse::err(e),
                    }
                }
            }
            IpcRequest::DeleteProfile { name } => match self.delete_profile(&name) {
                Ok(m) => IpcResponse::ok(m),
                Err(e) => IpcResponse::err(e),
            },
            IpcRequest::AddVirtual => match self.add_virtual() {
                Ok(m) => IpcResponse::ok(m),
                Err(e) => IpcResponse::err(e),
            },
            IpcRequest::RemoveVirtual => {
                if self.session0_only {
                    let cur = self.session.lock().unwrap().desired();
                    match self.set_virtual_count(cur.saturating_sub(1)) {
                        Ok(m) => IpcResponse::ok(m),
                        Err(e) => IpcResponse::err(e),
                    }
                } else {
                    match self.remove_virtual() {
                        Ok(m) => IpcResponse::ok(m),
                        Err(e) => IpcResponse::err(e),
                    }
                }
            }
            IpcRequest::RestoreDesktop => {
                if self.session0_only {
                    match self.set_virtual_count(0) {
                        Ok(m) => {
                            self.active_profile = Some("desktop".into());
                            IpcResponse::ok(m)
                        }
                        Err(e) => IpcResponse::err(e),
                    }
                } else {
                    match self.restore_desktop() {
                        Ok(m) => IpcResponse::ok(m),
                        Err(e) => IpcResponse::err(e),
                    }
                }
            }
            IpcRequest::ReloadConfig => match self.reload_config() {
                Ok(m) => IpcResponse::ok(m),
                Err(e) => IpcResponse::err(e),
            },
            IpcRequest::Shutdown => IpcResponse::ok("shutting down"),
        }
    }

    pub fn shutdown(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        if !self.session0_only && self.session.lock().unwrap().desired() > 0 {
            self.ensure_physical_active();
        }
        self.heartbeat.stop();
        let mut s = self.session.lock().unwrap();
        let st = s.stats();
        s.shutdown();
        log_info!(
            "controller stopped (pings {}, failures {}, reconnects {})",
            st.pings,
            st.ping_failures,
            st.reconnects
        );
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.shutdown();
    }
}
