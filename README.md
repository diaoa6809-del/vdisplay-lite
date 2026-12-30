# vdisplay-lite

Lightweight, single-binary native Windows virtual display & multi-monitor profile manager for the official signed **Parsec Virtual Display Driver (VDD)**.

- **Single EXE (~575 KB)**, zero `.NET` / WebView2 / external DLL dependencies.
- **Idle CPU 0%, Private memory ~1.8 MB** (driver handle & heartbeat pause automatically when 0 virtual displays are active).
- **4 target workflows**: multi-screen dev/debug, tablet/secondary display extension, Sunshine/Moonlight CLI hooks, and headless remote desktop via optional Session 0 Windows Service.

## Quick Start

```powershell
# Start native system tray (default when double-clicked or run with no arguments)
vdisplay-lite

# Inspect driver status, displays, Windows Service, and custom modes
vdisplay-lite status
vdisplay-lite list -a

# Switch profiles (delegates instantly over \\.\pipe\vdisplay-lite when tray/service is running)
vdisplay-lite profile tablet-ext
vdisplay-lite profile debug-dual
vdisplay-lite profile stream-only
vdisplay-lite profile desktop

# Save your current physical + virtual monitor layout
vdisplay-lite profile save work-setup --desc "Main + vertical tablet"

# Safe switch with 10-second confirmation auto-rollback (standalone mode)
vdisplay-lite profile apply debug-dual --confirm 10
```

## Sunshine / Moonlight Hook Example

With `vdisplay-lite` running in the tray (or as a Windows Service):

- **Do Command** (before stream starts):
  ```text
  vdisplay-lite.exe profile stream-only
  ```
- **Undo Command** (when stream ends):
  ```text
  vdisplay-lite.exe profile desktop
  ```

## Global Hotkeys (`%APPDATA%\vdisplay-lite\profiles.json`)

Add an optional `"hotkey"` field to any profile (e.g. `"Ctrl+Alt+1"`, `"Ctrl+Shift+F5"`), then click **Reload Config & Hotkeys** in the tray menu or run `vdisplay-lite daemon reload`.

## Optional Session 0 Windows Service (Headless / Lock-Screen Keep-Alive)

```powershell
# Install and start background service (triggers UAC prompt with --elevate)
vdisplay-lite service install --virtual 1 --start --elevate

# Check or uninstall service
vdisplay-lite service status
vdisplay-lite service uninstall --elevate
```

When the Windows Service is running, launching `vdisplay-lite` (tray) automatically attaches in **service-client mode** so closing or restarting the tray never disconnects virtual displays.

## Custom Resolutions (`HKLM\SOFTWARE\Parsec\vdd`)

```powershell
vdisplay-lite custom-mode list
vdisplay-lite custom-mode set 0 2560 1600 120 --elevate
vdisplay-lite custom-mode remove 0 --elevate
```

## Building from Source

```powershell
./build.ps1                # Release build (target\release\vdisplay-lite.exe)
./build.ps1 -Cargo test    # Run unit tests
./build.ps1 -CleanDebug    # Remove target\debug cache
```
