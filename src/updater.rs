use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::scoop::release_parser::{fetch_and_parse_release, ArchKind, ReleaseAsset};
use crate::scoop::scanner::is_version_newer;
use crate::settings::load_scoop_cli_config;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const APP_REPO_URL: &str = "https://github.com/cyscjl/scoop-manager";
pub const APP_RELEASES_URL: &str = "https://github.com/cyscjl/scoop-manager/releases";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppUpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub tag_name: String,
    pub release_url: String,
    pub asset_name: Option<String>,
    pub download_url: Option<String>,
    pub asset_size: u64,
    pub sha256: Option<String>,
    pub has_update: bool,
    pub no_release_published: bool,
}

#[derive(Debug, Clone)]
pub struct StagedUpdate {
    pub version: String,
    pub staging_dir: PathBuf,
    pub staged_exe: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedUpdate {
    pub version: String,
    pub relaunch_exe: PathBuf,
}

pub fn select_self_update_asset(assets: &[ReleaseAsset]) -> Option<&ReleaseAsset> {
    assets
        .iter()
        .filter(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.ends_with(".exe") || lower.ends_with(".zip")
        })
        .max_by_key(|a| {
            let lower = a.name.to_ascii_lowercase();
            let mut score: i32 = a.score as i32;
            if lower.contains("scoop-manager") || lower.contains("scoop_manager") {
                score += 60;
            }
            if lower.ends_with(".exe") {
                score += 40;
            } else if lower.ends_with(".zip") {
                score += 25;
            }
            if lower.contains("setup") || lower.contains("installer") {
                score -= 80;
            }
            match a.arch {
                ArchKind::X64 => score += 30,
                ArchKind::Neutral => score += 10,
                ArchKind::X86 => score -= 10,
                ArchKind::Arm64 => score -= 40,
            }
            score
        })
}

pub fn is_version_covered_by_ready_restart(
    ready: Option<&AppliedUpdate>,
    candidate_ver: &str,
) -> bool {
    let Some(applied) = ready else {
        return false;
    };
    !is_version_newer(candidate_ver, &applied.version)
}

pub fn check_app_update() -> Result<AppUpdateInfo, String> {
    match fetch_and_parse_release(APP_RELEASES_URL) {
        Ok(parsed) => {
            let has_update = is_version_newer(&parsed.version, APP_VERSION);
            let best_asset = select_self_update_asset(&parsed.assets);
            let release_url = if parsed.tag_name.is_empty() {
                APP_RELEASES_URL.to_owned()
            } else {
                format!("{APP_REPO_URL}/releases/tag/{}", parsed.tag_name)
            };
            Ok(AppUpdateInfo {
                current_version: APP_VERSION.to_owned(),
                latest_version: parsed.version,
                tag_name: parsed.tag_name,
                release_url,
                asset_name: best_asset.map(|a| a.name.clone()),
                download_url: best_asset.map(|a| a.download_url.clone()),
                asset_size: best_asset.map(|a| a.size).unwrap_or(0),
                sha256: best_asset.and_then(|a| a.sha256.clone()),
                has_update,
                no_release_published: false,
            })
        }
        Err(err) => {
            if err.contains("暂无可下载的 Release")
                || err.contains("未能从 GitHub 发行版")
                || err.contains("404")
            {
                Ok(AppUpdateInfo {
                    current_version: APP_VERSION.to_owned(),
                    latest_version: APP_VERSION.to_owned(),
                    tag_name: format!("v{APP_VERSION}"),
                    release_url: APP_RELEASES_URL.to_owned(),
                    asset_name: None,
                    download_url: None,
                    asset_size: 0,
                    sha256: None,
                    has_update: false,
                    no_release_published: true,
                })
            } else {
                Err(err)
            }
        }
    }
}

fn sanitize_path_component(input: &str) -> String {
    let clean: String = input
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        String::from("latest")
    } else {
        clean
    }
}

fn is_valid_pe_exe(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic).is_ok() && magic == *b"MZ"
}

