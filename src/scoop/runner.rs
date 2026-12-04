use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpui::Waker;
use serde_json::{Map, Value};

use super::local_bucket::check_and_update_local_manifests_native;
use super::models::{LogLine, ScoopSnapshot, TaskExpectation, TaskRequest, WorkerMessage};
use super::online_search::search_scoop_online;
use super::release_parser::{enrich_installed_manifest_bins, fetch_and_parse_release};
use super::scanner::load_snapshot;
use crate::updater::{check_app_update, download_and_stage_update, AppUpdateInfo, AppliedUpdate};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn validate_token(token: &str) -> bool {
    !token.is_empty()
        && !token.starts_with('-')
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
}

pub fn validate_bucket_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return false;
    }
    let valid_scheme = trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("git@")
        || trimmed.starts_with("ssh://");
    valid_scheme
        && !trimmed
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '`' | '$' | '"' | '\'' | '<' | '>'))
}

pub fn strip_ansi(input: &str) -> String {
    let effective = match input.rsplit('\r').next() {
        Some(tail) if !tail.is_empty() => tail,
        _ => input.trim_end_matches('\r'),
    };

    let mut out = String::with_capacity(effective.len());
    let mut chars = effective.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for nc in chars.by_ref() {
                        if ('@'..='~').contains(&nc) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    let mut prev = '\0';
                    for nc in chars.by_ref() {
                        if nc == '\x07' || (prev == '\x1b' && nc == '\\') {
                            break;
                        }
                        prev = nc;
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

pub fn is_error_output_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("ERROR ")
        || trimmed.starts_with("fatal:")
        || trimmed.starts_with("Remove-Item:")
        || trimmed.contains("Running process detected, skip updating")
        || trimmed.contains("Access to the path")
        || trimmed.contains("being used by another process")
        || trimmed.contains("Cannot open shim file for read")
        || trimmed.contains("Could not read shim file")
        || trimmed.eq_ignore_ascii_case("Update failed.")
}

pub fn normalize_task_output_line(
    line: &str,
    was_bucket_sync: bool,
    sync_local_checkver: bool,
) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("'local' is not a git repository. Skipped.") {
        if was_bucket_sync && !sync_local_checkver {
            return Some(String::from("local 为本地软件源，已跳过 Git 同步"));
        }
        return None;
    }
    Some(line.to_owned())
}

fn extract_quoted_running_app(line: &str) -> Option<String> {
    let marker = "instances of ";
    let idx = line.find(marker)?;
    let rest = &line[idx + marker.len()..];
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let after = &rest[quote.len_utf8()..];
    let end = after.find(quote)?;
    let candidate = after[..end].trim();
    if validate_token(candidate) {
        Some(candidate.to_owned())
    } else {
        None
    }
}

fn extract_app_from_locked_path(line: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    let is_lock_err = lower.contains("access to the path")
        || lower.contains("is denied")
        || lower.contains("being used by another process")
        || line.contains("拒绝访问")
        || line.contains("正由另一进程使用");
    if !is_lock_err {
        return None;
    }

    let marker_idx = lower
        .find("\\apps\\")
        .or_else(|| lower.find("/apps/"))?;
    let rest = &line[marker_idx + 6..];
    let app = rest
        .split(['\\', '/', '\'', '"', ' '])
        .next()?
        .trim();
    if validate_token(app) && !app.contains('/') && !app.eq_ignore_ascii_case("scoop") {
        Some(app.to_owned())
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskOutcome {
    pub success: bool,
    pub failure_reason: Option<String>,
    pub blocked_by_running: Vec<String>,
}

pub fn evaluate_task_outcome(
    exit_ok: bool,
    lines: &[String],
    expectation: &TaskExpectation,
    post_snapshot: &ScoopSnapshot,
) -> TaskOutcome {
    let mut blocked = Vec::<String>::new();
    let mut saw_running_skip = false;
    let mut saw_shim_read_error = false;
    let mut saw_update_failed = false;
    let mut first_error: Option<String> = None;

    for line in lines {
        let trimmed = line.trim();
        if trimmed.starts_with("ERROR ") && first_error.is_none() {
            first_error = Some(trimmed.trim_start_matches("ERROR ").trim().to_owned());
        }
        if trimmed.contains("Cannot open shim file for read")
            || trimmed.contains("Could not read shim file")
        {
            saw_shim_read_error = true;
        }
        if trimmed.eq_ignore_ascii_case("Update failed.") {
            saw_update_failed = true;
        }
        if trimmed.contains("are still running") && !trimmed.contains("ignore this condition") {
            saw_running_skip = true;
            if let Some(app) = extract_quoted_running_app(trimmed) {
                if !blocked.iter().any(|b| b.eq_ignore_ascii_case(&app)) {
                    blocked.push(app);
                }
            }
        }
        if trimmed.contains("Running process detected, skip updating") {
            saw_running_skip = true;
        }
        if let Some(app) = extract_app_from_locked_path(trimmed) {
            saw_running_skip = true;
            if !blocked.iter().any(|b| b.eq_ignore_ascii_case(&app)) {
                blocked.push(app);
            }
        }
    }

    if saw_running_skip && blocked.is_empty() {
        match expectation {
            TaskExpectation::Updated { targets } => {
                for (name, old_ver) in targets {
                    let still_old = post_snapshot.installed.iter().any(|a| {
                        a.name.eq_ignore_ascii_case(name) && &a.version == old_ver && a.has_update
                    });
                    if still_old && !blocked.iter().any(|b| b.eq_ignore_ascii_case(name)) {
                        blocked.push(name.clone());
                    }
                }
            }
            TaskExpectation::Uninstalled { name, .. } => {
                blocked.push(name.clone());
            }
            _ => {}
        }
    }

    if !blocked.is_empty() {
        let reason = format!("{} 正在运行，Scoop 已跳过本次操作", blocked.join("、"));
        return TaskOutcome {
            success: false,
            failure_reason: Some(reason),
            blocked_by_running: blocked,
        };
    }

    if saw_shim_read_error && (!exit_ok || saw_update_failed) {
        return TaskOutcome {
            success: false,
            failure_reason: Some(String::from(
                "检测到 Scoop Shim 文件缺失或损坏（常见于 git.shim 残缺），请先关闭占用终端/IDE 后执行 scoop reset git 或在「环境体检」中一键修复",
            )),
            blocked_by_running: Vec::new(),
        };
    }

    if saw_shim_read_error && first_error.is_none() {
        first_error = Some(String::from(
            "检测到 Scoop Shim 文件缺失或损坏（常见于 git.shim 残缺），请先关闭占用终端/IDE 后执行 scoop reset git 或在「环境体检」中一键修复",
        ));
    }

    match expectation {
        TaskExpectation::Updated { targets } => {
            let mut unchanged = Vec::new();
            for (name, old_ver) in targets {
                let still_outdated = post_snapshot.installed.iter().any(|a| {
                    a.name.eq_ignore_ascii_case(name) && &a.version == old_ver && a.has_update
                });
                if still_outdated {
                    unchanged.push(name.clone());
                }
            }
            if !unchanged.is_empty() {
                let reason = first_error.unwrap_or_else(|| {
                    format!(
                        "{} 版本未变更（仍为旧版本），请查看任务输出",
                        unchanged.join("、")
                    )
                });
                return TaskOutcome {
                    success: false,
                    failure_reason: Some(reason),
                    blocked_by_running: Vec::new(),
                };
            }
        }
        TaskExpectation::Installed(name) => {
            let exists = post_snapshot
                .installed
                .iter()
                .any(|a| a.name.eq_ignore_ascii_case(name));
            if !exists {
                let reason = first_error
                    .unwrap_or_else(|| format!("{name} 未成功安装，请查看任务输出"));
                return TaskOutcome {
                    success: false,
                    failure_reason: Some(reason),
                    blocked_by_running: Vec::new(),
                };
            }
        }
        TaskExpectation::Uninstalled { name, .. } => {
            let still_exists = post_snapshot
                .installed
                .iter()
                .any(|a| a.name.eq_ignore_ascii_case(name));
            if still_exists {
                let reason = first_error
                    .unwrap_or_else(|| format!("{name} 仍在已安装列表中，请查看任务输出"));
                return TaskOutcome {
                    success: false,
                    failure_reason: Some(reason),
                    blocked_by_running: Vec::new(),
                };
            }
        }
        TaskExpectation::None => {}
    }

    if !exit_ok {
        return TaskOutcome {
            success: false,
            failure_reason: first_error.or_else(|| Some(String::from("命令返回非零退出码"))),
            blocked_by_running: Vec::new(),
        };
    }

    TaskOutcome {
        success: true,
        failure_reason: None,
        blocked_by_running: Vec::new(),
    }
}

fn find_powershell() -> &'static str {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.join("pwsh.exe").is_file() {
                return "pwsh.exe";
            }
        }
    }
    "powershell.exe"
}

