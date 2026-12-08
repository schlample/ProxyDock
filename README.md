# ProxyDock

轻量、单文件的 Windows 进程级代理注入启动台（Proxy Injection Launcher），基于 **Rust (`tao` + `wry` 原生 WebView2)** 构建。

ProxyDock 允许你为每个桌面应用单独指定代理节点并按需启动，**不修改 Windows 系统代理、不污染全局环境变量、不需要开启全局 TUN**，启动后的子进程独立运行，关闭启动台也不受影响。

## 核心特性

- **进程级精准代理注入**：仅对通过 ProxyDock 启动的目标子进程注入代理配置，不影响本机其他软件。
- **多种应用形态支持**：支持本地 `.exe`、`.lnk` 快捷方式以及已安装的 Microsoft Store (Appx / MSIX) 桌面应用，自动提取 96×96 原生图标。
- **三种注入模式**：
  - **环境变量模式**：注入 `HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY`、`WS_PROXY`、`WSS_PROXY`、`NO_PROXY` 与 `NODE_USE_ENV_PROXY=1`。
  - **Chromium / Electron 模式**：在环境变量基础上，自动附加 `--proxy-server` 与 `--proxy-bypass-list` 启动参数。
  - **WebView2 模式**：额外注入 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` 环境变量。
- **本地回环直连保护**：默认在 `NO_PROXY` 中合并保留 `localhost,127.0.0.1,::1,[::1],127.0.0.0/8`，保障本机回环服务直连。
- **多代理节点与单应用绑定**：支持管理多个本地/局域网 HTTP 代理节点、一键测速切换默认代理，以及为单个应用独立绑定固定代理节点。
- **进程预检与优雅重启**：启动前自动校验路径、同名运行中进程与代理端口 TCP 可达性；支持向运行中应用发送正常关闭请求后重新带代理拉起。
- **Squirrel / Electron 路径自愈**：检测到目标应用自动升级导致版本目录变更（如 `app-x.y.z`）时，支持一键修复对齐新版可执行文件路径。
- **磨砂主题与自定义壁纸**：内置「凝脂浅色」与「曜石暗色」双主题，支持自由选择本地 `.png` / `.jpg` / `.jpeg` / `.webp` / `.bmp` 壁纸并实时调节透光度与模糊度。

## 数据存储位置

- 配置文件：`%LOCALAPPDATA%\ProxyLauncher\config.json`
- 启动日志：`%LOCALAPPDATA%\ProxyLauncher\launch.log`
- 运行时解压的 WebView2 Loader：`%LOCALAPPDATA%\ProxyLauncher\bin\WebView2Loader.dll`

## 环境要求

- Windows 10 / Windows 11（64 位）
- 系统已安装 [Microsoft Edge WebView2 Runtime](https://developer.microsoft.com/en-us/microsoft-edge/webview2/)（Windows 11 默认自带）
- 构建环境：Rust Toolchain（`stable-x86_64-pc-windows-msvc`）

## 从源码构建

```powershell
cargo build --release
```

编译产物位于 `target\release\ProxyLauncher.exe`，为独立无外部依赖的单文件可执行程序（内嵌图标与 `WebView2Loader.dll`）。

## 自动发布

仓库已配置 GitHub Actions（[`.github/workflows/release.yml`](.github/workflows/release.yml)）：
- 推送 `main` 或发起 PR 时自动执行 Windows 构建检查。
- 推送形如 `v2.4.0` 的标签时，自动编译 Release 单文件可执行程序并发布到 GitHub Releases。

## License

本项目基于 [MIT License](LICENSE) 开源。
