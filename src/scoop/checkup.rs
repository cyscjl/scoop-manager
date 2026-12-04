use std::path::Path;

use super::runner::{find_broken_shims, is_git_shim_broken};
use crate::settings::load_scoop_cli_config;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Ok,
    Warning,
    Info,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckFixAction {
    None,
    InstallApp(String),
    ResetApp(String),
    CopyCommand(String),
    OpenUrl(String),
    OpenSettingsScoop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckupItem {
    pub id: &'static str,
    pub title: String,
    pub status: CheckStatus,
    pub detail: String,
    pub fix_label: Option<String>,
    pub fix_action: CheckFixAction,
}

#[cfg(windows)]
fn read_hklm_dword(subkey: &str, value_name: &str) -> Option<u32> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
        REG_DWORD,
    };

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    let key_w = to_wide(subkey);
    let val_w = to_wide(value_name);
    let mut hkey: HKEY = null_mut();
    unsafe {
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, key_w.as_ptr(), 0, KEY_READ, &mut hkey)
            != ERROR_SUCCESS
        {
            return None;
        }
        let mut reg_type: u32 = 0;
        let mut data: u32 = 0;
        let mut data_size: u32 = std::mem::size_of::<u32>() as u32;
        let status = RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            null(),
            &mut reg_type,
            (&mut data as *mut u32) as *mut u8,
            &mut data_size,
        );
        RegCloseKey(hkey);
        if status == ERROR_SUCCESS && reg_type == REG_DWORD {
            Some(data)
        } else {
            None
        }
    }
}

#[cfg(not(windows))]
fn read_hklm_dword(_subkey: &str, _value_name: &str) -> Option<u32> {
    None
}

fn command_available(scoop_root: &Path, exe: &str) -> bool {
    if scoop_root.join("shims").join(exe).is_file() {
        return true;
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.join(exe).is_file() {
                return true;
            }
        }
    }
    false
}