pub fn is_shim_pair_healthy(shims_dir: &Path, exe_stem: &str) -> bool {
    let shim_file = shims_dir.join(format!("{exe_stem}.shim"));
    match fs::read_to_string(&shim_file) {
        Ok(content) => !content.trim().is_empty(),
        Err(_) => false,
    }
}

pub fn is_git_shim_broken(scoop_root: &Path) -> bool {
    let shims_dir = scoop_root.join("shims");
    shims_dir.join("git.exe").is_file() && !is_shim_pair_healthy(&shims_dir, "git")
}

pub fn find_broken_shims(scoop_root: &Path) -> Vec<String> {
    let shims_dir = scoop_root.join("shims");
    let Ok(entries) = fs::read_dir(&shims_dir) else {
        return Vec::new();
    };
    let mut broken = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_exe = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
        if !is_exe {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !is_shim_pair_healthy(&shims_dir, stem) {
            broken.push(stem.to_owned());
        }
    }
    broken.sort_by_key(|s| s.to_ascii_lowercase());
    broken
}

fn find_scoop_internal_git(scoop_root: &Path) -> Option<PathBuf> {
    let git_current = scoop_root.join("apps").join("git").join("current");
    for rel in [
        &["ucrt64", "bin", "git.exe"][..],
        &["clangarm64", "bin", "git.exe"][..],
        &["mingw64", "bin", "git.exe"][..],
        &["mingw32", "bin", "git.exe"][..],
        &["cmd", "git.exe"][..],
    ] {
        let mut candidate = git_current.clone();
        for seg in rel {
            candidate.push(seg);
        }
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn find_git_cmd_dir_for_broken_shim(scoop_root: &Path) -> Option<PathBuf> {
    let cmd_dir = scoop_root.join("apps").join("git").join("current").join("cmd");
    if cmd_dir.join("git.exe").is_file() {
        return Some(cmd_dir);
    }
    None
}

fn paths_match_ignore_case(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .replace('/', "\\")
            .to_ascii_lowercase()
    };
    norm(a) == norm(b)
}

fn find_git_with_path(scoop_root: &Path, path_env: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    // 1. Prefer real Scoop-installed git binary directly (immune to broken git.shim and supports ucrt64/clangarm64/mingw64)
    if let Some(internal) = find_scoop_internal_git(scoop_root) {
        return Some(internal);
    }
    // 2. Fall back to Scoop's git shim only when its paired git.shim is readable and non-empty
    let shims_dir = scoop_root.join("shims");
    let shim_git = shims_dir.join("git.exe");
    if shim_git.is_file() && is_shim_pair_healthy(&shims_dir, "git") {
        return Some(shim_git);
    }
    // 3. Scan PATH, skipping Scoop's own broken shim dir if git.shim is missing/unreadable
    if let Some(path_var) = path_env {
        for dir in std::env::split_paths(path_var) {
            let candidate = dir.join("git.exe");
            if !candidate.is_file() {
                continue;
            }
            if paths_match_ignore_case(&dir, &shims_dir) && !is_shim_pair_healthy(&dir, "git") {
                continue;
            }
            return Some(candidate);
        }
    }
    None
}

fn find_git(scoop_root: &Path) -> Option<PathBuf> {
    find_git_with_path(scoop_root, std::env::var_os("PATH").as_deref())
}

fn build_scoop_child_path(
    scoop_root: &Path,
    existing_path: Option<&std::ffi::OsStr>,
) -> Option<std::ffi::OsString> {
    let mut paths = Vec::new();
    // If shims\git.exe exists without a valid git.shim, Scoop's own Get-HelperPath falls back to
    // shims\git.exe (especially on Git 2.56+ ucrt64) and deadlocks `scoop update`.
    // Putting apps\git\current\cmd ahead of shims lets Scoop invoke real git.exe cleanly.
    if is_git_shim_broken(scoop_root) {
        if let Some(git_cmd_dir) = find_git_cmd_dir_for_broken_shim(scoop_root) {
            paths.push(git_cmd_dir);
        }
    }
    paths.push(scoop_root.join("shims"));
    if let Some(existing) = existing_path {
        paths.extend(std::env::split_paths(existing));
    }
    std::env::join_paths(paths).ok()
}

fn scoop_config_json_path() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".config").join("scoop").join("config.json"))
}

#[derive(Debug, Default)]
struct FastSyncConfig {
    use_sqlite_cache: bool,
    proxy: Option<String>,
    autostash_on_conflict: bool,
}

fn normalize_scoop_proxy_for_git(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("default")
    {
        return None;
    }
    let adjusted = if let Some(rest) = trimmed.strip_prefix("currentuser@") {
        format!(":@{rest}")
    } else {
        trimmed.to_owned()
    };
    if adjusted.starts_with("http://")
        || adjusted.starts_with("https://")
        || adjusted.starts_with("socks5://")
        || adjusted.starts_with("socks5h://")
    {
        Some(adjusted)
    } else {
        Some(format!("http://{adjusted}"))
    }
}

fn read_fast_sync_config() -> FastSyncConfig {
    let Some(path) = scoop_config_json_path() else {
        return FastSyncConfig::default();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return FastSyncConfig::default();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return FastSyncConfig::default();
    };
    let use_sqlite_cache = val
        .get("use_sqlite_cache")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let autostash_on_conflict = val
        .get("autostash_on_conflict")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let proxy = val
        .get("proxy")
        .and_then(|v| v.as_str())
        .and_then(normalize_scoop_proxy_for_git);

    FastSyncConfig {
        use_sqlite_cache,
        proxy,
        autostash_on_conflict,
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

#[cfg(windows)]
pub fn format_local_iso_timestamp() -> String {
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

    let mut local = SystemTimeWin::default();
    let mut utc = SystemTimeWin::default();
    unsafe {
        GetLocalTime(&mut local);
        GetSystemTime(&mut utc);
    }

    let local_secs = (days_from_civil(local.year as i64, local.month as i64, local.day as i64)
        * 86400)
        + (local.hour as i64) * 3600
        + (local.minute as i64) * 60
        + (local.second as i64);
    let utc_secs = (days_from_civil(utc.year as i64, utc.month as i64, utc.day as i64) * 86400)
        + (utc.hour as i64) * 3600
        + (utc.minute as i64) * 60
        + (utc.second as i64);
    let diff_secs = local_secs - utc_secs;
    let offset_mins = (diff_secs + if diff_secs >= 0 { 30 } else { -30 }) / 60;
    let sign = if offset_mins >= 0 { '+' } else { '-' };
    let abs_mins = offset_mins.abs();
    let off_h = abs_mins / 60;
    let off_m = abs_mins % 60;

    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}0000{}{:02}:{:02}",
        local.year,
        local.month,
        local.day,
        local.hour,
        local.minute,
        local.second,
        local.milliseconds,
        sign,
        off_h,
        off_m
    )
}

#[cfg(not(windows))]
pub fn format_local_iso_timestamp() -> String {
    String::from("1970-01-01T00:00:00.0000000+00:00")
}

fn write_scoop_last_update() {
    let Some(path) = scoop_config_json_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut obj: Map<String, Value> = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    obj.insert("last_update".into(), Value::String(format_local_iso_timestamp()));
    if let Ok(json) = serde_json::to_string_pretty(&Value::Object(obj)) {
        let _ = fs::write(path, json);
    }
}

fn should_retry_without_ipv4(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("could not resolve host")
        || lower.contains("failed to connect")
        || lower.contains("couldn't connect")
        || lower.contains("network is unreachable")
        || lower.contains("unable to access")
        || lower.contains("ipv4")
}

fn run_git_capture(
    git: &Path,
    repo_dir: &Path,
    args: &[&str],
    proxy: Option<&str>,
) -> std::io::Result<std::process::Output> {
    let mut cmd = Command::new(git);
    cmd.arg("-C").arg(repo_dir).args(args);
    if let Some(p) = proxy {
        cmd.env("HTTP_PROXY", p).env("HTTPS_PROXY", p);
    }
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.output()
}

