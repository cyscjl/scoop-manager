use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use rayon::prelude::*;
use serde_json::{Map, Value};

use super::release_parser::fetch_and_parse_release;
use super::runner::{is_error_output_line, strip_ansi, validate_token};
use super::scanner::is_version_newer;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalManifestSummary {
    pub name: String,
    pub path: PathBuf,
    pub version: String,
    pub description: String,
    pub github_repo: Option<String>,
    pub has_autoupdate: bool,
}

pub fn local_bucket_dir(scoop_root: &Path) -> PathBuf {
    scoop_root.join("buckets").join("local").join("bucket")
}

pub fn extract_github_checkver_repo(val: &Value) -> Option<String> {
    let checkver = val.get("checkver")?;
    let candidate = match checkver {
        Value::String(s) if s.eq_ignore_ascii_case("github") => {
            val.get("homepage").and_then(|v| v.as_str())
        }
        Value::Object(obj) => obj
            .get("github")
            .and_then(|v| v.as_str())
            .or_else(|| {
                let is_gh = obj
                    .get("url")
                    .and_then(|v| v.as_str())
                    .is_some_and(|u| u.contains("github.com"));
                if is_gh {
                    val.get("homepage").and_then(|v| v.as_str())
                } else {
                    None
                }
            }),
        _ => None,
    }?;
    let trimmed = candidate.trim().trim_end_matches('/');
    if trimmed.to_ascii_lowercase().contains("github.com/") {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

pub fn list_local_manifests(scoop_root: &Path) -> Vec<LocalManifestSummary> {
    let dir = local_bucket_dir(scoop_root);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else {
            continue;
        };
        let raw = fs::read_to_string(&path).unwrap_or_default();
        let val: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        let version = val
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .trim()
            .to_owned();
        let description = val
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        let github_repo = extract_github_checkver_repo(&val);
        let has_autoupdate = val.get("autoupdate").is_some();

        items.push(LocalManifestSummary {
            name,
            path,
            version,
            description,
            github_repo,
            has_autoupdate,
        });
    }
    items.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    items
}

pub fn read_local_manifest_raw(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("读取清单失败: {e}"))
}

pub fn save_local_manifest_raw(path: &Path, raw: &str) -> Result<String, String> {
    let val: Value =
        serde_json::from_str(raw.trim()).map_err(|e| format!("JSON 语法错误: {e}"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| String::from("清单顶层必须是 JSON 对象"))?;
    if obj
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        return Err(String::from("清单缺少有效的 version 字段"));
    }
    let pretty =
        serde_json::to_string_pretty(&val).map_err(|e| format!("格式化 JSON 失败: {e}"))?;
    fs::write(path, &pretty).map_err(|e| format!("保存清单失败: {e}"))?;
    Ok(pretty)
}

pub fn delete_local_manifest(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err(String::from("清单文件不存在"));
    }
    fs::remove_file(path).map_err(|e| format!("删除清单失败: {e}"))
}

fn expand_version_template(template: &str, version: &str) -> String {
    let mut parts = version.split('.');
    let major = parts.next().unwrap_or(version);
    let minor = parts.next().unwrap_or("0");
    let patch = parts.next().unwrap_or("0");
    template
        .replace("$version", version)
        .replace("$majorVersion", major)
        .replace("$minorVersion", minor)
        .replace("$patchVersion", patch)
}

fn strip_url_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

