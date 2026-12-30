//! vdisplay-lite — lightweight Windows virtual display & multi-monitor profile manager.

#![cfg_attr(not(test), windows_subsystem = "windows")]

#[macro_use]
mod log;
mod daemon;
mod driver;
mod ipc;
mod profile;
mod topology;
mod ui;
mod win;

use std::ffi::c_void;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{mem, ptr};

use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, FlushConsoleInputBuffer, GetNumberOfConsoleInputEvents, GetStdHandle,
    INPUT_RECORD, KEY_EVENT, ReadConsoleInputW, STD_INPUT_HANDLE, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Threading::{CreateMutexW, INFINITE, SetEvent, WaitForSingleObject};

use daemon::heartbeat::Heartbeat;
use daemon::service::{self, ServiceError};
use daemon::session::Session;
use driver::custom_modes::{self, CustomMode, CustomModeError};
use driver::parsec_vdd::{self, ParsecVdd};
use driver::{DeviceStatus, DisplayDriver, DriverError};
use profile::ProfileConfig;
use topology::TopologySnapshot;
use win::{OwnedHandle, last_error, new_event, shell_elevate_self, wide};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const CONTROLLER_MUTEX: &str = "Global\\vdisplay-lite-controller";
const TRAY_MUTEX: &str = "Local\\vdisplay-lite-tray";

mod exit {
    pub const USAGE: u8 = 1;
    pub const DRIVER_UNAVAILABLE: u8 = 2;
    pub const BUSY: u8 = 3;
    pub const RUNTIME: u8 = 4;
    pub const REVERTED: u8 = 5;
}

const HELP: &str = "\
vdisplay-lite — 轻量级 Parsec VDD 虚拟显示器与多屏场景管理器

用法:
    vdisplay-lite                          启动原生中文 GUI 主界面 + 系统托盘（默认）
    vdisplay-lite --tray [--ping-ms MS] [--keep-console]
                                           静默启动到系统托盘（适合开机自启）
    vdisplay-lite <命令> [选项]

常用命令:
    gui                            打开主界面（若已在运行则自动唤起到前台）
    tray                           静默驻留系统托盘 + Named Pipe IPC 服务端
    status                         查看驱动状态、版本、显示器、守护进程与服务状态
    list [-a|--all]                列出显示器（默认活动屏；-a 包含未激活物理屏）
    profile list                   列出所有场景预设（不存在时自动生成 profiles.json）
    profile show <名称>            查看指定预设的 JSON 定义
    profile save <名称> [--desc 说明]
                                   将当前物理+虚拟多屏布局保存为预设
    profile delete <名称>          删除指定预设
    profile init [--force]         生成（或加 --force 重置）内置预设
    profile apply <名称> [选项]    切换场景（托盘/服务运行时通过管道瞬时生效；
                                   独立运行支持 --confirm [秒] --seconds 秒 --standalone）
    profile <名称>                 profile apply <名称> 的简写（推荐用于 Sunshine/Moonlight 钩子）
    add / remove / restore         通过管道快速 +1 / -1 虚拟屏或恢复纯物理桌面
    daemon reload | stop           重载配置与热键 / 优雅退出常驻守护进程
    service status | install [--virtual N] [--start] | uninstall | start | stop
                                   管理 Session 0 后台保活服务（加 --elevate 呼出 UAC）
    custom-mode list | set <0-4> <宽> <高> <Hz> | remove <0-4>
                                   管理 HKLM\\SOFTWARE\\Parsec\\vdd 自定义分辨率（加 --elevate）
    autostart [on|off|status]      设置/查询开机自动启动（HKCU\\Run）
    hold [-n N] [--ping-ms MS] [--seconds S]
                                   独立前台模式：插入 N 块虚拟屏并保持心跳
    --service [--virtual N] [--ping-ms MS]
                                   Windows 服务控制管理器 (SCM) 内部入口
    help                           显示本帮助

全局选项:
    --config <路径>                指定 profiles.json 路径（默认 %APPDATA%\\vdisplay-lite\\profiles.json）
    -v, --verbose                  输出调试日志
    -V, --version                  显示版本号

退出码: 0 正常, 1 参数错误, 2 驱动不可用, 3 已有实例运行, 4 运行错误, 5 确认超时已回滚";

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut config_path: Option<PathBuf> = None;

    // Extract global flags anywhere on the command line.
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-v" | "--verbose" => {
                log::set_level(log::Level::Debug);
                args.remove(i);
            }
            "--config" => {
                if i + 1 >= args.len() {
                    return ExitCode::from(usage_error("--config 需要指定配置文件路径"));
                }
                config_path = Some(PathBuf::from(args[i + 1].clone()));
                args.drain(i..=i + 1);
            }
            _ => i += 1,
        }
    }

    let cfg_path = config_path.unwrap_or_else(profile::default_config_path);
    let cmd = args.first().map(String::as_str).unwrap_or("--gui");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };

    // Because this binary uses `windows_subsystem = "windows"` (zero console flash on GUI launch),
    // attach to the parent terminal when invoked with a CLI command so stdout/stderr print normally.
    if !matches!(cmd, "--gui" | "gui" | "--tray" | "tray" | "--service") {
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }

    let code = match cmd {
        "--gui" | "gui" => cmd_tray(rest, cfg_path, true),
        "--tray" | "tray" => cmd_tray(rest, cfg_path, false),
        "--service" => cmd_run_service(rest, cfg_path),
        "status" => cmd_status(&cfg_path),
        "list" => cmd_list(rest),
        "hold" => match parse_hold(rest) {
            Ok(opts) => cmd_hold(opts),
            Err(e) => usage_error(&e),
        },
        "profile" => cmd_profile(rest, &cfg_path),
        "add" => cmd_ipc_simple(ipc::IpcRequest::AddVirtual),
        "remove" => cmd_ipc_simple(ipc::IpcRequest::RemoveVirtual),
        "restore" => cmd_ipc_simple(ipc::IpcRequest::RestoreDesktop),
        "daemon" => cmd_daemon(rest),
        "service" => cmd_service(rest),
        "custom-mode" | "modes" => cmd_custom_mode(rest),
        "autostart" => cmd_autostart(rest),
        "-V" | "--version" | "version" => {
            println!("vdisplay-lite {VERSION}");
            0
        }
        "help" | "-h" | "--help" => {
            println!("{HELP}");
            0
        }
        other => usage_error(&format!("未知命令 '{other}'")),
    };
    ExitCode::from(code)
}