fn git_head_hash(git: &Path, repo_dir: &Path) -> Option<String> {
    let out = run_git_capture(git, repo_dir, &["rev-parse", "HEAD"], None).ok()?;
    if !out.status.success() {
        return None;
    }
    let hash = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if hash.is_empty() {
        None
    } else {
        Some(hash)
    }
}

struct RepoSyncResult {
    name: String,
    success: bool,
    error: Option<String>,
}

fn sync_single_git_repo(
    git: &Path,
    name: String,
    repo_dir: PathBuf,
    is_scoop_repo: bool,
    proxy: Option<String>,
    autostash_on_conflict: bool,
    tx: &Sender<WorkerMessage>,
    waker: &Waker,
) -> RepoSyncResult {
    let start = Instant::now();
    let emit = |text: String, is_err: bool| {
        let _ = tx.send(WorkerMessage::TaskOutput(LogLine { text, is_err }));
        waker.wake();
    };

    if is_scoop_repo {
        if let Ok(diff_out) = run_git_capture(git, &repo_dir, &["diff", "HEAD", "--name-only"], None)
        {
            if diff_out.status.success()
                && !String::from_utf8_lossy(&diff_out.stdout).trim().is_empty()
            {
                if autostash_on_conflict {
                    let _ = run_git_capture(
                        git,
                        &repo_dir,
                        &["stash", "push", "-u", "-q", "-m", "scoop-manager autostash"],
                        None,
                    );
                } else {
                    emit(
                        format!(
                            "[{name}] 检测到未提交修改，已跳过更新 ({:.2}s)",
                            start.elapsed().as_secs_f32()
                        ),
                        false,
                    );
                    return RepoSyncResult {
                        name,
                        success: true,
                        error: None,
                    };
                }
            }
        }
    }

    let before_head = git_head_hash(git, &repo_dir);
    let ipv4_args: &[&str] = if is_scoop_repo {
        &["pull", "-4", "--tags", "--force", "-q"]
    } else {
        &["pull", "-4", "-q"]
    };
    let fallback_args: &[&str] = if is_scoop_repo {
        &["pull", "--tags", "--force", "-q"]
    } else {
        &["pull", "-q"]
    };

    let mut out = match run_git_capture(git, &repo_dir, ipv4_args, proxy.as_deref()) {
        Ok(o) => o,
        Err(err) => {
            let msg = format!("[{name}] 无法启动 git: {err}");
            emit(msg.clone(), true);
            return RepoSyncResult {
                name,
                success: false,
                error: Some(msg),
            };
        }
    };

    if !out.status.success() {
        let first_err = strip_ansi(&String::from_utf8_lossy(&out.stderr));
        if should_retry_without_ipv4(&first_err) {
            if let Ok(retry_out) =
                run_git_capture(git, &repo_dir, fallback_args, proxy.as_deref())
            {
                out = retry_out;
            }
        }
    }

    let elapsed = start.elapsed().as_secs_f32();
    if !out.status.success() {
        let stderr = strip_ansi(&String::from_utf8_lossy(&out.stderr));
        let detail = stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("git pull 返回非零退出码")
            .to_owned();
        let msg = format!("[{name}] 同步失败 ({elapsed:.2}s): {detail}");
        emit(msg.clone(), true);
        return RepoSyncResult {
            name,
            success: false,
            error: Some(msg),
        };
    }

    let after_head = git_head_hash(git, &repo_dir);
    let summary = match (before_head, after_head) {
        (Some(ref b), Some(ref a)) if b != a => {
            let range = format!("{b}..{a}");
            let count = run_git_capture(git, &repo_dir, &["rev-list", "--count", &range], None)
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .trim()
                        .parse::<usize>()
                        .ok()
                });
            match count {
                Some(n) if n > 0 => format!("[{name}] 已更新 {n} 条提交 ({elapsed:.2}s)"),
                _ => format!("[{name}] 已更新 ({elapsed:.2}s)"),
            }
        }
        _ => format!("[{name}] 已是最新 ({elapsed:.2}s)"),
    };
    emit(summary, false);
    RepoSyncResult {
        name,
        success: true,
        error: None,
    }
}

fn run_local_checkver(scoop_root: &Path) -> (bool, Vec<(String, bool)>, Duration) {
    check_and_update_local_manifests_native(scoop_root, None)
}

pub fn spawn_check_local_manifests(
    scoop_root: PathBuf,
    only_app: Option<String>,
    tx: Sender<WorkerMessage>,
    waker: Waker,
) {
    std::thread::spawn(move || {
        let title = match only_app.as_deref() {
            Some(name) => format!("检测 local 清单更新：{name}"),
            None => String::from("并行检测全部 local 清单更新"),
        };
        let _ = tx.send(WorkerMessage::TaskStarted {
            title: title.clone(),
            quiet: false,
        });
        let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
            text: format!("> {title} (原生 Rust 并发)..."),
            is_err: false,
        }));
        waker.wake();

        let (ok, lines, elapsed) =
            check_and_update_local_manifests_native(&scoop_root, only_app.as_deref());
        for (text, is_err) in lines {
            let _ = tx.send(WorkerMessage::TaskOutput(LogLine { text, is_err }));
        }
        let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
            text: format!("> 检测完成，耗时 {:.2}s", elapsed.as_secs_f32()),
            is_err: !ok,
        }));
        let post_snapshot = load_snapshot(&scoop_root);
        let _ = tx.send(WorkerMessage::SnapshotReady(post_snapshot));
        let _ = tx.send(WorkerMessage::TaskFinished {
            title,
            success: ok,
            exit_code: Some(if ok { 0 } else { 1 }),
            failure_reason: if ok {
                None
            } else {
                Some(String::from("部分 local 清单检测失败，请查看任务输出"))
            },
            blocked_by_running: Vec::new(),
            failed_request: None,
            relaunched_apps: Vec::new(),
            self_updated_to: None,
            quiet: false,
            was_bucket_sync: false,
        });
        waker.wake();
    });
}

