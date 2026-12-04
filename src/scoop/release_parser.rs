use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Map, Value};

use super::runner::validate_token;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const INSTALLABLE_EXTS: &[&str] = &[
    ".tar.gz", ".tar.xz", ".tar.zst", ".tgz", ".zip", ".7z", ".exe", ".msi",
];

const EXCLUDED_EXTS: &[&str] = &[
    ".sha256",
    ".sha256sum",
    ".sha512",
    ".md5",
    ".sig",
    ".asc",
    ".gpg",
    ".xml",
    ".json",
    ".txt",
    ".yml",
    ".yaml",
    ".blockmap",
    ".pdb",
    ".sbom",
    ".dmg",
    ".pkg",
    ".deb",
    ".rpm",
    ".apk",
    ".ipa",
    ".appimage",
    ".snap",
    ".flatpak",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseSource {
    GitHub {
        owner: String,
        repo: String,
        tag: Option<String>,
        preferred_asset: Option<String>,
    },
    GitLab {
        base_url: String,
        project_path: String,
        tag: Option<String>,
    },
    Gitea {
        base_url: String,
        owner: String,
        repo: String,
        tag: Option<String>,
    },
    DirectUrl {
        url: String,
        filename: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchKind {
    X64,
    Arm64,
    X86,
    Neutral,
}

impl ArchKind {
    pub fn label(self) -> &'static str {
        match self {
            ArchKind::X64 => "x64",
            ArchKind::Arm64 => "arm64",
            ArchKind::X86 => "x86",
            ArchKind::Neutral => "通用",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
    pub sha256: Option<String>,
    pub arch: ArchKind,
    pub score: u32,
}

#[derive(Debug, Clone)]
pub struct ParsedRelease {
    pub source_kind: String,
    pub repo_url: String,
    pub suggested_name: String,
    pub tag_name: String,
    pub version: String,
    pub description: String,
    pub homepage: Option<String>,
    pub license: Option<String>,
    pub assets: Vec<ReleaseAsset>,
    pub supports_github_autoupdate: bool,
}

pub fn looks_like_release_url(input: &str) -> bool {
    let t = input.trim().to_ascii_lowercase();
    t.starts_with("https://")
        || t.starts_with("http://")
        || t.starts_with("github.com/")
        || t.starts_with("gitlab.com/")
        || t.starts_with("codeberg.org/")
}

fn has_installable_ext(name_lower: &str) -> bool {
    INSTALLABLE_EXTS.iter().any(|ext| name_lower.ends_with(ext))
}

pub fn sanitize_app_name(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '_' || lower == '.' {
            out.push(lower);
            last_dash = false;
        } else if (lower == '-' || lower == ' ') && !out.is_empty() && !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') || out.ends_with('.') {
        out.pop();
    }
    while out.starts_with('-') || out.starts_with('.') {
        out.remove(0);
    }
    if out.is_empty() {
        String::from("custom-app")
    } else {
        out
    }
}

pub fn clean_version(tag: &str) -> String {
    let trimmed = tag.trim();
    if let Some(rest) = trimmed.strip_prefix('v').or_else(|| trimmed.strip_prefix('V')) {
        if rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return rest.to_owned();
        }
    }
    if let Some(rest) = trimmed.strip_prefix("release-") {
        if rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return rest.to_owned();
        }
    }
    trimmed.to_owned()
}

pub fn parse_release_url(raw: &str) -> Result<ReleaseSource, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(String::from("请输入 Git 仓库或 Releases 链接"));
    }

    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };

    let without_frag = with_scheme.split('#').next().unwrap_or(&with_scheme);
    let clean_url = without_frag.split('?').next().unwrap_or(without_frag);
    let clean_trimmed = clean_url.trim_end_matches('/');

    let (scheme, rest) = clean_trimmed
        .split_once("://")
        .ok_or_else(|| String::from("链接格式无效，请以 https:// 开头"))?;
    if scheme != "http" && scheme != "https" {
        return Err(String::from("仅支持 http:// 或 https:// 链接"));
    }

    let mut segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 {
        return Err(String::from("链接缺少仓库所有者或项目名称"));
    }

    let host = segs[0].to_ascii_lowercase();
    let base_url = format!("{scheme}://{}", segs[0]);

    // Direct binary/archive URL (except GitHub download links which we also parse as GitHub releases)
    let last_seg = segs.last().copied().unwrap_or("");
    let last_lower = last_seg.to_ascii_lowercase();
    if host != "github.com" && has_installable_ext(&last_lower) {
        return Ok(ReleaseSource::DirectUrl {
            url: clean_url.to_owned(),
            filename: last_seg.to_owned(),
        });
    }

    if host == "github.com" || host == "www.github.com" {
        if segs.len() < 3 {
            return Err(String::from("GitHub 链接至少需要包含 owner/repo"));
        }
        let owner = segs[1].to_owned();
        let repo = segs[2].trim_end_matches(".git").to_owned();
        let tail = &segs[3..];
        let (tag, preferred_asset) = match tail {
            [] | ["releases"] | ["releases", "latest"] => (None, None),
            ["releases", "tag", t, ..] => (Some((*t).to_owned()), None),
            ["releases", "download", t, file, ..] => {
                (Some((*t).to_owned()), Some((*file).to_owned()))
            }
            ["releases", "download", t] => (Some((*t).to_owned()), None),
            _ => (None, None),
        };
        return Ok(ReleaseSource::GitHub {
            owner,
            repo,
            tag,
            preferred_asset,
        });
    }

    // GitLab style: /-/releases or gitlab.com/<ns...>/<repo>
    if let Some(dash_idx) = segs.iter().position(|&s| s == "-") {
        if dash_idx >= 3 && segs.get(dash_idx + 1).copied() == Some("releases") {
            let project_path = segs[1..dash_idx]
                .join("/")
                .trim_end_matches(".git")
                .to_owned();
            let tag = segs.get(dash_idx + 2).and_then(|s| {
                if *s == "permalink" {
                    None
                } else {
                    Some((*s).to_owned())
                }
            });
            return Ok(ReleaseSource::GitLab {
                base_url,
                project_path,
                tag,
            });
        }
    }

    if host == "gitlab.com" || host.contains("gitlab") {
        if let Some(last) = segs.last_mut() {
            *last = last.trim_end_matches(".git");
        }
        let project_path = segs[1..].join("/");
        return Ok(ReleaseSource::GitLab {
            base_url,
            project_path,
            tag: None,
        });
    }

    // Gitea / Codeberg / Forgejo style: /owner/repo[/releases[/tag/<tag>]]
    if host == "codeberg.org" || segs.get(3).copied() == Some("releases") {
        if segs.len() < 3 {
            return Err(String::from("仓库链接缺少 owner/repo"));
        }
        let owner = segs[1].to_owned();
        let repo = segs[2].trim_end_matches(".git").to_owned();
        let tag = match &segs[3..] {
            ["releases", "tag", t, ..] => Some((*t).to_owned()),
            _ => None,
        };
        return Ok(ReleaseSource::Gitea {
            base_url,
            owner,
            repo,
            tag,
        });
    }

    if has_installable_ext(&last_lower) {
        return Ok(ReleaseSource::DirectUrl {
            url: clean_url.to_owned(),
            filename: last_seg.to_owned(),
        });
    }

    Err(String::from(
        "暂无法识别该链接格式，请输入 GitHub / GitLab / Codeberg Releases 链接或直链安装包地址",
    ))
}

