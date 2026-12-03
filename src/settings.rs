use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use cpui::{Appearance, Color};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppAppearance {
    System,
    Dark,
    Light,
}

impl Default for AppAppearance {
    fn default() -> Self {
        Self::Dark
    }
}

impl AppAppearance {
    pub fn to_cpui(self) -> Appearance {
        match self {
            AppAppearance::System => Appearance::System,
            AppAppearance::Dark => Appearance::Dark,
            AppAppearance::Light => Appearance::Light,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccentPreset {
    Blue,
    Green,
    Purple,
    Amber,
    Rose,
}

impl Default for AccentPreset {
    fn default() -> Self {
        Self::Blue
    }
}

impl AccentPreset {
    pub fn color(self) -> Color {
        match self {
            AccentPreset::Blue => Color::hex(0x4c8bf5),
            AccentPreset::Green => Color::hex(0x22c55e),
            AccentPreset::Purple => Color::hex(0x8b5cf6),
            AccentPreset::Amber => Color::hex(0xf59e0b),
            AccentPreset::Rose => Color::hex(0xf43f5e),
        }
    }

    pub fn light_color(self) -> Color {
        match self {
            AccentPreset::Blue => Color::hex(0x3b82f6),
            AccentPreset::Green => Color::hex(0x16a34a),
            AccentPreset::Purple => Color::hex(0x7c3aed),
            AccentPreset::Amber => Color::hex(0xd97706),
            AccentPreset::Rose => Color::hex(0xe11d48),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub appearance: AppAppearance,
    pub accent: AccentPreset,
    pub compact: bool,
    pub enable_motion: bool,

    pub scoop_root_override: String,
    pub sync_local_on_refresh: bool,
    pub auto_cleanup_after_update: bool,

    pub default_purge_uninstall: bool,
    pub default_logs_newest_first: bool,
    pub auto_open_tasks_on_run: bool,

    pub default_auto_shim: bool,
    pub default_autoupdate: bool,

    pub enable_tray: bool,
    pub close_to_tray: bool,

    pub launch_at_startup: bool,
    pub start_minimized_to_tray: bool,

    pub auto_check_scoop_updates: bool,
    pub scoop_check_interval_mins: u32,
    pub auto_update_scoop_packages: bool,

    pub auto_check_app_updates: bool,
    pub auto_install_app_updates: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            appearance: AppAppearance::Dark,
            accent: AccentPreset::Blue,
            compact: false,
            enable_motion: true,
            scoop_root_override: String::new(),
            sync_local_on_refresh: true,
            auto_cleanup_after_update: false,
            default_purge_uninstall: false,
            default_logs_newest_first: false,
            auto_open_tasks_on_run: false,
            default_auto_shim: true,
            default_autoupdate: true,
            enable_tray: true,
            close_to_tray: true,
            launch_at_startup: false,
            start_minimized_to_tray: true,
            auto_check_scoop_updates: true,
            scoop_check_interval_mins: 360,
            auto_update_scoop_packages: false,
            auto_check_app_updates: true,
            auto_install_app_updates: false,
        }
    }
}

pub fn settings_dir() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(appdata).join("scoop-manager");
    }
    if let Some(home) = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
    {
        return PathBuf::from(home).join(".config").join("scoop-manager");
    }
    PathBuf::from(".")
}

pub fn settings_file_path() -> PathBuf {
    settings_dir().join("settings.json")
}

pub fn load_app_settings() -> AppSettings {
    let path = settings_file_path();
    let Ok(raw) = fs::read_to_string(path) else {
        return AppSettings::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn save_app_settings(settings: &AppSettings) -> Result<(), String> {
    let dir = settings_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("无法创建设置目录: {e}"))?;
    let json =
        serde_json::to_string_pretty(settings).map_err(|e| format!("序列化设置失败: {e}"))?;
    fs::write(settings_file_path(), json).map_err(|e| format!("保存设置失败: {e}"))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScoopCliConfig {
    pub proxy: String,
    pub gh_token: String,
    pub aria2_enabled: bool,
    pub ignore_running_processes: bool,
    pub scoop_repo: String,
    pub scoop_branch: String,
}

pub fn scoop_config_path() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".config").join("scoop").join("config.json"))
}

pub fn load_scoop_cli_config() -> ScoopCliConfig {
    let Some(path) = scoop_config_path() else {
        return ScoopCliConfig::default();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return ScoopCliConfig::default();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return ScoopCliConfig::default();
    };

    ScoopCliConfig {
        proxy: val
            .get("proxy")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned(),
        gh_token: val
            .get("gh_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned(),
        aria2_enabled: val
            .get("aria2-enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        ignore_running_processes: val
            .get("ignore_running_processes")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        scoop_repo: val
            .get("scoop_repo")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned(),
        scoop_branch: val
            .get("scoop_branch")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned(),
    }
}

pub fn save_scoop_cli_config(cfg: &ScoopCliConfig) -> Result<(), String> {
    let path = scoop_config_path().ok_or_else(|| String::from("无法定位 Scoop 配置路径"))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("无法创建 Scoop 配置目录: {e}"))?;
    }

    let mut obj: Map<String, Value> = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    let proxy_trimmed = cfg.proxy.trim();
    if proxy_trimmed.is_empty() {
        obj.remove("proxy");
    } else {
        obj.insert("proxy".into(), Value::String(proxy_trimmed.to_owned()));
    }

    let token_trimmed = cfg.gh_token.trim();
    if token_trimmed.is_empty() {
        obj.remove("gh_token");
    } else {
        obj.insert("gh_token".into(), Value::String(token_trimmed.to_owned()));
    }

    if cfg.aria2_enabled {
        obj.insert("aria2-enabled".into(), Value::Bool(true));
    } else {
        obj.remove("aria2-enabled");
    }

    if cfg.ignore_running_processes {
        obj.insert("ignore_running_processes".into(), Value::Bool(true));
    } else {
        obj.remove("ignore_running_processes");
    }

    let json = serde_json::to_string_pretty(&Value::Object(obj))
        .map_err(|e| format!("序列化 Scoop 配置失败: {e}"))?;
    fs::write(&path, json).map_err(|e| format!("写入 Scoop 配置失败: {e}"))
}

