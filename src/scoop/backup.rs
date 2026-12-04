use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::models::{BucketDetail, InstalledApp};
use super::runner::{format_local_iso_timestamp, validate_bucket_url, validate_token};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupBucket {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupApp {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub held: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScoopBackupBundle {
    pub schema_version: u32,
    pub exported_at: String,
    pub buckets: Vec<BackupBucket>,
    pub apps: Vec<BackupApp>,
    #[serde(default)]
    pub local_manifests: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePlan {
    pub missing_buckets: Vec<BackupBucket>,
    pub local_manifest_count: usize,
    pub missing_apps: Vec<BackupApp>,
    pub already_installed_count: usize,
    pub apps_to_hold: Vec<String>,
}

pub fn build_backup_bundle(
    scoop_root: &Path,
    bucket_details: &[BucketDetail],
    installed: &[InstalledApp],
) -> ScoopBackupBundle {
    let buckets = bucket_details
        .iter()
        .filter(|b| b.is_git)
        .map(|b| BackupBucket {
            name: b.name.clone(),
            source: b.remote_url.clone(),
        })
        .collect();

    let apps = installed
        .iter()
        .map(|a| BackupApp {
            name: a.name.clone(),
            bucket: a.bucket.clone(),
            version: a.version.clone(),
            held: a.held,
        })
        .collect();

    let mut local_manifests = BTreeMap::new();
    let local_dir = scoop_root.join("buckets").join("local").join("bucket");
    if let Ok(entries) = fs::read_dir(&local_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Some(fname) = path.file_name().and_then(|n| n.to_str()) {
                if let Ok(content) = fs::read_to_string(&path) {
                    local_manifests.insert(fname.to_owned(), content);
                }
            }
        }
    }

    ScoopBackupBundle {
        schema_version: 1,
        exported_at: format_local_iso_timestamp(),
        buckets,
        apps,
        local_manifests,
    }
}

pub fn export_backup_to_file(path: &Path, bundle: &ScoopBackupBundle) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("无法创建目标目录: {e}"))?;
        }
    }
    let json = serde_json::to_string_pretty(bundle)
        .map_err(|e| format!("序列化备份文件失败: {e}"))?;
    fs::write(path, json).map_err(|e| format!("写入备份文件失败: {e}"))
}

