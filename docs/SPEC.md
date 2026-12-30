# vdisplay-lite — 轻量级 Windows 虚拟显示器与多屏场景管理器规格书

## 1. 项目背景与目标

替代原版 `ParsecVDisplay`（`nomi-san/parsec-vdd` 的 C# / .NET WPF 桌面端），**底层直接复用系统已安装的官方签名 Parsec Virtual Display Driver (VDD)**，仅重写上层控制器，打造一个**极致小体积、低内存占用、高健壮性、面向多场景切换**的纯原生 Windows 工具。

### 核心目标指标
- **体积**：单文件原生 EXE，零 .NET / WebView2 / Electron 运行时依赖，目标体积 **150 KB – 1.5 MB**（C++/Win32 目标 ~200–400 KB；Rust 目标 ~500 KB–1.5 MB）。
- **性能**：常驻内存 **< 5 MB**，空闲 CPU 占用趋近 **0%**（纯事件驱动 + 低频心跳保活）。
- **健壮性**：支持休眠/唤醒自愈、驱动句柄断连重连、锁屏/注销后台保活（可选 Windows Service）、崩溃清理防止僵尸屏。

### 目标使用场景（核心差异化）
1. **多屏调试**：一键生成预设的多屏开发/测试环境（如 `1080p 竖屏 + 4K 150% 缩放`），测完一键销毁并恢复物理屏原布局。
2. **扩展副屏**：记住平板/副屏的分辨率、刷新率及相对坐标拓扑（左/右/下），托盘或全局热键一键开关，窗口不乱跑。
3. **远程桌面（无头/关屏远控）**：支持以 Windows Service 模式在 Session 0 持续维持驱动心跳，锁屏、注销或 UI 异常退出时虚拟屏不掉线、远控不黑屏。
4. **串流联动（Sunshine / Moonlight）**：提供干净的命令行（CLI）接口（如 `vdisplay-lite profile stream` / `vdisplay-lite profile desktop`），可直接挂入串流软件的启动前/退出后钩子，自动切到单虚拟屏并关闭物理屏，结束时恢复物理多屏。

### 非目标（Non-Goals）
- **不自研底层内核/UMDF 驱动**（规避 EV 代码签名与 WHQL 认证成本）；默认对接 Parsec VDD，架构上通过 `DisplayDriverBackend` 接口预留未来扩展 `Virtual-Display-Driver` / `SudoVDA` 的能力。

---

## 2. 技术调研与底层协议参考

### 2.1 Parsec VDD 驱动通信协议（参考 `nomi-san/parsec-vdd` `core/parsec-vdd.h`）
- **设备接口 GUID**：`{00b41627-04c4-429e-a26e-0265cf50c8fa}`（`VDD_ADAPTER_GUID`）
- **打开句柄**：通过 `SetupDiGetClassDevs` + `SetupDiEnumDeviceInterfaces` + `SetupDiGetDeviceInterfaceDetail` 获取设备路径后调用 `CreateFileW`。
- **核心 IOCTL（`DeviceIoControl`）**：
  - `IOCTL_ADD`（如 `0x0022e004`）：插入新虚拟显示器，返回显示器索引（最多支持 16 个，Parsec 驱动限制）。
  - `IOCTL_REMOVE`：拔出指定索引的虚拟显示器。
  - `IOCTL_UPDATE`：心跳保活（Watchdog Ping）。**必须在固定周期（推荐 100ms–200ms）内持续发送**，否则驱动看门狗会自动拔出所有虚拟显示器。
  - `IOCTL_VERSION`：查询驱动版本，用于启动时健康检查。
  > 实现阶段请直接核对 `https://github.com/nomi-san/parsec-vdd/blob/master/core/parsec-vdd.h` 中的精确结构体布局、IOCTL 常量与大小端/字节序细节。

### 2.2 自定义分辨率注册表（Parsec VDD 特性）
- 路径：`HKLM\SOFTWARE\Parsec\vdd`
- 最多支持 **5 组自定义模式**（子键名 `0` 到 `4`），每个子键包含 3 个 `REG_DWORD`：
  - `width`（宽，如 `2560`）
  - `height`（高，如 `1600`）
  - `hz`（刷新率，如 `120`）
- 写入后需重新插拔/重启虚拟显示器适配器生效（修改 `HKLM` 需要管理员权限，仅在修改自定义分辨率时按需 UAC 提权）。

### 2.3 Windows 多屏拓扑与显示控制 API
- **查询与精确恢复拓扑**：使用 `QueryDisplayConfig` / `SetDisplayConfig`（CCD API，比老旧的 `ChangeDisplaySettingsEx` 更可靠，支持精确控制多屏 `(x, y)` 坐标、主屏、旋转方向、独立开关物理屏/虚拟屏）。
- **DPI 缩放设置**：通过 `DisplayConfigSetDeviceInfo`（`DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE`）或对应官方/半公开结构调整虚拟屏缩放比例，方便多屏调试。
- **物理屏识别与匹配**：通过 `DISPLAYCONFIG_TARGET_DEVICE_NAME` 区分 Parsec 虚拟显示器与真实物理显示器（按 EDID / 友好名 / Adapter 路径识别）。

---

## 3. 系统架构设计

采用**单可执行文件（Single Binary）多模式运行**架构，一个 `vdisplay-lite.exe` 即可承担全部角色：

```text
vdisplay-lite.exe
├── [默认 / --tray]     极简原生 Win32 托盘程序（主 UI、场景切换菜单、全局热键）
├── [cli 子命令]        命令行控制端（供 Sunshine/Moonlight/脚本调用，通过 Named Pipe 通知常驻进程）
└── [--service]         可选 Windows Service 守护模式（Session 0 后台保活心跳 + Named Pipe 服务端）
```

