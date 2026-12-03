use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;

use super::models::{
    BucketApp, CachedBucketEntry, InstalledApp, RawInstallMeta, RawManifest, ScoopSnapshot,
};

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

pub fn scan_buckets(scoop_root: &Path) -> (Vec<String>, Vec<CachedBucketEntry>) {
    let buckets_dir = scoop_root.join("buckets");
    let Ok(dir_entries) = fs::read_dir(&buckets_dir) else {
        return (Vec::new(), Vec::new());
    };

    let mut bucket_names = Vec::new();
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
        for file in files {
            manifest_files.push((bucket_name.clone(), file));
        }
    }

    bucket_names.sort_by_key(|b| b.to_ascii_lowercase());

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

    (bucket_names, entries)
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

pub fn scan_installed(scoop_root: &Path, bucket_index: &[CachedBucketEntry]) -> Vec<InstalledApp> {
    let apps_dir = scoop_root.join("apps");
    let Ok(dir_entries) = fs::read_dir(&apps_dir) else {
        return Vec::new();
    };

    let mut by_name: HashMap<&str, Vec<&CachedBucketEntry>> = HashMap::new();
    for entry in bucket_index {
        by_name.entry(entry.name_lower.as_str()).or_default().push(entry);
    }

    let mut apps = Vec::new();

    for entry in dir_entries.flatten() {
        let app_dir = entry.path();
        if !app_dir.is_dir() {
            continue;
        }
        let Some(name) = app_dir.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        if name.eq_ignore_ascii_case("scoop") || name.starts_with('.') {
            continue;
        }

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

        let manifest: RawManifest =
            read_first_existing_json(&active_dir, &["scoop-manifest.json", "manifest.json"])
                .unwrap_or_default();
        let install_meta: RawInstallMeta =
            read_first_existing_json(&active_dir, &["scoop-install.json", "install.json"])
                .unwrap_or_default();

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

        apps.push(InstalledApp {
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
            other_versions,
            notes,
        });
    }

    apps.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    apps
}

pub fn load_snapshot(scoop_root: &Path) -> ScoopSnapshot {
    let (buckets, bucket_entries) = scan_buckets(scoop_root);
    let installed = scan_installed(scoop_root, &bucket_entries);
    let last_update = read_last_update();
    ScoopSnapshot {
        scoop_root: scoop_root.to_path_buf(),
        last_update,
        buckets,
        installed,
        bucket_entries,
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
    }
}
