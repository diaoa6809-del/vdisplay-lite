# vdisplay-lite

轻量级、高健壮性的 Windows 虚拟显示器与多屏场景管理工具，底层直接复用官方签名的 **Parsec Virtual Display Driver (VDD)**，上层采用纯原生 Rust + Win32 API 重写。

- **极致轻量**：单文件原生 EXE（~600 KB），零 `.NET` / WebView2 / Electron 运行时依赖。
- **低占用**：托盘待机私有内存约 **2 MB**，空闲 CPU **0%**（0 虚拟屏时自动释放句柄并暂停心跳）。
- **原生中文 GUI + 系统托盘**：内置实时多屏拓扑可视化画布、一键切换/保存/删除场景预设、快捷增删虚拟屏与自定义分辨率（HKLM 0~4 槽位）管理。
- **覆盖 4 大核心场景**：多屏调试、扩展副屏、Sunshine/Moonlight 串流联动（CLI）、远程桌面锁屏保活（Session 0 Windows Service）。

## 快速开始

- **直接双击 `vdisplay-lite.exe`**：打开原生中文主界面并驻留系统托盘（关闭主界面自动最小化到托盘，再次运行自动唤起已有窗口）。
- **静默启动到托盘（适合开机自启）**：
  ```powershell
  vdisplay-lite --tray
  ```

## 常用 CLI 命令

```powershell
# 查看驱动、显示器、后台服务与自定义分辨率状态
vdisplay-lite status
vdisplay-lite list -a

# 一键切换场景预设（托盘/服务运行时通过命名管道 \\.\pipe\vdisplay-lite 瞬时生效）
vdisplay-lite profile tablet-ext      # 扩展副屏（右侧 1080p@60 125%）
vdisplay-lite profile debug-dual      # 多屏调试（左 1080p 竖屏 + 右 2K 150%）
vdisplay-lite profile stream-only     # 串流专用（关闭物理屏，单虚拟屏主屏）
vdisplay-lite profile desktop         # 恢复纯物理屏（无损还原高刷与缩放）

# 保存当前布局为自定义预设
vdisplay-lite profile save work-setup --desc "主屏 + 竖屏副屏"

# 独立模式下带 10 秒防黑屏确认自动回滚
vdisplay-lite profile apply debug-dual --confirm 10
```

## Sunshine / Moonlight 串流钩子配置

保持 `vdisplay-lite` 在托盘或后台服务运行，在 Sunshine 应用命令中配置：

- **启动命令（Do Command）**：`vdisplay-lite.exe profile stream-only`
- **退出命令（Undo Command）**：`vdisplay-lite.exe profile desktop`

## 全局热键配置（`%APPDATA%\vdisplay-lite\profiles.json`）

在任意预设下添加 `"hotkey": "Ctrl+Alt+1"`（支持 `Ctrl`/`Alt`/`Shift`/`Win` + `0-9`/`A-Z`/`F1-F12`），保存后在界面或托盘点击 **重载配置与热键**（或运行 `vdisplay-lite daemon reload`）即可生效。

## Session 0 后台保活服务（锁屏 / 注销不断屏）

```powershell
# 安装并启动后台服务（--elevate 自动呼出 UAC 提权）
vdisplay-lite service install --virtual 1 --start --elevate

# 查询 / 卸载服务
vdisplay-lite service status
vdisplay-lite service uninstall --elevate
```

后台服务运行期间，打开 GUI / 托盘会自动切换为**服务客户端模式**，关闭或重启界面不会导致虚拟屏掉线。

## 自定义分辨率（`HKLM\SOFTWARE\Parsec\vdd` 槽位 0~4）

```powershell
vdisplay-lite custom-mode list
vdisplay-lite custom-mode set 0 2560 1600 120 --elevate
vdisplay-lite custom-mode remove 0 --elevate
```

## 从源码构建

```powershell
./build.ps1                # Release 构建（target\release\vdisplay-lite.exe）
./build.ps1 -Cargo test    # 运行单元测试
./build.ps1 -CleanDebug    # 清理 target\debug 缓存
```