fn find_extracted_exe(dir: &Path) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    collect_exes(dir, 0, &mut candidates);
    if candidates.is_empty() {
        return None;
    }
    if let Some(exact) = candidates.iter().find(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("scoop-manager.exe"))
    }) {
        return Some(exact.clone());
    }
    candidates.into_iter().max_by_key(|p| {
        fs::metadata(p).map(|m| m.len()).unwrap_or(0)
    })
}

fn collect_exes(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 3 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_exes(&path, depth + 1, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            && is_valid_pe_exe(&path)
        {
            out.push(path);
        }
    }
}

fn download_file(url: &str, dest: &Path) -> Result<(), String> {
    let cli_cfg = load_scoop_cli_config();
    let mut cmd = Command::new("curl.exe");
    cmd.args([
        "--silent",
        "--show-error",
        "--fail",
        "--location",
        "--retry",
        "2",
        "--max-time",
        "180",
        "-H",
        "User-Agent: scoop-manager/0.1",
    ]);
    if !cli_cfg.proxy.trim().is_empty() {
        cmd.arg("-x").arg(cli_cfg.proxy.trim());
    }
    if !cli_cfg.gh_token.trim().is_empty() && url.contains("github.com") {
        cmd.arg("-H")
            .arg(format!("Authorization: Bearer {}", cli_cfg.gh_token.trim()));
    }
    cmd.arg("-o").arg(dest).arg(url);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let out = cmd
        .output()
        .map_err(|e| format!("无法调用 curl.exe 下载更新: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if err.is_empty() {
            format!("下载更新包失败（退出码 {:?}）", out.status.code())
        } else {
            format!("下载更新包失败: {err}")
        });
    }
    Ok(())
}