fn usage_error(msg: &str) -> u8 {
    eprintln!("error: {msg}\n\nRun 'vdisplay-lite help' for usage.");
    exit::USAGE
}

// ---------------------------------------------------------------- status / list

fn cmd_status(cfg_path: &PathBuf) -> u8 {
    println!("vdisplay-lite {VERSION}");
    let adapter = parsec_vdd::query_adapter();
    let name = if adapter.description.is_empty() { parsec_vdd::VDD_ADAPTER_NAME } else { &adapter.description };
    println!("Adapter      : {name}");
    if !adapter.hardware_ids.is_empty() {
        println!("Hardware ID  : {}", adapter.hardware_ids.join(", "));
    }
    println!("Device status: {}", adapter.status);
    println!("Interface    : {}", adapter.interface_path.as_deref().unwrap_or("(not found)"));

    let mut code = 0;
    if adapter.status != DeviceStatus::Ok || adapter.interface_path.is_none() {
        print_driver_hint(&adapter.status);
        code = exit::DRIVER_UNAVAILABLE;
    } else {
        let mut drv = ParsecVdd::new();
        match drv.open().and_then(|_| drv.version()) {
            Ok(v) => {
                println!("Handle       : opened OK");
                println!("Driver ver.  : {v}");
            }
            Err(e) => {
                println!("Handle       : FAILED - {e}");
                code = exit::DRIVER_UNAVAILABLE;
            }
        }
    }
    match topology::active_displays() {
        Ok(d) => {
            let virt = d.iter().filter(|d| d.is_parsec).count();
            println!("Displays     : {} active ({} Parsec virtual, max {})", d.len(), virt, parsec_vdd::VDD_MAX_DISPLAYS);
        }
        Err(e) => println!("Displays     : query failed ({e})"),
    }
    match ipc::send(&ipc::IpcRequest::Status, 500) {
        Ok(resp) if resp.ok => {
            if let Some(st) = resp.status {
                println!(
                    "Daemon       : running ({}, profile={}, virtual={}/{}, pings={}, reconnects={})",
                    st.mode,
                    st.active_profile.as_deref().unwrap_or("custom"),
                    st.virtual_count,
                    st.max_displays,
                    st.pings,
                    st.reconnects
                );
            }
        }
        _ => println!("Daemon       : not running"),
    }
    match service::query_status() {
        Ok(s) => println!("Win Service  : {s}"),
        Err(e) => println!("Win Service  : {e}"),
    }
    let cmodes = custom_modes::list_modes();
    println!("Custom modes : {} / {} configured (HKLM\\{})", cmodes.len(), custom_modes::MAX_SLOTS, custom_modes::VDD_REG_ROOT);
    println!("Config       : {}", cfg_path.display());
    println!("Log file     : {}", log::default_log_path(false).display());
    code
}

// ---------------------------------------------------------------- tray / service / custom-mode / daemon / autostart

fn cmd_tray(args: &[String], cfg_path: PathBuf, show_gui: bool) -> u8 {
    let mut ping_ms = 100u32;
    let mut keep_console = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--ping-ms" => {
                let Some(v) = args.get(i + 1) else { return usage_error("--ping-ms 需要指定毫秒值") };
                match v.parse::<u32>() {
                    Ok(n) if (20..=500).contains(&n) => ping_ms = n,
                    _ => return usage_error("--ping-ms 必须在 20..=500 之间"),
                }
                i += 2;
            }
            "--keep-console" => {
                keep_console = true;
                i += 1;
            }
            other => return usage_error(&format!("tray/gui 未知选项 '{other}'")),
        }
    }

    // If another tray instance is already running and the user opened GUI mode, bring the
    // existing GUI window to the front cleanly without printing a busy error.
    let _tray_lock = match try_acquire_named_lock(TRAY_MUTEX) {
        Ok(Some(l)) => l,
        Ok(None) => {
            if show_gui {
                if let Ok(r) = ipc::send(&ipc::IpcRequest::ShowWindow, 1000) {
                    if r.ok {
                        return 0;
                    }
                }
            }
            eprintln!("error: vdisplay-lite 托盘实例已在运行");
            return exit::BUSY;
        }
        Err(c) => return c,
    };

    // If the Session 0 Windows Service is already running, attach as a Session 1 UI client
    // instead of competing for the driver handle.
    let service_running = matches!(
        ipc::send(&ipc::IpcRequest::Status, 300),
        Ok(r) if r.ok && r.status.as_ref().is_some_and(|s| s.mode == "service")
    );

    let _ctrl_lock = if service_running {
        None
    } else {
        match acquire_controller_lock() {
            Ok(l) => Some(l),
            Err(c) => return c,
        }
    };

    match ui::tray::run(cfg_path, ping_ms, keep_console, service_running, show_gui) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            exit::RUNTIME
        }
    }
}