pub fn apply_autoupdate_to_manifest(
    manifest: &mut Value,
    new_version: &str,
    asset_hashes: &[(String, String)],
) -> Result<(), String> {
    let obj = manifest
        .as_object_mut()
        .ok_or_else(|| String::from("清单顶层不是对象"))?;
    let autoupdate = obj
        .get("autoupdate")
        .and_then(|v| v.as_object())
        .cloned()
        .ok_or_else(|| String::from("清单未配置 autoupdate"))?;

    let lookup_hash = |url: &str| -> Option<String> {
        let bare = strip_url_fragment(url);
        let fname = bare.rsplit('/').next().unwrap_or("");
        asset_hashes
            .iter()
            .find(|(u, _)| u.eq_ignore_ascii_case(bare))
            .or_else(|| {
                asset_hashes.iter().find(|(u, _)| {
                    u.rsplit('/')
                        .next()
                        .is_some_and(|n| !fname.is_empty() && n.eq_ignore_ascii_case(fname))
                })
            })
            .map(|(_, h)| h.clone())
    };

    let mut updated_any_url = false;

    if let Some(auto_arch) = autoupdate.get("architecture").and_then(|v| v.as_object()) {
        let arch_entry = obj
            .entry("architecture")
            .or_insert_with(|| Value::Object(Map::new()));
        let arch_map = arch_entry
            .as_object_mut()
            .ok_or_else(|| String::from("architecture 字段格式异常"))?;

        for (arch_key, auto_spec) in auto_arch {
            let Some(url_tpl) = auto_spec.get("url").and_then(|v| v.as_str()) else {
                continue;
            };
            let new_url = expand_version_template(url_tpl, new_version);
            let target_arch = arch_map
                .entry(arch_key.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            let Some(target_obj) = target_arch.as_object_mut() else {
                continue;
            };
            let had_hash = target_obj.get("hash").is_some();
            if let Some(h) = lookup_hash(&new_url) {
                target_obj.insert("hash".into(), Value::String(h));
            } else if had_hash {
                return Err(format!("未从 Release 元数据获取到 {arch_key} 的 SHA256"));
            }
            target_obj.insert("url".into(), Value::String(new_url));
            updated_any_url = true;
        }
    }

    if let Some(url_tpl) = autoupdate.get("url").and_then(|v| v.as_str()) {
        let new_url = expand_version_template(url_tpl, new_version);
        let had_hash = obj.get("hash").is_some();
        if let Some(h) = lookup_hash(&new_url) {
            obj.insert("hash".into(), Value::String(h));
        } else if had_hash {
            return Err(String::from("未从 Release 元数据获取到 SHA256"));
        }
        obj.insert("url".into(), Value::String(new_url));
        updated_any_url = true;
    }

    if !updated_any_url {
        return Err(String::from("autoupdate 中未找到可替换的 url 模板"));
    }

    obj.insert("version".into(), Value::String(new_version.to_owned()));
    Ok(())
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

fn run_ps_checkver_fallback(scoop_root: &Path, apps: &[String]) -> (bool, Vec<(String, bool)>) {
    let cv = scoop_root
        .join("apps")
        .join("scoop")
        .join("current")
        .join("bin")
        .join("checkver.ps1");
    let lb = local_bucket_dir(scoop_root);
    if !cv.is_file() || !lb.is_dir() {
        return (true, Vec::new());
    }

    let valid_apps: Vec<&str> = apps
        .iter()
        .filter(|a| validate_token(a) && !a.contains('/'))
        .map(String::as_str)
        .collect();
    if valid_apps.is_empty() {
        return (true, Vec::new());
    }

    let mut all_ok = true;
    let mut lines = Vec::new();
    for app in valid_apps {
        let script = format!(
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
             $OutputEncoding = [System.Text.Encoding]::UTF8; \
             & '{}' -App '{}' -Dir '{}' -Update",
            cv.display().to_string().replace('\'', "''"),
            app,
            lb.display().to_string().replace('\'', "''")
        );
        let mut cmd = Command::new(find_powershell());
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ])
        .env("SCOOP", scoop_root);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        match cmd.output() {
            Ok(out) => {
                if !out.status.success() {
                    all_ok = false;
                }
                for l in String::from_utf8_lossy(&out.stdout).lines() {
                    let clean = strip_ansi(l);
                    if !clean.is_empty() {
                        let is_err = is_error_output_line(&clean);
                        lines.push((clean, is_err));
                    }
                }
                for l in String::from_utf8_lossy(&out.stderr).lines() {
                    let clean = strip_ansi(l);
                    if !clean.is_empty() {
                        lines.push((clean, true));
                    }
                }
            }
            Err(err) => {
                all_ok = false;
                lines.push((format!("{app}: 调用 checkver.ps1 失败: {err}"), true));
            }
        }
    }
    (all_ok, lines)
}

enum SingleCheckOutcome {
    Line(String, bool),
    NeedsPsFallback(String),
}

