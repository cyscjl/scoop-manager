# Scoop Manager

基于纯 Rust 与 [`DEEIX-AI/cpui`](https://github.com/DEEIX-AI/cpui) 构建的轻量级 Windows Scoop 桌面管理工具。

## 特性

- **纯 Rust 原生界面**：无 WebView / Electron 依赖，CPU 直接渲染，单文件 Release 体积约 7–8 MB。
- **极速本地扫描与高清图标**：使用 `rayon` 并行解析 Scoop 软件、Bucket 清单、磁盘占用与持久化目录，并通过 Win32 高清图标提取按当前系统 DPI 1:1 渲染应用真实图标。
- **极速全并行刷新**：采用原生 Rust 多线程并发同步 Scoop 自身、所有 Git 软件源（IPv4 优先 + 自动回退）与 `local` 源（纯 Rust 并发查 GitHub Releases API），常规刷新无需启动 PowerShell。
- **完整日常管理**：
  - **已安装**：一键「打开」GUI 主程序（支持 UAC 提权）或 CLI 终端、按软件源筛选、支持按名称/可更新/占用空间/最近更新排序、侧滑详情页（支持 `scoop hold` 版本锁定、历史旧版本一键回滚切换、打开安装目录与 `persist` 数据目录、复制命令/打开终端、创建桌面快捷方式与查看 Notes）、卸载确认弹窗（可选 `-p` 清理 `persist` 数据）。
  - **可更新**：查看待更新软件、一键全部更新与快速并行同步软件源。
  - **搜索安装**：支持本地全量 Bucket 极速搜索，以及切换 **全网在线搜索（`scoop.sh`）** 检索未添加源并一键「加源并安装」。
  - **链接安装**：粘贴 GitHub / GitLab / Gitea / Codeberg 仓库或 Releases 链接，自动识别并优先推荐 Windows x64 便携版资产、提取官方 SHA-256、生成标准 Scoop Manifest 写入 `local` 软件源并一键安装；解压后自动识别主程序 `.exe` 生成 Shim 与 GUI 开始菜单快捷方式。
  - **软件源管理 & `local` 清单管理**：查看各软件源状态、一键添加官方常用源或自定义 Git 源、内置多行 JSON 编辑器直接编辑/检测/删除 `buckets\local` 清单。
  - **清理与迁移**：统计 `cache` 下载缓存与残留旧版本占用并支持一键清理；支持一键导出含 `local` 自定义清单的完整备份包（兼容原生 `scoop export`），换机时自动对比差异一键恢复。
  - **环境体检（Checkup）**：可视化检查 Windows 长路径、开发者模式、根目录规范、`git`/`7zip`/`aria2`、Scoop Shim 完整性、GitHub Token 与 Defender 排除建议，提供一键安装或修复（含 `scoop reset`）入口。
  - **任务输出**：后台无黑框执行 Scoop 命令，实时流式输出并过滤 ANSI 转义字符；自动识别更新/清理时的运行中进程与文件占用，支持按进程树关闭占用进程、一键重试并在完成后自动重新打开应用，同时智能识别残缺 Shim 报错并给出修复指引。
- **桌面常驻与自动化**：
  - **状态栏托管（系统托盘）**：常驻 Windows 右下角托盘，支持关闭隐藏到后台、右键快捷操作与系统气泡提醒。
  - **开机自启动**：免管理员写入当前用户启动项，支持 `--minimized` 开机静默驻留托盘。
  - **检测更新与自动更新**：支持 Scoop 软件包后台定时检测与静默自动升级（自动跳过已锁定与运行中程序）；支持 Scoop Manager 自身（含 Scoop 清单更新与 GitHub Releases 校验 SHA-256 自更新）**不关闭进程就地更新并提示重启**，同时内置单实例保护，重复启动自动唤起已有窗口。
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
