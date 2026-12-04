use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::{json, Value};

use super::release_parser::sanitize_app_name;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const SCOOP_SEARCH_URL: &str =
    "https://scoopsearch.search.windows.net/indexes/apps/docs/search?api-version=2020-06-30";
const SCOOP_SEARCH_PUBLIC_KEY: &str = "78CB5DCD0A7ABACE5B4DC3C34BC54C8F";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnlineBucketApp {
    pub name: String,
    pub version: String,
    pub description: String,
    pub homepage: Option<String>,
    pub license: Option<String>,
    pub bucket_name: String,
    pub bucket_repo: String,
    pub official: bool,
    pub stars: u64,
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

pub fn derive_bucket_name(repo_url: &str, official: bool) -> String {
    let trimmed = repo_url.trim().trim_end_matches('/').trim_end_matches(".git");
    let lower = trimmed.to_ascii_lowercase();
    if official {
        if lower.ends_with("/main") {
            return String::from("main");
        }
        if lower.ends_with("/extras") {
            return String::from("extras");
        }
        if lower.ends_with("/versions") {
            return String::from("versions");
        }
        if lower.ends_with("/scoop-nerd-fonts") || lower.ends_with("/nerd-fonts") {
            return String::from("nerd-fonts");
        }
        if lower.ends_with("/java") {
            return String::from("java");
        }
        if lower.ends_with("/scoop-games") || lower.ends_with("/games") {
            return String::from("games");
        }
        if lower.ends_with("/nonportable") {
            return String::from("nonportable");
        }
        if lower.ends_with("/php") {
            return String::from("php");
        }
    }
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 2 {
        let owner = parts[parts.len() - 2];
        let repo = parts[parts.len() - 1];
        sanitize_app_name(&format!("{owner}_{repo}"))
    } else {
        sanitize_app_name(parts.last().copied().unwrap_or("community"))
    }
}

pub fn parse_online_search_response(raw: &str) -> Result<(usize, Vec<OnlineBucketApp>), String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("解析在线搜索响应失败: {e}"))?;
    let total = val
        .get("@odata.count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    let items = val
        .get("value")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(name) = item.get("Name").and_then(|v| v.as_str()).map(str::trim) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let version = item
            .get("Version")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        let description = item
            .get("Description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        let homepage = item
            .get("Homepage")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
            .map(str::to_owned);
        let license = item
            .get("License")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let meta = item.get("Metadata");
        let bucket_repo = meta
            .and_then(|m| m.get("Repository"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        if bucket_repo.is_empty() {
            continue;
        }
        let official = meta
            .and_then(|m| m.get("OfficialRepository"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let stars = meta
            .and_then(|m| m.get("RepositoryStars"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let bucket_name = derive_bucket_name(&bucket_repo, official);

        out.push(OnlineBucketApp {
            name: name.to_owned(),
            version,
            description,
            homepage,
            license,
            bucket_name,
            bucket_repo,
            official,
            stars,
        });
    }

    Ok((total, out))
}

pub fn search_scoop_online(query: &str, top: usize) -> Result<(usize, Vec<OnlineBucketApp>), String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(String::from("请输入要搜索的软件关键词"));
    }

    let payload = json!({
        "count": true,
        "search": trimmed,
        "searchMode": "all",
        "top": top.clamp(1, 50),
        "orderby": "search.score() desc, Metadata/OfficialRepositoryNumber desc, Metadata/RepositoryStars desc"
    })
    .to_string();

    let run_once = |ipv4: bool| -> Result<std::process::Output, String> {
        let mut cmd = Command::new("curl.exe");
        cmd.args([
            "--silent",
            "--show-error",
            "--fail",
            "--max-time",
            "12",
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-H",
            &format!("api-key: {SCOOP_SEARCH_PUBLIC_KEY}"),
            "-H",
            "User-Agent: scoop-manager/1.0",
            "--data-raw",
            &payload,
        ]);
        if ipv4 {
            cmd.arg("--ipv4");
        }
        if let Some(proxy) = read_scoop_proxy() {
            cmd.arg("-x").arg(proxy);
        }
        cmd.arg(SCOOP_SEARCH_URL);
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
            format!("在线搜索请求失败（状态码 {:?}）", out.status.code())
        } else {
            format!("在线搜索失败：{err}")
        });
    }

    let body = String::from_utf8_lossy(&out.stdout);
    parse_online_search_response(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_official_and_community_bucket_names() {
        assert_eq!(
            derive_bucket_name("https://github.com/ScoopInstaller/Extras", true),
            "extras"
        );
        assert_eq!(
            derive_bucket_name("https://github.com/matthewjberger/scoop-nerd-fonts", true),
            "nerd-fonts"
        );
        assert_eq!(
            derive_bucket_name("https://github.com/Koimsurai/scoop-bucket", false),
            "koimsurai_scoop-bucket"
        );
    }

    #[test]
    fn parses_scoop_search_azure_payload() {
        let raw = r#"{
            "@odata.count": 42,
            "value": [
                {
                    "Name": "neovim",
                    "Version": "0.12.7",
                    "Description": "Vim-fork",
                    "Homepage": "https://neovim.io/",
                    "License": "Apache-2.0",
                    "Metadata": {
                        "Repository": "https://github.com/ScoopInstaller/Main",
                        "OfficialRepository": true,
                        "RepositoryStars": 1891
                    }
                }
            ]
        }"#;
        let (total, apps) = parse_online_search_response(raw).unwrap();
        assert_eq!(total, 42);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "neovim");
        assert_eq!(apps[0].bucket_name, "main");
        assert!(apps[0].official);
    }
}