fn extract_zip_archive(zip_path: &Path, out_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(out_dir).map_err(|e| format!("创建解压目录失败: {e}"))?;

    // Windows 10/11 built-in bsdtar extracts .zip quickly without PowerShell overhead
    let mut tar_cmd = Command::new("tar.exe");
    tar_cmd.arg("-xf").arg(zip_path).arg("-C").arg(out_dir);
    #[cfg(windows)]
    tar_cmd.creation_flags(CREATE_NO_WINDOW);

    if let Ok(out) = tar_cmd.output() {
        if out.status.success() {
            return Ok(());
        }
    }

    let ps_zip = zip_path.display().to_string().replace('\'', "''");
    let ps_out = out_dir.display().to_string().replace('\'', "''");
    let script = format!(
        "Expand-Archive -LiteralPath '{ps_zip}' -DestinationPath '{ps_out}' -Force"
    );
    let mut ps = Command::new("powershell.exe");
    ps.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    #[cfg(windows)]
    ps.creation_flags(CREATE_NO_WINDOW);

    let out = ps
        .output()
        .map_err(|e| format!("调用解压程序失败: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(format!("解压更新包失败: {err}"));
    }
    Ok(())
}

pub fn download_and_stage_update(info: &AppUpdateInfo) -> Result<StagedUpdate, String> {
    let download_url = info
        .download_url
        .as_deref()
        .ok_or_else(|| String::from("该版本未提供可直接替换的 Windows 安装包，请前往 Releases 页面手动下载"))?;
    let raw_name = info
        .asset_name
        .as_deref()
        .unwrap_or("scoop-manager-update.exe");
    let file_name = sanitize_path_component(raw_name);
    let ver_dir = sanitize_path_component(&info.latest_version);

    let staging_dir = std::env::temp_dir()
        .join("scoop-manager-update")
        .join(ver_dir);
    let _ = fs::remove_dir_all(&staging_dir);
    fs::create_dir_all(&staging_dir).map_err(|e| format!("无法创建临时更新目录: {e}"))?;

    let downloaded_path = staging_dir.join(&file_name);
    download_file(download_url, &downloaded_path)?;

    if let Some(expected_hash) = info.sha256.as_deref() {
        let actual = compute_file_sha256(&downloaded_path)?;
        if !actual.eq_ignore_ascii_case(expected_hash) {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(format!(
                "安装包 SHA-256 校验失败（预期 {}…，实际 {}…）",
                &expected_hash[..expected_hash.len().min(12)],
                &actual[..actual.len().min(12)]
            ));
        }
    }

    let lower = file_name.to_ascii_lowercase();
    let staged_exe = if lower.ends_with(".exe") {
        if !is_valid_pe_exe(&downloaded_path) {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(String::from("下载的文件不是有效的 Windows 可执行程序 (.exe)"));
        }
        downloaded_path
    } else if lower.ends_with(".zip") {
        let extract_dir = staging_dir.join("extracted");
        extract_zip_archive(&downloaded_path, &extract_dir)?;
        find_extracted_exe(&extract_dir).ok_or_else(|| {
            let _ = fs::remove_dir_all(&staging_dir);
            String::from("更新压缩包中未找到有效的 .exe 可执行文件")
        })?
    } else {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(format!("不支持自动替换的更新包格式: {file_name}"));
    };

    Ok(StagedUpdate {
        version: info.latest_version.clone(),
        staging_dir,
        staged_exe,
    })
}

fn ps_escape(path: &Path) -> String {
    path.display().to_string().replace('\'', "''")
}

pub fn build_apply_update_script(
    pid: u32,
    current_exe: &Path,
    staged_exe: &Path,
    staging_dir: &Path,
    relaunch_minimized: bool,
) -> String {
    let cur = ps_escape(current_exe);
    let src = ps_escape(staged_exe);
    let dir = ps_escape(staging_dir);
    let backup = format!("{cur}.old");
    let relaunch_line = if relaunch_minimized {
        format!("Start-Process -FilePath '{cur}' -ArgumentList '--minimized'")
    } else {
        format!("Start-Process -FilePath '{cur}'")
    };

    format!(
        r#"$ErrorActionPreference = 'Stop'
$targetPid = {pid}
for ($i = 0; $i -lt 150; $i++) {{
    if (-not (Get-Process -Id $targetPid -ErrorAction SilentlyContinue)) {{ break }}
    Start-Sleep -Milliseconds 100
}}
Start-Sleep -Milliseconds 250
$cur = '{cur}'
$src = '{src}'
$bak = '{backup}'
$replaced = $false
for ($try = 0; $try -lt 20; $try++) {{
    try {{
        if (Test-Path -LiteralPath $bak) {{ Remove-Item -LiteralPath $bak -Force -ErrorAction SilentlyContinue }}
        if (Test-Path -LiteralPath $cur) {{ Move-Item -LiteralPath $cur -Destination $bak -Force }}
        Copy-Item -LiteralPath $src -Destination $cur -Force
        $replaced = $true
        break
    }} catch {{
        Start-Sleep -Milliseconds 300
    }}
}}
if (-not $replaced) {{
    if ((-not (Test-Path -LiteralPath $cur)) -and (Test-Path -LiteralPath $bak)) {{
        Move-Item -LiteralPath $bak -Destination $cur -Force -ErrorAction SilentlyContinue
    }}
    exit 1
}}
{relaunch_line}
Start-Sleep -Milliseconds 400
Remove-Item -LiteralPath '{dir}' -Recurse -Force -ErrorAction SilentlyContinue
"#
    )
}

fn pick_backup_exe_path(target_exe: &Path) -> PathBuf {
    let mut base = target_exe.as_os_str().to_os_string();
    base.push(".old");
    let primary = PathBuf::from(&base);
    if !primary.exists() || fs::remove_file(&primary).is_ok() {
        return primary;
    }
    let pid = std::process::id();
    for idx in 1..=32u32 {
        let mut alt = target_exe.as_os_str().to_os_string();
        alt.push(format!(".old.{pid}.{idx}"));
        let candidate = PathBuf::from(alt);
        if !candidate.exists() {
            return candidate;
        }
    }
    primary
}

/// Replace `target_exe` in place while it may still be running on Windows.
/// Windows NTFS permits renaming a running executable (`target.exe` -> `target.exe.old`)
/// and writing the new binary to `target.exe` without terminating the process first.
pub fn apply_staged_update_to_target(
    staged_exe: &Path,
    target_exe: &Path,
    staging_dir: Option<&Path>,
    version: &str,
) -> Result<AppliedUpdate, String> {
    if !staged_exe.is_file() || !is_valid_pe_exe(staged_exe) {
        return Err(String::from("暂存的新版本文件无效或不是可执行程序 (.exe)"));
    }

    let backup_exe = pick_backup_exe_path(target_exe);
    let mut moved_existing = false;
    if target_exe.exists() {
        fs::rename(target_exe, &backup_exe)
            .map_err(|e| format!("重命名当前程序文件失败（可能缺少写入权限）: {e}"))?;
        moved_existing = true;
    }

    if let Err(err) = fs::copy(staged_exe, target_exe) {
        if moved_existing {
            let _ = fs::rename(&backup_exe, target_exe);
        }
        return Err(format!("写入新版本程序失败: {err}"));
    }

    if let Some(dir) = staging_dir {
        let _ = fs::remove_dir_all(dir);
    }

    Ok(AppliedUpdate {
        version: version.to_owned(),
        relaunch_exe: target_exe.to_path_buf(),
    })
}

pub fn apply_staged_update_in_place(staged: &StagedUpdate) -> Result<AppliedUpdate, String> {
    let current_exe =
        std::env::current_exe().map_err(|e| format!("无法获取当前可执行文件路径: {e}"))?;
    apply_staged_update_to_target(
        &staged.staged_exe,
        &current_exe,
        Some(&staged.staging_dir),
        &staged.version,
    )
}

pub fn parse_relaunch_wait_pid<I, S>(args: I) -> Option<u32>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let s = arg.as_ref();
        if s == "--relaunch-wait-pid" {
            return iter.next().and_then(|v| v.as_ref().parse::<u32>().ok());
        }
        if let Some(rest) = s.strip_prefix("--relaunch-wait-pid=") {
            return rest.parse::<u32>().ok();
        }
    }
    None
}

