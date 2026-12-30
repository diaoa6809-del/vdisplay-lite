//! Lightweight leveled logger with stderr output + optional 1 MB rolling file sink.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use windows_sys::Win32::System::SystemInformation::GetLocalTime;

pub const DEFAULT_MAX_LOG_BYTES: u64 = 1024 * 1024; // 1 MB

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error = 0,
    Warn = 1,
    Info = 2,
    Debug = 3,
}

static LEVEL: AtomicU8 = AtomicU8::new(Level::Info as u8);
static FILE_SINK: Mutex<Option<RollingFile>> = Mutex::new(None);

struct RollingFile {
    path: PathBuf,
    backup_path: PathBuf,
    max_bytes: u64,
    file: File,
    written: u64,
}

impl RollingFile {
    fn open(path: &Path, max_bytes: u64) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        let backup_path = PathBuf::from(format!("{}.1", path.display()));
        Ok(Self { path: path.to_path_buf(), backup_path, max_bytes: max_bytes.max(1024), file, written })
    }

    fn write_line(&mut self, line: &str) {
        let bytes = line.as_bytes();
        if self.written + bytes.len() as u64 > self.max_bytes {
            let _ = self.rotate();
        }
        if self.file.write_all(bytes).is_ok() {
            self.written += bytes.len() as u64;
        }
    }

    fn rotate(&mut self) -> std::io::Result<()> {
        let _ = self.file.flush();
        // Open a temporary dummy handle only after renaming? On Windows, we must drop/replace the open file
        // before renaming it! Re-open via atomic swap by temporarily opening NUL? Even simpler: replace
        // via a fresh dummy open only if rename succeeds, using a `File` created in the same folder or
        // closing via Option. Since we have `&mut self`, let's just copy+truncate or move after closing!
        // Note: `RollingFile` can hold `Option<File>` or simply truncate after copying to `.1`!
        let _ = fs::copy(&self.path, &self.backup_path);
        // Truncate existing file in place (works cleanly even while other tools tail the log on Windows!).
        self.file = OpenOptions::new().create(true).write(true).truncate(true).open(&self.path)?;
        self.written = 0;
        Ok(())
    }
}

/// Default log file path:
/// * User / Tray: `%LOCALAPPDATA%\vdisplay-lite\vdisplay-lite.log`
/// * Windows Service (Session 0): `%ProgramData%\vdisplay-lite\vdisplay-lite.log`
pub fn default_log_path(is_service: bool) -> PathBuf {
    let base = if is_service {
        std::env::var("ProgramData").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| r"C:\ProgramData".into())
    } else {
        std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("APPDATA").ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| ".".into())
    };
    PathBuf::from(base).join("vdisplay-lite").join("vdisplay-lite.log")
}

/// Enable the rolling file sink (called by Tray and Service modes).
pub fn init_file_sink(path: &Path, max_bytes: u64) -> std::io::Result<()> {
    let rf = RollingFile::open(path, max_bytes)?;
    *FILE_SINK.lock().unwrap() = Some(rf);
    Ok(())
}

pub fn set_level(level: Level) {
    LEVEL.store(level as u8, Ordering::Relaxed);
}

pub fn enabled(level: Level) -> bool {
    level as u8 <= LEVEL.load(Ordering::Relaxed)
}

pub fn write(level: Level, args: fmt::Arguments) {
    if !enabled(level) {
        return;
    }
    let t = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    let tag = match level {
        Level::Error => "ERROR",
        Level::Warn => "WARN ",
        Level::Info => "INFO ",
        Level::Debug => "DEBUG",
    };
    let short_line = format!(
        "{:02}:{:02}:{:02}.{:03} {} {}\n",
        t.wHour, t.wMinute, t.wSecond, t.wMilliseconds, tag, args
    );
    {
        let mut err = std::io::stderr().lock();
        let _ = err.write_all(short_line.as_bytes());
    }
    if let Ok(mut guard) = FILE_SINK.lock() {
        if let Some(rf) = guard.as_mut() {
            let full_line = format!(
                "{:04}-{:02}-{:02} {}",
                t.wYear, t.wMonth, t.wDay, short_line
            );
            rf.write_line(&full_line);
        }
    }
}

#[macro_export]
macro_rules! log_error { ($($a:tt)*) => { $crate::log::write($crate::log::Level::Error, format_args!($($a)*)) } }
#[macro_export]
macro_rules! log_warn  { ($($a:tt)*) => { $crate::log::write($crate::log::Level::Warn,  format_args!($($a)*)) } }
#[macro_export]
macro_rules! log_info  { ($($a:tt)*) => { $crate::log::write($crate::log::Level::Info,  format_args!($($a)*)) } }
#[macro_export]
macro_rules! log_debug { ($($a:tt)*) => { $crate::log::write($crate::log::Level::Debug, format_args!($($a)*)) } }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_file_rotates_past_limit() {
        let p = std::env::temp_dir().join(format!("vdl_log_test_{}.log", std::process::id()));
        let b = PathBuf::from(format!("{}.1", p.display()));
        let _ = fs::remove_file(&p);
        let _ = fs::remove_file(&b);

        let mut rf = RollingFile::open(&p, 1024).unwrap();
        let line = "2026-12-30 18:00:00.000 INFO  test log payload padding 0123456789abcdef\n";
        for _ in 0..30 {
            rf.write_line(line);
        }
        drop(rf);

        assert!(b.exists(), "backup .1 file should be created on rotation");
        assert!(fs::metadata(&p).unwrap().len() <= 1024);
        let _ = fs::remove_file(&p);
        let _ = fs::remove_file(&b);
    }
}
