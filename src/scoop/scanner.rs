use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use cpui::Bitmap;
use rayon::prelude::*;

use super::models::{
    BucketApp, BucketDetail, CacheStats, CachedBucketEntry, InstalledApp, OldVersionEntry,
    RawInstallMeta, RawInstalledManifest, RawManifest, ScoopSnapshot,
};
use super::release_parser::is_gui_executable;
use crate::icon::extract_exe_icon_bitmap;

pub struct KnownBucketInfo {
    pub name: &'static str,
    pub description: &'static str,
}

pub const KNOWN_BUCKETS: &[KnownBucketInfo] = &[
    KnownBucketInfo {
        name: "main",
        description: "Scoop 官方主软件源（常用命令行工具与运行时）",
    },
    KnownBucketInfo {
        name: "extras",
        description: "官方扩展软件源（桌面 GUI 软件与丰富工具生态）",
    },
    KnownBucketInfo {
        name: "versions",
        description: "历史版本与多版本并存（Node / Python / JDK 等）",
    },
    KnownBucketInfo {
        name: "nerd-fonts",
        description: "Nerd Fonts 编程等宽与图标字体集合",
    },
    KnownBucketInfo {
        name: "java",
        description: "OpenJDK / Adoptium / GraalVM / Zulu 等 Java 运行时",
    },
    KnownBucketInfo {
        name: "games",
        description: "开源游戏、启动器与模拟器工具",
    },
    KnownBucketInfo {
        name: "nonportable",
        description: "需要系统级安装或管理员权限的非便携软件",
    },
    KnownBucketInfo {
        name: "php",
        description: "PHP 解释器各版本与扩展",
    },
];

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn dir_size_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_file() {
            total = total.saturating_add(meta.len());
        } else if meta.is_dir() {
            // Avoid recursing through Windows junctions/symlinks to prevent double counting
            let Ok(sym_meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if !sym_meta.file_type().is_symlink() {
                total = total.saturating_add(dir_size_bytes(&entry.path()));
            }
        }
    }
    total
}

fn read_git_origin_url(repo_dir: &Path) -> Option<String> {
    let cfg_path = repo_dir.join(".git").join("config");
    let raw = fs::read_to_string(cfg_path).ok()?;
    let mut in_origin = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_origin = trimmed.eq_ignore_ascii_case("[remote \"origin\"]");
            continue;
        }
        if in_origin {
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim().eq_ignore_ascii_case("url") {
                    let url = v.trim();
                    if !url.is_empty() {
                        return Some(url.to_owned());
                    }
                }
            }
        }
    }
    None
}

fn format_unix_epoch_local(secs: i64) -> String {
    // Convert UTC epoch seconds to civil date/time (offset by local timezone on Windows)
    let offset_secs = local_utc_offset_secs();
    let adjusted = secs + offset_secs;
    let days = adjusted.div_euclid(86_400);
    let rem = adjusted.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;

    // Civil from days (Howard Hinnant algorithm)
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02}")
}

#[cfg(windows)]
fn local_utc_offset_secs() -> i64 {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTimeWin {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    extern "system" {
        fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
        fn GetSystemTime(lp_system_time: *mut SystemTimeWin);
    }
    fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
        let y = year - if month <= 2 { 1 } else { 0 };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = y - era * 400;
        let m = month + if month > 2 { -3 } else { 9 };
        let doy = (153 * m + 2) / 5 + day - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }
    let mut local = SystemTimeWin::default();
    let mut utc = SystemTimeWin::default();
    unsafe {
        GetLocalTime(&mut local);
        GetSystemTime(&mut utc);
    }
    let l = days_from_civil(local.year as i64, local.month as i64, local.day as i64) * 86_400
        + local.hour as i64 * 3600
        + local.minute as i64 * 60
        + local.second as i64;
    let u = days_from_civil(utc.year as i64, utc.month as i64, utc.day as i64) * 86_400
        + utc.hour as i64 * 3600
        + utc.minute as i64 * 60
        + utc.second as i64;
    let diff = l - u;
    ((diff + if diff >= 0 { 30 } else { -30 }) / 60) * 60
}