fn cmd_run_service(args: &[String], cfg_path: PathBuf) -> u8 {
    let mut ping_ms = 100u32;
    let mut initial_virtual = 0usize;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--ping-ms" => {
                let Some(v) = args.get(i + 1) else { return usage_error("--ping-ms needs a value") };
                match v.parse::<u32>() {
                    Ok(n) if (20..=500).contains(&n) => ping_ms = n,
                    _ => return usage_error("--ping-ms must be 20..=500"),
                }
                i += 2;
            }
            "--virtual" => {
                let Some(v) = args.get(i + 1) else { return usage_error("--virtual needs a count") };
                match v.parse::<usize>() {
                    Ok(n) if n <= parsec_vdd::VDD_MAX_DISPLAYS => initial_virtual = n,
                    _ => return usage_error("--virtual must be 0..=8"),
                }
                i += 2;
            }
            other => return usage_error(&format!("unknown option '{other}' for --service")),
        }
    }
    let _lock = match acquire_controller_lock() {
        Ok(l) => l,
        Err(c) => return c,
    };
    match service::run_dispatcher(cfg_path, ping_ms, initial_virtual) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            exit::RUNTIME
        }
    }
}

fn cmd_service(args: &[String]) -> u8 {
    let elevate = args.iter().any(|a| a == "--elevate");
    let filtered: Vec<String> = args.iter().filter(|a| a.as_str() != "--elevate").cloned().collect();
    let sub = filtered.first().map(String::as_str).unwrap_or("status");

    if elevate && sub != "status" {
        let mut raw_args = vec!["service".to_string()];
        raw_args.extend(filtered.iter().cloned());
        return match shell_elevate_self(&raw_args.join(" ")) {
            Ok(()) => {
                println!("Launched elevated UAC command: {}", raw_args.join(" "));
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                exit::RUNTIME
            }
        };
    }

    match sub {
        "status" => match service::query_status() {
            Ok(s) => {
                println!("Service '{}': {s}", service::SERVICE_NAME);
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                exit::RUNTIME
            }
        },
        "install" => {
            let mut initial_virtual = 0usize;
            let mut ping_ms = 100u32;
            let mut start_after = false;
            let mut i = 1;
            while i < filtered.len() {
                match filtered[i].as_str() {
                    "--virtual" => {
                        let Some(v) = filtered.get(i + 1) else { return usage_error("--virtual needs a value") };
                        match v.parse::<usize>() {
                            Ok(n) if n <= parsec_vdd::VDD_MAX_DISPLAYS => initial_virtual = n,
                            _ => return usage_error("--virtual must be 0..=8"),
                        }
                        i += 2;
                    }
                    "--ping-ms" => {
                        let Some(v) = filtered.get(i + 1) else { return usage_error("--ping-ms needs a value") };
                        match v.parse::<u32>() {
                            Ok(n) if (20..=500).contains(&n) => ping_ms = n,
                            _ => return usage_error("--ping-ms must be 20..=500"),
                        }
                        i += 2;
                    }
                    "--start" => {
                        start_after = true;
                        i += 1;
                    }
                    other => return usage_error(&format!("unknown option '{other}' for service install")),
                }
            }
            match service::install(initial_virtual, ping_ms) {
                Ok(()) => {
                    println!("Installed Windows Service '{}' (initial virtual={initial_virtual})", service::SERVICE_NAME);
                    if start_after {
                        if let Err(e) = service::start() {
                            eprintln!("warning: installed, but failed to start: {e}");
                            return exit::RUNTIME;
                        }
                        println!("Started Windows Service '{}'", service::SERVICE_NAME);
                    }
                    0
                }
                Err(ServiceError::NeedElevation) => {
                    eprintln!("error: {}", ServiceError::NeedElevation);
                    exit::RUNTIME
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    exit::RUNTIME
                }
            }
        }
        "uninstall" => match service::uninstall() {
            Ok(()) => {
                println!("Uninstalled Windows Service '{}'", service::SERVICE_NAME);
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                exit::RUNTIME
            }
        },
        "start" => match service::start() {
            Ok(()) => {
                println!("Started Windows Service '{}'", service::SERVICE_NAME);
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                exit::RUNTIME
            }
        },
        "stop" => match service::stop() {
            Ok(()) => {
                println!("Stopped Windows Service '{}'", service::SERVICE_NAME);
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                exit::RUNTIME
            }
        },
        other => usage_error(&format!("unknown service subcommand '{other}'")),
    }
}

fn cmd_custom_mode(args: &[String]) -> u8 {
    let elevate = args.iter().any(|a| a == "--elevate");
    let filtered: Vec<String> = args.iter().filter(|a| a.as_str() != "--elevate").cloned().collect();
    let sub = filtered.first().map(String::as_str).unwrap_or("list");

    if elevate && sub != "list" {
        let mut raw = vec!["custom-mode".to_string()];
        raw.extend(filtered.iter().cloned());
        return match shell_elevate_self(&raw.join(" ")) {
            Ok(()) => {
                println!("Launched elevated UAC command: {}", raw.join(" "));
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                exit::RUNTIME
            }
        };
    }

    match sub {
        "list" | "ls" => {
            let modes = custom_modes::list_modes();
            println!("Registry: HKLM\\{}", custom_modes::VDD_REG_ROOT);
            if modes.is_empty() {
                println!("(no custom modes configured; slots 0..=4 are empty)");
            } else {
                println!("{:<6} {:>12} {:>6}", "SLOT", "RESOLUTION", "HZ");
                for (slot, m) in modes {
                    println!("{:<6} {:>12} {:>6}", slot, format!("{}x{}", m.width, m.height), m.hz);
                }
            }
            0
        }
        "set" => {
            if filtered.len() != 5 {
                return usage_error("usage: custom-mode set <SLOT 0-4> <WIDTH> <HEIGHT> <HZ> [--elevate]");
            }
            let Ok(slot) = filtered[1].parse::<u8>() else { return usage_error("slot must be 0..=4") };
            let Ok(width) = filtered[2].parse::<u32>() else { return usage_error("width must be an integer") };
            let Ok(height) = filtered[3].parse::<u32>() else { return usage_error("height must be an integer") };
            let Ok(hz) = filtered[4].parse::<u32>() else { return usage_error("hz must be an integer") };
            match custom_modes::set_mode(slot, CustomMode { width, height, hz }) {
                Ok(()) => {
                    println!("Saved custom mode slot {slot}: {width}x{height} @{hz}Hz (re-plug virtual display to apply)");
                    0
                }
                Err(CustomModeError::NeedElevation) => {
                    eprintln!("error: {}", CustomModeError::NeedElevation);
                    exit::RUNTIME
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    exit::RUNTIME
                }
            }
        }
        "remove" | "rm" | "delete" => {
            if filtered.len() != 2 {
                return usage_error("usage: custom-mode remove <SLOT 0-4> [--elevate]");
            }
            let Ok(slot) = filtered[1].parse::<u8>() else { return usage_error("slot must be 0..=4") };
            match custom_modes::remove_mode(slot) {
                Ok(()) => {
                    println!("Removed custom mode slot {slot}");
                    0
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    exit::RUNTIME
                }
            }
        }
        other => usage_error(&format!("unknown custom-mode subcommand '{other}'")),
    }
}

