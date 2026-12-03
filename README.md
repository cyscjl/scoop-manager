# Scoop Manager

基于纯 Rust 与 [`DEEIX-AI/cpui`](https://github.com/DEEIX-AI/cpui) 构建的轻量级 Windows Scoop 桌面管理工具。

## 特性

- **纯 Rust 原生界面**：无 WebView / Electron 依赖，CPU 直接渲染，单文件 Release 体积约 5–6 MB。
- **极速本地扫描**：使用 `rayon` 并行解析 Scoop 本地软件与 Bucket 清单，同时兼容 `scoop-manifest.json` / `manifest.json` 与 `scoop-install.json` / `install.json`。
- **完整日常管理**：
  - **已安装**：按软件源筛选、排序、版本更新、侧滑详情页（支持 `scoop hold` 版本锁定、打开安装目录、访问主页与查看 Notes）、卸载确认弹窗（可选 `-p` 清理 `persist` 数据）。
  - **可更新**：查看待更新软件、一键全部更新；同步软件源时联动执行 Scoop `checkver.ps1` 检查 `local` 源新版本。
  - **搜索安装**：本地全量 Bucket 快速关键词搜索与一键安装。
  - **链接安装**：粘贴 GitHub / GitLab / Gitea / Codeberg 仓库或 Releases 链接，自动识别并优先推荐 Windows x64 便携版资产、提取官方 SHA256、生成标准 Scoop Manifest 写入 `local` 软件源并一键安装；解压后自动识别主程序 `.exe` 生成 Shim 与 GUI 开始菜单快捷方式。
  - **任务输出**：后台无黑框执行 Scoop 命令，实时流式输出并过滤 ANSI 转义字符；针对 Scoop 检测到运行中进程跳过更新却返回退出码 `0` 的情况，自动校验真实版本变化并弹出「关闭占用进程并重试」提示。
- **桌面常驻与自动化**：
  - **状态栏托管（系统托盘）**：常驻 Windows 右下角托盘，支持关闭隐藏到后台、右键快捷操作与系统气泡提醒。
  - **开机自启动**：免管理员写入当前用户启动项，支持 `--minimized` 开机静默驻留托盘。
  - **检测更新与自动更新**：支持 Scoop 软件包后台定时检测与静默自动升级（自动跳过已锁定与运行中程序），并支持 Scoop Manager 自身从 GitHub Releases 校验 SHA-256 一键/自动替换重启。
  - **独立设置面板**：深色/浅色/跟随系统、5 种主题强调色、紧凑布局、Scoop 代理与 `gh_token` 配置同步等。

## 快捷键

- `Ctrl+K` / `Ctrl+F`：聚焦当前页面搜索框
- `F5` / `Ctrl+R`：重新扫描本地 Scoop 清单
- `Ctrl+J`：切换至任务输出页面
- `Ctrl+,`：打开 / 关闭软件设置面板

## 构建与运行

前置要求：Windows 10/11、Rust `1.89+`（MSVC 工具链 + Windows SDK）、已安装 Scoop。

```powershell
# 运行测试（含离屏 UI 渲染测试）
cargo test

# 构建单文件 Release 可执行程序
cargo build --release
```

编译产物位于 `target\release\scoop-manager.exe`。

## 协议与链接

- 开源协议：[MIT License](https://github.com/cyscjl/agy-colab-panel/blob/main/LICENSE)
- 友情链接：[LINUX DO](https://linux.do/) - 新的理想型社区