#[cfg(not(windows))]
fn local_utc_offset_secs() -> i64 {
    0
}

fn path_mtime_label(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(format_unix_epoch_local(dur.as_secs() as i64))
}

fn scan_cache(scoop_root: &Path) -> CacheStats {
    let cache_dir = scoop_root.join("cache");
    let Ok(entries) = fs::read_dir(&cache_dir) else {
        return CacheStats::default();
    };
    let mut stats = CacheStats::default();
    for entry in entries.flatten() {
        if let Ok(meta) = entry.metadata() {
            if meta.is_file() {
                stats.file_count += 1;
                stats.total_bytes = stats.total_bytes.saturating_add(meta.len());
            }
        }
    }
    stats
}

fn scan_old_versions(scoop_root: &Path, installed: &[InstalledApp]) -> Vec<OldVersionEntry> {
    let apps_dir = scoop_root.join("apps");
    let mut entries: Vec<OldVersionEntry> = installed
        .par_iter()
        .filter(|app| !app.other_versions.is_empty())
        .map(|app| {
            let app_dir = apps_dir.join(&app.name);
            let total_bytes: u64 = app
                .other_versions
                .iter()
                .map(|ver| dir_size_bytes(&app_dir.join(ver)))
                .sum();
            OldVersionEntry {
                app_name: app.name.clone(),
                versions: app.other_versions.clone(),
                total_bytes,
            }
        })
        .collect();
    entries.sort_by(|a, b| {
        b.total_bytes
            .cmp(&a.total_bytes)
            .then_with(|| a.app_name.to_ascii_lowercase().cmp(&b.app_name.to_ascii_lowercase()))
    });
    entries
}

const POPULAR_PACKAGES: &[&str] = &[
    "7zip",
    "git",
    "ripgrep",
    "fd",
    "fzf",
    "bat",
    "jq",
    "uv",
    "rustup",
    "nodejs-lts",
    "python",
    "go",
    "cmake",
    "ffmpeg",
    "aria2",
    "gh",
    "lazygit",
    "neovim",
    "vscode",
    "fastfetch",
    "starship",
    "wget",
    "curl",
];

fn user_profile_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn read_scoop_user_config() -> Option<serde_json::Value> {
    let profile = user_profile_dir()?;
    let cfg_path = profile.join(".config").join("scoop").join("config.json");
    let raw = fs::read_to_string(cfg_path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn resolve_scoop_root() -> PathBuf {
    if let Some(val) = std::env::var_os("SCOOP") {
        let p = PathBuf::from(val);
        if !p.as_os_str().is_empty() && p.exists() {
            return p;
        }
    }

    if let Some(cfg) = read_scoop_user_config() {
        if let Some(root) = cfg.get("root_path").and_then(|v| v.as_str()) {
            let p = PathBuf::from(root);
            if p.exists() {
                return p;
            }
        }
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.join("scoop.ps1").exists() || dir.join("scoop.cmd").exists() {
                if let Some(parent) = dir.parent() {
                    if parent.join("apps").exists() || parent.join("buckets").exists() {
                        return parent.to_path_buf();
                    }
                }
            }
        }
    }

    user_profile_dir()
        .map(|p| p.join("scoop"))
        .unwrap_or_else(|| PathBuf::from(r"C:\scoop"))
}

pub fn read_last_update() -> Option<String> {
    let cfg = read_scoop_user_config()?;
    let raw = cfg.get("last_update").and_then(|v| v.as_str())?;
    Some(format_iso_timestamp(raw))
}

fn format_iso_timestamp(raw: &str) -> String {
    if let Some((date, rest)) = raw.split_once('T') {
        let hm = rest.get(..5).unwrap_or(rest);
        return format!("{date} {hm}");
    }
    raw.to_owned()
}

fn collect_json_files(dir: &Path, skip_root_meta: bool, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if skip_root_meta {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if matches!(
                    name.to_ascii_lowercase().as_str(),
                    "schema.json" | "package.json" | "buckets.json"
                ) {
                    continue;
                }
            }
        }
        if path.is_file() {
            out.push(path);
        }
    }
}