fn cmd_ipc_simple(req: ipc::IpcRequest) -> u8 {
    match ipc::send(&req, 3000) {
        Ok(resp) if resp.ok => {
            println!("{}", resp.message);
            0
        }
        Ok(resp) => {
            eprintln!("error: {}", resp.message);
            exit::RUNTIME
        }
        Err(ipc::ClientError::NotRunning) => {
            eprintln!("error: vdisplay-lite tray/daemon is not running (start it with 'vdisplay-lite --tray')");
            exit::RUNTIME
        }
        Err(e) => {
            eprintln!("error: {e}");
            exit::RUNTIME
        }
    }
}

fn cmd_daemon(args: &[String]) -> u8 {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    match sub {
        "reload" => cmd_ipc_simple(ipc::IpcRequest::ReloadConfig),
        "stop" | "shutdown" => cmd_ipc_simple(ipc::IpcRequest::Shutdown),
        "ping" => cmd_ipc_simple(ipc::IpcRequest::Ping),
        other => usage_error(&format!("unknown daemon subcommand '{other}' (expected reload|stop|ping)")),
    }
}

fn cmd_autostart(args: &[String]) -> u8 {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    match sub {
        "status" => {
            println!("Start with Windows: {}", if ui::autostart::is_enabled() { "enabled" } else { "disabled" });
            0
        }
        "on" | "enable" => match ui::autostart::set_enabled(true) {
            Ok(()) => {
                println!("Start with Windows enabled");
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                exit::RUNTIME
            }
        },
        "off" | "disable" => match ui::autostart::set_enabled(false) {
            Ok(()) => {
                println!("Start with Windows disabled");
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                exit::RUNTIME
            }
        },
        other => usage_error(&format!("unknown autostart option '{other}' (expected on|off|status)")),
    }
}

fn print_driver_hint(status: &DeviceStatus) {
    let hint = match status {
        DeviceStatus::NotInstalled => {
            "Install the Parsec Virtual Display Driver (parsec-vdd-*.exe from nomi-san/parsec-vdd releases or the Parsec app)."
        }
        DeviceStatus::Disabled => "Enable 'Parsec Virtual Display Adapter' in Device Manager > Display adapters.",
        DeviceStatus::RestartRequired => "Reboot Windows to finish the driver installation.",
        _ => "Check 'Parsec Virtual Display Adapter' in Device Manager; reinstall the driver if needed.",
    };
    eprintln!("hint: {hint}");
}

fn cmd_list(args: &[String]) -> u8 {
    let mut show_all = false;
    for a in args {
        match a.as_str() {
            "-a" | "--all" => show_all = true,
            other => return usage_error(&format!("unknown option '{other}' for list")),
        }
    }
    let res = if show_all { topology::all_available_displays() } else { topology::active_displays() };
    match res {
        Ok(list) => {
            print_displays(&list);
            0
        }
        Err(e) => {
            eprintln!("error: QueryDisplayConfig failed ({e})");
            exit::RUNTIME
        }
    }
}

fn print_displays(list: &[topology::DisplayInfo]) {
    println!(
        "{:<14} {:<8} {:<18} {:>11} {:>7} {:>13} {:>4} {:>5}  {}",
        "SOURCE", "KIND", "MONITOR", "RESOLUTION", "HZ", "POSITION", "ROT", "DPI", "FLAGS"
    );
    for d in list {
        let kind = if d.is_parsec { "virtual" } else { "physical" };
        let name = if d.friendly_name.is_empty() { "(unknown)" } else { &d.friendly_name };
        let src = if d.gdi_name.is_empty() { "(inactive)" } else { &d.gdi_name };
        let dpi = d.dpi_scale.map(|s| format!("{s}%")).unwrap_or_else(|| "-".into());
        let mut flags = Vec::new();
        if d.primary {
            flags.push("primary");
        }
        if !d.active {
            flags.push("inactive");
        }
        println!(
            "{:<14} {:<8} {:<18} {:>11} {:>7.2} {:>13} {:>4} {:>5}  {}",
            src,
            kind,
            truncate(name, 18),
            format!("{}x{}", d.width, d.height),
            d.refresh_hz,
            if d.active { format!("({},{})", d.x, d.y) } else { "-".into() },
            d.rotation,
            dpi,
            flags.join(",")
        );
        if log::enabled(log::Level::Debug) && !d.device_path.is_empty() {
            println!("{:<14} target={} path: {}", "", d.target_id, d.device_path);
        }
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n - 1).chain(Some('~')).collect() }
}

// ---------------------------------------------------------------- profile