fn run_fast_parallel_sync(
    scoop_root: &Path,
    request: TaskRequest,
    git_path: PathBuf,
    cfg: FastSyncConfig,
    tx: Sender<WorkerMessage>,
    waker: Waker,
) {
    let total_start = Instant::now();
    let title = request.title.clone();
    let quiet = request.quiet;
    let sync_local_checkver = request.sync_local_checkver;

    let _ = tx.send(WorkerMessage::TaskStarted {
        title: title.clone(),
        quiet,
    });

    let mut git_targets: Vec<(String, PathBuf, bool)> = Vec::new();
    let scoop_repo = scoop_root.join("apps").join("scoop").join("current");
    if scoop_repo.join(".git").exists() {
        git_targets.push((String::from("scoop"), scoop_repo, true));
    }

    let mut has_local_bucket = false;
    let buckets_dir = scoop_root.join("buckets");
    if let Ok(entries) = fs::read_dir(&buckets_dir) {
        let mut bucket_repos = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            if path.join(".git").exists() {
                bucket_repos.push((name, path));
            } else if name.eq_ignore_ascii_case("local") {
                has_local_bucket = true;
            }
        }
        bucket_repos.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
        for (name, path) in bucket_repos {
            git_targets.push((name, path, false));
        }
    }

    let bucket_count = git_targets.iter().filter(|(_, _, is_sc)| !*is_sc).count();
    let local_bucket_manifests = scoop_root.join("buckets").join("local").join("bucket");
    let run_checkver = sync_local_checkver && local_bucket_manifests.is_dir();

    let header = if run_checkver {
        format!("> 并行同步 Scoop、{bucket_count} 个软件源与 local 源 (IPv4 优先)...")
    } else {
        format!("> 并行同步 Scoop 与 {bucket_count} 个软件源 (IPv4 优先)...")
    };
    let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
        text: header,
        is_err: false,
    }));
    waker.wake();

    let checkver_handle = if run_checkver {
        let root_clone = scoop_root.to_path_buf();
        Some(std::thread::spawn(move || run_local_checkver(&root_clone)))
    } else {
        None
    };

    let mut handles = Vec::with_capacity(git_targets.len());
    for (name, path, is_scoop_repo) in git_targets {
        let git_clone = git_path.clone();
        let proxy_clone = cfg.proxy.clone();
        let tx_clone = tx.clone();
        let waker_clone = waker.clone();
        let autostash = cfg.autostash_on_conflict;
        handles.push(std::thread::spawn(move || {
            sync_single_git_repo(
                &git_clone,
                name,
                path,
                is_scoop_repo,
                proxy_clone,
                autostash,
                &tx_clone,
                &waker_clone,
            )
        }));
    }

    let mut first_error: Option<String> = None;
    let mut all_git_ok = true;
    for handle in handles {
        match handle.join() {
            Ok(res) => {
                if !res.success {
                    all_git_ok = false;
                    if first_error.is_none() {
                        first_error = res
                            .error
                            .or_else(|| Some(format!("{} 软件源同步失败", res.name)));
                    }
                }
            }
            Err(_) => {
                all_git_ok = false;
                if first_error.is_none() {
                    first_error = Some(String::from("软件源同步线程异常终止"));
                }
            }
        }
    }

    if has_local_bucket && !sync_local_checkver {
        let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
            text: String::from("local 为本地软件源，已跳过 Git 同步"),
            is_err: false,
        }));
        waker.wake();
    }

    if let Some(cv_handle) = checkver_handle {
        if let Ok((cv_ok, cv_lines, cv_elapsed)) = cv_handle.join() {
            let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
                text: format!(
                    "> local 软件源更新检查完成 (checkver, {:.2}s)",
                    cv_elapsed.as_secs_f32()
                ),
                is_err: false,
            }));
            for (text, is_err) in cv_lines {
                let _ = tx.send(WorkerMessage::TaskOutput(LogLine { text, is_err }));
            }
            if !cv_ok && first_error.is_none() {
                first_error = Some(String::from("local 软件源 checkver 检查失败"));
            }
            waker.wake();
        }
    }

    if all_git_ok {
        write_scoop_last_update();
    }

    let total_secs = total_start.elapsed().as_secs_f32();
    let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
        text: if all_git_ok {
            format!("> 同步完成，总耗时 {total_secs:.2}s")
        } else {
            format!("> 同步结束（存在失败项），总耗时 {total_secs:.2}s")
        },
        is_err: !all_git_ok,
    }));

    let post_snapshot = load_snapshot(scoop_root);
    let _ = tx.send(WorkerMessage::SnapshotReady(post_snapshot));
    let _ = tx.send(WorkerMessage::TaskFinished {
        title,
        success: all_git_ok,
        exit_code: Some(if all_git_ok { 0 } else { 1 }),
        failure_reason: if all_git_ok { None } else { first_error },
        blocked_by_running: Vec::new(),
        failed_request: if all_git_ok { None } else { Some(request) },
        relaunched_apps: Vec::new(),
        self_updated_to: None,
        quiet,
        was_bucket_sync: true,
    });
    waker.wake();
}

pub fn spawn_scan(scoop_root: PathBuf, tx: Sender<WorkerMessage>, waker: Waker) {
    std::thread::spawn(move || {
        let snapshot = load_snapshot(&scoop_root);
        let _ = tx.send(WorkerMessage::SnapshotReady(snapshot));
        waker.wake();
    });
}

pub fn spawn_parse_release(raw_url: String, tx: Sender<WorkerMessage>, waker: Waker) {
    std::thread::spawn(move || {
        let result = fetch_and_parse_release(&raw_url);
        let _ = tx.send(WorkerMessage::ReleaseParsed(result));
        waker.wake();
    });
}

pub fn spawn_online_search(query: String, tx: Sender<WorkerMessage>, waker: Waker) {
    std::thread::spawn(move || {
        let result = search_scoop_online(&query, 30);
        let _ = tx.send(WorkerMessage::OnlineSearchReady { query, result });
        waker.wake();
    });
}

pub fn spawn_check_app_update(manual: bool, tx: Sender<WorkerMessage>, waker: Waker) {
    std::thread::spawn(move || {
        let result = check_app_update();
        let _ = tx.send(WorkerMessage::AppUpdateChecked { manual, result });
        waker.wake();
    });
}

pub fn spawn_stage_app_update(info: AppUpdateInfo, tx: Sender<WorkerMessage>, waker: Waker) {
    std::thread::spawn(move || {
        let result = download_and_stage_update(&info);
        let _ = tx.send(WorkerMessage::AppUpdateStaged { info, result });
        waker.wake();
    });
}

fn extract_scoop_app_from_exe_path(scoop_root: &Path, exe_path: &Path) -> Option<String> {
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('/', "\\");
        let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
        stripped.trim_end_matches('\\').to_owned()
    };
    let apps_prefix = format!("{}\\apps\\", norm(scoop_root)).to_ascii_lowercase();
    let exe_norm = norm(exe_path);
    let exe_lower = exe_norm.to_ascii_lowercase();
    if !exe_lower.starts_with(&apps_prefix) {
        return None;
    }
    let rest = &exe_norm[apps_prefix.len()..];
    let app_name = rest.split('\\').next()?.trim();
    if validate_token(app_name) && !app_name.eq_ignore_ascii_case("scoop") {
        Some(app_name.to_owned())
    } else {
        None
    }
}

pub fn current_self_scoop_app(scoop_root: &Path) -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    if let Some(app) = extract_scoop_app_from_exe_path(scoop_root, &exe) {
        return Some(app);
    }
    if let Ok(canon) = fs::canonicalize(&exe) {
        if let Some(app) = extract_scoop_app_from_exe_path(scoop_root, &canon) {
            return Some(app);
        }
    }
    None
}

fn arg_matches_app(arg: &str, app_name: &str) -> bool {
    let bare = arg.rsplit('/').next().unwrap_or(arg);
    bare.eq_ignore_ascii_case(app_name)
}

fn build_ps_script(request: &TaskRequest, self_app: Option<&str>) -> String {
    let mut parts = vec![
        String::from("[Console]::OutputEncoding = [System.Text.Encoding]::UTF8"),
        String::from("$OutputEncoding = [System.Text.Encoding]::UTF8"),
    ];

    let self_pid = std::process::id();
    for app in &request.kill_apps_first {
        if validate_token(app) && !self_app.is_some_and(|s| s.eq_ignore_ascii_case(app)) {
            parts.push(format!(
                "Write-Host '> 正在关闭占用进程: {app}...'; \
                 $appDir = [System.IO.Path]::GetFullPath((Join-Path $env:SCOOP 'apps\\{app}')) + '\\'; \
                 $procs = Get-Process | Where-Object {{ $_.Id -ne $PID -and $_.Id -ne {self_pid} -and $_.Path -and $_.Path.StartsWith($appDir, [System.StringComparison]::OrdinalIgnoreCase) }}; \
                 foreach ($p in $procs) {{ taskkill /F /T /PID $p.Id 2>$null | Out-Null; Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }}; \
                 Start-Sleep -Milliseconds 700"
            ));
        }
    }

    let is_app_update = request
        .scoop_args
        .first()
        .is_some_and(|a| a.eq_ignore_ascii_case("update"))
        && request.scoop_args.len() > 1;

    let mut handled_with_self_update = false;
    if is_app_update {
        if let Some(self_name) = self_app {
            let mut flags = Vec::new();
            let mut other_apps = Vec::new();
            let mut self_targets = Vec::new();
            for arg in &request.scoop_args[1..] {
                if arg.starts_with('-') {
                    flags.push(arg.as_str());
                } else if arg_matches_app(arg, self_name) {
                    self_targets.push(arg.as_str());
                } else {
                    other_apps.push(arg.as_str());
                }
            }
            if !self_targets.is_empty() {
                handled_with_self_update = true;
                if !other_apps.is_empty() {
                    let mut cmd_parts = vec!["scoop", "update"];
                    cmd_parts.extend(flags.iter().copied());
                    cmd_parts.extend(other_apps.iter().copied());
                    parts.push(cmd_parts.join(" "));
                }
                let mut self_cmd = vec!["scoop", "update"];
                self_cmd.extend(flags.iter().copied());
                self_cmd.extend(self_targets.iter().copied());
                let self_cmd_str = self_cmd.join(" ");
                parts.push(format!(
                    "Write-Host '> 检测到正在更新当前运行中的 {self_name}，将在不关闭进程的情况下就地更新...'; \
                     $__prevIgnore = scoop config ignore_running_processes; \
                     scoop config ignore_running_processes true | Out-Null; \
                     $__selfUpdateExit = 0; \
                     try {{ {self_cmd_str}; if ($null -ne $LASTEXITCODE) {{ $__selfUpdateExit = $LASTEXITCODE }} }} finally {{ \
                       if ($__prevIgnore -is [bool]) {{ scoop config ignore_running_processes ($__prevIgnore.ToString().ToLowerInvariant()) | Out-Null }} \
                       elseif (\"$__prevIgnore\" -match '^(?i:true|false)$') {{ scoop config ignore_running_processes (\"$__prevIgnore\".ToLowerInvariant()) | Out-Null }} \
                       else {{ scoop config rm ignore_running_processes | Out-Null }} \
                     }}; \
                     if ($__selfUpdateExit -ne 0) {{ exit $__selfUpdateExit }}"
                ));
            }
        }
    }

    if !handled_with_self_update {
        parts.push(format!("scoop {}", request.scoop_args.join(" ")));
    }

    if request.sync_local_checkver {
        parts.push(String::from(
            "$cv = Join-Path $env:SCOOP 'apps\\scoop\\current\\bin\\checkver.ps1'; \
             $lb = Join-Path $env:SCOOP 'buckets\\local\\bucket'; \
             if ((Test-Path $cv) -and (Test-Path $lb)) { Write-Host '> 正在检查 local 软件源更新 (checkver)...'; & $cv -Dir $lb -Update }",
        ));
    }

    parts.join("; ")
}

