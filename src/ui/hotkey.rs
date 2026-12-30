//! Global hotkey parser and `RegisterHotKey` / `UnregisterHotKey` manager.

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
};

use crate::profile::ProfileConfig;
use crate::win::last_error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeySpec {
    pub modifiers: u32,
    pub vk: u32,
}

/// Parse strings like `"Ctrl+Alt+1"`, `"Ctrl+Shift+F5"`, `"Win+Alt+D"`.
pub fn parse_hotkey(s: &str) -> Result<HotkeySpec, String> {
    let mut mods = 0u32;
    let mut vk: Option<u32> = None;

    for raw in s.split('+') {
        let tok = raw.trim();
        if tok.is_empty() {
            continue;
        }
        match tok.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "super" | "meta" => mods |= MOD_WIN,
            key => {
                if vk.is_some() {
                    return Err(format!("multiple non-modifier keys in hotkey '{s}'"));
                }
                vk = Some(parse_vk(key).ok_or_else(|| format!("unsupported key '{tok}' in hotkey '{s}'"))?);
            }
        }
    }

    let Some(vk) = vk else {
        return Err(format!("hotkey '{s}' is missing a main key"));
    };
    if mods == 0 {
        return Err(format!("hotkey '{s}' must include at least one modifier (Ctrl/Alt/Shift/Win)"));
    }
    Ok(HotkeySpec { modifiers: mods | MOD_NOREPEAT, vk })
}

fn parse_vk(key: &str) -> Option<u32> {
    let b = key.as_bytes();
    if b.len() == 1 {
        let c = b[0].to_ascii_uppercase();
        if c.is_ascii_digit() || c.is_ascii_uppercase() {
            return Some(c as u32);
        }
    }
    if let Some(rest) = key.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=12).contains(&n) {
                return Some(0x70 + (n - 1)); // VK_F1 = 0x70
            }
        }
    }
    None
}

pub struct HotkeyManager {
    hwnd: HWND,
    registered: Vec<(i32, String)>,
}

impl HotkeyManager {
    pub fn new(hwnd: HWND) -> Self {
        Self { hwnd, registered: Vec::new() }
    }

    pub fn unregister_all(&mut self) {
        for (id, _) in self.registered.drain(..) {
            unsafe { UnregisterHotKey(self.hwnd, id) };
        }
    }

    pub fn sync(&mut self, cfg: &ProfileConfig) {
        self.unregister_all();
        let mut next_id = 1i32;
        for (name, prof) in &cfg.profiles {
            let Some(hk_str) = prof.hotkey.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            match parse_hotkey(hk_str) {
                Ok(spec) => {
                    let ok = unsafe { RegisterHotKey(self.hwnd, next_id, spec.modifiers, spec.vk) };
                    if ok != 0 {
                        log_info!("registered hotkey '{hk_str}' -> profile '{name}'");
                        self.registered.push((next_id, name.clone()));
                        next_id += 1;
                    } else {
                        log_warn!("failed to register hotkey '{hk_str}' for '{name}' (win32 {})", last_error());
                    }
                }
                Err(e) => log_warn!("invalid hotkey for profile '{name}': {e}"),
            }
        }
    }

    pub fn profile_for_id(&self, id: i32) -> Option<&str> {
        self.registered.iter().find(|(i, _)| *i == id).map(|(_, n)| n.as_str())
    }
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        self.unregister_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_hotkeys() {
        let h = parse_hotkey("Ctrl+Alt+1").unwrap();
        assert_eq!(h.modifiers, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT);
        assert_eq!(h.vk, b'1' as u32);

        let h2 = parse_hotkey("win + shift + f12").unwrap();
        assert_eq!(h2.modifiers, MOD_WIN | MOD_SHIFT | MOD_NOREPEAT);
        assert_eq!(h2.vk, 0x7B);

        assert!(parse_hotkey("A").is_err());
        assert!(parse_hotkey("Ctrl+Alt").is_err());
        assert!(parse_hotkey("Ctrl+Alt+1+2").is_err());
    }
}