fn cmd_profile(args: &[String], cfg_path: &PathBuf) -> u8 {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match sub {
        "list" | "ls" => cmd_profile_list(cfg_path),
        "show" => {
            let Some(name) = rest.first() else {
                return usage_error("profile show requires <NAME>");
            };
            cmd_profile_show(cfg_path, name)
        }
        "init" => {
            let force = rest.iter().any(|a| a == "--force");
            cmd_profile_init(cfg_path, force)
        }
        "save" => cmd_profile_save(cfg_path, rest),
        "delete" | "rm" => {
            let Some(name) = rest.first() else {
                return usage_error("profile delete requires <NAME>");
            };
            cmd_profile_delete(cfg_path, name)
        }
        "apply" => match parse_apply(rest) {
            Ok(opts) => cmd_profile_apply(cfg_path, opts),
            Err(e) => usage_error(&e),
        },
        // Shorthand: `vdisplay-lite profile <NAME>` (e.g. for Sunshine/Moonlight hooks)
        other if !other.starts_with('-') => match parse_apply(args) {
            Ok(opts) => cmd_profile_apply(cfg_path, opts),
            Err(e) => usage_error(&e),
        },
        other => usage_error(&format!("unknown profile subcommand '{other}'")),
    }
}

fn cmd_profile_list(cfg_path: &PathBuf) -> u8 {
    let cfg = match profile::load_or_init(cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return exit::RUNTIME;
        }
    };
    println!("Config: {}", cfg_path.display());
    println!("{:<2} {:<16} {:<11} {:>4}  {}", "", "NAME", "PHYSICAL", "VIRT", "DESCRIPTION");
    for (name, p) in &cfg.profiles {
        let mark = if cfg.active_profile.as_deref() == Some(name.as_str()) { "*" } else { "" };
        let mode = match p.physical.mode {
            profile::PhysicalMode::Keep => "keep",
            profile::PhysicalMode::EnableAll => "enable_all",
            profile::PhysicalMode::DisableAll => "disable_all",
            profile::PhysicalMode::Custom => "custom",
        };
        println!("{:<2} {:<16} {:<11} {:>4}  {}", mark, name, mode, p.virtual_displays.len(), p.description);
    }
    0
}

fn cmd_profile_show(cfg_path: &PathBuf, name: &str) -> u8 {
    let cfg = match profile::load_or_init(cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return exit::RUNTIME;
        }
    };
    let Some(p) = cfg.profiles.get(name) else {
        eprintln!("error: profile '{name}' not found");
        return exit::USAGE;
    };
    match serde_json::to_string_pretty(p) {
        Ok(s) => {
            println!("{s}");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            exit::RUNTIME
        }
    }
}

fn cmd_profile_init(cfg_path: &PathBuf, force: bool) -> u8 {
    if cfg_path.exists() && !force {
        println!("Config already exists at {} (use --force to overwrite)", cfg_path.display());
        return 0;
    }
    let cfg = ProfileConfig::default_presets();
    match profile::save_atomic(cfg_path, &cfg) {
        Ok(()) => {
            println!("Wrote {} default presets to {}", cfg.profiles.len(), cfg_path.display());
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            exit::RUNTIME
        }
    }
}

fn cmd_profile_save(cfg_path: &PathBuf, args: &[String]) -> u8 {
    let Some(name) = args.first() else {
        return usage_error("profile save requires <NAME>");
    };
    if name.starts_with('-') {
        return usage_error("profile save requires <NAME>");
    }
    let mut desc = String::new();
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--desc" | "-d" => match it.next() {
                Some(d) => desc = d.clone(),
                None => return usage_error("--desc needs a value"),
            },
            other => return usage_error(&format!("unknown option '{other}' for profile save")),
        }
    }
    let displays = match topology::all_available_displays() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: QueryDisplayConfig failed ({e})");
            return exit::RUNTIME;
        }
    };
    if desc.is_empty() {
        let act = displays.iter().filter(|d| d.active).count();
        let virt = displays.iter().filter(|d| d.active && d.is_parsec).count();
        desc = format!("Saved layout ({act} active, {virt} virtual)");
    }
    let captured = profile::capture_profile(desc, &displays);
    if let Err(e) = captured.validate() {
        eprintln!("error: {e}");
        return exit::RUNTIME;
    }
    let mut cfg = match profile::load_or_init(cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return exit::RUNTIME;
        }
    };
    cfg.profiles.insert(name.clone(), captured);
    cfg.active_profile = Some(name.clone());
    match profile::save_atomic(cfg_path, &cfg) {
        Ok(()) => {
            println!("Saved profile '{name}' to {}", cfg_path.display());
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            exit::RUNTIME
        }
    }
}

fn cmd_profile_delete(cfg_path: &PathBuf, name: &str) -> u8 {
    let mut cfg = match profile::load_or_init(cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return exit::RUNTIME;
        }
    };
    if cfg.profiles.remove(name).is_none() {
        eprintln!("error: profile '{name}' not found");
        return exit::USAGE;
    }
    if cfg.active_profile.as_deref() == Some(name) {
        cfg.active_profile = None;
    }
    match profile::save_atomic(cfg_path, &cfg) {
        Ok(()) => {
            println!("Deleted profile '{name}'");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            exit::RUNTIME
        }
    }
}

struct ApplyOpts {
    name: String,
    confirm_secs: Option<u32>,
    seconds: Option<u32>,
    ping_ms: u32,
    restore_on_exit: bool,
    standalone: bool,
}

