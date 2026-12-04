use std::collections::HashMap;
use std::path::PathBuf;

use cpui::Bitmap;
use serde::Deserialize;

use super::online_search::OnlineBucketApp;
use super::release_parser::ParsedRelease;
use crate::updater::{AppUpdateInfo, AppliedUpdate, StagedUpdate};

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum StringOrVec {
    One(String),
    Many(Vec<String>),
    Other(serde_json::Value),
}

impl StringOrVec {
    pub fn into_joined(self, sep: &str) -> String {
        match self {
            StringOrVec::One(s) => s.trim().to_owned(),
            StringOrVec::Many(lines) => lines
                .into_iter()
                .map(|l| l.trim_end().to_owned())
                .collect::<Vec<_>>()
                .join(sep)
                .trim()
                .to_owned(),
            StringOrVec::Other(_) => String::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum LicenseField {
    Text(String),
    Obj { identifier: Option<StringOrVec> },
    Many(Vec<serde_json::Value>),
    Other(serde_json::Value),
}

impl LicenseField {
    pub fn into_label(self) -> Option<String> {
        let s = match self {
            LicenseField::Text(s) => s.trim().to_owned(),
            LicenseField::Obj { identifier } => identifier
                .map(|v| v.into_joined(", "))
                .unwrap_or_default(),
            LicenseField::Many(items) => items
                .into_iter()
                .filter_map(|v| match v {
                    serde_json::Value::String(s) => Some(s),
                    serde_json::Value::Object(mut m) => m
                        .remove("identifier")
                        .and_then(|x| x.as_str().map(str::to_owned)),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(", "),
            LicenseField::Other(_) => String::new(),
        };
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct RawManifest {
    pub version: Option<String>,
    pub description: Option<StringOrVec>,
    pub homepage: Option<String>,
    pub license: Option<LicenseField>,
    pub notes: Option<StringOrVec>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct RawInstalledManifest {
    pub version: Option<String>,
    pub description: Option<StringOrVec>,
    pub homepage: Option<String>,
    pub license: Option<LicenseField>,
    pub notes: Option<StringOrVec>,
    pub shortcuts: Option<serde_json::Value>,
    pub bin: Option<serde_json::Value>,
    pub architecture: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct RawInstallMeta {
    pub bucket: Option<String>,
    pub hold: Option<bool>,
    pub architecture: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    pub name: String,
    pub version: String,
    pub latest_version: Option<String>,
    pub has_update: bool,
    pub bucket: Option<String>,
    pub description: String,
    pub homepage: Option<String>,
    pub license: Option<String>,
    pub held: bool,
    pub install_path: PathBuf,
    pub launch_exe: Option<PathBuf>,
    pub launch_args: Option<String>,
    pub disk_bytes: u64,
    pub updated_epoch: u64,
    pub updated_at: Option<String>,
    pub persist_path: Option<PathBuf>,
    pub persist_bytes: u64,
    pub shims: Vec<String>,
    pub other_versions: Vec<String>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CachedBucketEntry {
    pub name: String,
    pub name_lower: String,
    pub version: String,
    pub bucket: String,
    pub description: String,
    pub desc_lower: String,
    pub homepage: Option<String>,
    pub license: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BucketApp {
    pub name: String,
    pub version: String,
    pub bucket: String,
    pub description: String,
    pub homepage: Option<String>,
    pub license: Option<String>,
    pub installed_version: Option<String>,
    pub has_update: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BucketDetail {
    pub name: String,
    pub path: PathBuf,
    pub remote_url: Option<String>,
    pub is_git: bool,
    pub manifest_count: usize,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub file_count: usize,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OldVersionEntry {
    pub app_name: String,
    pub versions: Vec<String>,
    pub total_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct ScoopSnapshot {
    pub scoop_root: PathBuf,
    pub last_update: Option<String>,
    pub buckets: Vec<String>,
    pub bucket_details: Vec<BucketDetail>,
    pub installed: Vec<InstalledApp>,
    pub app_icons: HashMap<String, Bitmap>,
    pub bucket_entries: Vec<CachedBucketEntry>,
    pub cache_stats: CacheStats,
    pub old_versions: Vec<OldVersionEntry>,
}

#[derive(Debug, Clone)]
pub struct LogLine {
    pub text: String,
    pub is_err: bool,
}

#[derive(Debug, Clone)]
pub enum TaskExpectation {
    None,
    Installed(String),
    Updated { targets: Vec<(String, String)> },
    Uninstalled { name: String, purge: bool },
}

#[derive(Debug, Clone)]
pub struct TaskRequest {
    pub title: String,
    pub scoop_args: Vec<String>,
    pub expectation: TaskExpectation,
    pub kill_apps_first: Vec<String>,
    pub relaunch_apps_after: Vec<String>,
    pub auto_shim_after_install: bool,
    pub sync_local_checkver: bool,
    pub cleanup_after_update: Vec<String>,
    pub quiet: bool,
}

#[derive(Debug)]
pub enum WorkerMessage {
    SnapshotReady(ScoopSnapshot),
    ReleaseParsed(Result<ParsedRelease, String>),
    OnlineSearchReady {
        query: String,
        result: Result<(usize, Vec<OnlineBucketApp>), String>,
    },
    AppUpdateChecked {
        manual: bool,
        result: Result<AppUpdateInfo, String>,
    },
    AppUpdateStaged {
        info: AppUpdateInfo,
        result: Result<StagedUpdate, String>,
    },
    TaskStarted {
        title: String,
        quiet: bool,
    },
    TaskOutput(LogLine),
    TaskFinished {
        title: String,
        success: bool,
        exit_code: Option<i32>,
        failure_reason: Option<String>,
        blocked_by_running: Vec<String>,
        failed_request: Option<TaskRequest>,
        relaunched_apps: Vec<String>,
        self_updated_to: Option<AppliedUpdate>,
        quiet: bool,
        was_bucket_sync: bool,
    },
}