pub fn parse_backup_json(raw: &str) -> Result<ScoopBackupBundle, String> {
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    if let Ok(bundle) = serde_json::from_str::<ScoopBackupBundle>(trimmed) {
        if bundle.schema_version >= 1 {
            return Ok(bundle);
        }
    }

    // Fallback: parse official `scoop export` JSON format
    let val: Value =
        serde_json::from_str(trimmed).map_err(|e| format!("JSON 格式解析失败: {e}"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| String::from("备份文件顶层必须是 JSON 对象"))?;

    let mut buckets = Vec::new();
    if let Some(arr) = obj.get("buckets").and_then(|v| v.as_array()) {
        for item in arr {
            let name = item
                .get("Name")
                .or_else(|| item.get("name"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if name.is_empty() || name.eq_ignore_ascii_case("local") {
                continue;
            }
            let source = item
                .get("Source")
                .or_else(|| item.get("source"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            buckets.push(BackupBucket {
                name: name.to_owned(),
                source,
            });
        }
    }

    let mut apps = Vec::new();
    if let Some(arr) = obj.get("apps").and_then(|v| v.as_array()) {
        for item in arr {
            let name = item
                .get("Name")
                .or_else(|| item.get("name"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let bucket = item
                .get("Source")
                .or_else(|| item.get("bucket"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let version = item
                .get("Version")
                .or_else(|| item.get("version"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_owned();
            let info_held = item
                .get("Info")
                .and_then(|v| v.as_str())
                .is_some_and(|s| s.to_ascii_lowercase().contains("held"));
            let held = item
                .get("held")
                .and_then(|v| v.as_bool())
                .unwrap_or(info_held);
            apps.push(BackupApp {
                name: name.to_owned(),
                bucket,
                version,
                held,
            });
        }
    }

    if buckets.is_empty() && apps.is_empty() {
        return Err(String::from("该 JSON 文件中未识别到 Scoop 软件源或软件列表"));
    }

    Ok(ScoopBackupBundle {
        schema_version: 1,
        exported_at: String::from("来自 scoop export"),
        buckets,
        apps,
        local_manifests: BTreeMap::new(),
    })
}

pub fn load_backup_from_file(path: &Path) -> Result<ScoopBackupBundle, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("读取备份文件失败: {e}"))?;
    parse_backup_json(&raw)
}

pub fn write_local_manifests_from_bundle(
    scoop_root: &Path,
    bundle: &ScoopBackupBundle,
) -> Result<usize, String> {
    if bundle.local_manifests.is_empty() {
        return Ok(0);
    }
    let local_dir = scoop_root.join("buckets").join("local").join("bucket");
    fs::create_dir_all(&local_dir).map_err(|e| format!("无法创建 local 软件源目录: {e}"))?;

    let mut written = 0usize;
    for (filename, content) in &bundle.local_manifests {
        let Some(stem) = filename.strip_suffix(".json") else {
            continue;
        };
        if !validate_token(stem) || stem.contains('/') || filename.contains('\\') {
            continue;
        }
        // Validate JSON syntax before writing
        if serde_json::from_str::<Value>(content).is_err() {
            continue;
        }
        let target = local_dir.join(filename);
        fs::write(&target, content)
            .map_err(|e| format!("写入 local 清单 {} 失败: {e}", target.display()))?;
        written += 1;
    }
    Ok(written)
}

pub fn build_restore_plan(
    bundle: &ScoopBackupBundle,
    existing_buckets: &[String],
    existing_apps: &[InstalledApp],
    include_local: bool,
    apply_holds: bool,
) -> RestorePlan {
    let missing_buckets: Vec<BackupBucket> = bundle
        .buckets
        .iter()
        .filter(|b| {
            validate_token(&b.name)
                && !b.name.contains('/')
                && !existing_buckets
                    .iter()
                    .any(|eb| eb.eq_ignore_ascii_case(&b.name))
        })
        .cloned()
        .collect();

    let mut missing_apps = Vec::new();
    let mut already_installed_count = 0usize;
    let mut apps_to_hold = Vec::new();

    for app in &bundle.apps {
        if !validate_token(&app.name) || app.name.contains('/') {
            continue;
        }
        let existing = existing_apps
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(&app.name));
        if let Some(inst) = existing {
            already_installed_count += 1;
            if apply_holds && app.held && !inst.held {
                apps_to_hold.push(app.name.clone());
            }
        } else {
            missing_apps.push(app.clone());
            if apply_holds && app.held {
                apps_to_hold.push(app.name.clone());
            }
        }
    }

    RestorePlan {
        missing_buckets,
        local_manifest_count: if include_local {
            bundle.local_manifests.len()
        } else {
            0
        },
        missing_apps,
        already_installed_count,
        apps_to_hold,
    }
}

pub fn build_restore_ps_script(plan: &RestorePlan) -> String {
    let mut parts = vec![
        String::from("[Console]::OutputEncoding = [System.Text.Encoding]::UTF8"),
        String::from("$OutputEncoding = [System.Text.Encoding]::UTF8"),
    ];

    for b in &plan.missing_buckets {
        if !validate_token(&b.name) || b.name.contains('/') {
            continue;
        }
        if let Some(ref src) = b.source {
            if validate_bucket_url(src) {
                parts.push(format!(
                    "Write-Host '> 添加软件源: {}...'; scoop bucket add {} {}",
                    b.name, b.name, src
                ));
                continue;
            }
        }
        parts.push(format!(
            "Write-Host '> 添加软件源: {}...'; scoop bucket add {}",
            b.name, b.name
        ));
    }

    if !plan.missing_apps.is_empty() {
        let mut specs = Vec::new();
        for app in &plan.missing_apps {
            if !validate_token(&app.name) || app.name.contains('/') {
                continue;
            }
            let spec = match app.bucket.as_deref() {
                Some(b) if validate_token(b) && !b.contains('/') => format!("{b}/{}", app.name),
                _ => app.name.clone(),
            };
            specs.push(spec);
        }
        if !specs.is_empty() {
            parts.push(format!(
                "Write-Host '> 批量安装缺失软件 ({} 个)...'; scoop install {}",
                specs.len(),
                specs.join(" ")
            ));
        }
    }

    for name in &plan.apps_to_hold {
        if validate_token(name) && !name.contains('/') {
            parts.push(format!(
                "Write-Host '> 恢复版本锁定: {name}...'; scoop hold {name}"
            ));
        }
    }

    parts.join("; ")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn dummy_installed(name: &str, held: bool) -> InstalledApp {
        InstalledApp {
            name: name.into(),
            version: "1.0.0".into(),
            latest_version: None,
            has_update: false,
            bucket: Some("main".into()),
            description: String::new(),
            homepage: None,
            license: None,
            held,
            install_path: PathBuf::from(r"D:\scoop\apps\demo\current"),
            launch_exe: None,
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
    fn round_trip_bundle_and_restore_plan() {
        let mut local_manifests = BTreeMap::new();
        local_manifests.insert("demo.json".into(), r#"{"version":"1.0.0"}"#.into());
        let bundle = ScoopBackupBundle {
            schema_version: 1,
            exported_at: "2026-12-04T10:30:00.0000000+08:00".into(),
            buckets: vec![
                BackupBucket {
                    name: "main".into(),
                    source: Some("https://github.com/ScoopInstaller/Main.git".into()),
                },
                BackupBucket {
                    name: "arke".into(),
                    source: Some("https://github.com/Koimsurai/scoop-bucket".into()),
                },
            ],
            apps: vec![
                BackupApp {
                    name: "7zip".into(),
                    bucket: Some("main".into()),
                    version: "26.06".into(),
                    held: false,
                },
                BackupApp {
                    name: "arke".into(),
                    bucket: Some("arke".into()),
                    version: "0.11.0".into(),
                    held: true,
                },
            ],
            local_manifests,
        };

        let raw = serde_json::to_string_pretty(&bundle).unwrap();
        let parsed = parse_backup_json(&raw).unwrap();
        assert_eq!(parsed, bundle);

        let existing_buckets = vec!["main".into()];
        let existing_apps = vec![dummy_installed("7zip", false)];
        let plan = build_restore_plan(&parsed, &existing_buckets, &existing_apps, true, true);
        assert_eq!(plan.missing_buckets.len(), 1);
        assert_eq!(plan.missing_buckets[0].name, "arke");
        assert_eq!(plan.missing_apps.len(), 1);
        assert_eq!(plan.missing_apps[0].name, "arke");
        assert_eq!(plan.already_installed_count, 1);
        assert_eq!(plan.apps_to_hold, vec!["arke"]);

        let script = build_restore_ps_script(&plan);
        assert!(script.contains("scoop bucket add arke https://github.com/Koimsurai/scoop-bucket"));
        assert!(script.contains("scoop install arke/arke"));
        assert!(script.contains("scoop hold arke"));
    }

    #[test]
    fn parses_official_scoop_export_format() {
        let raw = r#"{
            "buckets": [
                { "Name": "main", "Source": "https://github.com/ScoopInstaller/Main.git" },
                { "Name": "extras", "Source": "https://github.com/ScoopInstaller/Extras" }
            ],
            "apps": [
                { "Name": "git", "Version": "2.56.1.2", "Source": "main", "Info": "" },
                { "Name": "uv", "Version": "0.13.12", "Source": "main", "Info": "Held package" }
            ]
        }"#;
        let parsed = parse_backup_json(raw).unwrap();
        assert_eq!(parsed.buckets.len(), 2);
        assert_eq!(parsed.apps.len(), 2);
        assert!(!parsed.apps[0].held);
        assert!(parsed.apps[1].held);
    }
}