pub fn scan_buckets(scoop_root: &Path) -> (Vec<String>, Vec<BucketDetail>, Vec<CachedBucketEntry>) {
    let buckets_dir = scoop_root.join("buckets");
    let Ok(dir_entries) = fs::read_dir(&buckets_dir) else {
        return (Vec::new(), Vec::new(), Vec::new());
    };

    let mut bucket_names = Vec::new();
    let mut bucket_details = Vec::new();
    let mut manifest_files: Vec<(String, PathBuf)> = Vec::new();

    for entry in dir_entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(bucket_name) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        if bucket_name.starts_with('.') {
            continue;
        }
        bucket_names.push(bucket_name.clone());

        let nested = path.join("bucket");
        let mut files = Vec::new();
        if nested.is_dir() {
            collect_json_files(&nested, false, &mut files);
        } else {
            collect_json_files(&path, true, &mut files);
        }
        let manifest_count = files.len();
        for file in files {
            manifest_files.push((bucket_name.clone(), file));
        }

        let is_git = path.join(".git").exists();
        let remote_url = if is_git {
            read_git_origin_url(&path)
        } else {
            None
        };
        let updated_at = if is_git {
            path_mtime_label(&path.join(".git").join("FETCH_HEAD"))
                .or_else(|| path_mtime_label(&path.join(".git").join("logs").join("HEAD")))
                .or_else(|| path_mtime_label(&path))
        } else {
            path_mtime_label(&nested).or_else(|| path_mtime_label(&path))
        };

        bucket_details.push(BucketDetail {
            name: bucket_name,
            path,
            remote_url,
            is_git,
            manifest_count,
            updated_at,
        });
    }

    bucket_names.sort_by_key(|b| b.to_ascii_lowercase());
    bucket_details.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));

    let mut entries: Vec<CachedBucketEntry> = manifest_files
        .into_par_iter()
        .filter_map(|(bucket, path)| {
            let name = path.file_stem()?.to_str()?.to_owned();
            let raw = fs::read_to_string(&path).ok()?;
            let parsed: RawManifest = serde_json::from_str(&raw).ok()?;
            let version = parsed.version?.trim().to_owned();
            if version.is_empty() {
                return None;
            }
            let description = parsed
                .description
                .map(|d| d.into_joined(" "))
                .unwrap_or_default();
            let name_lower = name.to_ascii_lowercase();
            let desc_lower = description.to_ascii_lowercase();
            let homepage = parsed.homepage.filter(|s| !s.trim().is_empty());
            let license = parsed.license.and_then(|l| l.into_label());

            Some(CachedBucketEntry {
                name,
                name_lower,
                version,
                bucket,
                description,
                desc_lower,
                homepage,
                license,
            })
        })
        .collect();

    entries.sort_by(|a, b| {
        a.name_lower
            .cmp(&b.name_lower)
            .then_with(|| a.bucket.cmp(&b.bucket))
    });

    (bucket_names, bucket_details, entries)
}

#[derive(Debug, PartialEq, Eq)]
enum VerToken<'a> {
    Num(u64),
    Text(&'a str),
}

fn tokenize_version(v: &str) -> Vec<VerToken<'_>> {
    v.split(['.', '-', '_', '+'])
        .filter(|s| !s.is_empty())
        .map(|part| {
            if let Ok(num) = part.parse::<u64>() {
                VerToken::Num(num)
            } else {
                VerToken::Text(part)
            }
        })
        .collect()
}

pub fn is_version_newer(candidate: &str, current: &str) -> bool {
    let cand_trim = candidate.trim();
    let curr_trim = current.trim();
    if cand_trim.is_empty() || cand_trim == curr_trim {
        return false;
    }
    if curr_trim.eq_ignore_ascii_case("nightly") || cand_trim.eq_ignore_ascii_case("nightly") {
        return cand_trim != curr_trim;
    }

    let a = tokenize_version(cand_trim);
    let b = tokenize_version(curr_trim);
    let max_len = a.len().max(b.len());

    for i in 0..max_len {
        let ta = a.get(i);
        let tb = b.get(i);
        match (ta, tb) {
            (Some(VerToken::Num(na)), Some(VerToken::Num(nb))) => {
                if na != nb {
                    return na > nb;
                }
            }
            (Some(VerToken::Num(_)), None) => return true,
            (None, Some(VerToken::Num(_))) => return false,
            (Some(VerToken::Text(sa)), Some(VerToken::Text(sb))) => {
                if !sa.eq_ignore_ascii_case(sb) {
                    return sa.to_ascii_lowercase() > sb.to_ascii_lowercase();
                }
            }
            (Some(VerToken::Num(_)), Some(VerToken::Text(_))) => return true,
            (Some(VerToken::Text(_)), Some(VerToken::Num(_))) => return false,
            (Some(_), None) => return true,
            (None, Some(_)) => return false,
            (None, None) => {}
        }
    }
    false
}