fn parse_apply(args: &[String]) -> Result<ApplyOpts, String> {
    let Some(name) = args.first() else {
        return Err("profile apply requires <NAME>".into());
    };
    if name.starts_with('-') {
        return Err("profile apply requires <NAME>".into());
    }
    let mut o = ApplyOpts {
        name: name.clone(),
        confirm_secs: None,
        seconds: None,
        ping_ms: 100,
        restore_on_exit: true,
        standalone: false,
    };
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--confirm" => {
                // Optional seconds argument (default 10)
                if i + 1 < args.len() {
                    if let Ok(s) = args[i + 1].parse::<u32>() {
                        o.confirm_secs = Some(s.clamp(1, 60));
                        i += 2;
                        continue;
                    }
                }
                o.confirm_secs = Some(10);
                i += 1;
            }
            "--seconds" => {
                let v = args.get(i + 1).ok_or("--seconds needs a value")?;
                o.seconds = Some(v.parse::<u32>().map_err(|_| "--seconds expects a positive integer")?);
                i += 2;
            }
            "--ping-ms" => {
                let v = args.get(i + 1).ok_or("--ping-ms needs a value")?;
                o.ping_ms = v.parse::<u32>().map_err(|_| "--ping-ms expects an integer")?;
                i += 2;
            }
            "--no-restore" => {
                o.restore_on_exit = false;
                i += 1;
            }
            "--standalone" => {
                o.standalone = true;
                i += 1;
            }
            other => return Err(format!("unknown option '{other}' for profile apply")),
        }
    }
    if !(20..=500).contains(&o.ping_ms) {
        return Err("--ping-ms must be 20..=500".into());
    }
    Ok(o)
}

fn cmd_profile_apply(cfg_path: &PathBuf, o: ApplyOpts) -> u8 {
    // If a resident tray/service daemon is listening and standalone flags were not requested,
    // delegate over Named Pipe IPC so CLI hooks return immediately!
    if !o.standalone && o.confirm_secs.is_none() && o.seconds.is_none() {
        if let Ok(st_resp) = ipc::send(&ipc::IpcRequest::Status, 500) {
            if st_resp.ok {
                let is_service = st_resp.status.as_ref().is_some_and(|s| s.mode == "service");
                if is_service {
                    // Session 0 Service owns the driver; apply CCD topology from this Session 1 CLI process.
                    return match profile::engine::apply_via_service(cfg_path, &o.name, None) {
                        Ok(msg) => {
                            println!("{msg}");
                            0
                        }
                        Err(e) => {
                            eprintln!("error: {e}");
                            exit::RUNTIME
                        }
                    };
                }
                match ipc::send(&ipc::IpcRequest::ApplyProfile { name: o.name.clone() }, 3000) {
                    Ok(resp) if resp.ok => {
                        println!("{}", resp.message);
                        return 0;
                    }
                    Ok(resp) => {
                        eprintln!("error: {}", resp.message);
                        return exit::RUNTIME;
                    }
                    Err(ipc::ClientError::NotRunning) => {}
                    Err(e) => {
                        eprintln!("error: {e}");
                        return exit::RUNTIME;
                    }
                }
            }
        }
    }
    let mut cfg = match profile::load_or_init(cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return exit::RUNTIME;
        }
    };
    let Some(prof) = cfg.profiles.get(&o.name).cloned() else {
        eprintln!("error: profile '{}' not found", o.name);
        return exit::USAGE;
    };
    if let Err(e) = prof.validate() {
        eprintln!("error: {e}");
        return exit::RUNTIME;
    }

    let pre_snapshot = match TopologySnapshot::capture() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: failed to capture current topology snapshot: {e}");
            return exit::RUNTIME;
        }
    };
    log_debug!("captured pre-switch snapshot ({} active displays)", pre_snapshot.active_count());

    // Case 1: Pure physical profile (0 virtual displays) — no driver handle or heartbeat needed.
    if prof.virtual_displays.is_empty() {
        let avail = match topology::all_available_displays() {
            Ok(a) => a,
            Err(e) => {
                eprintln!("error: QueryDisplayConfig failed ({e})");
                return exit::RUNTIME;
            }
        };
        let plan = match profile::engine::plan_layout(&prof, &avail) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("error: {e}");
                return exit::RUNTIME;
            }
        };
        if let Err(e) = topology::apply_layout(&plan) {
            eprintln!("error: {e}");
            return exit::RUNTIME;
        }
        log_info!("applied profile '{}' ({} display(s))", o.name, plan.len());
        if let Ok(list) = topology::active_displays() {
            print_displays(&list);
        }
        if let Some(secs) = o.confirm_secs {
            let Some(stop) = new_event(true) else { return exit::RUNTIME };
            if !wait_for_confirm(secs, &stop) {
                log_warn!("not confirmed within {secs}s; reverting to previous display layout");
                if let Err(e) = pre_snapshot.restore() {
                    eprintln!("error: rollback failed: {e}");
                }
                return exit::REVERTED;
            }
        }
        cfg.active_profile = Some(o.name);
        let _ = profile::save_atomic(cfg_path, &cfg);
        return 0;
    }

    // Case 2: Profile requires virtual displays — acquire controller lock, plug & heartbeat.
    let _lock = match acquire_controller_lock() {
        Ok(l) => l,
        Err(c) => return c,
    };
    let (Some(stop), Some(done)) = (new_event(true), new_event(true)) else {
        eprintln!("error: CreateEvent failed ({})", last_error());
        return exit::RUNTIME;
    };
    STOP_EVENT.store(stop.raw(), Ordering::Release);
    DONE_EVENT.store(done.raw(), Ordering::Release);
    unsafe { SetConsoleCtrlHandler(Some(console_ctrl_handler), 1) };

    let code = apply_virtual_profile(&o, &prof, &pre_snapshot, &stop, cfg_path, &mut cfg);

    unsafe { SetEvent(done.raw()) };
    code
}