pub fn relaunch_executable_and_detach(exe_path: &Path, minimized: bool) -> Result<(), String> {
    if !exe_path.is_file() {
        return Err(format!("未找到新版本可执行文件：{}", exe_path.display()));
    }
    let mut cmd = Command::new(exe_path);
    cmd.arg("--relaunch-wait-pid")
        .arg(std::process::id().to_string());
    if minimized {
        cmd.arg("--minimized");
    }
    if let Some(dir) = exe_path.parent() {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);

    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("启动新版本程序失败: {e}"))
}

pub fn launch_self_update_helper(
    staged: &StagedUpdate,
    relaunch_minimized: bool,
) -> Result<(), String> {
    let current_exe =
        std::env::current_exe().map_err(|e| format!("无法获取当前可执行文件路径: {e}"))?;
    let script_content = build_apply_update_script(
        std::process::id(),
        &current_exe,
        &staged.staged_exe,
        &staged.staging_dir,
        relaunch_minimized,
    );
    let script_path = staged.staging_dir.join("apply-update.ps1");
    fs::write(&script_path, script_content)
        .map_err(|e| format!("写入自更新脚本失败: {e}"))?;

    let mut cmd = Command::new("powershell.exe");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-WindowStyle",
        "Hidden",
        "-File",
    ])
    .arg(&script_path);
    // Do NOT combine DETACHED_PROCESS with CREATE_NO_WINDOW: PowerShell 5.1 exits silently without running scripts.
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);

    cmd.spawn()
        .map_err(|e| format!("启动更新替换进程失败: {e}"))?;
    Ok(())
}

pub fn cleanup_old_executable() {
    if let Ok(exe) = std::env::current_exe() {
        let mut old_name = exe.as_os_str().to_os_string();
        old_name.push(".old");
        let old_path = PathBuf::from(old_name);
        if old_path.is_file() {
            let _ = fs::remove_file(&old_path);
        }
        if let (Some(parent), Some(fname)) = (exe.parent(), exe.file_name().and_then(|n| n.to_str()))
        {
            let prefix = format!("{}.old.", fname.to_ascii_lowercase());
            if let Ok(entries) = fs::read_dir(parent) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_file() {
                        continue;
                    }
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        if name.to_ascii_lowercase().starts_with(&prefix) {
                            let _ = fs::remove_file(path);
                        }
                    }
                }
            }
        }
    }
}

// ===== Compact pure-Rust SHA-256 (FIPS 180-4) =====

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);

        let mut hex = String::with_capacity(64);
        for word in self.state {
            hex.push_str(&format!("{word:08x}"));
        }
        hex
    }
}

pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize_hex()
}