fn read_first_existing_json<T: serde::de::DeserializeOwned>(dir: &Path, names: &[&str]) -> Option<T> {
    for name in names {
        let p = dir.join(name);
        if p.is_file() {
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(parsed) = serde_json::from_str(&raw) {
                    return Some(parsed);
                }
            }
        }
    }
    None
}

fn resolve_exe_in_dir(active_dir: &Path, raw_rel: &str) -> Option<PathBuf> {
    let trimmed = raw_rel.trim();
    if trimmed.is_empty() || !trimmed.to_ascii_lowercase().ends_with(".exe") {
        return None;
    }
    let normalized = trimmed.replace('/', "\\");
    let candidate = active_dir.join(normalized);
    if !candidate.is_file() {
        return None;
    }
    let fname = candidate
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if fname.contains("uninstall") || fname.contains("unins000") {
        return None;
    }
    Some(candidate)
}

fn extract_shortcut_candidates(val: &serde_json::Value) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let Some(arr) = val.as_array() else {
        return out;
    };
    if arr.first().is_some_and(|v| v.is_string()) {
        if let Some(target) = arr.first().and_then(|v| v.as_str()) {
            let args = arr
                .get(2)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            out.push((target.to_owned(), args));
        }
        return out;
    }
    for entry in arr {
        if let Some(tuple) = entry.as_array() {
            if let Some(target) = tuple.first().and_then(|v| v.as_str()) {
                let args = tuple
                    .get(2)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                out.push((target.to_owned(), args));
            }
        }
    }
    out
}