### 模块划分
1. **`driver`（驱动抽象层）**
   - 定义 `IDisplayDriver` 接口（`open`, `check_health`, `add_display`, `remove_display`, `ping`, `driver_version`）。
   - 首发实现 `ParsecVddDriver`，封装 `SetupDi` 枚举、IOCTL 封装、句柄失效检测与自动重连。
2. **`topology`（Windows 显示拓扑层）**
   - 封装 CCD API（`QueryDisplayConfig` / `SetDisplayConfig`），实现：
     - 保存当前物理+虚拟显示器布局快照；
     - 应用指定分辨率、刷新率、旋转角度（0/90/180/270）、相对坐标、主屏设置、以及关闭/开启指定物理屏；
     - 切换失败自动回滚（防止误操作把所有屏幕全关导致黑屏！必须带 **10 秒未确认自动回滚**或 **安全防全黑保护**）。
3. **`profile`（场景预设引擎）**
   - 人类可读的 JSON/TOML 配置文件（如 `%APPDATA%\vdisplay-lite\profiles.json`），支持原子写入（写临时文件 + `MoveFileExW(REPLACE_EXISTING)`）。
   - 内置示例预设：`desktop`（纯物理屏）、`tablet-ext`（平板扩展副屏）、`debug-dual`（多屏调试）、`stream-only`（仅虚拟屏串流）。
4. **`daemon`（保活与自愈核心）**
   - 高精度独立心跳线程（`timeBeginPeriod` 非必需，用 `WaitForSingleObject` / 可等待定时器即可，低功耗）。
   - 监听系统事件：
     - `WM_POWERBROADCAST`（休眠前记录状态，唤醒后自动重连驱动句柄并恢复目标 Profile）；
     - `WM_DEVICECHANGE`（驱动重置/物理显示器插拔检测）；
     - 进程退出信号 / 崩溃清理钩子，防止残留僵尸虚拟屏。
   - **IPC（Named Pipe `\\.\pipe\vdisplay-lite`）**：托盘 UI 和 CLI 命令均通过本地命名管道向守护核心发指令（若未安装 Service，则由托盘进程内嵌守护核心）。
5. **`ui`（原生托盘 + 极简设置弹窗）**
   - 纯 Win32 `Shell_NotifyIconW` 托盘图标 + 右键菜单：
     - 一键切换各 Profile（带勾选状态）；
     - 快捷操作：添加/移除虚拟屏、刷新分辨率、恢复默认物理屏、打开配置文件、查看驱动状态；
     - 开机自启 / 安装或卸载后台保活服务。
   - 支持单实例互斥锁（`CreateMutexW`）。

---

## 4. 健壮性强制要求（Checklist）

- [ ] **防全黑保护**：执行 `SetDisplayConfig` 前校验至少保留 1 个活动显示器；支持 `--confirm` 超时自动回滚机制。
- [ ] **驱动未安装友好提示**：启动检测不到 Parsec VDD 设备时明确提示状态，不崩溃、不死循环刷 CPU。
- [ ] **句柄失效自愈**：心跳返回错误（如 `ERROR_GEN_FAILURE` / `ERROR_DEVICE_NOT_CONNECTED`）时，指数退避尝试重新枚举并打开句柄，恢复后按最后有效 Profile 重建显示器。
- [ ] **休眠唤醒恢复**：系统从睡眠/休眠恢复后延迟 1–2 秒检查虚拟屏状态并自动补全。
- [ ] **无内存泄漏与句柄泄漏**：严格使用 RAII 封装所有 Win32 `HANDLE` / `HDEVINFO` / `HKEY` / `HMENU`。
- [ ] **轻量结构化日志**：滚动日志文件（最大 1MB），便于排查远程/服务模式下的问题。

---

## 5. 技术栈与本机环境说明

- **推荐语言（二选一，新会话开头确认即可）**：
  - **方案 A：C++20 + CMake + 纯 Win32 API**（最极致体积 ~200–350 KB，静态链接 CRT，零外部依赖）。
  - **方案 B：Rust + `windows-rs` crate**（内存安全、错误处理严谨、Cargo 依赖和单测体验极佳，Release + LTO + strip 体积 ~600 KB–1.5 MB）。
- **本机环境备注（2026-12-30 探测结果）**：
  - 当前机器 PATH 中仅检测到 `.NET Runtime 6/8/10` 与 `Python 3.11`，**未在默认 PATH 中检测到 MSVC / MinGW / Rust 工具链**。
  - 新会话开始编码前，需先检查本机是否存在未加入 PATH 的 VS Build Tools / MinGW / Rust，或引导安装所需编译工具链（如 `rustup` 或 `Visual Studio Build Tools` / `LLVM+MinGW`）。

---

## 6. 建议开发里程碑

1. **M1 — 驱动通信与最小 CLI（MVP）**：验证 Parsec VDD 枚举、`add` / `remove` / `ping` 心跳、驱动状态查询。
2. **M2 — 拓扑引擎与 Profile 切换**：实现 `QueryDisplayConfig` / `SetDisplayConfig` 封装、防全黑保护、JSON Profile 解析与 `profile apply` / `profile save` 命令。
3. **M3 — 原生托盘 + Named Pipe IPC**：实现单文件托盘菜单、单实例互斥、全局热键、CLI 与托盘进程联动。
4. **M4 — 健壮性与服务保活**：实现休眠唤醒恢复、驱动断连自愈、可选 Windows Service 安装/卸载、自定义分辨率注册表管理与自动化测试。