pub fn compute_file_sha256(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("无法打开更新包校验哈希: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读取更新包校验哈希失败: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_standard_vectors() {
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_bytes(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn self_update_asset_prefers_x64_exe_over_installer_and_arm64() {
        let assets = vec![
            ReleaseAsset {
                name: "scoop-manager-setup-0.2.0.exe".into(),
                download_url: "https://example.com/setup.exe".into(),
                size: 1000,
                sha256: None,
                arch: ArchKind::X64,
                score: 50,
            },
            ReleaseAsset {
                name: "scoop-manager-0.2.0-arm64.zip".into(),
                download_url: "https://example.com/arm64.zip".into(),
                size: 1000,
                sha256: None,
                arch: ArchKind::Arm64,
                score: 80,
            },
            ReleaseAsset {
                name: "scoop-manager-0.2.0-x64.exe".into(),
                download_url: "https://example.com/x64.exe".into(),
                size: 1000,
                sha256: Some("a".repeat(64)),
                arch: ArchKind::X64,
                score: 120,
            },
        ];
        let picked = select_self_update_asset(&assets).unwrap();
        assert_eq!(picked.name, "scoop-manager-0.2.0-x64.exe");
    }

    #[test]
    fn apply_update_script_includes_pid_paths_and_minimized_flag() {
        let script = build_apply_update_script(
            4242,
            Path::new(r"D:\Apps\scoop-manager.exe"),
            Path::new(r"C:\Temp\new.exe"),
            Path::new(r"C:\Temp\staging"),
            true,
        );
        assert!(script.contains("$targetPid = 4242"));
        assert!(script.contains("D:\\Apps\\scoop-manager.exe"));
        assert!(script.contains("--minimized"));
    }

    #[test]
    fn apply_staged_update_to_target_renames_existing_and_writes_new_exe() {
        let base = std::env::temp_dir().join(format!(
            "scoop_mgr_live_update_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let staging = base.join("staging");
        let install_dir = base.join("install");
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(&install_dir).unwrap();

        let target_exe = install_dir.join("scoop-manager.exe");
        let staged_exe = staging.join("scoop-manager.exe");
        fs::write(&target_exe, b"MZ-old-binary").unwrap();
        fs::write(&staged_exe, b"MZ-new-binary-1.2.1").unwrap();

        let applied =
            apply_staged_update_to_target(&staged_exe, &target_exe, Some(&staging), "1.2.1")
                .unwrap();
        assert_eq!(applied.version, "1.2.1");
        assert_eq!(applied.relaunch_exe, target_exe);
        assert_eq!(fs::read(&target_exe).unwrap(), b"MZ-new-binary-1.2.1");
        assert_eq!(
            fs::read(install_dir.join("scoop-manager.exe.old")).unwrap(),
            b"MZ-old-binary"
        );
        assert!(!staging.exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn parse_relaunch_wait_pid_handles_both_flag_forms() {
        assert_eq!(
            parse_relaunch_wait_pid(["scoop-manager.exe", "--relaunch-wait-pid", "12345"]),
            Some(12345)
        );
        assert_eq!(
            parse_relaunch_wait_pid(["scoop-manager.exe", "--relaunch-wait-pid=67890", "--minimized"]),
            Some(67890)
        );
        assert_eq!(parse_relaunch_wait_pid(["scoop-manager.exe", "--minimized"]), None);
        assert_eq!(
            parse_relaunch_wait_pid(["scoop-manager.exe", "--relaunch-wait-pid", "not-a-pid"]),
            None
        );
    }

    #[test]
    fn ready_restart_covers_same_or_older_versions_only() {
        let ready = AppliedUpdate {
            version: "1.2.1".into(),
            relaunch_exe: PathBuf::from(r"D:\scoop\apps\scoop-manager\current\scoop-manager.exe"),
        };
        assert!(!is_version_covered_by_ready_restart(None, "1.2.1"));
        assert!(is_version_covered_by_ready_restart(Some(&ready), "1.2.1"));
        assert!(is_version_covered_by_ready_restart(Some(&ready), "1.2.0"));
        assert!(!is_version_covered_by_ready_restart(Some(&ready), "1.2.2"));
    }
}