fn contains_token_word(haystack: &str, token: &str) -> bool {
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(token) {
        let abs = start + pos;
        let before_ok = abs == 0
            || !haystack[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        let after_idx = abs + token.len();
        let after_ok = after_idx >= haystack.len()
            || !haystack[after_idx..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        start = abs + token.len();
    }
    false
}

pub fn score_asset(filename: &str) -> (ArchKind, u32) {
    let lower = filename.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return (ArchKind::Neutral, 0);
    }

    if EXCLUDED_EXTS.iter().any(|ext| lower.ends_with(ext)) {
        return (ArchKind::Neutral, 0);
    }

    if !has_installable_ext(&lower) {
        return (ArchKind::Neutral, 0);
    }

    const NON_WIN: &[&str] = &[
        "linux", "darwin", "macos", "osx", "apple", "android", "ios", "freebsd", "netbsd",
        "openbsd", "musl",
    ];
    if NON_WIN.iter().any(|kw| contains_token_word(&lower, kw)) {
        return (ArchKind::Neutral, 0);
    }

    let arch = if lower.contains("arm64") || lower.contains("aarch64") {
        ArchKind::Arm64
    } else if lower.contains("x86_64")
        || contains_token_word(&lower, "x64")
        || lower.contains("amd64")
        || lower.contains("win64")
        || lower.contains("64bit")
        || lower.contains("64-bit")
    {
        ArchKind::X64
    } else if lower.contains("i686")
        || lower.contains("i386")
        || lower.contains("win32")
        || lower.contains("32bit")
        || lower.contains("32-bit")
        || contains_token_word(&lower, "x86")
    {
        ArchKind::X86
    } else {
        ArchKind::Neutral
    };

    let mut score = 20u32;

    let has_win_hint = lower.contains("windows")
        || lower.contains("win64")
        || lower.contains("win32")
        || contains_token_word(&lower, "win")
        || lower.contains("msvc")
        || lower.contains("pc-windows");
    if has_win_hint {
        score += 45;
    } else if lower.ends_with(".exe") || lower.ends_with(".msi") {
        score += 35;
    }

    let is_installer = lower.contains("setup")
        || lower.contains("installer")
        || contains_token_word(&lower, "install")
        || lower.ends_with(".msi");

    if lower.contains("portable") {
        score += 35;
    }
    if lower.ends_with(".zip") || lower.ends_with(".7z") {
        score += 25;
    } else if lower.ends_with(".exe") && !is_installer {
        score += 18;
    } else if lower.ends_with(".tar.gz")
        || lower.ends_with(".tar.xz")
        || lower.ends_with(".tar.zst")
        || lower.ends_with(".tgz")
    {
        score += 12;
    } else if is_installer {
        score += 5;
    }

    score += match arch {
        ArchKind::X64 => 30,
        ArchKind::Neutral => 15,
        ArchKind::X86 => 5,
        ArchKind::Arm64 => 3,
    };

    (arch, score)
}

fn read_github_token() -> Option<String> {
    if let Ok(t) = std::env::var("GITHUB_TOKEN") {
        if !t.trim().is_empty() {
            return Some(t.trim().to_owned());
        }
    }
    if let Ok(t) = std::env::var("SCOOP_GH_TOKEN") {
        if !t.trim().is_empty() {
            return Some(t.trim().to_owned());
        }
    }
    let profile = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    let cfg_path = PathBuf::from(profile)
        .join(".config")
        .join("scoop")
        .join("config.json");
    let raw = fs::read_to_string(cfg_path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val.get("gh_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn read_scoop_proxy() -> Option<String> {
    let profile = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    let cfg_path = PathBuf::from(profile)
        .join(".config")
        .join("scoop")
        .join("config.json");
    let raw = fs::read_to_string(cfg_path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let proxy = val.get("proxy").and_then(|v| v.as_str())?.trim();
    if proxy.is_empty()
        || proxy.eq_ignore_ascii_case("none")
        || proxy.eq_ignore_ascii_case("default")
    {
        return None;
    }
    if proxy.starts_with("http://")
        || proxy.starts_with("https://")
        || proxy.starts_with("socks5://")
        || proxy.starts_with("socks5h://")
    {
        Some(proxy.to_owned())
    } else if !proxy.contains('@') {
        Some(format!("http://{proxy}"))
    } else {
        None
    }
}

fn http_get(url: &str, extra_headers: &[(&str, &str)]) -> Result<String, String> {
    let run_once = |ipv4: bool| -> Result<std::process::Output, String> {
        let mut cmd = Command::new("curl.exe");
        cmd.args([
            "--silent",
            "--show-error",
            "--fail",
            "--location",
            "--max-time",
            "15",
            "-H",
            "User-Agent: scoop-manager/0.1",
        ]);
        if ipv4 {
            cmd.arg("--ipv4");
        }
        if let Some(proxy) = read_scoop_proxy() {
            cmd.arg("-x").arg(proxy);
        }
        for (k, v) in extra_headers {
            cmd.arg("-H").arg(format!("{k}: {v}"));
        }
        cmd.arg(url);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.output().map_err(|e| format!("无法调用 curl.exe: {e}"))
    };

    let mut out = run_once(true)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
        if err.contains("could not resolve") || err.contains("failed to connect") {
            if let Ok(retry) = run_once(false) {
                out = retry;
            }
        }
    }
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if err.is_empty() {
            format!("HTTP 请求失败（状态码 {:?}）", out.status.code())
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn resolve_effective_url(url: &str) -> Result<String, String> {
    let mut cmd = Command::new("curl.exe");
    cmd.args([
        "--silent",
        "--location",
        "--max-time",
        "15",
        "-I",
        "-o",
        "NUL",
        "-w",
        "%{url_effective}",
        "-H",
        "User-Agent: scoop-manager/0.1",
    ]);
    if let Some(proxy) = read_scoop_proxy() {
        cmd.arg("-x").arg(proxy);
    }
    cmd.arg(url);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let out = cmd
        .output()
        .map_err(|e| format!("无法调用 curl.exe: {e}"))?;
    if !out.status.success() {
        return Err(String::from("无法解析最新发行版跳转地址"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn url_encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn is_valid_sha256(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn parse_checksum_map(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        if is_valid_sha256(first) {
            if let Some(file_tok) = parts.next() {
                let clean_name = file_tok
                    .trim_start_matches('*')
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(file_tok);
                map.insert(clean_name.to_ascii_lowercase(), first.to_ascii_lowercase());
            } else {
                map.insert(String::from("__single__"), first.to_ascii_lowercase());
            }
        }
    }
    map
}

fn attach_checksums(
    assets: &mut [ReleaseAsset],
    raw_files: &[(String, String, u64)],
    headers: &[(&str, &str)],
) {
    let needs_hash = assets.iter().any(|a| a.sha256.is_none());
    if !needs_hash {
        return;
    }

    let mut sum_file_urls = Vec::new();
    for (name, url, size) in raw_files {
        let lower = name.to_ascii_lowercase();
        if *size <= 131_072
            && (lower == "sha256sums"
                || lower == "sha256sums.txt"
                || lower == "checksums.txt"
                || lower == "sha256.txt"
                || lower.ends_with(".sha256")
                || lower.ends_with(".sha256sum"))
        {
            sum_file_urls.push((lower, url.clone()));
        }
    }

    // Prefer consolidated checksums files first, then per-asset .sha256 matching top asset
    let mut bulk_map: HashMap<String, String> = HashMap::new();
    for (lower, url) in &sum_file_urls {
        if lower == "sha256sums"
            || lower == "sha256sums.txt"
            || lower == "checksums.txt"
            || lower == "sha256.txt"
        {
            if let Ok(body) = http_get(url, headers) {
                bulk_map.extend(parse_checksum_map(&body));
            }
            break;
        }
    }

    for asset in assets.iter_mut() {
        if asset.sha256.is_some() {
            continue;
        }
        let key = asset.name.to_ascii_lowercase();
        if let Some(h) = bulk_map.get(&key) {
            asset.sha256 = Some(h.clone());
            continue;
        }
        let sidecar_sha = format!("{key}.sha256");
        let sidecar_sum = format!("{key}.sha256sum");
        if let Some((_, url)) = sum_file_urls
            .iter()
            .find(|(n, _)| *n == sidecar_sha || *n == sidecar_sum)
        {
            if let Ok(body) = http_get(url, headers) {
                let parsed = parse_checksum_map(&body);
                if let Some(h) = parsed.get(&key).or_else(|| parsed.get("__single__")) {
                    asset.sha256 = Some(h.clone());
                }
            }
        }
    }
}

fn finalize_assets(
    raw_items: Vec<(String, String, u64, Option<String>)>,
    preferred_asset: Option<&str>,
    headers: &[(&str, &str)],
) -> Result<Vec<ReleaseAsset>, String> {
    let raw_for_sums: Vec<(String, String, u64)> = raw_items
        .iter()
        .map(|(n, u, s, _)| (n.clone(), u.clone(), *s))
        .collect();

    let mut windows_assets = Vec::new();
    for (name, download_url, size, sha256) in raw_items {
        let (arch, mut score) = score_asset(&name);
        if score == 0 {
            continue;
        }
        if preferred_asset.is_some_and(|p| p.eq_ignore_ascii_case(&name)) {
            score += 500;
        }
        windows_assets.push(ReleaseAsset {
            name,
            download_url,
            size,
            sha256,
            arch,
            score,
        });
    }

    if windows_assets.is_empty() {
        return Err(String::from("该发行版中未找到适用于 Windows 的安装包资产"));
    }

    windows_assets.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });

    attach_checksums(&mut windows_assets, &raw_for_sums, headers);
    Ok(windows_assets)
}

fn fetch_github_via_html_fallback(
    owner: &str,
    repo: &str,
    tag_opt: Option<&str>,
    preferred_asset: Option<&str>,
) -> Result<ParsedRelease, String> {
    let tag = if let Some(t) = tag_opt {
        t.to_owned()
    } else {
        let latest_url = format!("https://github.com/{owner}/{repo}/releases/latest");
        let eff = resolve_effective_url(&latest_url)?;
        eff.rsplit('/')
            .next()
            .filter(|s| !s.is_empty() && *s != "releases")
            .ok_or_else(|| String::from("未能从 GitHub 获取最新发行版标签"))?
            .to_owned()
    };

    let expanded_url = format!("https://github.com/{owner}/{repo}/releases/expanded_assets/{tag}");
    let html = http_get(&expanded_url, &[])?;
    let needle = format!("/{owner}/{repo}/releases/download/");
    let mut raw_items = Vec::new();
    let mut scan_from = 0;

    while let Some(pos) = html[scan_from..].find(&needle) {
        let abs = scan_from + pos;
        let rest = &html[abs..];
        let end = rest.find('"').unwrap_or(rest.len());
        let rel_path = &rest[..end];
        let full_url = format!("https://github.com{rel_path}");
        if let Some(filename) = rel_path.rsplit('/').next() {
            if !filename.is_empty() && !raw_items.iter().any(|(n, _, _, _): &(String, String, u64, Option<String>)| n == filename) {
                raw_items.push((filename.to_owned(), full_url, 0u64, None));
            }
        }
        scan_from = abs + end;
    }

    let assets = finalize_assets(raw_items, preferred_asset, &[])?;
    let version = clean_version(&tag);

    Ok(ParsedRelease {
        source_kind: String::from("GitHub"),
        repo_url: format!("https://github.com/{owner}/{repo}"),
        suggested_name: sanitize_app_name(repo),
        tag_name: tag,
        version,
        description: String::new(),
        homepage: Some(format!("https://github.com/{owner}/{repo}")),
        license: None,
        assets,
        supports_github_autoupdate: true,
    })
}

fn fetch_github_release(
    owner: &str,
    repo: &str,
    tag_opt: Option<&str>,
    preferred_asset: Option<&str>,
) -> Result<ParsedRelease, String> {
    let token = read_github_token();
    let mut header_storage: Vec<(&str, String)> = vec![("Accept", String::from("application/vnd.github+json"))];
    if let Some(tok) = token {
        header_storage.push(("Authorization", format!("Bearer {tok}")));
    }
    let headers: Vec<(&str, &str)> = header_storage
        .iter()
        .map(|(k, v)| (*k, v.as_str()))
        .collect();

    let repo_api = format!("https://api.github.com/repos/{owner}/{repo}");
    let repo_json: Option<Value> = http_get(&repo_api, &headers)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    let rel_api = match tag_opt {
        Some(tag) => format!("https://api.github.com/repos/{owner}/{repo}/releases/tags/{tag}"),
        None => format!("https://api.github.com/repos/{owner}/{repo}/releases/latest"),
    };

    let rel_val: Value = match http_get(&rel_api, &headers) {
        Ok(raw) => serde_json::from_str(&raw).map_err(|e| format!("解析 GitHub JSON 失败: {e}"))?,
        Err(err) => {
            if tag_opt.is_none() && (err.contains("404") || err.contains("Not Found")) {
                let list_api =
                    format!("https://api.github.com/repos/{owner}/{repo}/releases?per_page=5");
                match http_get(&list_api, &headers) {
                    Ok(list_raw) => {
                        let arr: Vec<Value> = serde_json::from_str(&list_raw)
                            .map_err(|e| format!("解析 GitHub Releases 列表失败: {e}"))?;
                        arr.into_iter()
                            .find(|item| {
                                item.get("assets")
                                    .and_then(|a| a.as_array())
                                    .is_some_and(|a| !a.is_empty())
                            })
                            .ok_or_else(|| String::from("该 GitHub 仓库暂无可下载的 Release 资产"))?
                    }
                    Err(_) => {
                        return fetch_github_via_html_fallback(owner, repo, tag_opt, preferred_asset);
                    }
                }
            } else {
                return fetch_github_via_html_fallback(owner, repo, tag_opt, preferred_asset)
                    .map_err(|_| format!("请求 GitHub API 失败: {err}"));
            }
        }
    };

    let tag_name = rel_val
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    if tag_name.is_empty() {
        return Err(String::from("GitHub Release 响应中缺少 tag_name"));
    }

    let raw_assets = rel_val
        .get("assets")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut items = Vec::new();
    for asset in raw_assets {
        let Some(name) = asset.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(url) = asset.get("browser_download_url").and_then(|v| v.as_str()) else {
            continue;
        };
        let size = asset.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
        let digest = asset
            .get("digest")
            .and_then(|v| v.as_str())
            .and_then(|d| d.strip_prefix("sha256:"))
            .filter(|h| is_valid_sha256(h))
            .map(str::to_ascii_lowercase);
        items.push((name.to_owned(), url.to_owned(), size, digest));
    }

    let assets = finalize_assets(items, preferred_asset, &headers)?;

    let description = repo_json
        .as_ref()
        .and_then(|r| r.get("description"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_owned();

    let homepage = repo_json
        .as_ref()
        .and_then(|r| r.get("homepage"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
        .map(str::to_owned)
        .or_else(|| Some(format!("https://github.com/{owner}/{repo}")));

    let license = repo_json
        .as_ref()
        .and_then(|r| r.get("license"))
        .and_then(|l| l.get("spdx_id"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty() && *s != "NOASSERTION")
        .map(str::to_owned);

    let version = clean_version(&tag_name);

    Ok(ParsedRelease {
        source_kind: String::from("GitHub"),
        repo_url: format!("https://github.com/{owner}/{repo}"),
        suggested_name: sanitize_app_name(repo),
        tag_name,
        version,
        description,
        homepage,
        license,
        assets,
        supports_github_autoupdate: true,
    })
}

fn fetch_gitlab_release(
    base_url: &str,
    project_path: &str,
    tag_opt: Option<&str>,
) -> Result<ParsedRelease, String> {
    let encoded = url_encode_component(project_path);
    let proj_api = format!("{base_url}/api/v4/projects/{encoded}");
    let proj_json: Option<Value> = http_get(&proj_api, &[])
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    let rel_api = match tag_opt {
        Some(tag) => format!(
            "{base_url}/api/v4/projects/{encoded}/releases/{}",
            url_encode_component(tag)
        ),
        None => format!("{base_url}/api/v4/projects/{encoded}/releases?per_page=5"),
    };
    let raw = http_get(&rel_api, &[]).map_err(|e| format!("请求 GitLab Releases 失败: {e}"))?;
    let val: Value =
        serde_json::from_str(&raw).map_err(|e| format!("解析 GitLab JSON 失败: {e}"))?;

    let rel_val = if val.is_array() {
        val.as_array()
            .and_then(|arr| arr.first())
            .cloned()
            .ok_or_else(|| String::from("该 GitLab 项目暂无发行版"))?
    } else {
        val
    };

    let tag_name = rel_val
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    if tag_name.is_empty() {
        return Err(String::from("GitLab Release 缺少 tag_name"));
    }

    let links = rel_val
        .get("assets")
        .and_then(|a| a.get("links"))
        .and_then(|l| l.as_array())
        .cloned()
        .unwrap_or_default();

    let mut items = Vec::new();
    for link in links {
        let url = link
            .get("direct_asset_url")
            .or_else(|| link.get("url"))
            .and_then(|v| v.as_str());
        let Some(url) = url else { continue };
        let name = link
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| url.rsplit('/').next().unwrap_or("asset"));
        items.push((name.to_owned(), url.to_owned(), 0u64, None));
    }

    let assets = finalize_assets(items, None, &[])?;
    let repo_name = project_path.rsplit('/').next().unwrap_or("gitlab-app");
    let description = proj_json
        .as_ref()
        .and_then(|p| p.get("description"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_owned();

    Ok(ParsedRelease {
        source_kind: String::from("GitLab"),
        repo_url: format!("{base_url}/{project_path}"),
        suggested_name: sanitize_app_name(repo_name),
        tag_name: tag_name.clone(),
        version: clean_version(&tag_name),
        description,
        homepage: Some(format!("{base_url}/{project_path}")),
        license: None,
        assets,
        supports_github_autoupdate: false,
    })
}

fn fetch_gitea_release(
    base_url: &str,
    owner: &str,
    repo: &str,
    tag_opt: Option<&str>,
) -> Result<ParsedRelease, String> {
    let repo_api = format!("{base_url}/api/v1/repos/{owner}/{repo}");
    let repo_json: Option<Value> = http_get(&repo_api, &[])
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    let rel_api = match tag_opt {
        Some(tag) => format!("{base_url}/api/v1/repos/{owner}/{repo}/releases/tags/{tag}"),
        None => format!("{base_url}/api/v1/repos/{owner}/{repo}/releases?limit=5"),
    };
    let raw = http_get(&rel_api, &[]).map_err(|e| format!("请求 Gitea/Codeberg 失败: {e}"))?;
    let val: Value =
        serde_json::from_str(&raw).map_err(|e| format!("解析 Gitea JSON 失败: {e}"))?;

    let rel_val = if val.is_array() {
        val.as_array()
            .and_then(|arr| arr.first())
            .cloned()
            .ok_or_else(|| String::from("该仓库暂无发行版"))?
    } else {
        val
    };

    let tag_name = rel_val
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    if tag_name.is_empty() {
        return Err(String::from("发行版响应中缺少 tag_name"));
    }

    let raw_assets = rel_val
        .get("assets")
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default();

    let mut items = Vec::new();
    for asset in raw_assets {
        let Some(name) = asset.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(url) = asset.get("browser_download_url").and_then(|v| v.as_str()) else {
            continue;
        };
        let size = asset.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
        items.push((name.to_owned(), url.to_owned(), size, None));
    }

    let assets = finalize_assets(items, None, &[])?;
    let description = repo_json
        .as_ref()
        .and_then(|r| r.get("description"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_owned();

    Ok(ParsedRelease {
        source_kind: String::from("Gitea"),
        repo_url: format!("{base_url}/{owner}/{repo}"),
        suggested_name: sanitize_app_name(repo),
        tag_name: tag_name.clone(),
        version: clean_version(&tag_name),
        description,
        homepage: Some(format!("{base_url}/{owner}/{repo}")),
        license: None,
        assets,
        supports_github_autoupdate: false,
    })
}

pub fn fetch_and_parse_release(raw_url: &str) -> Result<ParsedRelease, String> {
    match parse_release_url(raw_url)? {
        ReleaseSource::GitHub {
            owner,
            repo,
            tag,
            preferred_asset,
        } => fetch_github_release(&owner, &repo, tag.as_deref(), preferred_asset.as_deref()),
        ReleaseSource::GitLab {
            base_url,
            project_path,
            tag,
        } => fetch_gitlab_release(&base_url, &project_path, tag.as_deref()),
        ReleaseSource::Gitea {
            base_url,
            owner,
            repo,
            tag,
        } => fetch_gitea_release(&base_url, &owner, &repo, tag.as_deref()),
        ReleaseSource::DirectUrl { url, filename } => {
            let (arch, score) = score_asset(&filename);
            let stem = filename
                .split('.')
                .next()
                .unwrap_or("custom-app");
            let suggested_name = sanitize_app_name(stem);
            Ok(ParsedRelease {
                source_kind: String::from("直链安装包"),
                repo_url: url.clone(),
                suggested_name,
                tag_name: String::from("1.0.0"),
                version: String::from("1.0.0"),
                description: format!("从直链安装包构建：{filename}"),
                homepage: None,
                license: None,
                assets: vec![ReleaseAsset {
                    name: filename,
                    download_url: url,
                    size: 0,
                    sha256: None,
                    arch,
                    score: score.max(1),
                }],
                supports_github_autoupdate: false,
            })
        }
    }
}

fn format_scoop_url(asset: &ReleaseAsset, app_name: &str) -> (String, bool) {
    let lower = asset.name.to_ascii_lowercase();
    let is_installer = lower.contains("setup") || lower.contains("installer");
    if lower.ends_with(".exe") && !is_installer {
        (format!("{}#/{app_name}.exe", asset.download_url), true)
    } else {
        (asset.download_url.clone(), false)
    }
}

fn find_arm64_pair<'a>(primary: &ReleaseAsset, all: &'a [ReleaseAsset]) -> Option<&'a ReleaseAsset> {
    if primary.arch == ArchKind::Arm64 {
        return None;
    }
    let primary_ext = INSTALLABLE_EXTS
        .iter()
        .find(|ext| primary.name.to_ascii_lowercase().ends_with(*ext))?;
    all.iter().find(|cand| {
        cand.arch == ArchKind::Arm64 && cand.name.to_ascii_lowercase().ends_with(primary_ext)
    })
}

pub fn generate_manifest_json(
    parsed: &ParsedRelease,
    app_name_raw: &str,
    selected_idx: usize,
    custom_bin: &str,
    enable_autoupdate: bool,
) -> Result<String, String> {
    let app_name = sanitize_app_name(app_name_raw);
    if !validate_token(&app_name) {
        return Err(String::from("软件包名称包含非法字符"));
    }
    let primary = parsed
        .assets
        .get(selected_idx)
        .or_else(|| parsed.assets.first())
        .ok_or_else(|| String::from("未选择有效的安装包资产"))?;

    let (primary_url, is_standalone_exe) = format_scoop_url(primary, &app_name);
    let mut root = Map::new();
    root.insert("version".into(), Value::String(parsed.version.clone()));
    if !parsed.description.is_empty() {
        root.insert(
            "description".into(),
            Value::String(parsed.description.clone()),
        );
    }
    if let Some(ref hp) = parsed.homepage {
        root.insert("homepage".into(), Value::String(hp.clone()));
    }
    if let Some(ref lic) = parsed.license {
        root.insert("license".into(), Value::String(lic.clone()));
    }

    let mut arch_map = Map::new();
    let mut x64_obj = Map::new();
    x64_obj.insert("url".into(), Value::String(primary_url.clone()));
    if let Some(ref hash) = primary.sha256 {
        x64_obj.insert("hash".into(), Value::String(hash.clone()));
    }
    let primary_key = if primary.arch == ArchKind::Arm64 {
        "arm64"
    } else if primary.arch == ArchKind::X86 {
        "32bit"
    } else {
        "64bit"
    };
    arch_map.insert(primary_key.into(), Value::Object(x64_obj));

    let arm_pair = if primary_key == "64bit" {
        find_arm64_pair(primary, &parsed.assets)
    } else {
        None
    };

    let mut arm_url_formatted: Option<String> = None;
    if let Some(arm) = arm_pair {
        let (arm_url, _) = format_scoop_url(arm, &app_name);
        let mut arm_obj = Map::new();
        arm_obj.insert("url".into(), Value::String(arm_url.clone()));
        if let Some(ref hash) = arm.sha256 {
            arm_obj.insert("hash".into(), Value::String(hash.clone()));
        }
        arch_map.insert("arm64".into(), Value::Object(arm_obj));
        arm_url_formatted = Some(arm_url);
    }

    root.insert("architecture".into(), Value::Object(arch_map));

    let bin_trimmed = custom_bin.trim();
    if !bin_trimmed.is_empty() {
        root.insert("bin".into(), Value::String(bin_trimmed.to_owned()));
    } else if is_standalone_exe {
        root.insert("bin".into(), Value::String(format!("{app_name}.exe")));
    }

    if enable_autoupdate
        && parsed.supports_github_autoupdate
        && primary_url.contains(&parsed.version)
    {
        let mut checkver = Map::new();
        checkver.insert("github".into(), Value::String(parsed.repo_url.clone()));
        root.insert("checkver".into(), Value::Object(checkver));

        let mut auto_arch = Map::new();
        let mut auto_primary = Map::new();
        auto_primary.insert(
            "url".into(),
            Value::String(primary_url.replace(&parsed.version, "$version")),
        );
        auto_arch.insert(primary_key.into(), Value::Object(auto_primary));

        if let Some(arm_url) = arm_url_formatted {
            if arm_url.contains(&parsed.version) {
                let mut auto_arm = Map::new();
                auto_arm.insert(
                    "url".into(),
                    Value::String(arm_url.replace(&parsed.version, "$version")),
                );
                auto_arch.insert("arm64".into(), Value::Object(auto_arm));
            }
        }

        let mut autoupdate = Map::new();
        autoupdate.insert("architecture".into(), Value::Object(auto_arch));
        root.insert("autoupdate".into(), Value::Object(autoupdate));
    }

    serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|e| format!("序列化 Scoop Manifest 失败: {e}"))
}

pub fn save_manifest_to_local_bucket(
    scoop_root: &Path,
    app_name: &str,
    json: &str,
) -> Result<PathBuf, String> {
    let clean_name = sanitize_app_name(app_name);
    if !validate_token(&clean_name) {
        return Err(String::from("无效的软件包名称"));
    }
    let bucket_dir = scoop_root.join("buckets").join("local").join("bucket");
    fs::create_dir_all(&bucket_dir)
        .map_err(|e| format!("无法创建 local 软件源目录 {}: {e}", bucket_dir.display()))?;
    let target = bucket_dir.join(format!("{clean_name}.json"));
    fs::write(&target, json)
        .map_err(|e| format!("写入清单文件失败 {}: {e}", target.display()))?;
    Ok(target)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PeSubsystem {
    Gui,
    Cui,
    Unknown,
}

fn detect_pe_subsystem(exe_path: &Path) -> PeSubsystem {
    let Ok(mut file) = fs::File::open(exe_path) else {
        return PeSubsystem::Unknown;
    };
    let mut buf = [0u8; 4096];
    let Ok(n) = file.read(&mut buf) else {
        return PeSubsystem::Unknown;
    };
    let data = &buf[..n];
    if data.len() < 0x40 || &data[0..2] != b"MZ" {
        return PeSubsystem::Unknown;
    }
    let lfanew = u32::from_le_bytes([data[0x3c], data[0x3d], data[0x3e], data[0x3f]]) as usize;
    let sub_off = lfanew.saturating_add(24).saturating_add(68);
    if sub_off + 2 > data.len() || &data[lfanew..lfanew + 4] != b"PE\0\0" {
        return PeSubsystem::Unknown;
    }
    match u16::from_le_bytes([data[sub_off], data[sub_off + 1]]) {
        2 => PeSubsystem::Gui,
        3 => PeSubsystem::Cui,
        _ => PeSubsystem::Unknown,
    }
}

pub(crate) fn is_gui_executable(exe_path: &Path) -> bool {
    detect_pe_subsystem(exe_path) == PeSubsystem::Gui
}

fn collect_exes(dir: &Path, prefix: &str, depth: u8, out: &mut Vec<(String, u64, u8)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let rel = if prefix.is_empty() {
            fname.to_owned()
        } else {
            format!("{prefix}\\{fname}")
        };
        if path.is_file() {
            let lower = fname.to_ascii_lowercase();
            if lower.ends_with(".exe") {
                let skip = ["uninstall", "unins000", "crashpad", "updater", "elevate", "conpty", "openconsole"]
                    .iter()
                    .any(|bad| lower.contains(bad));
                if !skip {
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    out.push((rel, size, depth));
                }
            }
        } else if path.is_dir() && depth < 2 {
            collect_exes(&path, &rel, depth + 1, out);
        }
    }
}

fn title_case_app(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

pub fn enrich_installed_manifest_bins(scoop_root: &Path, app_name: &str) -> Option<String> {
    let current_dir = scoop_root.join("apps").join(app_name).join("current");
    if !current_dir.is_dir() {
        return None;
    }

    let manifest_path = ["scoop-manifest.json", "manifest.json"]
        .iter()
        .map(|n| current_dir.join(n))
        .find(|p| p.is_file())?;

    let raw = fs::read_to_string(&manifest_path).ok()?;
    let mut manifest_val: Value = serde_json::from_str(&raw).ok()?;
    if manifest_val.get("bin").is_some() {
        return None;
    }

    let mut exes = Vec::new();
    collect_exes(&current_dir, "", 1, &mut exes);
    if exes.is_empty() {
        return None;
    }

    let app_lower = app_name.to_ascii_lowercase();
    exes.sort_by(|a, b| {
        let score_fn = |item: &(String, u64, u8)| -> (u32, u64) {
            let fname = item
                .0
                .rsplit('\\')
                .next()
                .unwrap_or(&item.0)
                .to_ascii_lowercase();
            let stem = fname.trim_end_matches(".exe");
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
        score_fn(b).cmp(&score_fn(a))
    });

    let chosen_rel = exes.first()?.0.clone();
    let chosen_full = current_dir.join(&chosen_rel);
    let subsystem = detect_pe_subsystem(&chosen_full);

    if let Some(obj) = manifest_val.as_object_mut() {
        obj.insert("bin".into(), Value::String(chosen_rel.clone()));
        if subsystem == PeSubsystem::Gui && obj.get("shortcuts").is_none() {
            obj.insert(
                "shortcuts".into(),
                Value::Array(vec![Value::Array(vec![
                    Value::String(chosen_rel.clone()),
                    Value::String(title_case_app(app_name)),
                ])]),
            );
        }
    }

    if let Ok(updated_json) = serde_json::to_string_pretty(&manifest_val) {
        let _ = fs::write(&manifest_path, &updated_json);
        let local_manifest = scoop_root
            .join("buckets")
            .join("local")
            .join("bucket")
            .join(format!("{app_name}.json"));
        if local_manifest.is_file() {
            let _ = fs::write(&local_manifest, &updated_json);
        }
    }

    Some(chosen_rel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_github_gitlab_codeberg_and_direct_urls() {
        assert_eq!(
            parse_release_url("https://github.com/BurntSushi/ripgrep/releases/tag/14.1.1").unwrap(),
            ReleaseSource::GitHub {
                owner: "BurntSushi".into(),
                repo: "ripgrep".into(),
                tag: Some("14.1.1".into()),
                preferred_asset: None,
            }
        );
        assert_eq!(
            parse_release_url("github.com/DEEIX-AI/Winc").unwrap(),
            ReleaseSource::GitHub {
                owner: "DEEIX-AI".into(),
                repo: "Winc".into(),
                tag: None,
                preferred_asset: None,
            }
        );
        assert_eq!(
            parse_release_url(
                "https://github.com/DEEIX-AI/Winc/releases/download/v0.2.441/Winc-0.2.441-windows-x64-portable.zip"
            )
            .unwrap(),
            ReleaseSource::GitHub {
                owner: "DEEIX-AI".into(),
                repo: "Winc".into(),
                tag: Some("v0.2.441".into()),
                preferred_asset: Some("Winc-0.2.441-windows-x64-portable.zip".into()),
            }
        );
        assert_eq!(
            parse_release_url("https://gitlab.com/group/sub/mytool/-/releases/v1.2.0").unwrap(),
            ReleaseSource::GitLab {
                base_url: "https://gitlab.com".into(),
                project_path: "group/sub/mytool".into(),
                tag: Some("v1.2.0".into()),
            }
        );
        assert_eq!(
            parse_release_url("https://codeberg.org/forge/app/releases/tag/v0.4.0").unwrap(),
            ReleaseSource::Gitea {
                base_url: "https://codeberg.org".into(),
                owner: "forge".into(),
                repo: "app".into(),
                tag: Some("v0.4.0".into()),
            }
        );
        assert!(matches!(
            parse_release_url("https://example.com/files/tool-1.0-win64.zip").unwrap(),
            ReleaseSource::DirectUrl { .. }
        ));
    }

    #[test]
    fn asset_scorer_prefers_windows_x64_portable_over_other_platforms_and_installers() {
        let (_, win_portable) = score_asset("Winc-0.2.441-windows-x64-portable.zip");
        let (_, win_setup) = score_asset("Winc-0.2.441-windows-x64-setup.exe");
        let (_, win_arm64) = score_asset("Winc-0.2.441-windows-arm64-portable.zip");
        let (_, appcast) = score_asset("appcast-windows.xml");
        let (_, macos) = score_asset("Winc-0.2.441-macos-arm64.dmg");
        let (_, linux) = score_asset("Winc-0.2.441-linux-x86_64.AppImage");
        let (_, sha) = score_asset("Winc-0.2.441-windows-x64-portable.zip.sha256");

        assert!(win_portable > win_setup);
        assert!(win_portable > win_arm64);
        assert_eq!(appcast, 0);
        assert_eq!(macos, 0);
        assert_eq!(linux, 0);
        assert_eq!(sha, 0);
    }

    #[test]
    fn manifest_generator_handles_pairs_standalone_exe_and_autoupdate() {
        let parsed = ParsedRelease {
            source_kind: "GitHub".into(),
            repo_url: "https://github.com/acme/demo".into(),
            suggested_name: "demo".into(),
            tag_name: "v1.2.3".into(),
            version: "1.2.3".into(),
            description: "Demo tool".into(),
            homepage: Some("https://github.com/acme/demo".into()),
            license: Some("MIT".into()),
            assets: vec![
                ReleaseAsset {
                    name: "demo-1.2.3-windows-x64-portable.zip".into(),
                    download_url: "https://github.com/acme/demo/releases/download/v1.2.3/demo-1.2.3-windows-x64-portable.zip".into(),
                    size: 1024,
                    sha256: Some("a".repeat(64)),
                    arch: ArchKind::X64,
                    score: 120,
                },
                ReleaseAsset {
                    name: "demo-1.2.3-windows-arm64-portable.zip".into(),
                    download_url: "https://github.com/acme/demo/releases/download/v1.2.3/demo-1.2.3-windows-arm64-portable.zip".into(),
                    size: 1024,
                    sha256: Some("b".repeat(64)),
                    arch: ArchKind::Arm64,
                    score: 90,
                },
            ],
            supports_github_autoupdate: true,
        };

        let json = generate_manifest_json(&parsed, "demo", 0, "", true).unwrap();
        let val: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(val["version"], "1.2.3");
        assert!(val["architecture"]["64bit"]["url"].as_str().is_some());
        assert!(val["architecture"]["arm64"]["url"].as_str().is_some());
        assert_eq!(val["checkver"]["github"], "https://github.com/acme/demo");
        assert_eq!(
            val["autoupdate"]["architecture"]["64bit"]["url"],
            "https://github.com/acme/demo/releases/download/v$version/demo-$version-windows-x64-portable.zip"
        );
    }
}
