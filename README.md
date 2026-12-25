# FerrumFlow — 纯 Rust Mihomo 代理客户端（Windows 桌面端）

100% 纯 Rust 构建（零 WebView / 零 JS / 零 Electron），采用 **Slint 原生 GPU UI + `tiny-skia` 矢量动效渲染**，核心层 `ferrum-core` 与平台解耦，为后续扩展 Android APK 预留架构边界。

## 目录结构

- `crates/ferrum-core`：Mihomo 进程管理、REST/WebSocket API 客户端、订阅下载与 YAML 合并、配置持久化、Windows 系统代理（`winreg` + `InternetSetOptionW`）与开机自启。
- `crates/ferrum-desktop`：Slint 原生桌面 UI（左侧悬浮固定主控舱 + 右侧 5 Tab 流畅工作区 + 紧贴按钮的三轨道流光星环 + 居中实时双波形 + 连接页双曲线流量图）。

## 运行方式

1. 构建并运行：
   ```powershell
   cd d:\antigravity\ferrumflow
   cargo run -p ferrum-desktop
   ```
2. 接入真实 Mihomo 内核：
   将官方 `mihomo.exe`（Clash Meta Windows 内核）放到编译产出的 `ferrum-desktop.exe` 同目录（或 `%LOCALAPPDATA%\ferrumflow\FerrumFlow\data\mihomo.exe`），重启客户端即可自动拉起内核并接管真实流量与 Windows 系统代理。未放入 `mihomo.exe` 时会自动运行在演示模式方便预览交互。