pub fn spawn_custom_ps_task(
    scoop_root: PathBuf,
    title: String,
    preview: String,
    ps_script: String,
    tx: Sender<WorkerMessage>,
    waker: Waker,
) {
    std::thread::spawn(move || {
        let _ = tx.send(WorkerMessage::TaskStarted {
            title: title.clone(),
            quiet: false,
        });
        let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
            text: preview,
            is_err: false,
        }));
        waker.wake();

        let mut cmd = Command::new(find_powershell());
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &ps_script,
        ])
        .env("SCOOP", &scoop_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        if let Some(joined) =
            build_scoop_child_path(&scoop_root, std::env::var_os("PATH").as_deref())
        {
            cmd.env("PATH", joined);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                let reason = format!("无法启动 PowerShell: {err}");
                let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
                    text: reason.clone(),
                    is_err: true,
                }));
                let _ = tx.send(WorkerMessage::TaskFinished {
                    title,
                    success: false,
                    exit_code: None,
                    failure_reason: Some(reason),
                    blocked_by_running: Vec::new(),
                    failed_request: None,
                    relaunched_apps: Vec::new(),
                    self_updated_to: None,
                    quiet: false,
                    was_bucket_sync: false,
                });
                waker.wake();
                return;
            }
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let tx_out = tx.clone();
        let waker_out = waker.clone();
        let h_out = std::thread::spawn(move || {
            if let Some(out) = stdout {
                let reader = BufReader::new(out);
                for line in reader.lines().map_while(Result::ok) {
                    let clean = strip_ansi(&line);
                    if !clean.is_empty() {
                        let is_err = is_error_output_line(&clean);
                        let _ = tx_out.send(WorkerMessage::TaskOutput(LogLine {
                            text: clean,
                            is_err,
                        }));
                        waker_out.wake();
                    }
                }
            }
        });

        let tx_err = tx.clone();
        let waker_err = waker.clone();
        let h_err = std::thread::spawn(move || {
            if let Some(err_stream) = stderr {
                let reader = BufReader::new(err_stream);
                for line in reader.lines().map_while(Result::ok) {
                    let clean = strip_ansi(&line);
                    if !clean.is_empty() {
                        let _ = tx_err.send(WorkerMessage::TaskOutput(LogLine {
                            text: clean,
                            is_err: true,
                        }));
                        waker_err.wake();
                    }
                }
            }
        });

        let status = child.wait();
        let _ = h_out.join();
        let _ = h_err.join();

        let (exit_ok, exit_code) = match status {
            Ok(s) => (s.success(), s.code()),
            Err(_) => (false, None),
        };

        let post_snapshot = load_snapshot(&scoop_root);
        let _ = tx.send(WorkerMessage::SnapshotReady(post_snapshot));
        let _ = tx.send(WorkerMessage::TaskFinished {
            title,
            success: exit_ok,
            exit_code,
            failure_reason: if exit_ok {
                None
            } else {
                Some(String::from("迁移恢复过程中存在失败项，请查看任务输出"))
            },
            blocked_by_running: Vec::new(),
            failed_request: None,
            relaunched_apps: Vec::new(),
            self_updated_to: None,
            quiet: false,
            was_bucket_sync: false,
        });
        waker.wake();
    });
}

