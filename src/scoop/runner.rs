use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use cpui::Waker;

use super::models::{LogLine, ScoopSnapshot, TaskExpectation, TaskRequest, WorkerMessage};
use super::release_parser::{enrich_installed_manifest_bins, fetch_and_parse_release};
use super::scanner::load_snapshot;
use crate::updater::{check_app_update, download_and_stage_update, AppUpdateInfo};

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
        || trimmed.contains("Running process detected, skip updating")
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
    let mut first_error: Option<String> = None;

    for line in lines {
        let trimmed = line.trim();
        if trimmed.starts_with("ERROR ") && first_error.is_none() {
            first_error = Some(trimmed.trim_start_matches("ERROR ").trim().to_owned());
        }
        if trimmed.contains("are still running") {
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

fn build_ps_script(request: &TaskRequest) -> String {
    let mut parts = vec![
        String::from("[Console]::OutputEncoding = [System.Text.Encoding]::UTF8"),
        String::from("$OutputEncoding = [System.Text.Encoding]::UTF8"),
    ];

    for app in &request.kill_apps_first {
        if validate_token(app) {
            parts.push(format!(
                "Write-Host '> 正在关闭占用进程: {app}...'; \
                 $appDir = [System.IO.Path]::GetFullPath((Join-Path $env:SCOOP 'apps\\{app}')) + '\\'; \
                 Get-Process | Where-Object {{ $_.Path -and $_.Path.StartsWith($appDir, [System.StringComparison]::OrdinalIgnoreCase) }} | Stop-Process -Force -ErrorAction SilentlyContinue; \
                 Start-Sleep -Milliseconds 400"
            ));
        }
    }

    parts.push(format!("scoop {}", request.scoop_args.join(" ")));

    if request.sync_local_checkver {
        parts.push(String::from(
            "$cv = Join-Path $env:SCOOP 'apps\\scoop\\current\\bin\\checkver.ps1'; \
             $lb = Join-Path $env:SCOOP 'buckets\\local\\bucket'; \
             if ((Test-Path $cv) -and (Test-Path $lb)) { Write-Host '> 正在检查 local 软件源更新 (checkver)...'; & $cv -Dir $lb -Update }",
        ));
    }

    parts.join("; ")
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

        let ps_script = build_ps_script(&request);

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

        if let Some(existing_path) = std::env::var_os("PATH") {
            let shims = scoop_root.join("shims");
            let mut paths = vec![shims];
            paths.extend(std::env::split_paths(&existing_path));
            if let Ok(joined) = std::env::join_paths(paths) {
                cmd.env("PATH", joined);
            }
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
            let valid_cleanup: Vec<String> = request
                .cleanup_after_update
                .iter()
                .filter(|n| validate_token(n))
                .cloned()
                .collect();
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

        let _ = tx.send(WorkerMessage::SnapshotReady(post_snapshot));
        let _ = tx.send(WorkerMessage::TaskFinished {
            title,
            success: outcome.success,
            exit_code,
            failure_reason: outcome.failure_reason,
            blocked_by_running: outcome.blocked_by_running,
            failed_request: if outcome.success { None } else { Some(request) },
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
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return;
    }
    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/C", "start", "", url]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let _ = cmd.spawn();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scoop::models::InstalledApp;

    fn mock_snapshot(installed: Vec<InstalledApp>) -> ScoopSnapshot {
        ScoopSnapshot {
            scoop_root: PathBuf::from(r"D:\scoop"),
            last_update: None,
            buckets: vec!["main".into(), "arke".into()],
            installed,
            bucket_entries: Vec::new(),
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
}