fn apply_virtual_profile(
    o: &ApplyOpts,
    prof: &profile::Profile,
    pre_snapshot: &TopologySnapshot,
    stop: &OwnedHandle,
    cfg_path: &PathBuf,
    cfg: &mut ProfileConfig,
) -> u8 {
    let mut session = Session::new(Box::new(ParsecVdd::new()));
    match session.start() {
        Ok(v) => log_info!("Parsec VDD {v} opened"),
        Err(e) => {
            eprintln!("error: {e}");
            if let DriverError::NotInstalled | DriverError::DeviceProblem(_) = e {
                print_driver_hint(&parsec_vdd::query_adapter().status);
            }
            return exit::DRIVER_UNAVAILABLE;
        }
    }
    let need = prof.virtual_displays.len();
    if let Err(e) = session.set_desired(need) {
        eprintln!("error: failed to plug {need} virtual display(s): {e}");
        return exit::RUNTIME;
    }

    let session = Arc::new(Mutex::new(session));
    let hb_session = session.clone();
    let mut heartbeat = match Heartbeat::spawn(o.ping_ms, move || {
        hb_session.lock().unwrap().tick();
    }) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("error: cannot start heartbeat: {e}");
            return exit::RUNTIME;
        }
    };

    log_info!("waiting for Windows to enumerate {need} Parsec virtual display(s)...");
    let avail = match profile::engine::wait_for_virtual_displays(need, Duration::from_secs(10)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            cleanup_virtual_session(&mut heartbeat, &session, Some(pre_snapshot));
            return exit::RUNTIME;
        }
    };

    let plan = match profile::engine::plan_layout(prof, &avail) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            cleanup_virtual_session(&mut heartbeat, &session, Some(pre_snapshot));
            return exit::RUNTIME;
        }
    };

    if let Err(e) = topology::apply_layout(&plan) {
        eprintln!("error: {e}");
        cleanup_virtual_session(&mut heartbeat, &session, Some(pre_snapshot));
        return exit::RUNTIME;
    }

    log_info!("applied profile '{}' ({} active display(s))", o.name, plan.len());
    if let Ok(list) = topology::active_displays() {
        print_displays(&list);
    }

    if let Some(secs) = o.confirm_secs {
        if !wait_for_confirm(secs, stop) {
            log_warn!("layout not confirmed within {secs}s; reverting and unplugging virtual displays");
            cleanup_virtual_session(&mut heartbeat, &session, Some(pre_snapshot));
            return exit::REVERTED;
        }
        log_info!("layout confirmed");
    }

    cfg.active_profile = Some(o.name.clone());
    let _ = profile::save_atomic(cfg_path, cfg);

    log_info!("holding profile '{}' (heartbeat every {} ms; Ctrl+C to restore & exit)", o.name, o.ping_ms);
    let timeout = o.seconds.map(|s| s.saturating_mul(1000)).unwrap_or(INFINITE);
    wait(stop, timeout);

    let snap = if o.restore_on_exit { Some(pre_snapshot) } else { None };
    cleanup_virtual_session(&mut heartbeat, &session, snap);
    0
}

fn cleanup_virtual_session(heartbeat: &mut Heartbeat, session: &Arc<Mutex<Session>>, restore: Option<&TopologySnapshot>) {
    // Restore physical display topology *before* unplugging virtual displays so that
    // stream-only (physical off) transitions smoothly back to physical without ever hitting 0 screens.
    if let Some(snap) = restore {
        log_info!("restoring previous display layout...");
        if let Err(e) = snap.restore() {
            log_warn!("topology restore warning: {e}");
        }
    }
    heartbeat.stop();
    let mut s = session.lock().unwrap();
    let st = s.stats();
    log_info!("unplugging {} virtual display(s)", s.active().len());
    s.shutdown();
    log_info!("stopped (pings {}, failures {}, reconnects {})", st.pings, st.ping_failures, st.reconnects);
}