pub fn spawn_scoop_task(
    scoop_root: PathBuf,
    request: TaskRequest,
    tx: Sender<WorkerMessage>,
    waker: Waker,
) {
    std::thread::spawn(move || {
        let title = request.title.clone();
        let quiet = request.quiet;
        let was_bucket_sync = request.scoop_args.len() == 1
            && request.scoop_args[0].eq_ignore_ascii_case("update");
        if was_bucket_sync && request.kill_apps_first.is_empty() {
            let fast_cfg = read_fast_sync_config();
            if !fast_cfg.use_sqlite_cache {
                if let Some(git_path) = find_git(&scoop_root) {
                    run_fast_parallel_sync(&scoop_root, request, git_path, fast_cfg, tx, waker);
                    return;
                }
            }
        }
        let sync_local_checkver = request.sync_local_checkver;
        let _ = tx.send(WorkerMessage::TaskStarted {
            title: title.clone(),
            quiet,
        });
        let cmd_preview = format!("scoop {}", request.scoop_args.join(" "));
        let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
            text: format!("> {cmd_preview}"),
            is_err: false,
        }));
        waker.wake();

        let self_app = current_self_scoop_app(&scoop_root);
        let ps_script = build_ps_script(&request, self_app.as_deref());

        let mut cmd = Command::new(find_powershell());
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &ps_script,
        ])
        .env("SCOOP", &scoop_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        if let Some(joined) =
            build_scoop_child_path(&scoop_root, std::env::var_os("PATH").as_deref())
        {
            cmd.env("PATH", joined);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                let reason = format!("无法启动 PowerShell: {err}");
                let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
                    text: reason.clone(),
                    is_err: true,
                }));
                let _ = tx.send(WorkerMessage::TaskFinished {
                    title,
                    success: false,
                    exit_code: None,
                    failure_reason: Some(reason),
                    blocked_by_running: Vec::new(),
                    failed_request: Some(request),
                    relaunched_apps: Vec::new(),
                    self_updated_to: None,
                    quiet,
                    was_bucket_sync,
                });
                waker.wake();
                return;
            }
        };

        let captured = Arc::new(Mutex::new(Vec::<String>::new()));
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let tx_out = tx.clone();
        let waker_out = waker.clone();
        let cap_out = Arc::clone(&captured);
        let h_out = std::thread::spawn(move || {
            if let Some(out) = stdout {
                let reader = BufReader::new(out);
                for line in reader.lines().map_while(Result::ok) {
                    let clean = strip_ansi(&line);
                    if !clean.is_empty() {
                        if let Ok(mut guard) = cap_out.lock() {
                            guard.push(clean.clone());
                        }
                        if let Some(display) =
                            normalize_task_output_line(&clean, was_bucket_sync, sync_local_checkver)
                        {
                            let is_err = is_error_output_line(&display);
                            let _ = tx_out.send(WorkerMessage::TaskOutput(LogLine {
                                text: display,
                                is_err,
                            }));
                            waker_out.wake();
                        }
                    }
                }
            }
        });

        let tx_err = tx.clone();
        let waker_err = waker.clone();
        let cap_err = Arc::clone(&captured);
        let h_err = std::thread::spawn(move || {
            if let Some(err_stream) = stderr {
                let reader = BufReader::new(err_stream);
                for line in reader.lines().map_while(Result::ok) {
                    let clean = strip_ansi(&line);
                    if !clean.is_empty() {
                        if let Ok(mut guard) = cap_err.lock() {
                            guard.push(clean.clone());
                        }
                        let _ = tx_err.send(WorkerMessage::TaskOutput(LogLine {
                            text: clean,
                            is_err: true,
                        }));
                        waker_err.wake();
                    }
                }
            }
        });

        let status = child.wait();
        let _ = h_out.join();
        let _ = h_err.join();

        let (exit_ok, exit_code) = match status {
            Ok(s) => (s.success(), s.code()),
            Err(err) => {
                let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
                    text: format!("等待命令退出失败: {err}"),
                    is_err: true,
                }));
                (false, None)
            }
        };

        if exit_ok && request.auto_shim_after_install {
            if let TaskExpectation::Installed(ref app_name) = request.expectation {
                if validate_token(app_name) {
                    if let Some(rel_exe) = enrich_installed_manifest_bins(&scoop_root, app_name) {
                        let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
                            text: format!("> 已自动识别主程序: {rel_exe}，正在生成 Shim 与快捷方式..."),
                            is_err: false,
                        }));
                        waker.wake();

                        let reset_script = format!(
                            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8; scoop reset {app_name}"
                        );
                        let mut reset_cmd = Command::new(find_powershell());
                        reset_cmd
                            .args([
                                "-NoProfile",
                                "-NonInteractive",
                                "-ExecutionPolicy",
                                "Bypass",
                                "-Command",
                                &reset_script,
                            ])
                            .env("SCOOP", &scoop_root);
                        #[cfg(windows)]
                        reset_cmd.creation_flags(CREATE_NO_WINDOW);
                        if let Ok(out) = reset_cmd.output() {
                            for line in String::from_utf8_lossy(&out.stdout).lines() {
                                let clean = strip_ansi(line);
                                if !clean.is_empty() {
                                    let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
                                        text: clean,
                                        is_err: false,
                                    }));
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut post_snapshot = load_snapshot(&scoop_root);
        let lines_snapshot = captured
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let outcome = evaluate_task_outcome(
            exit_ok,
            &lines_snapshot,
            &request.expectation,
            &post_snapshot,
        );

        if outcome.success && !request.cleanup_after_update.is_empty() {
            let mut skipped_self_cleanup = false;
            let valid_cleanup: Vec<String> = request
                .cleanup_after_update
                .iter()
                .filter(|n| {
                    if !validate_token(n) {
                        return false;
                    }
                    if self_app
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case(n))
                    {
                        skipped_self_cleanup = true;
                        return false;
                    }
                    true
                })
                .cloned()
                .collect();
            if skipped_self_cleanup {
                if let Some(ref s) = self_app {
                    let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
                        text: format!("> 已跳过清理当前运行中的 {s} 旧版本，重启应用后可随时清理"),
                        is_err: false,
                    }));
                    waker.wake();
                }
            }
            if !valid_cleanup.is_empty() {
                let joined = valid_cleanup.join(" ");
                let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
                    text: format!("> 自动清理旧版本: scoop cleanup {joined}"),
                    is_err: false,
                }));
                waker.wake();

                let cleanup_script = format!(
                    "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8; scoop cleanup {joined}"
                );
                let mut cleanup_cmd = Command::new(find_powershell());
                cleanup_cmd
                    .args([
                        "-NoProfile",
                        "-NonInteractive",
                        "-ExecutionPolicy",
                        "Bypass",
                        "-Command",
                        &cleanup_script,
                    ])
                    .env("SCOOP", &scoop_root);
                #[cfg(windows)]
                cleanup_cmd.creation_flags(CREATE_NO_WINDOW);
                if let Ok(out) = cleanup_cmd.output() {
                    for line in String::from_utf8_lossy(&out.stdout).lines() {
                        let clean = strip_ansi(line);
                        if !clean.is_empty() {
                            let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
                                text: clean,
                                is_err: false,
                            }));
                        }
                    }
                }
                post_snapshot = load_snapshot(&scoop_root);
            }
        }

        let mut relaunched_apps = Vec::new();
        if outcome.success && !request.relaunch_apps_after.is_empty() {
            for app_name in &request.relaunch_apps_after {
                if let Some(inst) = post_snapshot
                    .installed
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(app_name))
                {
                    if let Some(ref exe) = inst.launch_exe {
                        match launch_executable(exe, inst.launch_args.as_deref()) {
                            Ok(()) => {
                                relaunched_apps.push(inst.name.clone());
                                let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
                                    text: format!("> 已重新打开: {}", inst.name),
                                    is_err: false,
                                }));
                            }
                            Err(err) => {
                                let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
                                    text: format!("> 重新打开 {} 失败: {err}", inst.name),
                                    is_err: true,
                                }));
                            }
                        }
                    } else {
                        let _ = tx.send(WorkerMessage::TaskOutput(LogLine {
                            text: format!(
                                "> 跳过重新打开 {}: 未在清单中找到可启动的主程序",
                                inst.name
                            ),
                            is_err: false,
                        }));
                    }
                }
            }
            waker.wake();
        }

        let self_updated_to = if outcome.success {
            self_app.as_deref().and_then(|self_name| {
                let target_old = match &request.expectation {
                    TaskExpectation::Updated { targets } => targets
                        .iter()
                        .find(|(n, _)| n.eq_ignore_ascii_case(self_name))
                        .map(|(_, old_ver)| old_ver.as_str()),
                    _ => None,
                }?;
                let inst = post_snapshot
                    .installed
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(self_name))?;
                if inst.version == target_old {
                    return None;
                }
                let exe_name = std::env::current_exe()
                    .ok()
                    .and_then(|p| p.file_name().map(|n| n.to_os_string()));
                let current_dir_exe = exe_name
                    .map(|name| scoop_root.join("apps").join(&inst.name).join("current").join(name))
                    .filter(|p| p.is_file());
                let relaunch_exe = current_dir_exe
                    .or_else(|| inst.launch_exe.clone())
                    .or_else(|| std::env::current_exe().ok())?;
                Some(AppliedUpdate {
                    version: inst.version.clone(),
                    relaunch_exe,
                })
            })
        } else {
            None
        };

        let _ = tx.send(WorkerMessage::SnapshotReady(post_snapshot));
        let _ = tx.send(WorkerMessage::TaskFinished {
            title,
            success: outcome.success,
            exit_code,
            failure_reason: outcome.failure_reason,
            blocked_by_running: outcome.blocked_by_running,
            failed_request: if outcome.success { None } else { Some(request) },
            relaunched_apps,
            self_updated_to,
            quiet,
            was_bucket_sync,
        });
        waker.wake();
    });
}

pub fn open_directory(path: &std::path::Path) {
    let mut cmd = Command::new("explorer.exe");
    cmd.arg(path);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let _ = cmd.spawn();
}

pub fn open_url(url: &str) {
    if !(url.starts_with("https://")
        || url.starts_with("http://")
        || url.starts_with("ms-settings:"))
    {
        return;
    }
    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/C", "start", "", url]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let _ = cmd.spawn();
}

pub fn launch_executable(exe_path: &std::path::Path, raw_args: Option<&str>) -> Result<(), String> {
    if !exe_path.is_file() {
        return Err(format!("未找到可执行文件：{}", exe_path.display()));
    }

    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        fn to_wide(s: &OsStr) -> Vec<u16> {
            s.encode_wide().chain(Some(0)).collect()
        }

        let verb = to_wide(OsStr::new("open"));
        let file = to_wide(exe_path.as_os_str());
        let params = raw_args
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| to_wide(OsStr::new(s)));
        let work_dir = exe_path.parent().map(|p| to_wide(p.as_os_str()));

        let res = unsafe {
            ShellExecuteW(
                null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                params.as_ref().map_or(null(), |v| v.as_ptr()),
                work_dir.as_ref().map_or(null(), |v| v.as_ptr()),
                SW_SHOWNORMAL,
            )
        } as isize;

        if res <= 32 {
            return Err(format!("启动程序失败（Windows Shell 错误码 {res}）"));
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let mut cmd = Command::new(exe_path);
        if let Some(args) = raw_args {
            cmd.args(args.split_whitespace());
        }
        if let Some(dir) = exe_path.parent() {
            cmd.current_dir(dir);
        }
        cmd.spawn()
            .map(|_| ())
            .map_err(|e| format!("启动程序失败：{e}"))
    }
}