pub fn run_environment_checkup(scoop_root: &Path) -> Vec<CheckupItem> {
    let mut items = Vec::new();
    let cli_cfg = load_scoop_cli_config();

    // 1. Windows Long Paths
    let long_paths = read_hklm_dword(
        r"SYSTEM\CurrentControlSet\Control\FileSystem",
        "LongPathsEnabled",
    ) == Some(1);
    items.push(CheckupItem {
        id: "long_paths",
        title: String::from("Windows 长路径支持 (LongPathsEnabled)"),
        status: if long_paths {
            CheckStatus::Ok
        } else {
            CheckStatus::Warning
        },
        detail: if long_paths {
            String::from("已启用，支持超过 260 字符的深层目录解压。")
        } else {
            String::from("未启用，解压 Node/Rust/Python 深层目录软件包时可能报路径过长错误。")
        },
        fix_label: if long_paths {
            None
        } else {
            Some(String::from("复制管理员修复命令"))
        },
        fix_action: if long_paths {
            CheckFixAction::None
        } else {
            CheckFixAction::CopyCommand(String::from(
                "Set-ItemProperty 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\FileSystem' -Name 'LongPathsEnabled' -Value 1",
            ))
        },
    });

    // 2. Windows Developer Mode (unprivileged symlinks)
    let dev_mode = read_hklm_dword(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock",
        "AllowDevelopmentWithoutDevLicense",
    ) == Some(1);
    items.push(CheckupItem {
        id: "dev_mode",
        title: String::from("Windows 开发者模式（免管理员符号链接）"),
        status: if dev_mode {
            CheckStatus::Ok
        } else {
            CheckStatus::Info
        },
        detail: if dev_mode {
            String::from("已开启，Scoop 可在无管理员权限下直接创建符号链接。")
        } else {
            String::from("未开启，部分需要符号链接的软件包可能会退回到复制或需要提权。")
        },
        fix_label: if dev_mode {
            None
        } else {
            Some(String::from("打开系统开发者设置"))
        },
        fix_action: if dev_mode {
            CheckFixAction::None
        } else {
            CheckFixAction::OpenUrl(String::from("ms-settings:developers"))
        },
    });

    // 3. Scoop Root path sanity
    let root_str = scoop_root.display().to_string();
    let root_ok = scoop_root.is_dir()
        && !root_str.contains(' ')
        && root_str.is_ascii();
    items.push(CheckupItem {
        id: "scoop_root",
        title: String::from("Scoop 根目录路径规范"),
        status: if root_ok {
            CheckStatus::Ok
        } else {
            CheckStatus::Warning
        },
        detail: if root_ok {
            format!("当前路径 {root_str} 符合纯 ASCII 且无空格要求。")
        } else {
            format!("当前路径 {root_str} 不存在或包含空格/非 ASCII 字符，可能导致部分脚本异常。")
        },
        fix_label: None,
        fix_action: CheckFixAction::None,
    });

    // 4. Git helper & git.shim integrity
    let git_app_installed = scoop_root.join("apps").join("git").is_dir();
    let git_shim_broken = is_git_shim_broken(scoop_root);
    let has_git = git_app_installed || command_available(scoop_root, "git.exe");
    items.push(CheckupItem {
        id: "git",
        title: String::from("Git 客户端"),
        status: if has_git && !git_shim_broken {
            CheckStatus::Ok
        } else {
            CheckStatus::Warning
        },
        detail: if git_shim_broken {
            String::from(
                "检测到 shims\\git.exe 缺少配套的 git.shim（或文件不可读），会导致 scoop update 报 Cannot open shim file for read 并失败。",
            )
        } else if has_git {
            String::from("已就绪，支持并发同步 Scoop 软件源。")
        } else {
            String::from("未检测到 git.exe，无法更新或添加 Git 软件源。")
        },
        fix_label: if git_shim_broken {
            if git_app_installed {
                Some(String::from("一键修复 (scoop reset git)"))
            } else {
                Some(String::from("一键安装 git"))
            }
        } else if has_git {
            None
        } else {
            Some(String::from("一键安装 git"))
        },
        fix_action: if git_shim_broken {
            if git_app_installed {
                CheckFixAction::ResetApp(String::from("git"))
            } else {
                CheckFixAction::InstallApp(String::from("main/git"))
            }
        } else if has_git {
            CheckFixAction::None
        } else {
            CheckFixAction::InstallApp(String::from("main/git"))
        },
    });

    // 4b. Scoop shims integrity check (detect orphaned *.exe missing *.shim)
    let broken_shims = find_broken_shims(scoop_root);
    let (shim_status, shim_detail, shim_fix_label, shim_fix_action) = if broken_shims.is_empty() {
        (
            CheckStatus::Ok,
            String::from("shims 目录下的可执行入口均配有正常的 .shim 配置文件。"),
            None,
            CheckFixAction::None,
        )
    } else {
        let preview = if broken_shims.len() <= 5 {
            broken_shims.join("、")
        } else {
            format!(
                "{} 等 {} 个",
                broken_shims[..5].join("、"),
                broken_shims.len()
            )
        };
        let detail = format!(
            "检测到 {} 个残缺 Shim（缺少或无法读取 .shim 配置）：{preview}。直接调用会报 Cannot open shim file for read。",
            broken_shims.len()
        );
        if broken_shims.len() == 1
            && broken_shims[0].eq_ignore_ascii_case("git")
            && git_app_installed
        {
            (
                CheckStatus::Warning,
                detail,
                Some(String::from("一键修复 (scoop reset git)")),
                CheckFixAction::ResetApp(String::from("git")),
            )
        } else {
            (
                CheckStatus::Warning,
                detail,
                Some(String::from("复制全量修复命令")),
                CheckFixAction::CopyCommand(String::from("scoop reset *")),
            )
        }
    };
    items.push(CheckupItem {
        id: "shims_integrity",
        title: String::from("Scoop Shim 文件完整性"),
        status: shim_status,
        detail: shim_detail,
        fix_label: shim_fix_label,
        fix_action: shim_fix_action,
    });

    // 5. 7-Zip helper
    let has_7z = scoop_root.join("apps").join("7zip").is_dir() || command_available(scoop_root, "7z.exe");
    items.push(CheckupItem {
        id: "7zip",
        title: String::from("7-Zip 解压组件"),
        status: if has_7z {
            CheckStatus::Ok
        } else {
            CheckStatus::Warning
        },
        detail: if has_7z {
            String::from("已安装，可高速解压 .7z / .tar.xz / .exe 自解压包。")
        } else {
            String::from("未安装 7zip，安装大量软件源包时会失败或回退缓慢解压。")
        },
        fix_label: if has_7z {
            None
        } else {
            Some(String::from("一键安装 7zip"))
        },
        fix_action: if has_7z {
            CheckFixAction::None
        } else {
            CheckFixAction::InstallApp(String::from("main/7zip"))
        },
    });

    // 6. aria2 download accelerator
    let has_aria2 = scoop_root.join("apps").join("aria2").is_dir()
        || command_available(scoop_root, "aria2c.exe");
    items.push(CheckupItem {
        id: "aria2",
        title: String::from("aria2 多线程下载加速"),
        status: if has_aria2 && cli_cfg.aria2_enabled {
            CheckStatus::Ok
        } else {
            CheckStatus::Info
        },
        detail: if has_aria2 && cli_cfg.aria2_enabled {
            String::from("已安装并在 Scoop 配置中启用多线程下载。")
        } else if has_aria2 {
            String::from("已安装 aria2，但 Scoop 配置中尚未启用 aria2-enabled。")
        } else {
            String::from("未安装（可选）。安装后可开启多连接下载，大体积安装包提速明显。")
        },
        fix_label: if has_aria2 && cli_cfg.aria2_enabled {
            None
        } else if has_aria2 {
            Some(String::from("前往 Scoop 设置启用"))
        } else {
            Some(String::from("一键安装 aria2"))
        },
        fix_action: if has_aria2 && cli_cfg.aria2_enabled {
            CheckFixAction::None
        } else if has_aria2 {
            CheckFixAction::OpenSettingsScoop
        } else {
            CheckFixAction::InstallApp(String::from("main/aria2"))
        },
    });

    // 7. GitHub Token check
    let has_token = !cli_cfg.gh_token.trim().is_empty()
        || std::env::var("GITHUB_TOKEN")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
        || std::env::var("SCOOP_GH_TOKEN")
            .ok()
            .is_some_and(|v| !v.trim().is_empty());
    items.push(CheckupItem {
        id: "gh_token",
        title: String::from("GitHub API 令牌 (gh_token)"),
        status: if has_token {
            CheckStatus::Ok
        } else {
            CheckStatus::Info
        },
        detail: if has_token {
            String::from("已配置，GitHub API 速率上限提升至 5,000 次/小时。")
        } else {
            String::from("未配置（匿名上限 60 次/小时）。若 local 源软件较多建议在设置中填入只读 Token。")
        },
        fix_label: if has_token {
            None
        } else {
            Some(String::from("去设置中配置"))
        },
        fix_action: if has_token {
            CheckFixAction::None
        } else {
            CheckFixAction::OpenSettingsScoop
        },
    });

    // 8. Windows Defender exclusion tip
    let def_cmd = format!(
        "Add-MpPreference -ExclusionPath '{}'",
        scoop_root.display().to_string().replace('\'', "''")
    );
    items.push(CheckupItem {
        id: "defender",
        title: String::from("Windows Defender 目录排除建议"),
        status: CheckStatus::Info,
        detail: format!(
            "将 {} 加入 Defender 排除项可大幅加快解压和本地扫描速度（需管理员 PowerShell 执行）。",
            scoop_root.display()
        ),
        fix_label: Some(String::from("复制排除命令")),
        fix_action: CheckFixAction::CopyCommand(def_cmd),
    });

    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scoop::scanner::resolve_scoop_root;

    #[test]
    fn checkup_returns_all_core_diagnostics() {
        let root = resolve_scoop_root();
        let items = run_environment_checkup(&root);
        assert!(items.len() >= 9);
        assert!(items.iter().any(|i| i.id == "long_paths"));
        assert!(items.iter().any(|i| i.id == "git"));
        assert!(items.iter().any(|i| i.id == "shims_integrity"));
        assert!(items.iter().any(|i| i.id == "7zip"));
    }

    #[test]
    fn checkup_flags_broken_git_shim_with_reset_fix() {
        let base = std::env::temp_dir().join(format!(
            "scoop_mgr_checkup_shim_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("shims")).unwrap();
        std::fs::create_dir_all(base.join("apps").join("git").join("current")).unwrap();
        std::fs::write(base.join("shims").join("git.exe"), b"shim").unwrap();

        let items = run_environment_checkup(&base);
        let git_item = items.iter().find(|i| i.id == "git").unwrap();
        assert_eq!(git_item.status, CheckStatus::Warning);
        assert_eq!(git_item.fix_action, CheckFixAction::ResetApp(String::from("git")));

        let shim_item = items.iter().find(|i| i.id == "shims_integrity").unwrap();
        assert_eq!(shim_item.status, CheckStatus::Warning);
        assert_eq!(shim_item.fix_action, CheckFixAction::ResetApp(String::from("git")));

        let _ = std::fs::remove_dir_all(&base);
    }
}