pub fn detect_windows_system_proxy() -> Option<String> {
    let mut cmd = Command::new("reg.exe");
    cmd.args([
        "query",
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
        "/v",
        "ProxyServer",
    ]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if line.contains("ProxyServer") && line.contains("REG_SZ") {
            let val = line.split("REG_SZ").nth(1)?.trim();
            if !val.is_empty() {
                return Some(val.to_owned());
            }
        }
    }
    None
}

pub fn format_startup_command(exe_path: &Path, minimized: bool) -> String {
    if minimized {
        format!("\"{}\" --minimized", exe_path.display())
    } else {
        format!("\"{}\"", exe_path.display())
    }
}

#[cfg(windows)]
mod startup_win {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ,
    };

    use super::format_startup_command;

    const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const RUN_VALUE_NAME: &str = "ScoopManager";

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    pub fn is_enabled() -> bool {
        let subkey = to_wide_null(RUN_KEY_PATH);
        let value_name = to_wide_null(RUN_VALUE_NAME);
        let mut hkey: HKEY = null_mut();
        unsafe {
            if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey)
                != ERROR_SUCCESS
            {
                return false;
            }
            let mut data_size: u32 = 0;
            let status = RegQueryValueExW(
                hkey,
                value_name.as_ptr(),
                null(),
                null_mut(),
                null_mut(),
                &mut data_size,
            );
            RegCloseKey(hkey);
            status == ERROR_SUCCESS && data_size > 2
        }
    }

    pub fn set_enabled(enabled: bool, minimized: bool) -> Result<(), String> {
        let subkey = to_wide_null(RUN_KEY_PATH);
        let value_name = to_wide_null(RUN_VALUE_NAME);

        if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("无法获取当前程序路径: {e}"))?;
            let cmd = format_startup_command(Path::new(&exe), minimized);
            let wide_cmd = to_wide_null(&cmd);
            let mut hkey: HKEY = null_mut();
            unsafe {
                let open_status = RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                    0,
                    null(),
                    0,
                    KEY_SET_VALUE,
                    null(),
                    &mut hkey,
                    null_mut(),
                );
                if open_status != ERROR_SUCCESS {
                    return Err(format!(
                        "无法打开 Windows 启动项注册表键 (错误码 {open_status})"
                    ));
                }
                let byte_len = (wide_cmd.len() * std::mem::size_of::<u16>()) as u32;
                let set_status = RegSetValueExW(
                    hkey,
                    value_name.as_ptr(),
                    0,
                    REG_SZ,
                    wide_cmd.as_ptr() as *const u8,
                    byte_len,
                );
                RegCloseKey(hkey);
                if set_status != ERROR_SUCCESS {
                    return Err(format!("写入开机自启动项失败 (错误码 {set_status})"));
                }
            }
            Ok(())
        } else {
            let mut hkey: HKEY = null_mut();
            unsafe {
                let open_status = RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                    0,
                    KEY_SET_VALUE,
                    &mut hkey,
                );
                if open_status == ERROR_FILE_NOT_FOUND {
                    return Ok(());
                }
                if open_status != ERROR_SUCCESS {
                    return Err(format!(
                        "无法打开 Windows 启动项注册表键 (错误码 {open_status})"
                    ));
                }
                let del_status = RegDeleteValueW(hkey, value_name.as_ptr());
                RegCloseKey(hkey);
                if del_status == ERROR_SUCCESS || del_status == ERROR_FILE_NOT_FOUND {
                    Ok(())
                } else {
                    Err(format!("移除开机自启动项失败 (错误码 {del_status})"))
                }
            }
        }
    }
}

pub fn is_startup_enabled() -> bool {
    #[cfg(windows)]
    {
        startup_win::is_enabled()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn set_startup_enabled(enabled: bool, minimized: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        startup_win::set_enabled(enabled, minimized)
    }
    #[cfg(not(windows))]
    {
        let _ = (enabled, minimized);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_serialization() {
        let mut s = AppSettings::default();
        s.appearance = AppAppearance::System;
        s.accent = AccentPreset::Purple;
        s.compact = true;
        s.auto_cleanup_after_update = true;
        s.launch_at_startup = true;
        s.start_minimized_to_tray = false;
        let json = serde_json::to_string(&s).unwrap();
        let back: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(s, back);
    }

    #[test]
    fn startup_command_formatting() {
        let exe = Path::new(r"D:\Program Files\Scoop Manager\scoop-manager.exe");
        assert_eq!(
            format_startup_command(exe, true),
            r#""D:\Program Files\Scoop Manager\scoop-manager.exe" --minimized"#
        );
        assert_eq!(
            format_startup_command(exe, false),
            r#""D:\Program Files\Scoop Manager\scoop-manager.exe""#
        );
    }

    #[test]
    fn loads_real_scoop_cli_config_without_error() {
        let cfg = load_scoop_cli_config();
        // Even on fresh environments this returns a valid struct
        assert!(cfg.scoop_branch.is_empty() || cfg.scoop_branch.len() < 64);
    }
}