pub fn open_terminal_for_app(
    scoop_root: &Path,
    work_dir: &Path,
    app_name: &str,
    shims: &[String],
) -> Result<(), String> {
    let ps = find_powershell();
    let dir = if work_dir.is_dir() {
        work_dir.to_path_buf()
    } else {
        scoop_root.to_path_buf()
    };
    let banner = if shims.is_empty() {
        format!("Write-Host 'Scoop 终端已就绪 ({app_name})' -ForegroundColor Cyan")
    } else {
        let safe_list: Vec<&str> = shims
            .iter()
            .filter(|s| validate_token(s))
            .map(String::as_str)
            .collect();
        format!(
            "Write-Host 'Scoop 终端 ({app_name}) - 可用命令: {}' -ForegroundColor Cyan",
            safe_list.join(", ")
        )
    };

    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/C", "start", "", ps, "-NoExit", "-Command", &banner])
        .current_dir(&dir)
        .env("SCOOP", scoop_root);
    if let Some(existing_path) = std::env::var_os("PATH") {
        let shims_dir = scoop_root.join("shims");
        let mut paths = vec![shims_dir];
        paths.extend(std::env::split_paths(&existing_path));
        if let Ok(joined) = std::env::join_paths(paths) {
            cmd.env("PATH", joined);
        }
    }
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("无法打开终端：{e}"))
}