fn extract_bin_candidates(val: &serde_json::Value) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    match val {
        serde_json::Value::String(s) => out.push((s.clone(), None)),
        serde_json::Value::Array(arr) => {
            for item in arr {
                match item {
                    serde_json::Value::String(s) => out.push((s.clone(), None)),
                    serde_json::Value::Array(tuple) => {
                        if let Some(target) = tuple.first().and_then(|v| v.as_str()) {
                            let args = tuple
                                .get(2)
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned);
                            out.push((target.to_owned(), args));
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    out
}

fn arch_section<'a>(
    manifest: &'a RawInstalledManifest,
    preferred_arch: Option<&str>,
) -> Option<&'a serde_json::Value> {
    let arch_obj = manifest.architecture.as_ref()?.as_object()?;
    if let Some(pref) = preferred_arch {
        if let Some(sec) = arch_obj.get(pref) {
            return Some(sec);
        }
    }
    for key in ["64bit", "arm64", "32bit"] {
        if let Some(sec) = arch_obj.get(key) {
            return Some(sec);
        }
    }
    None
}

fn collect_gui_exes(dir: &Path, depth: u8, out: &mut Vec<(PathBuf, u64, u8)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if path.is_file() {
            let lower = fname.to_ascii_lowercase();
            if lower.ends_with(".exe") {
                let skip = [
                    "uninstall",
                    "unins000",
                    "crashpad",
                    "updater",
                    "elevate",
                    "conpty",
                    "openconsole",
                    "-init",
                ]
                .iter()
                .any(|bad| lower.contains(bad));
                if !skip && is_gui_executable(&path) {
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    out.push((path, size, depth));
                }
            }
        } else if path.is_dir() && depth < 2 {
            collect_gui_exes(&path, depth + 1, out);
        }
    }
}

fn resolve_launch_target(
    active_dir: &Path,
    app_name: &str,
    manifest: &RawInstalledManifest,
    preferred_arch: Option<&str>,
) -> (Option<PathBuf>, Option<String>) {
    let arch_sec = arch_section(manifest, preferred_arch);

    // 1. Prefer manifest shortcuts (e.g. 7zFM.exe for 7zip, git-bash.exe for git)
    let mut shortcut_items = Vec::new();
    if let Some(ref sc) = manifest.shortcuts {
        shortcut_items.extend(extract_shortcut_candidates(sc));
    }
    if let Some(sc) = arch_sec.and_then(|s| s.get("shortcuts")) {
        shortcut_items.extend(extract_shortcut_candidates(sc));
    }
    for (rel, args) in shortcut_items {
        if let Some(exe) = resolve_exe_in_dir(active_dir, &rel) {
            return (Some(exe), args);
        }
    }

    // 2. Next check manifest bin entries, accepting GUI executables
    let mut bin_items = Vec::new();
    if let Some(ref bin) = manifest.bin {
        bin_items.extend(extract_bin_candidates(bin));
    }
    if let Some(bin) = arch_sec.and_then(|s| s.get("bin")) {
        bin_items.extend(extract_bin_candidates(bin));
    }
    let resolved_bins: Vec<(PathBuf, Option<String>)> = bin_items
        .into_iter()
        .filter_map(|(rel, args)| resolve_exe_in_dir(active_dir, &rel).map(|p| (p, args)))
        .collect();

    if !resolved_bins.is_empty() {
        let app_lower = app_name.to_ascii_lowercase();
        if let Some((exe, args)) = resolved_bins.iter().find(|(p, _)| {
            p.file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(&app_lower))
                && is_gui_executable(p)
        }) {
            return (Some(exe.clone()), args.clone());
        }
        if let Some((first_exe, first_args)) = resolved_bins.first() {
            if is_gui_executable(first_exe) {
                return (Some(first_exe.clone()), first_args.clone());
            }
        }
        return (None, None);
    }

    // 3. Fallback: scan directory for GUI executables when neither shortcuts nor bin exist
    let mut gui_exes = Vec::new();
    collect_gui_exes(active_dir, 1, &mut gui_exes);
    if gui_exes.is_empty() {
        return (None, None);
    }
    let app_lower = app_name.to_ascii_lowercase();
    gui_exes.sort_by(|a, b| {
        let score = |item: &(PathBuf, u64, u8)| -> (u32, u64) {
            let stem = item
                .0
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let mut s = 0u32;
            if stem == app_lower {
                s += 100;
            } else if stem.contains(&app_lower) {
                s += 60;
            }
            if item.2 == 1 {
                s += 20;
            }
            (s, item.1)
        };
        score(b).cmp(&score(a))
    });
    (gui_exes.into_iter().next().map(|(p, _, _)| p), None)
}