/// Interactive countdown confirmation for `--confirm`.
/// Returns `true` if user presses Enter or `y`/`Y`; `false` on timeout, Esc, `n`/`N`, or Ctrl+C.
fn wait_for_confirm(secs: u32, stop: &OwnedHandle) -> bool {
    let stdin = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    let mut dummy = 0u32;
    let is_console = !stdin.is_null()
        && stdin != INVALID_HANDLE_VALUE
        && unsafe { GetNumberOfConsoleInputEvents(stdin, &mut dummy) != 0 };

    if is_console {
        unsafe { FlushConsoleInputBuffer(stdin) };
    }

    let deadline = Instant::now() + Duration::from_secs(secs as u64);
    let mut last_shown = u32::MAX;
    loop {
        if !wait(stop, 0) {
            eprintln!();
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            eprintln!("\rConfirmation timed out.                                         ");
            return false;
        }
        let rem = (deadline - now).as_secs() as u32 + 1;
        if rem != last_shown {
            last_shown = rem;
            eprint!("\rKeep this display layout? Press [Enter/y] to confirm, [Esc/n] to revert ({rem}s)... ");
            let _ = std::io::stderr().flush();
        }
        if is_console {
            let mut count = 0u32;
            if unsafe { GetNumberOfConsoleInputEvents(stdin, &mut count) != 0 } && count > 0 {
                let mut rec: INPUT_RECORD = unsafe { mem::zeroed() };
                let mut read = 0u32;
                if unsafe { ReadConsoleInputW(stdin, &mut rec, 1, &mut read) != 0 } && read == 1 {
                    if rec.EventType as u32 == KEY_EVENT {
                        let ke = unsafe { rec.Event.KeyEvent };
                        if ke.bKeyDown != 0 {
                            let ch = unsafe { ke.uChar.UnicodeChar };
                            match ch {
                                0x0D | 0x0A | 0x79 | 0x59 => {
                                    // Enter, y, Y
                                    eprintln!();
                                    return true;
                                }
                                0x1B | 0x6E | 0x4E => {
                                    // Esc, n, N
                                    eprintln!();
                                    return false;
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---------------------------------------------------------------- hold

struct HoldOpts {
    count: usize,
    ping_ms: u32,
    seconds: Option<u32>,
}

fn parse_hold(args: &[String]) -> Result<HoldOpts, String> {
    let mut o = HoldOpts { count: 1, ping_ms: 100, seconds: None };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| -> Result<u32, String> {
            it.next()
                .ok_or(format!("{name} needs a value"))?
                .parse::<u32>()
                .map_err(|_| format!("{name} expects a positive integer"))
        };
        match a.as_str() {
            "-n" | "--count" => o.count = val("--count")? as usize,
            "--ping-ms" => o.ping_ms = val("--ping-ms")?,
            "--seconds" => o.seconds = Some(val("--seconds")?),
            other => return Err(format!("unknown option '{other}'")),
        }
    }
    if o.count == 0 || o.count > parsec_vdd::VDD_MAX_DISPLAYS {
        return Err(format!("--count must be 1..={}", parsec_vdd::VDD_MAX_DISPLAYS));
    }
    if !(20..=500).contains(&o.ping_ms) {
        return Err("--ping-ms must be 20..=500".into());
    }
    Ok(o)
}

/// Process-wide single controller lock (only one process may own the driver watchdog).
fn acquire_controller_lock() -> Result<OwnedHandle, u8> {
    acquire_named_lock(CONTROLLER_MUTEX, "another vdisplay-lite controller is already running")
}

fn try_acquire_named_lock(mutex_name: &str) -> Result<Option<OwnedHandle>, u8> {
    let name = wide(mutex_name);
    let h = unsafe { CreateMutexW(ptr::null(), 1, name.as_ptr()) };
    let err = last_error();
    let Some(h) = OwnedHandle::from_raw(h) else {
        eprintln!("error: cannot create mutex '{mutex_name}' ({err})");
        return Err(exit::RUNTIME);
    };
    if err == ERROR_ALREADY_EXISTS {
        return Ok(None);
    }
    Ok(Some(h))
}

fn acquire_named_lock(mutex_name: &str, busy_msg: &str) -> Result<OwnedHandle, u8> {
    match try_acquire_named_lock(mutex_name)? {
        Some(h) => Ok(h),
        None => {
            eprintln!("error: {busy_msg}");
            Err(exit::BUSY)
        }
    }
}

static STOP_EVENT: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static DONE_EVENT: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

unsafe extern "system" fn console_ctrl_handler(ctrl: u32) -> i32 {
    const CTRL_CLOSE_EVENT: u32 = 2;
    const CTRL_LOGOFF_EVENT: u32 = 5;
    const CTRL_SHUTDOWN_EVENT: u32 = 6;
    let stop = STOP_EVENT.load(Ordering::Acquire);
    if stop.is_null() {
        return 0;
    }
    unsafe { SetEvent(stop) };
    if matches!(ctrl, CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT) {
        let done = DONE_EVENT.load(Ordering::Acquire);
        if !done.is_null() {
            unsafe { WaitForSingleObject(done, 4500) };
        }
    }
    1
}

fn cmd_hold(o: HoldOpts) -> u8 {
    let _lock = match acquire_controller_lock() {
        Ok(l) => l,
        Err(c) => return c,
    };
    let (Some(stop), Some(done)) = (new_event(true), new_event(true)) else {
        eprintln!("error: CreateEvent failed ({})", last_error());
        return exit::RUNTIME;
    };
    STOP_EVENT.store(stop.raw(), Ordering::Release);
    DONE_EVENT.store(done.raw(), Ordering::Release);
    unsafe { SetConsoleCtrlHandler(Some(console_ctrl_handler), 1) };

    let code = hold_inner(&o, &stop);

    unsafe { SetEvent(done.raw()) };
    code
}

fn hold_inner(o: &HoldOpts, stop: &OwnedHandle) -> u8 {
    let mut session = Session::new(Box::new(ParsecVdd::new()));
    match session.start() {
        Ok(v) => log_info!("Parsec VDD {v} opened"),
        Err(e) => {
            eprintln!("error: {e}");
            if let DriverError::NotInstalled | DriverError::DeviceProblem(_) = e {
                print_driver_hint(&parsec_vdd::query_adapter().status);
            }
            return exit::DRIVER_UNAVAILABLE;
        }
    }
    if let Err(e) = session.set_desired(o.count) {
        eprintln!("error: failed to plug virtual display: {e}");
        return exit::RUNTIME;
    }

    let session = Arc::new(Mutex::new(session));
    let hb_session = session.clone();
    let mut heartbeat = match Heartbeat::spawn(o.ping_ms, move || {
        hb_session.lock().unwrap().tick();
    }) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("error: cannot start heartbeat: {e}");
            return exit::RUNTIME;
        }
    };
    log_info!("heartbeat every {} ms; press Ctrl+C to unplug and exit", o.ping_ms);

    if wait(stop, 2000) {
        if let Ok(list) = topology::active_displays() {
            print_displays(&list);
        }
        let timeout = o.seconds.map(|s| s.saturating_mul(1000).saturating_sub(2000)).unwrap_or(INFINITE);
        wait(stop, timeout);
    }

    heartbeat.stop();
    let mut s = session.lock().unwrap();
    let st = s.stats();
    log_info!("unplugging {} virtual display(s)", s.active().len());
    s.shutdown();
    log_info!("stopped (pings {}, failures {}, reconnects {})", st.pings, st.ping_failures, st.reconnects);
    0
}

/// Wait on `ev` for `ms`; returns true on timeout (i.e. keep going), false when signaled.
fn wait(ev: &OwnedHandle, ms: u32) -> bool {
    unsafe { WaitForSingleObject(ev.raw(), ms) != WAIT_OBJECT_0 }
}
