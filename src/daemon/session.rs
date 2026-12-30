//! A virtual display session: owns the driver, tracks the desired number of displays and
//! heals itself (reconnect with exponential backoff + re-plug) when the driver drops out.

use std::time::{Duration, Instant};

use crate::driver::{DisplayDriver, DriverError};

const BACKOFF_MIN: Duration = Duration::from_millis(250);
const BACKOFF_MAX: Duration = Duration::from_secs(8);

struct Backoff {
    delay: Duration,
    next: Option<Instant>,
}

impl Backoff {
    fn new() -> Self {
        Self { delay: BACKOFF_MIN, next: None }
    }
    fn ready(&self, now: Instant) -> bool {
        self.next.is_none_or(|t| now >= t)
    }
    fn fail(&mut self, now: Instant) -> Duration {
        let d = self.delay;
        self.next = Some(now + d);
        self.delay = (self.delay * 2).min(BACKOFF_MAX);
        d
    }
    fn reset(&mut self) {
        *self = Self::new();
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SessionStats {
    pub pings: u64,
    pub ping_failures: u64,
    pub reconnects: u64,
}

pub struct Session {
    driver: Box<dyn DisplayDriver>,
    desired: usize,
    active: Vec<i32>,
    backoff: Backoff,
    stats: SessionStats,
}

impl Session {
    pub fn new(driver: Box<dyn DisplayDriver>) -> Self {
        Self { driver, desired: 0, active: Vec::new(), backoff: Backoff::new(), stats: SessionStats::default() }
    }

    /// Open the driver and return its version string.
    pub fn start(&mut self) -> Result<String, DriverError> {
        log_debug!("opening backend '{}'", self.driver.name());
        self.driver.open()?;
        self.driver.version()
    }

    pub fn active(&self) -> &[i32] {
        &self.active
    }

    pub fn desired(&self) -> usize {
        self.desired
    }

    pub fn max_displays(&self) -> usize {
        self.driver.max_displays()
    }

    pub fn stats(&self) -> SessionStats {
        self.stats
    }

    pub fn set_desired(&mut self, count: usize) -> Result<(), DriverError> {
        let max = self.driver.max_displays();
        if count > max {
            return Err(DriverError::LimitReached(max));
        }
        if count > 0 && !self.driver.is_open() {
            self.driver.open()?;
            self.backoff.reset();
        }
        self.desired = count;
        self.reconcile()?;
        if self.desired == 0 && self.active.is_empty() {
            // Release driver handle while idle so background heartbeat does zero work.
            self.driver.close();
        }
        Ok(())
    }

    fn reconcile(&mut self) -> Result<(), DriverError> {
        while self.active.len() < self.desired {
            let idx = self.driver.add_display()?;
            log_info!("virtual display plugged (index {idx})");
            self.active.push(idx);
        }
        while self.active.len() > self.desired {
            let idx = *self.active.last().unwrap();
            self.driver.remove_display(idx)?;
            self.active.pop();
            log_info!("virtual display unplugged (index {idx})");
        }
        Ok(())
    }

    /// One heartbeat step: ping, or attempt recovery when disconnected.
    /// Does zero work when no virtual displays are desired or active.
    /// Returns `true` if a disconnect -> reconnect recovery just finished restoring displays.
    pub fn tick(&mut self) -> bool {
        if self.desired == 0 && self.active.is_empty() {
            return false;
        }
        let now = Instant::now();
        if !self.driver.is_open() {
            if !self.backoff.ready(now) {
                return false;
            }
            match self.driver.open() {
                Ok(()) => {
                    self.stats.reconnects += 1;
                    self.active.clear(); // watchdog already removed the old displays
                    match self.reconcile() {
                        Ok(()) => {
                            log_info!("driver reconnected, {} display(s) restored", self.active.len());
                            self.backoff.reset();
                            return true;
                        }
                        Err(e) => self.on_failure(now, e),
                    }
                }
                Err(e) => {
                    let d = self.backoff.fail(now);
                    log_warn!(
                        "reconnect failed: {e} (device: {}); next attempt in {} ms",
                        self.driver.check_health(),
                        d.as_millis()
                    );
                }
            }
            return false;
        }
        self.stats.pings += 1;
        if let Err(e) = self.driver.ping() {
            self.on_failure(now, e);
        }
        false
    }

    /// Force-verify / re-open the driver handle after system sleep/resume or device reset.
    /// Returns `true` if displays had to be re-plugged.
    pub fn recover_after_resume(&mut self) -> Result<bool, DriverError> {
        if self.desired == 0 {
            return Ok(false);
        }
        if self.driver.is_open() && self.driver.ping().is_ok() && self.active.len() == self.desired {
            return Ok(false);
        }
        self.driver.close();
        self.active.clear();
        self.backoff.reset();
        self.driver.open()?;
        self.stats.reconnects += 1;
        self.reconcile()?;
        log_info!("post-resume recovery restored {} virtual display(s)", self.active.len());
        Ok(true)
    }

    fn on_failure(&mut self, now: Instant, e: DriverError) {
        self.stats.ping_failures += 1;
        self.driver.close();
        self.active.clear();
        let d = self.backoff.fail(now);
        if e.is_recoverable() {
            log_warn!("heartbeat failed: {e}; reconnecting in {} ms", d.as_millis());
        } else {
            log_error!("heartbeat failed (non-transient): {e}; retrying in {} ms", d.as_millis());
        }
    }

    /// Unplug everything we own (best effort).
    pub fn shutdown(&mut self) {
        self.desired = 0;
        if !self.driver.is_open() {
            self.active.clear();
            return;
        }
        while let Some(idx) = self.active.pop() {
            match self.driver.remove_display(idx) {
                Ok(()) => log_info!("virtual display unplugged (index {idx})"),
                Err(e) => log_warn!("failed to unplug index {idx}: {e} (watchdog will clean up)"),
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown();
        self.driver.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::DeviceStatus;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct MockState {
        open: bool,
        fail_open: u32,
        fail_ping: bool,
        next_index: i32,
        plugged: Vec<i32>,
    }

    struct Mock(Arc<Mutex<MockState>>);

    impl DisplayDriver for Mock {
        fn name(&self) -> &'static str { "mock" }
        fn open(&mut self) -> Result<(), DriverError> {
            let mut s = self.0.lock().unwrap();
            if s.fail_open > 0 { s.fail_open -= 1; return Err(DriverError::NotInstalled); }
            s.open = true;
            Ok(())
        }
        fn close(&mut self) { let mut s = self.0.lock().unwrap(); s.open = false; s.plugged.clear(); }
        fn is_open(&self) -> bool { self.0.lock().unwrap().open }
        fn check_health(&self) -> DeviceStatus { DeviceStatus::Ok }
        fn version(&mut self) -> Result<String, DriverError> { Ok("0.45".into()) }
        fn add_display(&mut self) -> Result<i32, DriverError> {
            let mut s = self.0.lock().unwrap();
            let i = s.next_index; s.next_index += 1; s.plugged.push(i); Ok(i)
        }
        fn remove_display(&mut self, index: i32) -> Result<(), DriverError> {
            self.0.lock().unwrap().plugged.retain(|&i| i != index); Ok(())
        }
        fn ping(&mut self) -> Result<(), DriverError> {
            if self.0.lock().unwrap().fail_ping { Err(DriverError::Disconnected(31)) } else { Ok(()) }
        }
        fn max_displays(&self) -> usize { 8 }
    }

    fn session() -> (Session, Arc<Mutex<MockState>>) {
        let st = Arc::new(Mutex::new(MockState::default()));
        (Session::new(Box::new(Mock(st.clone()))), st)
    }

    #[test]
    fn add_remove_and_limit() {
        let (mut s, st) = session();
        s.start().unwrap();
        s.set_desired(3).unwrap();
        assert_eq!(st.lock().unwrap().plugged.len(), 3);
        s.set_desired(1).unwrap();
        assert_eq!(st.lock().unwrap().plugged, vec![0]);
        assert_eq!(s.set_desired(9), Err(DriverError::LimitReached(8)));
        s.shutdown();
        assert!(st.lock().unwrap().plugged.is_empty());
    }

    #[test]
    fn self_heals_after_disconnect() {
        let (mut s, st) = session();
        s.start().unwrap();
        s.set_desired(2).unwrap();
        {
            let mut m = st.lock().unwrap();
            m.fail_ping = true;
            m.fail_open = 1;
        }
        s.tick(); // ping fails -> closed
        assert!(!st.lock().unwrap().open);
        st.lock().unwrap().fail_ping = false;
        std::thread::sleep(BACKOFF_MIN + Duration::from_millis(20));
        s.tick(); // first reopen fails (fail_open)
        assert!(!st.lock().unwrap().open);
        std::thread::sleep(BACKOFF_MIN * 2 + Duration::from_millis(20));
        s.tick(); // reopen ok -> displays restored
        assert_eq!(st.lock().unwrap().plugged.len(), 2);
        assert_eq!(s.active().len(), 2);
        assert_eq!(s.stats().reconnects, 1);
    }

    #[test]
    fn backoff_caps() {
        let mut b = Backoff::new();
        let now = Instant::now();
        let mut last = Duration::ZERO;
        for _ in 0..10 { last = b.fail(now); }
        assert_eq!(last, BACKOFF_MAX);
    }

    #[test]
    fn recover_after_resume_replugs_when_handle_stale() {
        let (mut s, st) = session();
        s.start().unwrap();
        s.set_desired(2).unwrap();
        // Simulate sleep invalidating the kernel handle
        st.lock().unwrap().fail_ping = true;
        assert!(s.recover_after_resume().unwrap());
        assert_eq!(st.lock().unwrap().plugged.len(), 2);
        assert_eq!(s.stats().reconnects, 1);

        // When handle is healthy, resume check is a no-op
        st.lock().unwrap().fail_ping = false;
        assert!(!s.recover_after_resume().unwrap());
        assert_eq!(s.stats().reconnects, 1);
    }
}