fn extract_shim_names(manifest: &RawInstalledManifest, preferred_arch: Option<&str>) -> Vec<String> {
    let mut raw_values = Vec::new();
    if let Some(ref b) = manifest.bin {
        raw_values.push(b);
    }
    if let Some(b) = arch_section(manifest, preferred_arch).and_then(|s| s.get("bin")) {
        raw_values.push(b);
    }

    let mut names = Vec::new();
    let mut push_unique = |candidate: &str| {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return;
        }
        let clean = trimmed
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(trimmed);
        let stem = Path::new(clean)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(clean)
            .trim();
        if !stem.is_empty() && !names.iter().any(|n: &String| n.eq_ignore_ascii_case(stem)) {
            names.push(stem.to_owned());
        }
    };

    for val in raw_values {
        match val {
            serde_json::Value::String(s) => push_unique(s),
            serde_json::Value::Array(arr) => {
                for item in arr {
                    match item {
                        serde_json::Value::String(s) => push_unique(s),
                        serde_json::Value::Array(tuple) => {
                            if let Some(alias) = tuple.get(1).and_then(|v| v.as_str()) {
                                push_unique(alias);
                            } else if let Some(target) = tuple.first().and_then(|v| v.as_str()) {
                                push_unique(target);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    names
}

fn path_mtime_epoch(path: &Path) -> Option<u64> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

pub fn scan_installed(scoop_root: &Path, bucket_index: &[CachedBucketEntry]) -> Vec<InstalledApp> {
    let apps_dir = scoop_root.join("apps");
    let persist_root = scoop_root.join("persist");
    let Ok(dir_entries) = fs::read_dir(&apps_dir) else {
        return Vec::new();
    };

    let mut by_name: HashMap<&str, Vec<&CachedBucketEntry>> = HashMap::new();
    for entry in bucket_index {
        by_name.entry(entry.name_lower.as_str()).or_default().push(entry);
    }

    let app_dirs: Vec<(String, PathBuf)> = dir_entries
        .flatten()
        .filter_map(|entry| {
            let app_dir = entry.path();
            if !app_dir.is_dir() {
                return None;
            }
            let name = app_dir.file_name()?.to_str()?.to_owned();
            if name.eq_ignore_ascii_case("scoop") || name.starts_with('.') {
                return None;
            }
            Some((name, app_dir))
        })
        .collect();

    let mut apps: Vec<InstalledApp> = app_dirs
        .into_par_iter()
        .map(|(name, app_dir)| {
            let mut version_dirs = Vec::new();
            if let Ok(sub) = fs::read_dir(&app_dir) {
                for s in sub.flatten() {
                    let sp = s.path();
                    if sp.is_dir() {
                        if let Some(vname) = sp.file_name().and_then(|n| n.to_str()) {
                            if !vname.eq_ignore_ascii_case("current") {
                                version_dirs.push(vname.to_owned());
                            }
                        }
                    }
                }
            }
            version_dirs.sort_by(|a, b| {
                if a == b {
                    std::cmp::Ordering::Equal
                } else if is_version_newer(a, b) {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Less
                }
            });

            let current_dir = app_dir.join("current");
            let active_dir = if current_dir.is_dir() {
                current_dir
            } else if let Some(last_ver) = version_dirs.last() {
                app_dir.join(last_ver)
            } else {
                app_dir.clone()
            };

            let manifest: RawInstalledManifest =
                read_first_existing_json(&active_dir, &["scoop-manifest.json", "manifest.json"])
                    .unwrap_or_default();
            let install_meta: RawInstallMeta =
                read_first_existing_json(&active_dir, &["scoop-install.json", "install.json"])
                    .unwrap_or_default();

            let (launch_exe, launch_args) = resolve_launch_target(
                &active_dir,
                &name,
                &manifest,
                install_meta.architecture.as_deref(),
            );
            let shims = extract_shim_names(&manifest, install_meta.architecture.as_deref());

            let version = manifest
                .version
                .filter(|v| !v.trim().is_empty())
                .or_else(|| {
                    fs::canonicalize(&active_dir)
                        .ok()
                        .and_then(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
                })
                .or_else(|| version_dirs.last().cloned())
                .unwrap_or_else(|| "unknown".to_owned());

            // Calculate disk usage across all non-junction version directories
            let disk_bytes: u64 = if version_dirs.is_empty() {
                dir_size_bytes(&active_dir)
            } else {
                version_dirs
                    .iter()
                    .map(|v| dir_size_bytes(&app_dir.join(v)))
                    .sum()
            };

            let updated_epoch = path_mtime_epoch(&active_dir.join("install.json"))
                .or_else(|| path_mtime_epoch(&active_dir.join("manifest.json")))
                .or_else(|| path_mtime_epoch(&active_dir))
                .unwrap_or(0);
            let updated_at = if updated_epoch > 0 {
                Some(format_unix_epoch_local(updated_epoch as i64))
            } else {
                None
            };

            let persist_candidate = persist_root.join(&name);
            let (persist_path, persist_bytes) = if persist_candidate.is_dir() {
                let sz = dir_size_bytes(&persist_candidate);
                (Some(persist_candidate), sz)
            } else {
                (None, 0)
            };

            let bucket = install_meta.bucket.filter(|b| !b.trim().is_empty());
            let held = install_meta.hold.unwrap_or(false);
            let description = manifest
                .description
                .map(|d| d.into_joined(" "))
                .unwrap_or_default();
            let notes = manifest
                .notes
                .map(|n| n.into_joined("\n"))
                .filter(|s| !s.is_empty());
            let homepage = manifest.homepage.filter(|s| !s.trim().is_empty());
            let license = manifest.license.and_then(|l| l.into_label());

            let name_lower = name.to_ascii_lowercase();
            let matched_bucket_entry = by_name.get(name_lower.as_str()).and_then(|candidates| {
                if let Some(ref b) = bucket {
                    candidates
                        .iter()
                        .copied()
                        .find(|c| c.bucket.eq_ignore_ascii_case(b))
                        .or_else(|| candidates.first().copied())
                } else {
                    candidates.first().copied()
                }
            });

            let latest_version = matched_bucket_entry.and_then(|entry| {
                if is_version_newer(&entry.version, &version) {
                    Some(entry.version.clone())
                } else {
                    None
                }
            });
            let has_update = latest_version.is_some() && !held;

            let other_versions = version_dirs
                .into_iter()
                .filter(|v| v != &version)
                .collect();

            InstalledApp {
                name,
                version,
                latest_version,
                has_update,
                bucket: bucket.or_else(|| matched_bucket_entry.map(|c| c.bucket.clone())),
                description,
                homepage,
                license,
                held,
                install_path: active_dir,
                launch_exe,
                launch_args,
                disk_bytes,
                updated_epoch,
                updated_at,
                persist_path,
                persist_bytes,
                shims,
                other_versions,
                notes,
            }
        })
        .collect();

    apps.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    apps
}

pub fn load_snapshot(scoop_root: &Path) -> ScoopSnapshot {
    let (buckets, bucket_details, bucket_entries) = scan_buckets(scoop_root);
    let installed = scan_installed(scoop_root, &bucket_entries);
    let app_icons: HashMap<String, Bitmap> = installed
        .par_iter()
        .filter_map(|app| {
            let exe = app.launch_exe.as_ref()?;
            let bmp = extract_exe_icon_bitmap(exe)?;
            Some((app.name.to_ascii_lowercase(), bmp))
        })
        .collect();
    let last_update = read_last_update();
    let cache_stats = scan_cache(scoop_root);
    let old_versions = scan_old_versions(scoop_root, &installed);
    ScoopSnapshot {
        scoop_root: scoop_root.to_path_buf(),
        last_update,
        buckets,
        bucket_details,
        installed,
        app_icons,
        bucket_entries,
        cache_stats,
        old_versions,
    }
}

pub fn search_bucket_entries(
    entries: &[CachedBucketEntry],
    installed: &[InstalledApp],
    query: &str,
    bucket_filter: &str,
    limit: usize,
) -> Vec<BucketApp> {
    let installed_map: HashMap<String, &InstalledApp> = installed
        .iter()
        .map(|app| (app.name.to_ascii_lowercase(), app))
        .collect();

    let bucket_active = !bucket_filter.is_empty() && bucket_filter != "all";
    let trimmed = query.trim().to_ascii_lowercase();

    if trimmed.is_empty() {
        let mut results = Vec::new();
        let mut seen_popular = Vec::new();

        for &pop in POPULAR_PACKAGES {
            if let Some(entry) = entries.iter().find(|e| {
                e.name_lower == pop
                    && (!bucket_active || e.bucket.eq_ignore_ascii_case(bucket_filter))
            }) {
                let inst = installed_map.get(&entry.name_lower).copied();
                seen_popular.push((entry.name_lower.as_str(), entry.bucket.as_str()));
                results.push(to_bucket_app(entry, inst));
                if results.len() >= limit {
                    return results;
                }
            }
        }

        for entry in entries {
            if bucket_active && !entry.bucket.eq_ignore_ascii_case(bucket_filter) {
                continue;
            }
            if seen_popular
                .iter()
                .any(|(n, b)| *n == entry.name_lower && *b == entry.bucket)
            {
                continue;
            }
            let inst = installed_map.get(&entry.name_lower).copied();
            results.push(to_bucket_app(entry, inst));
            if results.len() >= limit {
                break;
            }
        }
        return results;
    }

    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let mut scored: Vec<(u32, &CachedBucketEntry)> = Vec::new();

    for entry in entries {
        if bucket_active && !entry.bucket.eq_ignore_ascii_case(bucket_filter) {
            continue;
        }
        let score = if tokens.len() == 1 {
            let q = tokens[0];
            if entry.name_lower == q {
                100
            } else if entry.name_lower.starts_with(q) {
                80
            } else if entry.name_lower.contains(q) {
                60
            } else if entry.desc_lower.contains(q) {
                30
            } else {
                0
            }
        } else {
            let all_match = tokens
                .iter()
                .all(|tok| entry.name_lower.contains(tok) || entry.desc_lower.contains(tok));
            if !all_match {
                0
            } else if entry.name_lower.contains(&trimmed) {
                70
            } else {
                40
            }
        };

        if score > 0 {
            scored.push((score, entry));
        }
    }

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.name.len().cmp(&b.1.name.len()))
            .then_with(|| a.1.name_lower.cmp(&b.1.name_lower))
            .then_with(|| a.1.bucket.cmp(&b.1.bucket))
    });

    scored
        .into_iter()
        .take(limit)
        .map(|(_, entry)| {
            let inst = installed_map.get(&entry.name_lower).copied();
            to_bucket_app(entry, inst)
        })
        .collect()
}

fn to_bucket_app(entry: &CachedBucketEntry, installed: Option<&InstalledApp>) -> BucketApp {
    let installed_version = installed.map(|a| a.version.clone());
    let has_update = installed.is_some_and(|a| !a.held && is_version_newer(&entry.version, &a.version));
    BucketApp {
        name: entry.name.clone(),
        version: entry.version.clone(),
        bucket: entry.bucket.clone(),
        description: entry.description.clone(),
        homepage: entry.homepage.clone(),
        license: entry.license.clone(),
        installed_version,
        has_update,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison_handles_numeric_and_multi_segment() {
        assert!(is_version_newer("26.06", "25.01"));
        assert!(!is_version_newer("25.01", "26.06"));
        assert!(!is_version_newer("26.06", "26.06"));
        assert!(is_version_newer("2.56.1.2", "2.56.1"));
        assert!(is_version_newer("1.10.0", "1.9.9"));
        assert!(!is_version_newer("1.9.9", "1.10.0"));
        assert!(is_version_newer("0.14.0", "0.13.12"));
    }

    #[test]
    fn scan_real_scoop_directory_if_present() {
        let root = resolve_scoop_root();
        assert!(root.exists(), "Expected Scoop root to exist at {:?}", root);
        let snap = load_snapshot(&root);
        assert!(
            snap.installed.len() >= 6,
            "Expected >= 6 installed apps, got {}",
            snap.installed.len()
        );
        assert!(
            snap.bucket_entries.len() > 4000,
            "Expected > 4000 bucket manifests, got {}",
            snap.bucket_entries.len()
        );

        let sevenzip = search_bucket_entries(&snap.bucket_entries, &snap.installed, "7zip", "all", 20);
        assert_eq!(sevenzip.first().map(|a| a.name.as_str()), Some("7zip"));

        let winc = search_bucket_entries(&snap.bucket_entries, &snap.installed, "winc", "all", 20);
        assert_eq!(winc.first().map(|a| a.name.as_str()), Some("winc"));

        if let Some(sevenzip_inst) = snap.installed.iter().find(|a| a.name == "7zip") {
            let exe_name = sevenzip_inst
                .launch_exe
                .as_ref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str());
            assert_eq!(exe_name, Some("7zFM.exe"));
            assert!(sevenzip_inst.disk_bytes > 0);
            assert!(sevenzip_inst.shims.iter().any(|s| s.eq_ignore_ascii_case("7z")));
            assert!(snap.app_icons.contains_key("7zip"), "Expected extracted icon for 7zip");
        }
        if let Some(uv_inst) = snap.installed.iter().find(|a| a.name == "uv") {
            assert!(uv_inst.launch_exe.is_none());
        }
        assert!(
            snap.bucket_details.iter().any(|b| b.name == "main" && b.is_git && b.manifest_count > 500),
            "Expected main bucket detail with manifests"
        );
    }

    #[test]
    fn format_bytes_scales_human_readable_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(12 * 1024 * 1024), "12.0 MB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
    }
}