pub fn create_desktop_shortcut(
    exe_path: &Path,
    raw_args: Option<&str>,
    shortcut_name: &str,
) -> Result<PathBuf, String> {
    if !exe_path.is_file() {
        return Err(format!("未找到可执行文件：{}", exe_path.display()));
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .ok_or_else(|| String::from("无法定位桌面目录"))?;
    let desktop = PathBuf::from(home).join("Desktop");
    let clean_title: String = shortcut_name
        .chars()
        .filter(|c| !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let title = if clean_title.trim().is_empty() {
        String::from("ScoopApp")
    } else {
        clean_title.trim().to_owned()
    };
    let lnk_path = desktop.join(format!("{title}.lnk"));
    let work_dir = exe_path.parent().unwrap_or(exe_path);

    fn ps_escape(s: &str) -> String {
        s.replace('\'', "''")
    }

    let script = format!(
        "$ws = New-Object -ComObject WScript.Shell; \
         $s = $ws.CreateShortcut('{}'); \
         $s.TargetPath = '{}'; \
         $s.WorkingDirectory = '{}'; \
         $s.IconLocation = '{},0'; \
         $s.Arguments = '{}'; \
         $s.Save()",
        ps_escape(&lnk_path.display().to_string()),
        ps_escape(&exe_path.display().to_string()),
        ps_escape(&work_dir.display().to_string()),
        ps_escape(&exe_path.display().to_string()),
        ps_escape(raw_args.unwrap_or("").trim()),
    );

    let mut cmd = Command::new(find_powershell());
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        &script,
    ]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd
        .output()
        .map_err(|e| format!("无法调用 PowerShell 创建快捷方式：{e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if err.is_empty() {
            String::from("创建桌面快捷方式失败")
        } else {
            err
        });
    }
    Ok(lnk_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scoop::models::{CacheStats, InstalledApp};

    fn mock_snapshot(installed: Vec<InstalledApp>) -> ScoopSnapshot {
        ScoopSnapshot {
            scoop_root: PathBuf::from(r"D:\scoop"),
            last_update: None,
            buckets: vec!["main".into(), "arke".into()],
            bucket_details: Vec::new(),
            installed,
            app_icons: std::collections::HashMap::new(),
            bucket_entries: Vec::new(),
            cache_stats: CacheStats::default(),
            old_versions: Vec::new(),
        }
    }

    fn mock_app(name: &str, version: &str, latest: Option<&str>, has_update: bool) -> InstalledApp {
        InstalledApp {
            name: name.into(),
            version: version.into(),
            latest_version: latest.map(str::to_owned),
            has_update,
            bucket: Some("arke".into()),
            description: String::new(),
            homepage: None,
            license: None,
            held: false,
            install_path: PathBuf::from(r"D:\scoop\apps\arke\current"),
            launch_exe: Some(PathBuf::from(r"D:\scoop\apps\arke\current\arke.exe")),
            launch_args: None,
            disk_bytes: 0,
            updated_epoch: 0,
            updated_at: None,
            persist_path: None,
            persist_bytes: 0,
            shims: Vec::new(),
            other_versions: Vec::new(),
            notes: None,
        }
    }

    #[test]
    fn strip_ansi_removes_escape_codes_and_carriage_returns() {
        assert_eq!(strip_ansi("\x1b[32mInstalled!\x1b[0m"), "Installed!");
        assert_eq!(
            strip_ansi("Downloading 50%\rDownloading 100%"),
            "Downloading 100%"
        );
    }

    #[test]
    fn validate_token_rejects_flags_and_shell_metacharacters() {
        assert!(validate_token("7zip"));
        assert!(validate_token("main/ripgrep"));
        assert!(validate_token("nodejs-lts"));
        assert!(!validate_token(""));
        assert!(!validate_token("-p"));
        assert!(!validate_token("git; calc"));
        assert!(!validate_token("a&b"));
    }

    #[test]
    fn evaluate_detects_running_process_even_when_exit_code_is_zero() {
        let lines = vec![
            "Updating 'arke' (0.10.1 -> 0.11.0)".into(),
            "ERROR The following instances of \"arke\" are still running. Close them and try again.".into(),
            "Running process detected, skip updating.".into(),
        ];
        let snap = mock_snapshot(vec![mock_app("arke", "0.10.1", Some("0.11.0"), true)]);
        let exp = TaskExpectation::Updated {
            targets: vec![("arke".into(), "0.10.1".into())],
        };

        let outcome = evaluate_task_outcome(true, &lines, &exp, &snap);
        assert!(!outcome.success);
        assert_eq!(outcome.blocked_by_running, vec!["arke"]);
        assert!(outcome.failure_reason.unwrap().contains("arke"));
    }

    #[test]
    fn evaluate_detects_unchanged_version_after_update() {
        let lines = vec!["Some silent scoop skip".into()];
        let snap = mock_snapshot(vec![mock_app("arke", "0.10.1", Some("0.11.0"), true)]);
        let exp = TaskExpectation::Updated {
            targets: vec![("arke".into(), "0.10.1".into())],
        };

        let outcome = evaluate_task_outcome(true, &lines, &exp, &snap);
        assert!(!outcome.success);
        assert!(outcome.blocked_by_running.is_empty());
    }

    #[test]
    fn evaluate_accepts_actual_version_upgrade() {
        let lines = vec!["'arke' (0.11.0) was installed successfully!".into()];
        let snap = mock_snapshot(vec![mock_app("arke", "0.11.0", None, false)]);
        let exp = TaskExpectation::Updated {
            targets: vec![("arke".into(), "0.10.1".into())],
        };

        let outcome = evaluate_task_outcome(true, &lines, &exp, &snap);
        assert!(outcome.success);
        assert!(outcome.failure_reason.is_none());
    }

    #[test]
    fn normalize_task_output_handles_local_non_git_bucket_notice() {
        let notice = "'local' is not a git repository. Skipped.";
        assert_eq!(normalize_task_output_line(notice, true, true), None);
        assert_eq!(normalize_task_output_line(notice, false, false), None);
        assert_eq!(
            normalize_task_output_line(notice, true, false).as_deref(),
            Some("local 为本地软件源，已跳过 Git 同步")
        );
        assert_eq!(
            normalize_task_output_line("'other' is not a git repository. Skipped.", true, true)
                .as_deref(),
            Some("'other' is not a git repository. Skipped.")
        );
    }

    #[test]
    fn format_local_iso_timestamp_is_valid_iso8601() {
        let ts = format_local_iso_timestamp();
        assert!(ts.len() >= 29, "unexpected timestamp: {ts}");
        assert_eq!(&ts[4..5], "-");
        assert_eq!(&ts[7..8], "-");
        assert_eq!(&ts[10..11], "T");
        assert_eq!(&ts[13..14], ":");
        assert_eq!(&ts[16..17], ":");
        assert!(ts.contains('+') || ts.contains('-'));
    }

    #[test]
    fn normalize_scoop_proxy_for_git_handles_common_formats() {
        assert_eq!(normalize_scoop_proxy_for_git(""), None);
        assert_eq!(normalize_scoop_proxy_for_git("none"), None);
        assert_eq!(normalize_scoop_proxy_for_git("default"), None);
        assert_eq!(
            normalize_scoop_proxy_for_git("127.0.0.1:2080").as_deref(),
            Some("http://127.0.0.1:2080")
        );
        assert_eq!(
            normalize_scoop_proxy_for_git("socks5://127.0.0.1:2080").as_deref(),
            Some("socks5://127.0.0.1:2080")
        );
        assert_eq!(
            normalize_scoop_proxy_for_git("currentuser@proxy.corp:8080").as_deref(),
            Some("http://:@proxy.corp:8080")
        );
    }

    #[test]
    fn evaluate_detects_locked_file_access_denied_during_cleanup() {
        let lines = vec![
            "Removing 7zip: 25.01".into(),
            "Remove-Item: D:\\scoop\\apps\\scoop\\current\\libexec\\scoop-cleanup.ps1:50".into(),
            "| Access to the path 'D:\\scoop\\apps\\arke\\0.10.1\\arke.exe' is denied.".into(),
            "Removing arke: 0.10.1".into(),
        ];
        let snap = mock_snapshot(vec![mock_app("arke", "0.11.0", None, false)]);
        let outcome = evaluate_task_outcome(true, &lines, &TaskExpectation::None, &snap);
        assert!(!outcome.success);
        assert_eq!(outcome.blocked_by_running, vec!["arke"]);
        assert!(outcome.failure_reason.unwrap().contains("arke"));
    }

    #[test]
    fn retry_without_ipv4_matches_network_errors_only() {
        assert!(should_retry_without_ipv4("fatal: unable to access 'https://...': Could not resolve host: github.com"));
        assert!(should_retry_without_ipv4("fatal: Failed to connect to github.com port 443"));
        assert!(!should_retry_without_ipv4("error: Your local changes to the following files would be overwritten by merge"));
    }

    #[test]
    fn evaluate_diagnoses_broken_shim_update_deadlock() {
        let lines = vec![
            "Updating Scoop...".into(),
            "Cannot open shim file for read.".into(),
            "Could not read shim file.".into(),
            "Invoke-GitLog: D:\\Scoop\\apps\\scoop\\current\\libexec\\scoop-update.ps1:144".into(),
            "| Cannot bind argument to parameter 'CommitHash' because it is an empty string.".into(),
            "Update failed.".into(),
        ];
        assert!(is_error_output_line("Cannot open shim file for read."));
        assert!(is_error_output_line("Could not read shim file."));
        assert!(is_error_output_line("Update failed."));

        let snap = mock_snapshot(vec![mock_app("git", "2.55.0", Some("2.56.1.2"), true)]);
        let exp = TaskExpectation::Updated {
            targets: vec![("git".into(), "2.55.0".into())],
        };
        let outcome = evaluate_task_outcome(false, &lines, &exp, &snap);
        assert!(!outcome.success);
        let reason = outcome.failure_reason.unwrap();
        assert!(reason.contains("Shim"), "unexpected reason: {reason}");
        assert!(reason.contains("scoop reset git"), "unexpected reason: {reason}");
    }

    #[test]
    fn find_git_and_child_path_bypass_broken_git_shim() {
        let base = std::env::temp_dir().join(format!(
            "scoop_mgr_git_shim_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let shims_dir = base.join("shims");
        let ucrt_bin = base.join("apps").join("git").join("current").join("ucrt64").join("bin");
        let cmd_dir = base.join("apps").join("git").join("current").join("cmd");
        let fallback_dir = base.join("external_git");
        fs::create_dir_all(&shims_dir).unwrap();
        fs::create_dir_all(&ucrt_bin).unwrap();
        fs::create_dir_all(&cmd_dir).unwrap();
        fs::create_dir_all(&fallback_dir).unwrap();

        // Orphaned git.exe without git.shim + healthy rg pair
        fs::write(shims_dir.join("git.exe"), b"shim").unwrap();
        fs::write(shims_dir.join("rg.exe"), b"shim").unwrap();
        fs::write(shims_dir.join("rg.shim"), "path = \"D:\\\\scoop\\\\apps\\\\ripgrep\\\\current\\\\rg.exe\"\n").unwrap();
        fs::write(ucrt_bin.join("git.exe"), b"real-ucrt-git").unwrap();
        fs::write(cmd_dir.join("git.exe"), b"real-cmd-git").unwrap();
        fs::write(fallback_dir.join("git.exe"), b"fallback-git").unwrap();

        assert!(is_git_shim_broken(&base));
        assert_eq!(find_broken_shims(&base), vec!["git"]);

        // 1. Prefers apps\git\current\ucrt64\bin\git.exe over broken shim
        assert_eq!(
            find_git_with_path(&base, None).as_deref(),
            Some(ucrt_bin.join("git.exe").as_path())
        );

        // 2. Child PATH prepends apps\git\current\cmd ahead of shims when git.shim is broken
        let child_path = build_scoop_child_path(&base, Some(fallback_dir.as_os_str())).unwrap();
        let parts: Vec<PathBuf> = std::env::split_paths(&child_path).collect();
        assert_eq!(parts[0], cmd_dir);
        assert_eq!(parts[1], shims_dir);

        // 3. Even if internal apps\git\current is missing, broken shims\git.exe in PATH is skipped
        fs::remove_dir_all(base.join("apps")).unwrap();
        let path_with_broken_first =
            std::env::join_paths([shims_dir.as_path(), fallback_dir.as_path()]).unwrap();
        assert_eq!(
            find_git_with_path(&base, Some(&path_with_broken_first)).as_deref(),
            Some(fallback_dir.join("git.exe").as_path())
        );

        // 4. Once git.shim is restored, shim is healthy and preferred over external PATH
        fs::write(shims_dir.join("git.shim"), "path = \"D:\\\\scoop\\\\apps\\\\git\\\\current\\\\cmd\\\\git.exe\"\n").unwrap();
        assert!(!is_git_shim_broken(&base));
        assert!(find_broken_shims(&base).is_empty());
        assert_eq!(
            find_git_with_path(&base, Some(&path_with_broken_first)).as_deref(),
            Some(shims_dir.join("git.exe").as_path())
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn extract_scoop_app_from_exe_path_identifies_self_app() {
        let root = Path::new(r"D:\scoop");
        assert_eq!(
            extract_scoop_app_from_exe_path(
                root,
                Path::new(r"D:\scoop\apps\scoop-manager\current\scoop-manager.exe"),
            )
            .as_deref(),
            Some("scoop-manager")
        );
        assert_eq!(
            extract_scoop_app_from_exe_path(
                root,
                Path::new(r"\\?\D:\Scoop\apps\scoop-manager\1.1.0\scoop-manager.exe"),
            )
            .as_deref(),
            Some("scoop-manager")
        );
        assert_eq!(
            extract_scoop_app_from_exe_path(root, Path::new(r"C:\Tools\scoop-manager.exe")),
            None
        );
    }

    #[test]
    fn build_ps_script_wraps_self_scoop_update_without_killing_self() {
        let req = TaskRequest {
            title: "更新全部".into(),
            scoop_args: vec!["update".into(), "git".into(), "scoop-manager".into()],
            expectation: TaskExpectation::None,
            kill_apps_first: vec!["scoop-manager".into(), "git".into()],
            relaunch_apps_after: Vec::new(),
            auto_shim_after_install: false,
            sync_local_checkver: false,
            cleanup_after_update: Vec::new(),
            quiet: false,
        };
        let script = build_ps_script(&req, Some("scoop-manager"));
        assert!(!script.contains("正在关闭占用进程: scoop-manager"));
        assert!(script.contains("正在关闭占用进程: git"));
        assert!(script.contains("scoop update git"));
        assert!(script.contains("scoop config ignore_running_processes true"));
        assert!(script.contains("scoop update scoop-manager"));
        assert!(script.contains("finally"));
    }

    #[test]
    fn evaluate_does_not_block_when_scoop_ignores_running_self_process() {
        let lines = vec![
            "Updating 'scoop-manager' (1.1.0 -> 1.2.0)".into(),
            "WARN  The following instances of \"scoop-manager\" are still running. Scoop is configured to ignore this condition.".into(),
            "'scoop-manager' (1.2.0) was installed successfully!".into(),
        ];
        let snap = mock_snapshot(vec![mock_app("scoop-manager", "1.2.0", None, false)]);
        let exp = TaskExpectation::Updated {
            targets: vec![("scoop-manager".into(), "1.1.0".into())],
        };
        let outcome = evaluate_task_outcome(true, &lines, &exp, &snap);
        assert!(outcome.success);
        assert!(outcome.blocked_by_running.is_empty());
    }
}