/// Pure-Rust concurrent checkver + autoupdate for `buckets\local\bucket`.
/// Falls back to Scoop's `checkver.ps1` only for non-GitHub manifests or when
/// a newly released version has no published SHA256 checksum in GitHub metadata.
pub fn check_and_update_local_manifests_native(
    scoop_root: &Path,
    only_app: Option<&str>,
) -> (bool, Vec<(String, bool)>, Duration) {
    let start = Instant::now();
    let mut manifests = list_local_manifests(scoop_root);
    if let Some(filter) = only_app {
        manifests.retain(|m| m.name.eq_ignore_ascii_case(filter));
    }
    if manifests.is_empty() {
        return (true, Vec::new(), start.elapsed());
    }

    let outcomes: Vec<SingleCheckOutcome> = manifests
        .into_par_iter()
        .map(|item| {
            let Some(ref gh_repo) = item.github_repo else {
                return SingleCheckOutcome::NeedsPsFallback(item.name);
            };
            match fetch_and_parse_release(gh_repo) {
                Ok(parsed) => {
                    if !is_version_newer(&parsed.version, &item.version) {
                        return SingleCheckOutcome::Line(
                            format!("{}: {} (最新)", item.name, item.version),
                            false,
                        );
                    }
                    if !item.has_autoupdate {
                        return SingleCheckOutcome::Line(
                            format!(
                                "{}: {} -> {} (未配置 autoupdate)",
                                item.name, item.version, parsed.version
                            ),
                            false,
                        );
                    }
                    let Ok(raw) = fs::read_to_string(&item.path) else {
                        return SingleCheckOutcome::NeedsPsFallback(item.name);
                    };
                    let Ok(mut val) = serde_json::from_str::<Value>(&raw) else {
                        return SingleCheckOutcome::NeedsPsFallback(item.name);
                    };
                    let hashes: Vec<(String, String)> = parsed
                        .assets
                        .iter()
                        .filter_map(|a| {
                            a.sha256
                                .as_ref()
                                .map(|h| (a.download_url.clone(), h.clone()))
                        })
                        .collect();

                    match apply_autoupdate_to_manifest(&mut val, &parsed.version, &hashes) {
                        Ok(()) => match serde_json::to_string_pretty(&val) {
                            Ok(pretty) if fs::write(&item.path, &pretty).is_ok() => {
                                SingleCheckOutcome::Line(
                                    format!(
                                        "{}: {} -> {} (已自动更新清单)",
                                        item.name, item.version, parsed.version
                                    ),
                                    false,
                                )
                            }
                            _ => SingleCheckOutcome::NeedsPsFallback(item.name),
                        },
                        Err(_) => SingleCheckOutcome::NeedsPsFallback(item.name),
                    }
                }
                Err(err) => SingleCheckOutcome::Line(
                    format!("{}: 检测失败 ({err})", item.name),
                    true,
                ),
            }
        })
        .collect();

    let mut ok = true;
    let mut lines = Vec::new();
    let mut fallbacks = Vec::new();
    for o in outcomes {
        match o {
            SingleCheckOutcome::Line(text, is_err) => {
                if is_err {
                    ok = false;
                }
                lines.push((text, is_err));
            }
            SingleCheckOutcome::NeedsPsFallback(name) => fallbacks.push(name),
        }
    }

    if !fallbacks.is_empty() {
        let (fb_ok, fb_lines) = run_ps_checkver_fallback(scoop_root, &fallbacks);
        if !fb_ok {
            ok = false;
        }
        lines.extend(fb_lines);
    }

    (ok, lines, start.elapsed())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_github_checkver_from_string_or_object() {
        let v1: Value = serde_json::from_str(
            r#"{"homepage":"https://github.com/acme/demo","checkver":"github"}"#,
        )
        .unwrap();
        assert_eq!(
            extract_github_checkver_repo(&v1).as_deref(),
            Some("https://github.com/acme/demo")
        );

        let v2: Value = serde_json::from_str(
            r#"{"checkver":{"github":"https://github.com/acme/demo/"}}"#,
        )
        .unwrap();
        assert_eq!(
            extract_github_checkver_repo(&v2).as_deref(),
            Some("https://github.com/acme/demo")
        );
    }

    #[test]
    fn applies_autoupdate_version_and_sha256() {
        let mut manifest: Value = serde_json::from_str(
            r#"{
                "version": "1.0.0",
                "architecture": {
                    "64bit": {
                        "url": "https://github.com/acme/demo/releases/download/v1.0.0/demo-1.0.0-win64.zip",
                        "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                    }
                },
                "autoupdate": {
                    "architecture": {
                        "64bit": {
                            "url": "https://github.com/acme/demo/releases/download/v$version/demo-$version-win64.zip"
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        let new_hash = "b".repeat(64);
        let hashes = vec![(
            "https://github.com/acme/demo/releases/download/v1.1.0/demo-1.1.0-win64.zip".into(),
            new_hash.clone(),
        )];
        apply_autoupdate_to_manifest(&mut manifest, "1.1.0", &hashes).unwrap();
        assert_eq!(manifest["version"], "1.1.0");
        assert_eq!(
            manifest["architecture"]["64bit"]["url"],
            "https://github.com/acme/demo/releases/download/v1.1.0/demo-1.1.0-win64.zip"
        );
        assert_eq!(manifest["architecture"]["64bit"]["hash"], new_hash);
    }
}
