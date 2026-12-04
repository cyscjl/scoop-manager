use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use cpui::{App, Bitmap, FileDialog, IconName, Key, Place, Side, Style, Ui, Window};

use crate::scoop::backup::{
    build_backup_bundle, build_restore_plan, build_restore_ps_script, export_backup_to_file,
    load_backup_from_file, write_local_manifests_from_bundle, ScoopBackupBundle,
};
use crate::scoop::checkup::{run_environment_checkup, CheckFixAction, CheckStatus, CheckupItem};
use crate::scoop::local_bucket::{
    delete_local_manifest, list_local_manifests, local_bucket_dir, read_local_manifest_raw,
    save_local_manifest_raw, LocalManifestSummary,
};
use crate::scoop::models::{
    BucketApp, BucketDetail, CacheStats, CachedBucketEntry, InstalledApp, LogLine, OldVersionEntry,
    TaskExpectation, TaskRequest, WorkerMessage,
};
use crate::scoop::online_search::OnlineBucketApp;
use crate::scoop::release_parser::{
    generate_manifest_json, looks_like_release_url, sanitize_app_name,
    save_manifest_to_local_bucket, ParsedRelease,
};
use crate::scoop::runner::{
    create_desktop_shortcut, current_self_scoop_app, launch_executable, open_directory,
    open_terminal_for_app, open_url, spawn_check_app_update, spawn_check_local_manifests,
    spawn_custom_ps_task, spawn_online_search, spawn_parse_release, spawn_scan, spawn_scoop_task,
    spawn_stage_app_update, validate_bucket_url, validate_token,
};
use crate::scoop::scanner::{
    format_bytes, resolve_scoop_root, search_bucket_entries, KNOWN_BUCKETS,
};
use crate::settings::{
    detect_windows_system_proxy, is_startup_enabled, load_scoop_cli_config, save_app_settings,
    save_scoop_cli_config, scoop_config_path, set_startup_enabled, settings_dir,
    settings_file_path, AccentPreset, AppAppearance, AppSettings, ScoopCliConfig,
};
use crate::theme::{
    bucket_pill, build_themes, card_group, content_bg, row_divider, section_header, size_pill,
    version_pill,
};
use crate::tray::{
    capture_main_window, hide_main_window, hide_main_window_if_visible, is_force_quit_requested,
    is_main_window_visible, request_force_quit, wake_when_main_window_visible, TrayCommand,
    TrayController,
};
use crate::updater::{
    apply_staged_update_in_place, is_version_covered_by_ready_restart,
    relaunch_executable_and_detach, AppUpdateInfo, AppliedUpdate, APP_REPO_URL, APP_VERSION,
};

cpui::actions! {
    pub enum AppCommand {
        FocusSearch = "focus_search",
        Refresh = "refresh",
        ShowTasks = "show_tasks",
        OpenSettings = "open_settings",
        RestartApp = "restart_app",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Appearance,
    Scoop,
    Releases,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavPage {
    Installed,
    Updates,
    Discover,
    GitInstall,
    Buckets,
    Cleanup,
    Checkup,
    Tasks,
}

#[derive(Debug, Clone)]
enum UiAction {
    Install {
        name: String,
        bucket: String,
    },
    AddBucketAndInstall {
        app_name: String,
        bucket_name: String,
        bucket_repo: String,
        official: bool,
    },
    SearchOnline(String),
    RunCheckup,
    Update(String),
    UpdateAll(Vec<String>),
    RefreshBuckets,
    AddBucket {
        name: String,
        url: Option<String>,
    },
    RemoveBucket(String),
    CheckLocalManifests(Option<String>),
    DeleteLocalManifest {
        name: String,
        path: PathBuf,
    },
    CleanCacheAll,
    CleanupOldVersions(Option<String>),
    SwitchVersion {
        name: String,
        version: String,
    },
    ResetApp(String),
    ExportBackup(PathBuf),
    ExecuteRestore,
    Uninstall {
        name: String,
        purge: bool,
    },
    ToggleHold {
        name: String,
        hold: bool,
    },
    OpenDir(PathBuf),
    OpenUrl(String),
    LaunchApp {
        name: String,
        exe_path: PathBuf,
        args: Option<String>,
    },
    OpenTerminal {
        name: String,
        work_dir: PathBuf,
        shims: Vec<String>,
    },
    CreateShortcut {
        name: String,
        exe_path: PathBuf,
        args: Option<String>,
    },
    OpenDetail(InstalledApp),
    PromptUninstall(String),
    GoToDiscoverWithQuery(String),
    RetryWithKill {
        apps: Vec<String>,
        request: TaskRequest,
        relaunch_after: bool,
    },
    SwitchToTasks,
    ParseReleaseUrl(String),
    SaveLocalManifest {
        install: bool,
    },
    CheckAppUpdate {
        manual: bool,
    },
    InstallAppUpdate,
    RestartApp,
}

pub struct ScoopApp {
    page: NavPage,
    settings: AppSettings,
    settings_open: bool,
    settings_tab: SettingsTab,
    settings_search: String,
    settings_root_input: String,
    scoop_cli_cfg: ScoopCliConfig,
    initialized: bool,

    scoop_root: PathBuf,
    last_update: Option<String>,
    buckets: Vec<String>,
    bucket_details: Vec<BucketDetail>,
    installed: Vec<InstalledApp>,
    app_icons: HashMap<String, Bitmap>,
    bucket_entries: Vec<CachedBucketEntry>,
    cache_stats: CacheStats,
    old_versions: Vec<OldVersionEntry>,
    scanning: bool,

    buckets_tab: usize,
    custom_bucket_name: String,
    custom_bucket_url: String,
    local_manifests: Vec<LocalManifestSummary>,
    editing_local_manifest: Option<(String, PathBuf)>,
    local_editor_json: String,
    local_editor_error: Option<String>,

    cleanup_tab: usize,
    loaded_backup: Option<(PathBuf, ScoopBackupBundle)>,
    backup_error: Option<String>,
    restore_include_local: bool,
    restore_apply_holds: bool,

    sidebar_query: String,
    installed_bucket: String,
    installed_sort: usize,

    discover_mode: usize,
    discover_query: String,
    discover_bucket: String,
    last_search_query: String,
    last_search_bucket: String,
    search_dirty: bool,
    search_results: Vec<BucketApp>,
    online_searching: bool,
    online_query_last: String,
    online_total: usize,
    online_results: Vec<OnlineBucketApp>,
    online_error: Option<String>,

    checkup_items: Vec<CheckupItem>,

    detail_app: Option<InstalledApp>,
    uninstall_target: Option<String>,
    uninstall_purge: bool,

    git_url_input: String,
    parsing_release: bool,
    git_parse_error: Option<String>,
    parsed_release: Option<ParsedRelease>,
    draft_app_name: String,
    draft_asset_idx: usize,
    draft_custom_bin: String,
    draft_auto_shim: bool,
    draft_autoupdate: bool,

    task_running: bool,
    active_task_title: String,
    last_task_title: Option<String>,
    last_task_success: Option<bool>,
    last_exit_code: Option<i32>,
    last_failure_reason: Option<String>,
    blocked_retry: Option<(Vec<String>, TaskRequest)>,
    logs: Vec<LogLine>,
    logs_newest_first: bool,

    tx: Sender<WorkerMessage>,
    rx: Receiver<WorkerMessage>,

    tray_runtime_allowed: bool,
    pending_start_minimized: bool,
    start_minimized_watcher_spawned: bool,
    tray: Option<TrayController>,
    tray_tx: Sender<TrayCommand>,
    tray_rx: Receiver<TrayCommand>,

    scheduler_started: bool,
    started_at: Instant,
    last_scoop_auto_check: Option<Instant>,
    last_app_update_check: Option<Instant>,
    app_update_checking: bool,
    app_update_installing: bool,
    app_update_info: Option<AppUpdateInfo>,
    app_update_ready_restart: Option<AppliedUpdate>,
    app_update_error: Option<String>,
    pending_auto_install_app_update: bool,
}

impl Default for ScoopApp {
    fn default() -> Self {
        Self::new()
    }
}

impl ScoopApp {
    pub fn new() -> Self {
        let mut app = Self::with_settings_and_args(AppSettings::default(), false);
        app.tray_runtime_allowed = false;
        app
    }

    pub fn with_settings(settings: AppSettings) -> Self {
        Self::with_settings_and_args(settings, false)
    }

    pub fn with_settings_and_args(mut settings: AppSettings, start_minimized: bool) -> Self {
        if start_minimized {
            settings.enable_tray = true;
        }
        let (tx, rx) = mpsc::channel();
        let (tray_tx, tray_rx) = mpsc::channel();
        let scoop_root = if !settings.scoop_root_override.trim().is_empty() {
            PathBuf::from(settings.scoop_root_override.trim())
        } else {
            resolve_scoop_root()
        };
        let settings_root_input = settings.scoop_root_override.clone();
        let draft_auto_shim = settings.default_auto_shim;
        let draft_autoupdate = settings.default_autoupdate;
        let uninstall_purge = settings.default_purge_uninstall;
        let logs_newest_first = settings.default_logs_newest_first;

        Self {
            page: NavPage::Installed,
            settings,
            settings_open: false,
            settings_tab: SettingsTab::General,
            settings_search: String::new(),
            settings_root_input,
            scoop_cli_cfg: ScoopCliConfig::default(),
            initialized: false,
            scoop_root,
            last_update: None,
            buckets: Vec::new(),
            bucket_details: Vec::new(),
            installed: Vec::new(),
            app_icons: HashMap::new(),
            bucket_entries: Vec::new(),
            cache_stats: CacheStats::default(),
            old_versions: Vec::new(),
            scanning: false,
            buckets_tab: 0,
            custom_bucket_name: String::new(),
            custom_bucket_url: String::new(),
            local_manifests: Vec::new(),
            editing_local_manifest: None,
            local_editor_json: String::new(),
            local_editor_error: None,
            cleanup_tab: 0,
            loaded_backup: None,
            backup_error: None,
            restore_include_local: true,
            restore_apply_holds: true,
            sidebar_query: String::new(),
            installed_bucket: String::from("all"),
            installed_sort: 0,
            discover_mode: 0,
            discover_query: String::new(),
            discover_bucket: String::from("all"),
            last_search_query: String::new(),
            last_search_bucket: String::from("all"),
            search_dirty: true,
            search_results: Vec::new(),
            online_searching: false,
            online_query_last: String::new(),
            online_total: 0,
            online_results: Vec::new(),
            online_error: None,
            checkup_items: Vec::new(),
            detail_app: None,
            uninstall_target: None,
            uninstall_purge,
            git_url_input: String::new(),
            parsing_release: false,
            git_parse_error: None,
            parsed_release: None,
            draft_app_name: String::new(),
            draft_asset_idx: 0,
            draft_custom_bin: String::new(),
            draft_auto_shim,
            draft_autoupdate,
            task_running: false,
            active_task_title: String::new(),
            last_task_title: None,
            last_task_success: None,
            last_exit_code: None,
            last_failure_reason: None,
            blocked_retry: None,
            logs: Vec::new(),
            logs_newest_first,
            tx,
            rx,
            tray_runtime_allowed: true,
            pending_start_minimized: start_minimized,
            start_minimized_watcher_spawned: false,
            tray: None,
            tray_tx,
            tray_rx,
            scheduler_started: false,
            started_at: Instant::now(),
            last_scoop_auto_check: None,
            last_app_update_check: None,
            app_update_checking: false,
            app_update_installing: false,
            app_update_info: None,
            app_update_ready_restart: None,
            app_update_error: None,
            pending_auto_install_app_update: false,
        }
    }

    fn sync_tray(&mut self, ui: &mut Ui<'_>) {
        if !self.tray_runtime_allowed {
            return;
        }
        capture_main_window();
        if self.settings.enable_tray {
            if self.tray.is_none() {
                self.tray = TrayController::start(self.tray_tx.clone(), ui.waker());
            }
            if let Some(ref tray) = self.tray {
                let updatable = self.installed.iter().filter(|a| a.has_update).count();
                let active = if self.task_running {
                    Some(self.active_task_title.as_str())
                } else if self.app_update_installing {
                    Some("正在下载软件更新…")
                } else {
                    None
                };
                let app_upd_ver = self
                    .app_update_info
                    .as_ref()
                    .filter(|i| i.has_update)
                    .map(|i| i.latest_version.as_str());
                tray.update_status(updatable, active, app_upd_ver);
            }
        } else if self.tray.is_some() {
            self.tray = None;
        }
        if self.pending_start_minimized {
            if hide_main_window_if_visible() {
                self.pending_start_minimized = false;
            } else if !self.start_minimized_watcher_spawned {
                self.start_minimized_watcher_spawned = true;
                wake_when_main_window_visible(ui.waker());
            }
        }
    }

    fn tick_auto_updates(&mut self, ui: &mut Ui<'_>) {
        if !self.tray_runtime_allowed {
            return;
        }
        if !self.scheduler_started {
            self.scheduler_started = true;
            let waker = ui.waker();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(15));
                waker.wake();
                std::thread::sleep(Duration::from_secs(10));
                waker.wake();
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                    waker.wake();
                }
            });
        }

        let scoop_managed_self = current_self_scoop_app(&self.scoop_root).is_some();

        // 1. Deferred Scoop Manager auto-install once any running Scoop task finishes (standalone/portable only)
        if !scoop_managed_self
            && self.pending_auto_install_app_update
            && self.app_update_ready_restart.is_none()
            && !self.task_running
            && !self.app_update_installing
        {
            self.pending_auto_install_app_update = false;
            if let Some(info) = self
                .app_update_info
                .clone()
                .filter(|i| i.has_update && i.download_url.is_some())
            {
                self.trigger_app_self_update(info, true, ui);
            }
        }

        // 2. Scoop Manager self-update periodic check (standalone/portable only; Scoop-managed installs update via Scoop)
        if !scoop_managed_self
            && self.settings.auto_check_app_updates
            && self.app_update_ready_restart.is_none()
            && !self.app_update_checking
            && !self.app_update_installing
        {
            let due = match self.last_app_update_check {
                None => self.started_at.elapsed() >= Duration::from_secs(12),
                Some(last) => last.elapsed() >= Duration::from_secs(12 * 3600),
            };
            if due {
                self.app_update_checking = true;
                self.last_app_update_check = Some(Instant::now());
                spawn_check_app_update(false, self.tx.clone(), ui.waker());
            }
        }

        // 3. Scoop packages periodic background sync
        if self.settings.auto_check_scoop_updates && !self.task_running && !self.scanning {
            let interval =
                Duration::from_secs((self.settings.scoop_check_interval_mins.max(15) as u64) * 60);
            let due = match self.last_scoop_auto_check {
                None => self.started_at.elapsed() >= Duration::from_secs(20),
                Some(last) => last.elapsed() >= interval,
            };
            if due {
                self.last_scoop_auto_check = Some(Instant::now());
                let req = TaskRequest {
                    title: "后台同步 Scoop 软件源".into(),
                    scoop_args: vec!["update".into()],
                    expectation: TaskExpectation::None,
                    kill_apps_first: Vec::new(),
                    relaunch_apps_after: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: self.settings.sync_local_on_refresh,
                    cleanup_after_update: Vec::new(),
                    quiet: true,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
            }
        }
    }

    fn drain_tray_commands(&mut self, ui: &mut Ui<'_>) -> Option<UiAction> {
        let mut action = None;
        while let Ok(cmd) = self.tray_rx.try_recv() {
            match cmd {
                TrayCommand::ShowWindow => {}
                TrayCommand::OpenUpdates => {
                    self.settings_open = false;
                    self.page = NavPage::Updates;
                }
                TrayCommand::SyncBuckets => {
                    self.settings_open = false;
                    self.page = NavPage::Updates;
                    action = Some(UiAction::RefreshBuckets);
                }
                TrayCommand::OpenGitInstall => {
                    self.settings_open = false;
                    self.page = NavPage::GitInstall;
                }
                TrayCommand::CheckAppUpdate => {
                    if self.app_update_ready_restart.is_some() {
                        action = Some(UiAction::RestartApp);
                    } else if current_self_scoop_app(&self.scoop_root).is_some() {
                        self.settings_open = false;
                        self.page = NavPage::Updates;
                    } else {
                        self.open_settings();
                        self.settings_tab = SettingsTab::Releases;
                        if self
                            .app_update_info
                            .as_ref()
                            .is_some_and(|i| i.has_update && i.download_url.is_some())
                        {
                            action = Some(UiAction::InstallAppUpdate);
                        } else {
                            action = Some(UiAction::CheckAppUpdate { manual: true });
                        }
                    }
                }
                TrayCommand::OpenSettings => {
                    self.open_settings();
                }
                TrayCommand::Quit => {
                    request_force_quit();
                    self.tray = None;
                    ui.quit();
                }
            }
        }
        action
    }

    pub fn open_settings(&mut self) {
        self.settings_open = true;
        self.settings_root_input = self.settings.scoop_root_override.clone();
        self.scoop_cli_cfg = load_scoop_cli_config();
        if self.tray_runtime_allowed {
            self.settings.launch_at_startup = is_startup_enabled();
        }
    }

    fn persist_settings(&self, ui: &mut Ui<'_>) {
        if let Err(err) = save_app_settings(&self.settings) {
            ui.toast(err).danger();
        }
    }

    fn trigger_app_self_update(&mut self, info: AppUpdateInfo, quiet: bool, ui: &mut Ui<'_>) {
        if is_version_covered_by_ready_restart(
            self.app_update_ready_restart.as_ref(),
            &info.latest_version,
        ) {
            return;
        }
        if let Some(self_name) = current_self_scoop_app(&self.scoop_root) {
            if !quiet {
                ui.toast(format_args!(
                    "更新由 Scoop 管理，请在「可更新」页面或运行 scoop update {self_name} 更新"
                ));
            }
            return;
        }

        if self.app_update_installing {
            return;
        }
        if info.download_url.is_none() {
            if !quiet {
                open_url(&info.release_url);
            }
            return;
        }
        self.app_update_installing = true;
        let msg = if quiet {
            format!(
                "发现 Scoop Manager v{}，正在后台自动更新…",
                info.latest_version
            )
        } else {
            format!("正在下载 Scoop Manager v{} 更新包…", info.latest_version)
        };
        ui.toast(msg).key("app_self_update").persistent();
        spawn_stage_app_update(info, self.tx.clone(), ui.waker());
    }

    fn apply_theme_and_save(&self, ui: &mut Ui<'_>) {
        let (light, dark) = build_themes(&self.settings);
        ui.set_themes(light, dark);
        ui.set_appearance(self.settings.appearance.to_cpui());
        self.persist_settings(ui);
    }

    pub fn active_page(&self) -> NavPage {
        self.page
    }

    pub fn set_page(&mut self, page: NavPage) {
        self.page = page;
    }

    fn drain_worker_messages(&mut self, ui: &mut Ui<'_>) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                WorkerMessage::SnapshotReady(snap) => {
                    self.scoop_root = snap.scoop_root;
                    self.last_update = snap.last_update;
                    self.buckets = snap.buckets;
                    self.bucket_details = snap.bucket_details;
                    self.installed = snap.installed;
                    self.app_icons = snap.app_icons;
                    self.bucket_entries = snap.bucket_entries;
                    self.cache_stats = snap.cache_stats;
                    self.old_versions = snap.old_versions;
                    self.local_manifests = list_local_manifests(&self.scoop_root);
                    self.checkup_items = run_environment_checkup(&self.scoop_root);
                    self.scanning = false;
                    self.search_dirty = true;

                    if self.installed_bucket != "all"
                        && !self
                            .buckets
                            .iter()
                            .any(|b| b.eq_ignore_ascii_case(&self.installed_bucket))
                    {
                        self.installed_bucket = String::from("all");
                    }
                    if self.discover_bucket != "all"
                        && !self
                            .buckets
                            .iter()
                            .any(|b| b.eq_ignore_ascii_case(&self.discover_bucket))
                    {
                        self.discover_bucket = String::from("all");
                    }

                    if let Some(detail) = self.detail_app.as_ref() {
                        let name = detail.name.clone();
                        self.detail_app = self
                            .installed
                            .iter()
                            .find(|a| a.name.eq_ignore_ascii_case(&name))
                            .cloned();
                    }
                }
                WorkerMessage::ReleaseParsed(result) => {
                    self.parsing_release = false;
                    match result {
                        Ok(parsed) => {
                            self.draft_app_name = parsed.suggested_name.clone();
                            self.draft_asset_idx = 0;
                            self.draft_custom_bin.clear();
                            self.draft_auto_shim = self.settings.default_auto_shim;
                            self.draft_autoupdate =
                                self.settings.default_autoupdate && parsed.supports_github_autoupdate;
                            self.git_parse_error = None;
                            self.parsed_release = Some(parsed);
                        }
                        Err(err) => {
                            self.git_parse_error = Some(err);
                            self.parsed_release = None;
                        }
                    }
                }
                WorkerMessage::OnlineSearchReady { query, result } => {
                    self.online_searching = false;
                    self.online_query_last = query;
                    match result {
                        Ok((total, items)) => {
                            self.online_total = total;
                            self.online_results = items;
                            self.online_error = None;
                        }
                        Err(err) => {
                            self.online_error = Some(err);
                        }
                    }
                }
                WorkerMessage::AppUpdateChecked { manual, result } => {
                    self.app_update_checking = false;
                    match result {
                        Ok(mut info) => {
                            self.app_update_error = None;
                            if is_version_covered_by_ready_restart(
                                self.app_update_ready_restart.as_ref(),
                                &info.latest_version,
                            ) {
                                info.has_update = false;
                            }
                            let has_update = info.has_update;
                            let latest_ver = info.latest_version.clone();
                            let can_auto_install = info.download_url.is_some();
                            let no_release = info.no_release_published;
                            self.app_update_info = Some(info.clone());

                            if has_update {
                                if self.settings.auto_install_app_updates && can_auto_install {
                                    if !self.task_running && !self.app_update_installing {
                                        self.trigger_app_self_update(info, true, ui);
                                    } else {
                                        self.pending_auto_install_app_update = true;
                                    }
                                } else {
                                    if is_main_window_visible() {
                                        ui.toast(format_args!(
                                            "发现 Scoop Manager 新版本 v{latest_ver}"
                                        ))
                                        .action("前往更新", AppCommand::OpenSettings);
                                    } else if let Some(ref tray) = self.tray {
                                        tray.show_balloon(
                                            "Scoop Manager 有新版本",
                                            &format!(
                                                "检测到 v{latest_ver}，右键托盘或打开设置即可一键更新"
                                            ),
                                        );
                                    }
                                }
                            } else if manual {
                                if no_release {
                                    ui.toast(format_args!(
                                        "当前版本 v{APP_VERSION}（仓库暂未发布 Release）"
                                    ));
                                } else {
                                    ui.toast(format_args!("当前已是最新版本 v{APP_VERSION}"))
                                        .success();
                                }
                            }
                        }
                        Err(err) => {
                            self.app_update_error = Some(err.clone());
                            if manual {
                                ui.toast("检查软件更新失败").description(err).danger();
                            }
                        }
                    }
                }
                WorkerMessage::AppUpdateStaged { info, result } => {
                    self.app_update_installing = false;
                    ui.close_toast("app_self_update");
                    match result {
                        Ok(staged) => match apply_staged_update_in_place(&staged) {
                            Ok(applied) => {
                                let ver = applied.version.clone();
                                self.app_update_ready_restart = Some(applied);
                                if let Some(ref mut cur_info) = self.app_update_info {
                                    cur_info.has_update = false;
                                }
                                if is_main_window_visible() {
                                    ui.toast(format_args!("Scoop Manager 已更新至 v{ver}"))
                                        .description("已不关闭当前窗口完成就地替换，点击「立即重启」即可生效")
                                        .success()
                                        .action("立即重启", AppCommand::RestartApp);
                                } else if let Some(ref tray) = self.tray {
                                    tray.show_balloon(
                                        &format!("Scoop Manager 已更新至 v{ver}"),
                                        "新版本已就地更新完成，打开窗口或点击托盘即可重启生效",
                                    );
                                }
                            }
                            Err(err) => {
                                ui.toast(format_args!("就地替换 v{} 失败", info.latest_version))
                                    .description(err)
                                    .danger();
                            }
                        },
                        Err(err) => {
                            ui.toast(format_args!("下载 v{} 更新失败", info.latest_version))
                                .description(err)
                                .danger();
                        }
                    }
                }
                WorkerMessage::TaskStarted { title, quiet } => {
                    self.task_running = true;
                    self.active_task_title = title.clone();
                    self.last_task_title = Some(title.clone());
                    self.last_task_success = None;
                    self.last_exit_code = None;
                    self.last_failure_reason = None;
                    self.blocked_retry = None;
                    self.logs.clear();
                    if !quiet {
                        if self.settings.auto_open_tasks_on_run {
                            self.page = NavPage::Tasks;
                        }
                        ui.toast(format_args!("正在执行：{title}"))
                            .key("running_task")
                            .persistent()
                            .action("查看输出", AppCommand::ShowTasks);
                    }
                }
                WorkerMessage::TaskOutput(line) => {
                    if self.logs.len() >= 5000 {
                        self.logs.remove(0);
                    }
                    self.logs.push(line);
                }
                WorkerMessage::TaskFinished {
                    title,
                    success,
                    exit_code,
                    failure_reason,
                    blocked_by_running,
                    failed_request,
                    relaunched_apps,
                    self_updated_to,
                    quiet,
                    was_bucket_sync,
                } => {
                    self.task_running = false;
                    self.active_task_title.clear();
                    self.last_task_success = Some(success);
                    self.last_exit_code = exit_code;
                    self.last_failure_reason = failure_reason.clone();
                    ui.close_toast("running_task");

                    if was_bucket_sync {
                        self.last_scoop_auto_check = Some(Instant::now());
                    }

                    if let Some(applied) = self_updated_to {
                        let ver = applied.version.clone();
                        self.app_update_ready_restart = Some(applied);
                        if let Some(ref mut cur_info) = self.app_update_info {
                            cur_info.has_update = false;
                        }
                        if is_main_window_visible() {
                            ui.toast(format_args!("Scoop Manager 已更新至 v{ver}"))
                                .description("已不关闭当前窗口完成更新，点击「立即重启」即可生效")
                                .success()
                                .action("立即重启", AppCommand::RestartApp);
                        } else if let Some(ref tray) = self.tray {
                            tray.show_balloon(
                                &format!("Scoop Manager 已更新至 v{ver}"),
                                "新版本已更新完成，打开窗口或点击托盘即可重启生效",
                            );
                        }
                        continue;
                    }

                    if quiet {
                        if was_bucket_sync && success {
                            let self_scoop_ready = if self.app_update_ready_restart.is_some() {
                                current_self_scoop_app(&self.scoop_root)
                            } else {
                                None
                            };
                            let updatable: Vec<(String, String)> = self
                                .installed
                                .iter()
                                .filter(|a| {
                                    a.has_update
                                        && !a.held
                                        && validate_token(&a.name)
                                        && !self_scoop_ready
                                            .as_deref()
                                            .is_some_and(|s| s.eq_ignore_ascii_case(&a.name))
                                })
                                .map(|a| (a.name.clone(), a.version.clone()))
                                .collect();
                            if !updatable.is_empty() {
                                let count = updatable.len();
                                if self.settings.auto_update_scoop_packages {
                                    let names: Vec<String> =
                                        updatable.iter().map(|(n, _)| n.clone()).collect();
                                    let cleanup = if self.settings.auto_cleanup_after_update {
                                        names.clone()
                                    } else {
                                        Vec::new()
                                    };
                                    let mut args = vec!["update".into()];
                                    args.extend(names);
                                    let req = TaskRequest {
                                        title: format!("后台自动更新 ({count} 个)"),
                                        scoop_args: args,
                                        expectation: TaskExpectation::Updated {
                                            targets: updatable,
                                        },
                                        kill_apps_first: Vec::new(),
                                        relaunch_apps_after: Vec::new(),
                                        auto_shim_after_install: false,
                                        sync_local_checkver: false,
                                        cleanup_after_update: cleanup,
                                        quiet: true,
                                    };
                                    spawn_scoop_task(
                                        self.scoop_root.clone(),
                                        req,
                                        self.tx.clone(),
                                        ui.waker(),
                                    );
                                } else if is_main_window_visible() {
                                    ui.toast(format_args!("检测到 {count} 个 Scoop 软件可更新"));
                                } else if let Some(ref tray) = self.tray {
                                    tray.show_balloon(
                                        "Scoop 可用更新",
                                        &format!("检测到 {count} 个软件包有新版本，点击托盘图标查看"),
                                    );
                                }
                            }
                        } else if !was_bucket_sync && success {
                            if is_main_window_visible() {
                                ui.toast(format_args!("{title} 已完成"))
                                    .success()
                                    .action("查看输出", AppCommand::ShowTasks);
                            } else if let Some(ref tray) = self.tray {
                                tray.show_balloon(
                                    "Scoop 自动更新完成",
                                    &format!("{title} 已在后台完成"),
                                );
                            }
                        } else if !was_bucket_sync
                            && !blocked_by_running.is_empty()
                            && is_main_window_visible()
                        {
                            ui.toast(format_args!(
                                "后台自动更新已跳过正在运行的 {}",
                                blocked_by_running.join("、")
                            ));
                        }
                    } else if success {
                        if relaunched_apps.is_empty() {
                            ui.toast(format_args!("{title} 已完成"))
                                .success()
                                .action("查看输出", AppCommand::ShowTasks);
                        } else {
                            ui.toast(format_args!(
                                "{title} 已完成，已重新打开 {}",
                                relaunched_apps.join("、")
                            ))
                            .success()
                            .action("查看输出", AppCommand::ShowTasks);
                        }
                    } else if !blocked_by_running.is_empty() {
                        if let Some(req) = failed_request {
                            self.blocked_retry = Some((blocked_by_running.clone(), req));
                            ui.open_dialog("running_process_blocked");
                        }
                        ui.toast(format_args!("{title} 未完成：进程正在运行"))
                            .danger()
                            .action("查看输出", AppCommand::ShowTasks);
                    } else if let Some(reason) = failure_reason {
                        ui.toast(format_args!("{title} 未完成"))
                            .description(reason)
                            .danger()
                            .action("查看输出", AppCommand::ShowTasks);
                    } else {
                        ui.toast(format_args!("{title} 执行失败"))
                            .danger()
                            .action("查看输出", AppCommand::ShowTasks);
                    }
                }
            }
        }
    }

    fn ensure_search_cache(&mut self) {
        if self.search_dirty
            || self.discover_query != self.last_search_query
            || self.discover_bucket != self.last_search_bucket
        {
            self.search_results = search_bucket_entries(
                &self.bucket_entries,
                &self.installed,
                &self.discover_query,
                &self.discover_bucket,
                100,
            );
            self.last_search_query = self.discover_query.clone();
            self.last_search_bucket = self.discover_bucket.clone();
            self.search_dirty = false;
        }
    }

    fn apply_action(&mut self, action: UiAction, ui: &mut Ui<'_>) {
        match action {
            UiAction::Install { name, bucket } => {
                if self.task_running || !validate_token(&name) || !validate_token(&bucket) {
                    return;
                }
                let target = format!("{bucket}/{name}");
                let req = TaskRequest {
                    title: format!("安装 {name}"),
                    scoop_args: vec!["install".into(), target],
                    expectation: TaskExpectation::Installed(name),
                    kill_apps_first: Vec::new(),
                    relaunch_apps_after: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
                    cleanup_after_update: Vec::new(),
                    quiet: false,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
            }
            UiAction::AddBucketAndInstall {
                app_name,
                bucket_name,
                bucket_repo,
                official,
            } => {
                if self.task_running
                    || !validate_token(&app_name)
                    || !validate_token(&bucket_name)
                    || bucket_name.contains('/')
                {
                    return;
                }
                let add_cmd = if official {
                    format!("scoop bucket add {bucket_name}")
                } else if validate_bucket_url(&bucket_repo) {
                    format!("scoop bucket add {bucket_name} {bucket_repo}")
                } else {
                    ui.toast("软件源仓库链接格式无效").danger();
                    return;
                };
                let script = format!(
                    "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
                     $OutputEncoding = [System.Text.Encoding]::UTF8; \
                     Write-Host '> 添加软件源 {bucket_name}...'; \
                     {add_cmd}; \
                     Write-Host '> 安装 {bucket_name}/{app_name}...'; \
                     scoop install {bucket_name}/{app_name}"
                );
                spawn_custom_ps_task(
                    self.scoop_root.clone(),
                    format!("加源并安装 {app_name}"),
                    format!("> {add_cmd} && scoop install {bucket_name}/{app_name}"),
                    script,
                    self.tx.clone(),
                    ui.waker(),
                );
                self.page = NavPage::Tasks;
            }
            UiAction::SearchOnline(query) => {
                let q = query.trim().to_owned();
                if q.is_empty() || self.online_searching {
                    return;
                }
                self.online_searching = true;
                self.online_error = None;
                spawn_online_search(q, self.tx.clone(), ui.waker());
            }
            UiAction::RunCheckup => {
                self.checkup_items = run_environment_checkup(&self.scoop_root);
                ui.toast("环境体检已刷新").success();
            }
            UiAction::Update(name) => {
                if self.task_running || !validate_token(&name) {
                    return;
                }
                let old_ver = self
                    .installed
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(&name))
                    .map(|a| a.version.clone())
                    .unwrap_or_default();
                let cleanup = if self.settings.auto_cleanup_after_update {
                    vec![name.clone()]
                } else {
                    Vec::new()
                };
                let req = TaskRequest {
                    title: format!("更新 {name}"),
                    scoop_args: vec!["update".into(), name.clone()],
                    expectation: TaskExpectation::Updated {
                        targets: vec![(name, old_ver)],
                    },
                    kill_apps_first: Vec::new(),
                    relaunch_apps_after: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
                    cleanup_after_update: cleanup,
                    quiet: false,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
            }
            UiAction::UpdateAll(names) => {
                if self.task_running || names.is_empty() {
                    return;
                }
                let valid: Vec<String> = names.into_iter().filter(|n| validate_token(n)).collect();
                if valid.is_empty() {
                    return;
                }
                let targets: Vec<(String, String)> = valid
                    .iter()
                    .map(|name| {
                        let old_ver = self
                            .installed
                            .iter()
                            .find(|a| a.name.eq_ignore_ascii_case(name))
                            .map(|a| a.version.clone())
                            .unwrap_or_default();
                        (name.clone(), old_ver)
                    })
                    .collect();
                let cleanup = if self.settings.auto_cleanup_after_update {
                    valid.clone()
                } else {
                    Vec::new()
                };
                let count = valid.len();
                let mut args = vec!["update".into()];
                args.extend(valid);
                let req = TaskRequest {
                    title: format!("更新全部软件 ({count} 个)"),
                    scoop_args: args,
                    expectation: TaskExpectation::Updated { targets },
                    kill_apps_first: Vec::new(),
                    relaunch_apps_after: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
                    cleanup_after_update: cleanup,
                    quiet: false,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
            }
            UiAction::RefreshBuckets => {
                if self.task_running {
                    return;
                }
                self.last_scoop_auto_check = Some(Instant::now());
                let req = TaskRequest {
                    title: "同步 Scoop 软件源".into(),
                    scoop_args: vec!["update".into()],
                    expectation: TaskExpectation::None,
                    kill_apps_first: Vec::new(),
                    relaunch_apps_after: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: self.settings.sync_local_on_refresh,
                    cleanup_after_update: Vec::new(),
                    quiet: false,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
            }
            UiAction::AddBucket { name, url } => {
                if self.task_running {
                    return;
                }
                let clean_name = name.trim().to_owned();
                if !validate_token(&clean_name) || clean_name.contains('/') {
                    ui.toast("软件源名称格式无效")
                        .description("请仅使用字母、数字、连字符或下划线")
                        .danger();
                    return;
                }
                let mut args = vec!["bucket".into(), "add".into(), clean_name.clone()];
                if let Some(raw_url) = url {
                    let trimmed_url = raw_url.trim();
                    if !trimmed_url.is_empty() {
                        if !validate_bucket_url(trimmed_url) {
                            ui.toast("软件源仓库链接无效")
                                .description("请输入合法的 https:// 或 git@ 仓库地址")
                                .danger();
                            return;
                        }
                        args.push(trimmed_url.to_owned());
                    }
                }
                let req = TaskRequest {
                    title: format!("添加软件源 {clean_name}"),
                    scoop_args: args,
                    expectation: TaskExpectation::None,
                    kill_apps_first: Vec::new(),
                    relaunch_apps_after: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
                    cleanup_after_update: Vec::new(),
                    quiet: false,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
            }
            UiAction::RemoveBucket(name) => {
                if self.task_running || !validate_token(&name) || name.eq_ignore_ascii_case("main")
                {
                    return;
                }
                let req = TaskRequest {
                    title: format!("移除软件源 {name}"),
                    scoop_args: vec!["bucket".into(), "rm".into(), name],
                    expectation: TaskExpectation::None,
                    kill_apps_first: Vec::new(),
                    relaunch_apps_after: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
                    cleanup_after_update: Vec::new(),
                    quiet: false,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
            }
            UiAction::CheckLocalManifests(only_app) => {
                if self.task_running {
                    return;
                }
                spawn_check_local_manifests(
                    self.scoop_root.clone(),
                    only_app,
                    self.tx.clone(),
                    ui.waker(),
                );
            }
            UiAction::DeleteLocalManifest { name, path } => match delete_local_manifest(&path) {
                Ok(()) => {
                    if self
                        .editing_local_manifest
                        .as_ref()
                        .is_some_and(|(_, p)| p == &path)
                    {
                        self.editing_local_manifest = None;
                        self.local_editor_json.clear();
                        self.local_editor_error = None;
                    }
                    self.local_manifests = list_local_manifests(&self.scoop_root);
                    self.scanning = true;
                    spawn_scan(self.scoop_root.clone(), self.tx.clone(), ui.waker());
                    ui.toast(format_args!("已删除 local 清单：{name}")).success();
                }
                Err(err) => {
                    ui.toast(format_args!("删除 {name} 失败"))
                        .description(err)
                        .danger();
                }
            },
            UiAction::CleanCacheAll => {
                if self.task_running {
                    return;
                }
                let req = TaskRequest {
                    title: "清空 Scoop 下载缓存".into(),
                    scoop_args: vec!["cache".into(), "rm".into(), "*".into()],
                    expectation: TaskExpectation::None,
                    kill_apps_first: Vec::new(),
                    relaunch_apps_after: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
                    cleanup_after_update: Vec::new(),
                    quiet: false,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
            }
            UiAction::CleanupOldVersions(target) => {
                if self.task_running {
                    return;
                }
                let (title, arg) = match target {
                    Some(name) => {
                        if !validate_token(&name) {
                            return;
                        }
                        (format!("清理 {name} 旧版本"), name)
                    }
                    None => (String::from("清理全部软件旧版本"), String::from("*")),
                };
                let req = TaskRequest {
                    title,
                    scoop_args: vec!["cleanup".into(), arg],
                    expectation: TaskExpectation::None,
                    kill_apps_first: Vec::new(),
                    relaunch_apps_after: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
                    cleanup_after_update: Vec::new(),
                    quiet: false,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
            }
            UiAction::SwitchVersion { name, version } => {
                if self.task_running || !validate_token(&name) || !validate_token(&version) {
                    return;
                }
                let req = TaskRequest {
                    title: format!("切换 {name} 至 v{version}"),
                    scoop_args: vec!["reset".into(), format!("{name}@{version}")],
                    expectation: TaskExpectation::None,
                    kill_apps_first: Vec::new(),
                    relaunch_apps_after: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
                    cleanup_after_update: Vec::new(),
                    quiet: false,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
            }
            UiAction::ResetApp(name) => {
                if self.task_running || !validate_token(&name) {
                    return;
                }
                let req = TaskRequest {
                    title: format!("修复并重置 {name}"),
                    scoop_args: vec!["reset".into(), name],
                    expectation: TaskExpectation::None,
                    kill_apps_first: Vec::new(),
                    relaunch_apps_after: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
                    cleanup_after_update: Vec::new(),
                    quiet: false,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
            }
            UiAction::ExportBackup(path) => {
                let bundle =
                    build_backup_bundle(&self.scoop_root, &self.bucket_details, &self.installed);
                match export_backup_to_file(&path, &bundle) {
                    Ok(()) => {
                        ui.toast("Scoop 备份已导出")
                            .description(format!(
                                "{} 个软件源 / {} 个软件 / {} 个 local 清单 → {}",
                                bundle.buckets.len(),
                                bundle.apps.len(),
                                bundle.local_manifests.len(),
                                path.display()
                            ))
                            .success();
                    }
                    Err(err) => {
                        ui.toast("导出备份失败").description(err).danger();
                    }
                }
            }
            UiAction::ExecuteRestore => {
                if self.task_running {
                    return;
                }
                let Some((_, ref bundle)) = self.loaded_backup else {
                    return;
                };
                let mut written_local = 0usize;
                if self.restore_include_local && !bundle.local_manifests.is_empty() {
                    match write_local_manifests_from_bundle(&self.scoop_root, bundle) {
                        Ok(n) => written_local = n,
                        Err(err) => {
                            ui.toast("恢复 local 清单失败").description(err).danger();
                            return;
                        }
                    }
                }
                let plan = build_restore_plan(
                    bundle,
                    &self.buckets,
                    &self.installed,
                    self.restore_include_local,
                    self.restore_apply_holds,
                );
                if plan.missing_buckets.is_empty()
                    && plan.missing_apps.is_empty()
                    && plan.apps_to_hold.is_empty()
                {
                    if written_local > 0 {
                        self.scanning = true;
                        spawn_scan(self.scoop_root.clone(), self.tx.clone(), ui.waker());
                        ui.toast(format_args!("已恢复 {written_local} 个 local 清单"))
                            .description("所有软件源与软件在当前机器均已存在")
                            .success();
                    } else {
                        ui.toast("当前环境已包含备份中的全部软件源与软件");
                    }
                    return;
                }
                let script = build_restore_ps_script(&plan);
                let preview = format!(
                    "> 开始换机恢复：写入 {written_local} 个 local 清单、添加 {} 个源、安装 {} 个软件、锁定 {} 个版本",
                    plan.missing_buckets.len(),
                    plan.missing_apps.len(),
                    plan.apps_to_hold.len()
                );
                spawn_custom_ps_task(
                    self.scoop_root.clone(),
                    String::from("从备份恢复 Scoop 环境"),
                    preview,
                    script,
                    self.tx.clone(),
                    ui.waker(),
                );
                self.page = NavPage::Tasks;
            }
            UiAction::Uninstall { name, purge } => {
                if self.task_running || !validate_token(&name) {
                    return;
                }
                let mut args = vec!["uninstall".into(), name.clone()];
                if purge {
                    args.push("-p".into());
                }
                let req = TaskRequest {
                    title: format!("卸载 {name}"),
                    scoop_args: args,
                    expectation: TaskExpectation::Uninstalled { name, purge },
                    kill_apps_first: Vec::new(),
                    relaunch_apps_after: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
                    cleanup_after_update: Vec::new(),
                    quiet: false,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
            }
            UiAction::ToggleHold { name, hold } => {
                if self.task_running || !validate_token(&name) {
                    return;
                }
                let sub = if hold { "hold" } else { "unhold" };
                let title = if hold {
                    format!("锁定版本 {name}")
                } else {
                    format!("解除锁定 {name}")
                };
                let req = TaskRequest {
                    title,
                    scoop_args: vec![sub.into(), name],
                    expectation: TaskExpectation::None,
                    kill_apps_first: Vec::new(),
                    relaunch_apps_after: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
                    cleanup_after_update: Vec::new(),
                    quiet: false,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
            }
            UiAction::OpenDir(path) => open_directory(&path),
            UiAction::OpenUrl(url) => open_url(&url),
            UiAction::LaunchApp {
                name,
                exe_path,
                args,
            } => {
                if let Err(err) = launch_executable(&exe_path, args.as_deref()) {
                    ui.toast(format_args!("无法打开 {name}"))
                        .description(err)
                        .danger();
                }
            }
            UiAction::OpenTerminal {
                name,
                work_dir,
                shims,
            } => {
                if let Err(err) = open_terminal_for_app(&self.scoop_root, &work_dir, &name, &shims)
                {
                    ui.toast(format_args!("无法为 {name} 打开终端"))
                        .description(err)
                        .danger();
                }
            }
            UiAction::CreateShortcut {
                name,
                exe_path,
                args,
            } => match create_desktop_shortcut(&exe_path, args.as_deref(), &name) {
                Ok(lnk) => {
                    ui.toast("已创建桌面快捷方式")
                        .description(lnk.display().to_string())
                        .success();
                }
                Err(err) => {
                    ui.toast("创建桌面快捷方式失败").description(err).danger();
                }
            },
            UiAction::OpenDetail(app) => {
                self.detail_app = Some(app);
                ui.open_dialog("app_detail");
            }
            UiAction::PromptUninstall(name) => {
                self.uninstall_target = Some(name);
                self.uninstall_purge = self.settings.default_purge_uninstall;
                ui.open_dialog("uninstall_confirm");
            }
            UiAction::GoToDiscoverWithQuery(q) => {
                self.discover_query = q;
                self.search_dirty = true;
                self.page = NavPage::Discover;
            }
            UiAction::RetryWithKill {
                apps,
                mut request,
                relaunch_after,
            } => {
                if self.task_running {
                    return;
                }
                request.kill_apps_first = apps.clone();
                if relaunch_after {
                    for app in apps {
                        if !request
                            .relaunch_apps_after
                            .iter()
                            .any(|existing| existing.eq_ignore_ascii_case(&app))
                        {
                            request.relaunch_apps_after.push(app);
                        }
                    }
                } else {
                    request.relaunch_apps_after.clear();
                }
                spawn_scoop_task(self.scoop_root.clone(), request, self.tx.clone(), ui.waker());
            }
            UiAction::SwitchToTasks => {
                self.page = NavPage::Tasks;
            }
            UiAction::ParseReleaseUrl(raw_url) => {
                if self.parsing_release {
                    return;
                }
                self.git_url_input = raw_url.clone();
                self.discover_query.clear();
                self.page = NavPage::GitInstall;
                self.parsing_release = true;
                self.git_parse_error = None;
                spawn_parse_release(raw_url, self.tx.clone(), ui.waker());
            }
            UiAction::SaveLocalManifest { install } => {
                let Some(ref parsed) = self.parsed_release else {
                    return;
                };
                let clean_name = sanitize_app_name(&self.draft_app_name);
                self.draft_app_name = clean_name.clone();
                let json = match generate_manifest_json(
                    parsed,
                    &clean_name,
                    self.draft_asset_idx,
                    &self.draft_custom_bin,
                    self.draft_autoupdate,
                ) {
                    Ok(j) => j,
                    Err(err) => {
                        ui.toast(err).danger();
                        return;
                    }
                };
                if let Err(err) = save_manifest_to_local_bucket(&self.scoop_root, &clean_name, &json)
                {
                    ui.toast(err).danger();
                    return;
                }
                if !install {
                    ui.toast(format_args!("已保存 {clean_name}.json 到 local 软件源"))
                        .success();
                    self.scanning = true;
                    spawn_scan(self.scoop_root.clone(), self.tx.clone(), ui.waker());
                } else if !self.task_running {
                    let req = TaskRequest {
                        title: format!("安装 {clean_name}"),
                        scoop_args: vec!["install".into(), format!("local/{clean_name}")],
                        expectation: TaskExpectation::Installed(clean_name),
                        kill_apps_first: Vec::new(),
                        relaunch_apps_after: Vec::new(),
                        auto_shim_after_install: self.draft_auto_shim,
                        sync_local_checkver: false,
                        cleanup_after_update: Vec::new(),
                        quiet: false,
                    };
                    spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
                }
            }
            UiAction::CheckAppUpdate { manual } => {
                if let Some(self_name) = current_self_scoop_app(&self.scoop_root) {
                    if manual {
                        ui.toast(format_args!(
                            "更新由 Scoop 管理，请在「可更新」页面或运行 scoop update {self_name} 更新"
                        ));
                    }
                    return;
                }
                if self.app_update_checking || self.app_update_installing {
                    return;
                }
                self.app_update_checking = true;
                self.last_app_update_check = Some(Instant::now());
                spawn_check_app_update(manual, self.tx.clone(), ui.waker());
            }
            UiAction::InstallAppUpdate => {
                let Some(info) = self.app_update_info.clone().filter(|i| i.has_update) else {
                    return;
                };
                self.trigger_app_self_update(info, false, ui);
            }
            UiAction::RestartApp => {
                let target_exe = self
                    .app_update_ready_restart
                    .as_ref()
                    .map(|a| a.relaunch_exe.clone())
                    .or_else(|| std::env::current_exe().ok());
                match target_exe {
                    Some(exe) => match relaunch_executable_and_detach(&exe, false) {
                        Ok(()) => {
                            request_force_quit();
                            self.tray = None;
                            ui.quit();
                        }
                        Err(err) => {
                            ui.toast("重启应用失败").description(err).danger();
                        }
                    },
                    None => {
                        ui.toast("重启应用失败")
                            .description("无法定位可执行文件路径，请手动重启应用")
                            .danger();
                    }
                }
            }
        }
    }

    fn bucket_select_options(&self) -> Vec<(String, String)> {
        let mut opts = vec![(String::from("all"), String::from("全部软件源"))];
        for b in &self.buckets {
            opts.push((b.clone(), b.clone()));
        }
        opts
    }

    fn filtered_installed(&self) -> Vec<InstalledApp> {
        let q = self.sidebar_query.trim().to_ascii_lowercase();
        let mut list: Vec<InstalledApp> = self
            .installed
            .iter()
            .filter(|app| {
                if self.installed_bucket != "all" {
                    let matches_bucket = app
                        .bucket
                        .as_deref()
                        .is_some_and(|b| b.eq_ignore_ascii_case(&self.installed_bucket));
                    if !matches_bucket {
                        return false;
                    }
                }
                if !q.is_empty() {
                    let name_hit = app.name.to_ascii_lowercase().contains(&q);
                    let desc_hit = app.description.to_ascii_lowercase().contains(&q);
                    return name_hit || desc_hit;
                }
                true
            })
            .cloned()
            .collect();

        match self.installed_sort {
            1 => {
                list.sort_by(|a, b| {
                    b.has_update
                        .cmp(&a.has_update)
                        .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
                });
            }
            2 => {
                list.sort_by(|a, b| {
                    b.disk_bytes
                        .cmp(&a.disk_bytes)
                        .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
                });
            }
            3 => {
                list.sort_by(|a, b| {
                    b.updated_epoch
                        .cmp(&a.updated_epoch)
                        .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
                });
            }
            _ => {}
        }
        list
    }

    fn render_installed_page(&mut self, ui: &mut Ui<'_>) -> Option<UiAction> {
        let mut pending: Option<UiAction> = None;
        let list = self.filtered_installed();
        let count = list.len();
        let query_snapshot = self.sidebar_query.clone();

        ui.scroll().fill().px(24).py(16).gap(6).children(|ui| {
            if list.is_empty() {
                if self.scanning {
                    ui.row().w_fill().py(32).center().gap(8).children(|ui| {
                        ui.spinner();
                        ui.text("正在扫描 Scoop 已安装软件…").muted();
                    });
                } else if !query_snapshot.trim().is_empty() {
                    ui.empty("未找到匹配的已安装软件")
                        .icon(IconName::Package)
                        .description(format_args!(
                            "本地未安装“{}”，可以前往软件源搜索并安装。",
                            query_snapshot.trim()
                        ))
                        .children(|ui| {
                            if ui.button("去软件源中搜索").primary().clicked() {
                                pending =
                                    Some(UiAction::GoToDiscoverWithQuery(query_snapshot.clone()));
                            }
                        });
                } else {
                    ui.empty("暂无已安装软件")
                        .icon(IconName::Package)
                        .description("点击左侧「搜索安装」从 Scoop 软件源安装常用工具。");
                }
                return;
            }

            section_header(ui, &format!("已安装软件（{count}）"));

            let busy = self.task_running;
            let t = ui.theme();
            let icon_box_bg = t.muted;
            let icon_box_border = t.border;
            let icon_muted = t.muted_foreground;
            card_group(ui, |ui| {
                for (idx, app) in list.iter().enumerate() {
                    if idx > 0 {
                        row_divider(ui);
                    }
                    let icon_bmp = self.app_icons.get(&app.name.to_ascii_lowercase()).cloned();
                    ui.key(&app.name, |ui| {
                        ui.row().w_fill().px(16).py(13).gap(12).children(|ui| {
                            if let Some(ref bmp) = icon_bmp {
                                ui.image(bmp).size(32, 32);
                            } else {
                                let fallback_icon = if !app.shims.is_empty() {
                                    IconName::Terminal
                                } else {
                                    IconName::Package
                                };
                                ui.container(
                                    Style::row()
                                        .w(32)
                                        .h(32)
                                        .center()
                                        .bg(icon_box_bg)
                                        .border(1, icon_box_border)
                                        .rounded(8),
                                )
                                .children(|ui| {
                                    ui.icon(fallback_icon).size(16).text_color(icon_muted);
                                });
                            }

                            ui.column().w_fill().gap(4).children(|ui| {
                                ui.flow().w_fill().gap(6).children(|ui| {
                                    ui.text(&app.name).font_medium();
                                    if let Some(ref latest) = app.latest_version {
                                        if !app.held {
                                            ui.badge(format_args!("{} → {}", app.version, latest))
                                                .primary();
                                        } else {
                                            version_pill(ui, &app.version);
                                        }
                                    } else {
                                        version_pill(ui, &app.version);
                                    }
                                    if let Some(ref b) = app.bucket {
                                        bucket_pill(ui, b);
                                    }
                                    if app.disk_bytes > 0 {
                                        let size_label = format_bytes(app.disk_bytes);
                                        size_pill(ui, &size_label, app.disk_bytes);
                                    }
                                    if app.held {
                                        ui.badge("已锁定").warning().icon(IconName::Lock);
                                    }
                                });
                                let desc = if app.description.is_empty() {
                                    "暂无描述"
                                } else {
                                    app.description.as_str()
                                };
                                ui.text(desc).text_sm().muted().truncate();
                            });

                            ui.row().gap(6).children(|ui| {
                                if app.has_update
                                    && ui
                                        .button("更新")
                                        .primary()
                                        .small()
                                        .disabled(busy)
                                        .clicked()
                                {
                                    pending = Some(UiAction::Update(app.name.clone()));
                                }
                                if let Some(ref exe) = app.launch_exe {
                                    if ui.button("打开").outline().small().clicked() {
                                        pending = Some(UiAction::LaunchApp {
                                            name: app.name.clone(),
                                            exe_path: exe.clone(),
                                            args: app.launch_args.clone(),
                                        });
                                    }
                                } else if !app.shims.is_empty() {
                                    if ui
                                        .button("终端")
                                        .icon(IconName::Terminal)
                                        .ghost()
                                        .small()
                                        .clicked()
                                    {
                                        pending = Some(UiAction::OpenTerminal {
                                            name: app.name.clone(),
                                            work_dir: app.install_path.clone(),
                                            shims: app.shims.clone(),
                                        });
                                    }
                                }
                                if ui.button("详情").ghost().small().clicked() {
                                    pending = Some(UiAction::OpenDetail(app.clone()));
                                }
                                if ui
                                    .button("卸载")
                                    .outline()
                                    .small()
                                    .disabled(busy)
                                    .clicked()
                                {
                                    pending = Some(UiAction::PromptUninstall(app.name.clone()));
                                }
                            });
                        });
                    });
                }
            });
        });

        pending
    }

    fn render_updates_page(&mut self, ui: &mut Ui<'_>) -> Option<UiAction> {
        let mut pending: Option<UiAction> = None;
        let outdated: Vec<InstalledApp> = self
            .installed
            .iter()
            .filter(|a| a.has_update)
            .cloned()
            .collect();
        let outdated_names: Vec<String> = outdated.iter().map(|a| a.name.clone()).collect();
        let last_update = self
            .last_update
            .clone()
            .unwrap_or_else(|| String::from("未知"));
        let total_indexed = self.bucket_entries.len();
        let busy = self.task_running;
        let t = ui.theme();

        ui.scroll().fill().px(24).py(16).gap(6).children(|ui| {
            section_header(ui, "软件源同步");
            card_group(ui, |ui| {
                ui.row().w_fill().px(16).py(14).gap(16).children(|ui| {
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.text("Scoop 与 Bucket 本地索引").font_medium();
                        ui.text(format_args!(
                            "上次更新：{last_update}  ·  已索引 {total_indexed} 个软件包"
                        ))
                        .text_sm()
                        .muted();
                    });
                    if ui
                        .button("同步软件源")
                        .icon(IconName::Sync)
                        .outline()
                        .small()
                        .disabled(busy)
                        .clicked()
                    {
                        pending = Some(UiAction::RefreshBuckets);
                    }
                });
            });

            ui.row().w_fill().pt(16).pb(6).px(2).children(|ui| {
                ui.text(format_args!("可用更新（{}）", outdated.len()))
                    .text_sm()
                    .muted()
                    .font_medium();
                ui.spacer();
                if !outdated.is_empty()
                    && ui
                        .button("一键全部更新")
                        .primary()
                        .small()
                        .icon(IconName::Download)
                        .disabled(busy)
                        .clicked()
                {
                    pending = Some(UiAction::UpdateAll(outdated_names.clone()));
                }
            });

            if outdated.is_empty() {
                card_group(ui, |ui| {
                    ui.row().w_fill().px(16).py(16).gap(10).children(|ui| {
                        ui.icon(IconName::Check).text_color(t.success);
                        ui.column().gap(2).children(|ui| {
                            ui.text("所有已安装软件均已是最新版本").font_medium();
                            ui.text("如需获取最新软件清单，可点击上方「同步软件源」。")
                                .text_sm()
                                .muted();
                        });
                    });
                });
            } else {
                card_group(ui, |ui| {
                    for (idx, app) in outdated.iter().enumerate() {
                        if idx > 0 {
                            row_divider(ui);
                        }
                        ui.key(&app.name, |ui| {
                            ui.row().w_fill().px(16).py(13).gap(16).children(|ui| {
                                ui.column().w_fill().gap(4).children(|ui| {
                                    ui.flow().w_fill().gap(6).children(|ui| {
                                        ui.text(&app.name).font_medium();
                                        if let Some(ref latest) = app.latest_version {
                                            ui.badge(format_args!("{} → {}", app.version, latest))
                                                .primary();
                                        }
                                        if let Some(ref b) = app.bucket {
                                            bucket_pill(ui, b);
                                        }
                                    });
                                    if !app.description.is_empty() {
                                        ui.text(&app.description).text_sm().muted().truncate();
                                    }
                                });
                                ui.row().gap(6).children(|ui| {
                                    if ui
                                        .button("更新")
                                        .primary()
                                        .small()
                                        .disabled(busy)
                                        .clicked()
                                    {
                                        pending = Some(UiAction::Update(app.name.clone()));
                                    }
                                    if ui.button("详情").ghost().small().clicked() {
                                        pending = Some(UiAction::OpenDetail(app.clone()));
                                    }
                                });
                            });
                        });
                    }
                });
            }
        });

        pending
    }

    fn render_discover_page(
        &mut self,
        ui: &mut Ui<'_>,
        discover_input_out: &mut Option<cpui::Response>,
    ) -> Option<UiAction> {
        self.ensure_search_cache();
        let mut pending: Option<UiAction> = None;
        let bucket_opts = self.bucket_select_options();
        let results = self.search_results.clone();
        let is_empty_query = self.discover_query.trim().is_empty();
        let total_indexed = self.bucket_entries.len();
        let busy = self.task_running;

        ui.scroll().fill().px(24).py(16).gap(6).children(|ui| {
            ui.tabs(
                &mut self.discover_mode,
                &[(0usize, "本地软件源"), (1usize, "全网在线搜索 (scoop.sh)")],
            )
            .line();

            card_group(ui, |ui| {
                ui.row().w_fill().px(12).py(10).gap(10).children(|ui| {
                    let placeholder = if self.discover_mode == 1 {
                        "搜索全网 Scoop 软件（如 neovim、ffmpeg、obsidian）…"
                    } else {
                        "输入软件名、描述，或直接粘贴 Git Releases 链接…"
                    };
                    let resp = ui
                        .text_input(&mut self.discover_query)
                        .placeholder(placeholder)
                        .icon(IconName::Search)
                        .clearable()
                        .response();
                    let submitted = resp.submitted();
                    *discover_input_out = Some(resp);
                    if self.discover_mode == 0 {
                        ui.select(&mut self.discover_bucket, &bucket_opts).w(140);
                    } else if ui
                        .button(if self.online_searching {
                            "搜索中…"
                        } else {
                            "在线搜索"
                        })
                        .icon(IconName::Globe)
                        .primary()
                        .disabled(self.online_searching || self.discover_query.trim().is_empty())
                        .clicked()
                        || (submitted && !self.discover_query.trim().is_empty())
                    {
                        pending = Some(UiAction::SearchOnline(self.discover_query.clone()));
                    }
                });
            });

            if self.discover_mode == 1 {
                if self.online_searching {
                    ui.row().w_fill().py(28).center().gap(8).children(|ui| {
                        ui.spinner();
                        ui.text("正在检索 scoop.sh 全网软件索引…").muted();
                    });
                    return;
                }
                if let Some(ref err) = self.online_error {
                    let danger = ui.theme().danger;
                    card_group(ui, |ui| {
                        ui.row().w_fill().px(16).py(12).gap(8).children(|ui| {
                            ui.icon(IconName::Error).text_color(danger);
                            ui.text(err).text_sm().text_color(danger);
                        });
                    });
                }
                let online_list = self.online_results.clone();
                if online_list.is_empty() {
                    if self.online_query_last.is_empty() {
                        ui.empty("全网搜索未添加的 Scoop 软件源")
                            .icon(IconName::Globe)
                            .description("输入关键词按回车或点击「在线搜索」，可检索官方及社区全网源并支持一键加源安装。");
                    } else {
                        ui.empty("未在全网索引中找到匹配软件")
                            .icon(IconName::Search)
                            .description("可尝试更换英文关键词，或直接前往「链接安装」粘贴 GitHub Releases 链接。");
                    }
                    return;
                }

                section_header(
                    ui,
                    &format!(
                        "全网搜索结果（显示前 {} 项，共 {} 项）",
                        online_list.len(),
                        self.online_total
                    ),
                );
                card_group(ui, |ui| {
                    for (idx, item) in online_list.iter().enumerate() {
                        if idx > 0 {
                            row_divider(ui);
                        }
                        let is_installed = self
                            .installed
                            .iter()
                            .any(|a| a.name.eq_ignore_ascii_case(&item.name));
                        let bucket_added = self
                            .buckets
                            .iter()
                            .any(|b| b.eq_ignore_ascii_case(&item.bucket_name));
                        ui.key((&item.bucket_repo, &item.name), |ui| {
                            ui.row().w_fill().px(16).py(13).gap(14).children(|ui| {
                                ui.column().w_fill().gap(4).children(|ui| {
                                    ui.flow().w_fill().gap(6).children(|ui| {
                                        ui.text(&item.name).font_medium().truncate();
                                        if !item.version.is_empty() {
                                            version_pill(ui, &item.version);
                                        }
                                        bucket_pill(ui, &item.bucket_name);
                                        if item.stars > 0 {
                                            ui.text(format_args!("★ {}", item.stars))
                                                .text_sm()
                                                .muted();
                                        }
                                        if is_installed {
                                            ui.badge("已安装").success().icon(IconName::Check);
                                        } else if !bucket_added {
                                            ui.badge("未添加源").warning();
                                        }
                                    });
                                    let desc = if item.description.is_empty() {
                                        item.bucket_repo.as_str()
                                    } else {
                                        item.description.as_str()
                                    };
                                    ui.text(desc).text_sm().muted().truncate();
                                });
                                ui.row().gap(6).children(|ui| {
                                    if let Some(ref hp) = item.homepage {
                                        if ui
                                            .button("主页")
                                            .icon(IconName::ExternalLink)
                                            .ghost()
                                            .small()
                                            .clicked()
                                        {
                                            pending = Some(UiAction::OpenUrl(hp.clone()));
                                        }
                                    }
                                    if !is_installed {
                                        if bucket_added {
                                            if ui
                                                .button("安装")
                                                .icon(IconName::Download)
                                                .primary()
                                                .small()
                                                .disabled(busy)
                                                .clicked()
                                            {
                                                pending = Some(UiAction::Install {
                                                    name: item.name.clone(),
                                                    bucket: item.bucket_name.clone(),
                                                });
                                            }
                                        } else if ui
                                            .button("加源并安装")
                                            .icon(IconName::Plus)
                                            .primary()
                                            .small()
                                            .disabled(busy)
                                            .clicked()
                                        {
                                            pending = Some(UiAction::AddBucketAndInstall {
                                                app_name: item.name.clone(),
                                                bucket_name: item.bucket_name.clone(),
                                                bucket_repo: item.bucket_repo.clone(),
                                                official: item.official,
                                            });
                                        }
                                    }
                                });
                            });
                        });
                    }
                });
                return;
            }

            let url_candidate = self.discover_query.trim().to_owned();
            if looks_like_release_url(&url_candidate) {
                section_header(ui, "链接识别");
                card_group(ui, |ui| {
                    ui.row().w_fill().px(16).py(13).gap(16).children(|ui| {
                        ui.column().w_fill().gap(3).children(|ui| {
                            ui.text("检测到 Git 仓库 / Releases 链接").font_medium();
                            ui.text("自动抓取安装包资产、SHA256 校验值并生成 Scoop 清单安装")
                                .text_sm()
                                .muted();
                        });
                        if ui
                            .button("解析链接")
                            .primary()
                            .small()
                            .icon(IconName::Link)
                            .clicked()
                        {
                            pending = Some(UiAction::ParseReleaseUrl(url_candidate));
                        }
                    });
                });
            }

            if is_empty_query {
                section_header(
                    ui,
                    &format!("推荐与常用软件（已索引 {total_indexed} 个软件包）"),
                );
            } else {
                section_header(ui, &format!("搜索结果（显示前 {} 项）", results.len()));
            }

            if results.is_empty() {
                ui.empty("未找到匹配的软件包")
                    .icon(IconName::Search)
                    .description("可尝试更换关键词，或在右上角切换到「全部软件源」。");
            } else {
                card_group(ui, |ui| {
                    for (idx, item) in results.iter().enumerate() {
                        if idx > 0 {
                            row_divider(ui);
                        }
                        ui.key((&item.bucket, &item.name), |ui| {
                            ui.row().w_fill().px(16).py(13).gap(16).children(|ui| {
                                ui.column().w_fill().gap(4).children(|ui| {
                                    ui.flow().w_fill().gap(6).children(|ui| {
                                        ui.text(&item.name).font_medium().truncate();
                                        version_pill(ui, &item.version);
                                        bucket_pill(ui, &item.bucket);
                                        if let Some(ref inst_v) = item.installed_version {
                                            if item.has_update {
                                                ui.badge(format_args!("已装 {inst_v} · 可更新"))
                                                    .primary();
                                            } else {
                                                ui.badge("已安装")
                                                    .success()
                                                    .icon(IconName::Check);
                                            }
                                        }
                                    });
                                    let desc = if item.description.is_empty() {
                                        "暂无描述"
                                    } else {
                                        item.description.as_str()
                                    };
                                    ui.text(desc).text_sm().muted().truncate();
                                });

                                ui.row().gap(6).children(|ui| {
                                    if let Some(ref url) = item.homepage {
                                        if ui
                                            .button("主页")
                                            .icon(IconName::ExternalLink)
                                            .icon_only()
                                            .ghost()
                                            .small()
                                            .tooltip(url)
                                            .clicked()
                                        {
                                            pending = Some(UiAction::OpenUrl(url.clone()));
                                        }
                                    }
                                    if item.installed_version.is_some() {
                                        if item.has_update
                                            && ui
                                                .button("更新")
                                                .primary()
                                                .small()
                                                .disabled(busy)
                                                .clicked()
                                        {
                                            pending = Some(UiAction::Update(item.name.clone()));
                                        }
                                        if ui
                                            .button("卸载")
                                            .outline()
                                            .small()
                                            .disabled(busy)
                                            .clicked()
                                        {
                                            pending =
                                                Some(UiAction::PromptUninstall(item.name.clone()));
                                        }
                                    } else if ui
                                        .button("安装")
                                        .primary()
                                        .small()
                                        .icon(IconName::Download)
                                        .disabled(busy)
                                        .clicked()
                                    {
                                        pending = Some(UiAction::Install {
                                            name: item.name.clone(),
                                            bucket: item.bucket.clone(),
                                        });
                                    }
                                });
                            });
                        });
                    }
                });
            }
        });

        pending
    }

    fn render_git_install_page(
        &mut self,
        ui: &mut Ui<'_>,
        git_input_out: &mut Option<cpui::Response>,
    ) -> Option<UiAction> {
        let mut pending: Option<UiAction> = None;
        let busy = self.task_running;
        let parsing = self.parsing_release;

        ui.scroll().fill().px(24).py(16).gap(6).children(|ui| {
            section_header(ui, "Git Releases 链接");
            card_group(ui, |ui| {
                ui.row().w_fill().px(12).py(10).gap(10).children(|ui| {
                    let input_resp = ui
                        .text_input(&mut self.git_url_input)
                        .placeholder("输入 GitHub / GitLab / Codeberg 仓库或 Releases 链接，回车解析…")
                        .icon(IconName::Link)
                        .clearable()
                        .response();
                    let submitted = input_resp.submitted();
                    *git_input_out = Some(input_resp);

                    let empty = self.git_url_input.trim().is_empty();
                    let clicked = ui
                        .button("解析")
                        .primary()
                        .loading(parsing)
                        .disabled(empty || parsing)
                        .clicked();
                    if (clicked || submitted) && !empty && !parsing {
                        pending = Some(UiAction::ParseReleaseUrl(self.git_url_input.trim().to_owned()));
                    }
                });
            });

            if let Some(ref err) = self.git_parse_error {
                ui.row().w_fill().pt(8).children(|ui| {
                    ui.alert(err).title("解析失败").danger();
                });
            }

            if parsing {
                ui.row().w_fill().py(28).center().gap(8).children(|ui| {
                    ui.spinner();
                    ui.text("正在请求发行版元数据与 Windows 安装包资产…").muted();
                });
                return;
            }

            let Some(parsed) = self.parsed_release.clone() else {
                ui.row().w_fill().pt(12).children(|ui| {
                    ui.empty("粘贴链接即可一键生成 Scoop 清单并安装")
                        .icon(IconName::Link)
                        .description(
                            "支持格式：github.com/owner/repo、releases/tag/v1.0、releases/download/...、GitLab 与 Codeberg Releases。",
                        );
                });
                return;
            };

            if self.draft_asset_idx >= parsed.assets.len() {
                self.draft_asset_idx = 0;
            }
            let asset_opts: Vec<(usize, String)> = parsed
                .assets
                .iter()
                .enumerate()
                .map(|(i, a)| (i, format!("[{}] {}", a.arch.label(), a.name)))
                .collect();
            let chosen = &parsed.assets[self.draft_asset_idx];
            let size_label = if chosen.size > 0 {
                format!("{:.2} MB", chosen.size as f64 / (1024.0 * 1024.0))
            } else {
                String::from("大小未知")
            };
            let hash_label = if chosen.sha256.is_some() {
                "已获取官方 SHA256"
            } else {
                "无官方校验文件（安装时跳过哈希校验）"
            };

            section_header(ui, "软件包与资产选择");
            card_group(ui, |ui| {
                ui.row().w_fill().px(16).py(12).gap(12).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.row().gap(8).children(|ui| {
                            ui.text("软件包名称").font_medium();
                            ui.badge(&parsed.version).primary();
                            ui.badge(&parsed.source_kind);
                        });
                        ui.text("将作为 Scoop 命令名写入 local 软件源清单")
                            .text_sm()
                            .muted();
                    });
                    ui.text_input(&mut self.draft_app_name).w(200);
                });

                row_divider(ui);

                ui.row().w_fill().px(16).py(12).gap(12).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("Windows 安装包资产").font_medium();
                        ui.text(format_args!(
                            "{size_label}  ·  架构：{}  ·  {hash_label}",
                            chosen.arch.label()
                        ))
                        .text_sm()
                        .muted();
                    });
                    ui.select(&mut self.draft_asset_idx, &asset_opts).w(290);
                });

                row_divider(ui);

                ui.row().w_fill().px(16).py(12).gap(12).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("项目信息").font_medium();
                        let desc = if parsed.description.is_empty() {
                            parsed.repo_url.as_str()
                        } else {
                            parsed.description.as_str()
                        };
                        ui.text(desc).text_sm().muted().truncate();
                    });
                    if ui
                        .button("访问仓库")
                        .icon(IconName::ExternalLink)
                        .outline()
                        .small()
                        .clicked()
                    {
                        pending = Some(UiAction::OpenUrl(parsed.repo_url.clone()));
                    }
                });
            });

            section_header(ui, "清单与自动化选项");
            card_group(ui, |ui| {
                ui.row().w_fill().px(16).py(12).gap(12).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("自动识别主程序 (.exe) 与快捷方式").font_medium();
                        ui.text("解压后自动扫描可执行文件，生成命令行 Shim 与开始菜单快捷方式")
                            .text_sm()
                            .muted();
                    });
                    ui.switch(&mut self.draft_auto_shim, "");
                });

                row_divider(ui);

                ui.row().w_fill().px(16).py(12).gap(12).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("指定可执行文件名（可选）").font_medium();
                        ui.text("留空则自动检测；已知主程序名时可直接填写（如 app.exe）")
                            .text_sm()
                            .muted();
                    });
                    ui.text_input(&mut self.draft_custom_bin)
                        .placeholder("自动检测")
                        .w(200);
                });

                if parsed.supports_github_autoupdate {
                    row_divider(ui);
                    ui.row().w_fill().px(16).py(12).gap(12).children(|ui| {
                        ui.column().w_fill().gap(2).children(|ui| {
                            ui.text("启用版本更新追踪 (autoupdate)").font_medium();
                            ui.text("写入 checkver 与 autoupdate，同步软件源时自动检测新版本")
                                .text_sm()
                                .muted();
                        });
                        ui.switch(&mut self.draft_autoupdate, "");
                    });
                }
            });

            let preview_json = generate_manifest_json(
                &parsed,
                &self.draft_app_name,
                self.draft_asset_idx,
                &self.draft_custom_bin,
                self.draft_autoupdate,
            )
            .unwrap_or_else(|e| e);

            ui.column().w_fill().pt(8).gap(6).children(|ui| {
                ui.collapsible("预览生成的 Scoop Manifest (JSON)")
                    .children(|ui| {
                        card_group(ui, |ui| {
                            ui.row().w_fill().px(14).py(8).children(|ui| {
                                ui.text("local/bucket Manifest 预览").text_sm().muted();
                                ui.spacer();
                                if ui
                                    .button("复制 JSON")
                                    .icon(IconName::Copy)
                                    .outline()
                                    .small()
                                    .clicked()
                                {
                                    ui.copy_text(&preview_json);
                                    ui.toast("已复制 Manifest JSON").success();
                                }
                            });
                            row_divider(ui);
                            ui.scroll()
                                .flex_row()
                                .w_fill()
                                .p(12)
                                .children(|ui| {
                                    ui.text(&preview_json).mono().text_sm().selectable();
                                });
                        });
                    });
            });

            ui.row().w_fill().pt(12).gap(8).justify_end().children(|ui| {
                if ui
                    .button("仅保存到 local 源")
                    .outline()
                    .disabled(self.draft_app_name.trim().is_empty())
                    .clicked()
                {
                    pending = Some(UiAction::SaveLocalManifest { install: false });
                }
                if ui
                    .button("保存并立即安装")
                    .primary()
                    .icon(IconName::Download)
                    .disabled(busy || self.draft_app_name.trim().is_empty())
                    .clicked()
                {
                    pending = Some(UiAction::SaveLocalManifest { install: true });
                }
            });
        });

        pending
    }

    fn render_buckets_page(&mut self, ui: &mut Ui<'_>) -> Option<UiAction> {
        let mut pending: Option<UiAction> = None;
        let busy = self.task_running;
        let details = self.bucket_details.clone();
        let existing_names: Vec<String> = details
            .iter()
            .map(|b| b.name.to_ascii_lowercase())
            .collect();

        ui.scroll().fill().px(24).py(16).gap(10).children(|ui| {
            ui.tabs(
                &mut self.buckets_tab,
                &[(0usize, "全部软件源"), (1usize, "local 自定义清单")],
            )
            .line();

            if self.buckets_tab == 1 {
                let manifests = self.local_manifests.clone();
                let local_dir = local_bucket_dir(&self.scoop_root);
                let danger = ui.theme().danger;
                let mut open_editor: Option<(String, PathBuf)> = None;
                let mut save_editor = false;
                let mut close_editor = false;

                section_header(ui, &format!("local 自定义软件清单（{}）", manifests.len()));
                card_group(ui, |ui| {
                    ui.row().w_fill().px(16).py(13).gap(12).children(|ui| {
                        ui.column().w_fill().gap(2).children(|ui| {
                            ui.text("纯 Rust 并发版本检测与清单编辑").font_medium();
                            ui.text("管理通过「链接安装」或手动放入 buckets\\local\\bucket 的自定义软件清单。")
                                .text_sm()
                                .muted();
                        });
                        ui.row().gap(6).children(|ui| {
                            if ui
                                .button("打开目录")
                                .icon(IconName::FolderOpen)
                                .ghost()
                                .small()
                                .clicked()
                            {
                                pending = Some(UiAction::OpenDir(local_dir.clone()));
                            }
                            if ui
                                .button("检测全部更新")
                                .icon(IconName::Refresh)
                                .primary()
                                .small()
                                .disabled(busy || manifests.is_empty())
                                .clicked()
                            {
                                pending = Some(UiAction::CheckLocalManifests(None));
                            }
                        });
                    });
                });

                if manifests.is_empty() {
                    ui.empty("local 软件源暂无清单")
                        .icon(IconName::FileJson)
                        .description("前往「链接安装」粘贴任意 GitHub Releases 链接即可自动生成清单。");
                } else {
                    card_group(ui, |ui| {
                        for (idx, item) in manifests.iter().enumerate() {
                            if idx > 0 {
                                row_divider(ui);
                            }
                            ui.key(&item.name, |ui| {
                                ui.row().w_fill().px(16).py(12).gap(14).children(|ui| {
                                    ui.column().w_fill().gap(4).children(|ui| {
                                        ui.row().gap(6).children(|ui| {
                                            ui.text(&item.name).font_medium();
                                            version_pill(ui, &item.version);
                                            if item.github_repo.is_some() && item.has_autoupdate {
                                                ui.badge("GitHub 自动检测").primary();
                                            }
                                        });
                                        let desc = if item.description.is_empty() {
                                            item.github_repo
                                                .as_deref()
                                                .unwrap_or("自定义本地清单")
                                        } else {
                                            item.description.as_str()
                                        };
                                        ui.text(desc).text_sm().muted().truncate();
                                    });
                                    ui.row().gap(6).children(|ui| {
                                        if ui
                                            .button("检测")
                                            .icon(IconName::Refresh)
                                            .ghost()
                                            .small()
                                            .disabled(busy)
                                            .clicked()
                                        {
                                            pending = Some(UiAction::CheckLocalManifests(Some(
                                                item.name.clone(),
                                            )));
                                        }
                                        if ui
                                            .button("编辑")
                                            .icon(IconName::Edit)
                                            .outline()
                                            .small()
                                            .clicked()
                                        {
                                            open_editor =
                                                Some((item.name.clone(), item.path.clone()));
                                        }
                                        if ui
                                            .button("删除")
                                            .icon(IconName::Trash)
                                            .ghost()
                                            .small()
                                            .disabled(busy)
                                            .clicked()
                                        {
                                            pending = Some(UiAction::DeleteLocalManifest {
                                                name: item.name.clone(),
                                                path: item.path.clone(),
                                            });
                                        }
                                    });
                                });
                            });
                        }
                    });
                }

                if let Some((edit_name, edit_path)) = self.editing_local_manifest.clone() {
                    section_header(ui, &format!("编辑清单：{edit_name}.json"));
                    card_group(ui, |ui| {
                        ui.column().w_fill().p(16).gap(10).children(|ui| {
                            ui.text(edit_path.display().to_string())
                                .mono()
                                .text_sm()
                                .muted()
                                .truncate();
                            ui.text_input(&mut self.local_editor_json)
                                .multiline(16)
                                .w_fill();
                            if let Some(ref err) = self.local_editor_error {
                                ui.text(err).text_sm().text_color(danger);
                            }
                            ui.row().w_fill().justify_end().gap(8).children(|ui| {
                                if ui.button("取消").ghost().small().clicked() {
                                    close_editor = true;
                                }
                                if ui
                                    .button("保存清单")
                                    .icon(IconName::Save)
                                    .primary()
                                    .small()
                                    .clicked()
                                {
                                    save_editor = true;
                                }
                            });
                        });
                    });
                }

                if let Some((name, path)) = open_editor {
                    match read_local_manifest_raw(&path) {
                        Ok(raw) => {
                            self.editing_local_manifest = Some((name, path));
                            self.local_editor_json = raw;
                            self.local_editor_error = None;
                        }
                        Err(err) => {
                            ui.toast("读取清单失败").description(err).danger();
                        }
                    }
                }
                if save_editor {
                    if let Some((name, path)) = self.editing_local_manifest.clone() {
                        match save_local_manifest_raw(&path, &self.local_editor_json) {
                            Ok(pretty) => {
                                self.local_editor_json = pretty;
                                self.local_editor_error = None;
                                self.local_manifests = list_local_manifests(&self.scoop_root);
                                self.scanning = true;
                                spawn_scan(
                                    self.scoop_root.clone(),
                                    self.tx.clone(),
                                    ui.waker(),
                                );
                                ui.toast(format_args!("已保存 {name}.json")).success();
                            }
                            Err(err) => {
                                self.local_editor_error = Some(err);
                            }
                        }
                    }
                }
                if close_editor {
                    self.editing_local_manifest = None;
                    self.local_editor_json.clear();
                    self.local_editor_error = None;
                }
                return;
            }

            section_header(ui, &format!("已添加的软件源（{}）", details.len()));
            card_group(ui, |ui| {
                if details.is_empty() {
                    ui.row().w_fill().px(16).py(16).children(|ui| {
                        ui.text("暂未扫描到软件源目录").muted();
                    });
                } else {
                    for (idx, bucket) in details.iter().enumerate() {
                        if idx > 0 {
                            row_divider(ui);
                        }
                        ui.key(&bucket.name, |ui| {
                            ui.row().w_fill().px(16).py(13).gap(16).children(|ui| {
                                ui.column().w_fill().gap(4).children(|ui| {
                                    ui.row().gap(8).children(|ui| {
                                        bucket_pill(ui, &bucket.name);
                                        if bucket.is_git {
                                            ui.badge("Git");
                                        } else {
                                            ui.badge("本地").success();
                                        }
                                        ui.badge(format_args!("{} 个软件", bucket.manifest_count));
                                        if let Some(ref updated) = bucket.updated_at {
                                            ui.text(format_args!("更新于 {updated}"))
                                                .text_sm()
                                                .muted();
                                        }
                                    });
                                    let sub = bucket
                                        .remote_url
                                        .clone()
                                        .unwrap_or_else(|| bucket.path.display().to_string());
                                    ui.text(&sub).text_sm().muted().truncate();
                                });

                                ui.row().gap(6).children(|ui| {
                                    if let Some(ref url) = bucket.remote_url {
                                        if (url.starts_with("https://")
                                            || url.starts_with("http://"))
                                            && ui
                                                .button("仓库")
                                                .icon(IconName::ExternalLink)
                                                .ghost()
                                                .small()
                                                .clicked()
                                        {
                                            pending = Some(UiAction::OpenUrl(url.clone()));
                                        }
                                    }
                                    if ui
                                        .button("目录")
                                        .icon(IconName::FolderOpen)
                                        .ghost()
                                        .small()
                                        .clicked()
                                    {
                                        pending = Some(UiAction::OpenDir(bucket.path.clone()));
                                    }
                                    if bucket.is_git && !bucket.name.eq_ignore_ascii_case("main") {
                                        if ui
                                            .button("移除")
                                            .icon(IconName::Trash)
                                            .outline()
                                            .small()
                                            .disabled(busy)
                                            .clicked()
                                        {
                                            pending =
                                                Some(UiAction::RemoveBucket(bucket.name.clone()));
                                        }
                                    }
                                });
                            });
                        });
                    }
                }
            });

            section_header(ui, "官方常用软件源（一键添加）");
            card_group(ui, |ui| {
                for (idx, kb) in KNOWN_BUCKETS.iter().enumerate() {
                    if idx > 0 {
                        row_divider(ui);
                    }
                    let added = existing_names.iter().any(|n| n == kb.name);
                    ui.key(kb.name, |ui| {
                        ui.row().w_fill().px(16).py(12).gap(16).children(|ui| {
                            ui.column().w_fill().gap(3).children(|ui| {
                                ui.row().gap(8).children(|ui| {
                                    ui.text(kb.name).font_medium();
                                    if added {
                                        ui.badge("已添加").success().icon(IconName::Check);
                                    }
                                });
                                ui.text(kb.description).text_sm().muted().truncate();
                            });

                            if !added
                                && ui
                                    .button("添加")
                                    .icon(IconName::Plus)
                                    .primary()
                                    .small()
                                    .disabled(busy)
                                    .clicked()
                            {
                                pending = Some(UiAction::AddBucket {
                                    name: kb.name.to_owned(),
                                    url: None,
                                });
                            }
                        });
                    });
                }
            });

            section_header(ui, "添加自定义 Git 软件源");
            card_group(ui, |ui| {
                ui.column().w_fill().p(16).gap(10).children(|ui| {
                    ui.text("输入源名称和 Git 仓库地址，相当于执行 scoop bucket add <名称> <仓库地址>。")
                        .text_sm()
                        .muted();
                    ui.row().w_fill().gap(8).children(|ui| {
                        ui.text_input(&mut self.custom_bucket_name)
                            .placeholder("源名称（如 my-bucket）")
                            .w(190);
                        ui.text_input(&mut self.custom_bucket_url)
                            .placeholder("https://github.com/user/scoop-bucket")
                            .w_fill();
                        let can_add = !busy
                            && !self.custom_bucket_name.trim().is_empty()
                            && !self.custom_bucket_url.trim().is_empty();
                        if ui
                            .button("添加软件源")
                            .icon(IconName::Plus)
                            .primary()
                            .disabled(!can_add)
                            .clicked()
                        {
                            let name = self.custom_bucket_name.trim().to_owned();
                            let url = self.custom_bucket_url.trim().to_owned();
                            self.custom_bucket_name.clear();
                            self.custom_bucket_url.clear();
                            pending = Some(UiAction::AddBucket {
                                name,
                                url: Some(url),
                            });
                        }
                    });
                });
            });
        });

        pending
    }

    fn render_cleanup_page(&mut self, ui: &mut Ui<'_>) -> Option<UiAction> {
        let mut pending: Option<UiAction> = None;

        if let Some([path]) = ui.file_dialog_result("backup_export") {
            pending = Some(UiAction::ExportBackup(path.clone()));
        }
        if let Some([path]) = ui.file_dialog_result("backup_import") {
            let chosen = path.clone();
            match load_backup_from_file(&chosen) {
                Ok(bundle) => {
                    self.loaded_backup = Some((chosen, bundle));
                    self.backup_error = None;
                }
                Err(err) => {
                    self.loaded_backup = None;
                    self.backup_error = Some(err);
                }
            }
        }

        let busy = self.task_running;
        let cache = self.cache_stats.clone();
        let old_versions = self.old_versions.clone();
        let old_total_bytes: u64 = old_versions.iter().map(|e| e.total_bytes).sum();
        let old_ver_count: usize = old_versions.iter().map(|e| e.versions.len()).sum();
        let cache_dir = self.scoop_root.join("cache");

        ui.scroll().fill().px(24).py(16).gap(10).children(|ui| {
            ui.tabs(&mut self.cleanup_tab, &[(0usize, "空间清理"), (1usize, "备份与迁移")])
                .line();

            if self.cleanup_tab == 1 {
                let local_manifest_count = self
                    .bucket_details
                    .iter()
                    .find(|b| b.name.eq_ignore_ascii_case("local"))
                    .map(|b| b.manifest_count)
                    .unwrap_or(0);
                let git_bucket_count = self.bucket_details.iter().filter(|b| b.is_git).count();

                section_header(ui, "一键导出备份（换机迁移）");
                card_group(ui, |ui| {
                    ui.row().w_fill().px(16).py(14).gap(16).children(|ui| {
                        ui.column().w_fill().gap(4).children(|ui| {
                            ui.row().gap(8).children(|ui| {
                                ui.text("导出完整 Scoop 环境快照").font_medium();
                                ui.badge(format_args!("{git_bucket_count} 个源"));
                                ui.badge(format_args!("{} 个软件", self.installed.len()));
                                if local_manifest_count > 0 {
                                    ui.badge(format_args!(
                                        "{local_manifest_count} 个 local 清单"
                                    ))
                                    .primary();
                                }
                            });
                            ui.text("打包所有 Git 软件源地址、已安装软件及锁定状态，并完整内嵌 buckets\\local 自定义清单（弥补原生 scoop export 不备份本地清单的不足）。")
                                .text_sm()
                                .muted();
                        });
                        if ui
                            .button("导出备份…")
                            .icon(IconName::Upload)
                            .primary()
                            .small()
                            .clicked()
                        {
                            ui.show_file_dialog(
                                "backup_export",
                                FileDialog::save_file()
                                    .title("导出 Scoop 迁移备份")
                                    .file_name("scoop-backup.json")
                                    .filter("Scoop 备份 JSON", &["json"]),
                            );
                        }
                    });
                });

                section_header(ui, "从备份文件导入恢复");
                card_group(ui, |ui| {
                    ui.row().w_fill().px(16).py(14).gap(16).children(|ui| {
                        ui.column().w_fill().gap(4).children(|ui| {
                            ui.text("选择备份 JSON（兼容 Scoop Manager 备份与原生 scoop export）")
                                .font_medium();
                            if let Some((ref path, ref bundle)) = self.loaded_backup {
                                ui.text(format_args!(
                                    "已加载：{}（导出时间：{}）",
                                    path.display(),
                                    bundle.exported_at
                                ))
                                .text_sm()
                                .muted()
                                .truncate();
                            } else {
                                ui.text("选择文件后将自动对比本机差异，仅恢复缺失的软件源与软件，不会重复安装已有软件。")
                                    .text_sm()
                                    .muted();
                            }
                        });
                        if ui
                            .button("选择文件…")
                            .icon(IconName::Download)
                            .outline()
                            .small()
                            .clicked()
                        {
                            ui.show_file_dialog(
                                "backup_import",
                                FileDialog::open_file()
                                    .title("选择 Scoop 备份文件")
                                    .filter("Scoop 备份 JSON", &["json"]),
                            );
                        }
                    });

                    if let Some(ref err) = self.backup_error {
                        let danger = ui.theme().danger;
                        row_divider(ui);
                        ui.row().w_fill().px(16).py(12).gap(8).children(|ui| {
                            ui.icon(IconName::Error).text_color(danger);
                            ui.text(err).text_sm().text_color(danger);
                        });
                    }
                });

                let mut clear_backup = false;
                if let Some((_, bundle)) = self.loaded_backup.clone() {
                    let plan = build_restore_plan(
                        &bundle,
                        &self.buckets,
                        &self.installed,
                        self.restore_include_local,
                        self.restore_apply_holds,
                    );
                    section_header(ui, "恢复预览与选项");
                    card_group(ui, |ui| {
                        ui.column().w_fill().p(16).gap(10).children(|ui| {
                            ui.row().gap(8).children(|ui| {
                                ui.badge(format_args!(
                                    "待添加源：{}",
                                    plan.missing_buckets.len()
                                ));
                                ui.badge(format_args!(
                                    "待安装软件：{}",
                                    plan.missing_apps.len()
                                ))
                                .primary();
                                ui.badge(format_args!(
                                    "本机已有：{}",
                                    plan.already_installed_count
                                ))
                                .success();
                                if !bundle.local_manifests.is_empty() {
                                    ui.badge(format_args!(
                                        "内嵌 local 清单：{}",
                                        bundle.local_manifests.len()
                                    ));
                                }
                            });

                            if !plan.missing_buckets.is_empty() {
                                let names: Vec<&str> = plan
                                    .missing_buckets
                                    .iter()
                                    .map(|b| b.name.as_str())
                                    .collect();
                                ui.text(format_args!("将添加软件源：{}", names.join(", ")))
                                    .text_sm()
                                    .muted();
                            }
                            if !plan.missing_apps.is_empty() {
                                let names: Vec<&str> = plan
                                    .missing_apps
                                    .iter()
                                    .map(|a| a.name.as_str())
                                    .collect();
                                ui.text(format_args!("将安装软件：{}", names.join(", ")))
                                    .text_sm()
                                    .muted();
                            }

                            ui.row().gap(16).children(|ui| {
                                if !bundle.local_manifests.is_empty() {
                                    ui.checkbox(
                                        &mut self.restore_include_local,
                                        "同时恢复 local 软件源自定义清单",
                                    );
                                }
                                ui.checkbox(
                                    &mut self.restore_apply_holds,
                                    "恢复原机版本锁定（scoop hold）",
                                );
                            });

                            ui.row().w_fill().justify_end().gap(8).children(|ui| {
                                if ui.button("清除预览").ghost().small().clicked() {
                                    clear_backup = true;
                                }
                                if ui
                                    .button("开始一键恢复")
                                    .icon(IconName::Play)
                                    .primary()
                                    .small()
                                    .disabled(busy)
                                    .clicked()
                                {
                                    pending = Some(UiAction::ExecuteRestore);
                                }
                            });
                        });
                    });
                }
                if clear_backup {
                    self.loaded_backup = None;
                    self.backup_error = None;
                }
                return;
            }

            section_header(ui, "空间占用概览");
            card_group(ui, |ui| {
                ui.row().w_fill().px(16).py(14).gap(16).children(|ui| {
                    ui.column().w_fill().gap(3).children(|ui| {
                        ui.row().gap(8).children(|ui| {
                            ui.text("下载缓存（cache）").font_medium();
                            ui.badge(format_bytes(cache.total_bytes));
                            ui.badge(format_args!("{} 个文件", cache.file_count));
                        });
                        ui.text("Scoop 安装/更新软件时保留的原始安装包缓存，清空后不影响已装软件。")
                            .text_sm()
                            .muted();
                    });
                    ui.row().gap(6).children(|ui| {
                        if ui
                            .button("打开目录")
                            .icon(IconName::FolderOpen)
                            .ghost()
                            .small()
                            .clicked()
                        {
                            pending = Some(UiAction::OpenDir(cache_dir.clone()));
                        }
                        if ui
                            .button("清空缓存")
                            .icon(IconName::Trash)
                            .outline()
                            .small()
                            .disabled(busy || cache.file_count == 0)
                            .clicked()
                        {
                            pending = Some(UiAction::CleanCacheAll);
                        }
                    });
                });
                row_divider(ui);
                ui.row().w_fill().px(16).py(14).gap(16).children(|ui| {
                    ui.column().w_fill().gap(3).children(|ui| {
                        ui.row().gap(8).children(|ui| {
                            ui.text("残留旧版本").font_medium();
                            ui.badge(format_bytes(old_total_bytes));
                            ui.badge(format_args!(
                                "{} 个软件 / {} 个旧版",
                                old_versions.len(),
                                old_ver_count
                            ));
                        });
                        ui.text("更新后保留在本地的历史版本目录，可用于详情页一键回滚，或直接一键清理释放磁盘。")
                            .text_sm()
                            .muted();
                    });
                    if ui
                        .button("一键清理全部")
                        .icon(IconName::Trash)
                        .primary()
                        .small()
                        .disabled(busy || old_versions.is_empty())
                        .clicked()
                    {
                        pending = Some(UiAction::CleanupOldVersions(None));
                    }
                });
            });

            section_header(ui, &format!("残留旧版本明细（{}）", old_versions.len()));
            if old_versions.is_empty() {
                ui.empty("没有残留旧版本")
                    .icon(IconName::Check)
                    .description("所有已安装软件均仅保留当前版本，磁盘很干净。");
            } else {
                card_group(ui, |ui| {
                    for (idx, item) in old_versions.iter().enumerate() {
                        if idx > 0 {
                            row_divider(ui);
                        }
                        ui.key(&item.app_name, |ui| {
                            ui.row().w_fill().px(16).py(13).gap(16).children(|ui| {
                                ui.column().w_fill().gap(4).children(|ui| {
                                    ui.row().gap(8).children(|ui| {
                                        ui.text(&item.app_name).font_medium();
                                        ui.badge(format_bytes(item.total_bytes)).warning();
                                        ui.badge(format_args!(
                                            "{} 个旧版本",
                                            item.versions.len()
                                        ));
                                    });
                                    ui.text(format_args!("旧版本：{}", item.versions.join(", ")))
                                        .mono()
                                        .text_sm()
                                        .muted()
                                        .truncate();
                                });
                                ui.row().gap(6).children(|ui| {
                                    if let Some(inst) = self
                                        .installed
                                        .iter()
                                        .find(|a| a.name.eq_ignore_ascii_case(&item.app_name))
                                        .cloned()
                                    {
                                        if ui.button("详情").ghost().small().clicked() {
                                            pending = Some(UiAction::OpenDetail(inst));
                                        }
                                    }
                                    if ui
                                        .button("清理旧版")
                                        .icon(IconName::Trash)
                                        .outline()
                                        .small()
                                        .disabled(busy)
                                        .clicked()
                                    {
                                        pending = Some(UiAction::CleanupOldVersions(Some(
                                            item.app_name.clone(),
                                        )));
                                    }
                                });
                            });
                        });
                    }
                });
            }
        });

        pending
    }

    fn render_checkup_page(&mut self, ui: &mut Ui<'_>) -> Option<UiAction> {
        let mut pending: Option<UiAction> = None;
        if self.checkup_items.is_empty() {
            self.checkup_items = run_environment_checkup(&self.scoop_root);
        }
        let items = self.checkup_items.clone();
        let ok_count = items.iter().filter(|i| i.status == CheckStatus::Ok).count();
        let warn_count = items
            .iter()
            .filter(|i| i.status == CheckStatus::Warning)
            .count();
        let busy = self.task_running;
        let t = ui.theme();
        let ok_color = t.success;
        let warn_color = t.warning;
        let muted_color = t.muted_foreground;

        ui.scroll().fill().px(24).py(16).gap(10).children(|ui| {
            section_header(ui, "Scoop 运行环境体检");
            card_group(ui, |ui| {
                ui.row().w_fill().px(16).py(14).gap(16).children(|ui| {
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.row().gap(8).children(|ui| {
                            ui.text("环境状态概览").font_medium();
                            ui.badge(format_args!("通过 {ok_count}")).success();
                            if warn_count > 0 {
                                ui.badge(format_args!("待修复 {warn_count}")).warning();
                            } else {
                                ui.badge("全部核心项健康").success();
                            }
                        });
                        ui.text("自动检查 Windows 长路径、开发者模式、7zip/Git/aria2 组件及性能建议。")
                            .text_sm()
                            .muted();
                    });
                    if ui
                        .button("重新体检")
                        .icon(IconName::Refresh)
                        .primary()
                        .small()
                        .clicked()
                    {
                        pending = Some(UiAction::RunCheckup);
                    }
                });
            });

            section_header(ui, &format!("检查明细（{} 项）", items.len()));
            card_group(ui, |ui| {
                for (idx, item) in items.iter().enumerate() {
                    if idx > 0 {
                        row_divider(ui);
                    }
                    ui.key(item.id, |ui| {
                        ui.row().w_fill().px(16).py(13).gap(12).children(|ui| {
                            match item.status {
                                CheckStatus::Ok => {
                                    ui.icon(IconName::Check).size(18).text_color(ok_color);
                                }
                                CheckStatus::Warning => {
                                    ui.icon(IconName::Warning).size(18).text_color(warn_color);
                                }
                                CheckStatus::Info => {
                                    ui.icon(IconName::Info).size(18).text_color(muted_color);
                                }
                            }
                            ui.column().w_fill().gap(3).children(|ui| {
                                ui.row().gap(8).children(|ui| {
                                    ui.text(&item.title).font_medium();
                                    match item.status {
                                        CheckStatus::Ok => {
                                            ui.badge("正常").success();
                                        }
                                        CheckStatus::Warning => {
                                            ui.badge("建议修复").warning();
                                        }
                                        CheckStatus::Info => {
                                            ui.badge("可选优化");
                                        }
                                    }
                                });
                                ui.text(&item.detail).text_sm().muted();
                            });

                            if let Some(ref label) = item.fix_label {
                                match &item.fix_action {
                                    CheckFixAction::None => {}
                                    CheckFixAction::InstallApp(spec) => {
                                        if let Some((bucket, name)) = spec.split_once('/') {
                                            if ui
                                                .button(label)
                                                .icon(IconName::Download)
                                                .primary()
                                                .small()
                                                .disabled(busy)
                                                .clicked()
                                            {
                                                pending = Some(UiAction::Install {
                                                    name: name.to_owned(),
                                                    bucket: bucket.to_owned(),
                                                });
                                            }
                                        }
                                    }
                                    CheckFixAction::ResetApp(app_name) => {
                                        if ui
                                            .button(label)
                                            .icon(IconName::RotateCcw)
                                            .primary()
                                            .small()
                                            .disabled(busy)
                                            .clicked()
                                        {
                                            pending = Some(UiAction::ResetApp(app_name.clone()));
                                        }
                                    }
                                    CheckFixAction::CopyCommand(cmd_text) => {
                                        if ui
                                            .button(label)
                                            .icon(IconName::Copy)
                                            .outline()
                                            .small()
                                            .clicked()
                                        {
                                            ui.copy_text(cmd_text);
                                            ui.toast("已复制 PowerShell 命令")
                                                .description("请粘贴到管理员 PowerShell 终端运行")
                                                .success();
                                        }
                                    }
                                    CheckFixAction::OpenUrl(url) => {
                                        if ui
                                            .button(label)
                                            .icon(IconName::ExternalLink)
                                            .outline()
                                            .small()
                                            .clicked()
                                        {
                                            pending = Some(UiAction::OpenUrl(url.clone()));
                                        }
                                    }
                                    CheckFixAction::OpenSettingsScoop => {
                                        if ui
                                            .button(label)
                                            .icon(IconName::Settings)
                                            .outline()
                                            .small()
                                            .clicked()
                                        {
                                            self.open_settings();
                                            self.settings_tab = SettingsTab::Scoop;
                                        }
                                    }
                                }
                            }
                        });
                    });
                }
            });
        });

        pending
    }

    fn render_tasks_page(&mut self, ui: &mut Ui<'_>) -> Option<UiAction> {
        let mut pending: Option<UiAction> = None;
        let t = ui.theme();
        let title = self
            .last_task_title
            .as_deref()
            .unwrap_or("暂无执行记录")
            .to_owned();
        let line_count = self.logs.len();
        let running = self.task_running;
        let success = self.last_task_success;
        let exit_code = self.last_exit_code;
        let blocked_retry = self.blocked_retry.clone();

        ui.column().fill().px(24).py(16).gap(12).children(|ui| {
            section_header(ui, "当前 / 最近任务");
            card_group(ui, |ui| {
                ui.row().w_fill().px(16).py(13).gap(12).children(|ui| {
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.row().gap(8).children(|ui| {
                            ui.text(&title).font_medium();
                            if running {
                                ui.badge("执行中").primary();
                            } else if let Some(ok) = success {
                                if ok {
                                    ui.badge("已完成").success().icon(IconName::Check);
                                } else {
                                    ui.badge("执行失败").danger().icon(IconName::Error);
                                }
                            }
                        });
                        let subtitle = if running {
                            String::from("Scoop 正在后台执行命令，日志实时输出中…")
                        } else if let Some(ref reason) = self.last_failure_reason {
                            reason.clone()
                        } else if let Some(code) = exit_code {
                            format!("退出码：{code}  ·  共 {line_count} 行输出")
                        } else {
                            String::from("安装、更新或卸载操作会在此显示完整控制台输出。")
                        };
                        if self.last_failure_reason.is_some() && !running {
                            ui.text(subtitle).text_sm().text_color(t.danger);
                        } else {
                            ui.text(subtitle).text_sm().muted();
                        }
                    });

                    ui.row().gap(8).children(|ui| {
                        ui.switch(&mut self.logs_newest_first, "最新置顶");
                        if ui
                            .button("复制输出")
                            .icon(IconName::Copy)
                            .outline()
                            .small()
                            .disabled(self.logs.is_empty())
                            .clicked()
                        {
                            let all = self
                                .logs
                                .iter()
                                .map(|l| l.text.as_str())
                                .collect::<Vec<_>>()
                                .join("\n");
                            ui.copy_text(&all);
                            ui.toast("已复制输出内容").success();
                        }
                        if ui
                            .button("清空")
                            .ghost()
                            .small()
                            .disabled(self.logs.is_empty() || running)
                            .clicked()
                        {
                            self.logs.clear();
                        }
                    });
                });

                if !running {
                    if let Some((ref apps, ref req)) = blocked_retry {
                        let is_cleanup = req
                            .scoop_args
                            .first()
                            .is_some_and(|a| a.eq_ignore_ascii_case("cleanup"));
                        let can_relaunch =
                            !matches!(req.expectation, TaskExpectation::Uninstalled { .. });
                        row_divider(ui);
                        ui.row().w_fill().px(16).py(10).gap(12).children(|ui| {
                            ui.column().w_fill().children(|ui| {
                                ui.text(format_args!(
                                    "检测到 {} 正在运行导致文件占用",
                                    apps.join("、")
                                ))
                                .text_sm()
                                .muted();
                            });
                            ui.row().gap(8).children(|ui| {
                                if can_relaunch {
                                    if ui
                                        .button(if is_cleanup {
                                            "仅关闭并清理"
                                        } else {
                                            "仅关闭并重试"
                                        })
                                        .icon(IconName::Refresh)
                                        .outline()
                                        .small()
                                        .clicked()
                                    {
                                        pending = Some(UiAction::RetryWithKill {
                                            apps: apps.clone(),
                                            request: req.clone(),
                                            relaunch_after: false,
                                        });
                                    }
                                    if ui
                                        .button(if is_cleanup {
                                            "关闭清理并重开"
                                        } else {
                                            "关闭重试并重开"
                                        })
                                        .icon(IconName::Play)
                                        .primary()
                                        .small()
                                        .clicked()
                                    {
                                        pending = Some(UiAction::RetryWithKill {
                                            apps: apps.clone(),
                                            request: req.clone(),
                                            relaunch_after: true,
                                        });
                                    }
                                } else if ui
                                    .button("关闭进程并重试")
                                    .icon(IconName::Refresh)
                                    .primary()
                                    .small()
                                    .clicked()
                                {
                                    pending = Some(UiAction::RetryWithKill {
                                        apps: apps.clone(),
                                        request: req.clone(),
                                        relaunch_after: false,
                                    });
                                }
                            });
                        });
                    }
                }
            });

            section_header(ui, "命令输出");
            if self.logs.is_empty() {
                ui.column().fill().center().children(|ui| {
                    ui.empty("暂无命令输出")
                        .icon(IconName::Terminal)
                        .description("触发安装、更新或卸载后，输出会实时显示在这里。");
                });
            } else {
                let newest_first = self.logs_newest_first;
                let logs_ref = &self.logs;
                let list_style = Style::column()
                    .fill()
                    .bg(t.surface)
                    .border(1, t.border)
                    .rounded(t.radius_lg)
                    .p(8);
                ui.list(logs_ref.len())
                    .row_height(22)
                    .style(list_style)
                    .show(|ui, row| {
                        let idx = if newest_first {
                            logs_ref.len() - 1 - row
                        } else {
                            row
                        };
                        let entry = &logs_ref[idx];
                        ui.row().w_fill().px(8).children(|ui| {
                            if entry.is_err {
                                ui.text(&entry.text).mono().text_sm().text_color(t.danger);
                            } else {
                                ui.text(&entry.text).mono().text_sm();
                            }
                        });
                    });
            }
        });
        pending
    }

    fn render_modals(&mut self, ui: &mut Ui<'_>) -> Option<UiAction> {
        let mut pending: Option<UiAction> = None;
        let busy = self.task_running;

        if let Some(app) = self.detail_app.clone() {
            let desc = if app.description.is_empty() {
                "Scoop 软件包详细信息"
            } else {
                app.description.as_str()
            };
            ui.sheet("app_detail")
                .title(&app.name)
                .description(desc)
                .side(Side::Right)
                .size(430)
                .children(|ui| {
                    ui.scroll().fill().gap(8).children(|ui| {
                        section_header(ui, "基本信息");
                        card_group(ui, |ui| {
                            ui.row().w_fill().px(14).py(12).children(|ui| {
                                ui.text("当前版本").muted();
                                ui.spacer();
                                if let Some(ref latest) = app.latest_version {
                                    ui.badge(format_args!("{} → {}", app.version, latest))
                                        .primary();
                                } else {
                                    version_pill(ui, &app.version);
                                }
                            });
                            row_divider(ui);
                            ui.row().w_fill().px(14).py(12).children(|ui| {
                                ui.text("所属软件源").muted();
                                ui.spacer();
                                if let Some(ref b) = app.bucket {
                                    bucket_pill(ui, b);
                                } else {
                                    ui.badge("未知");
                                }
                            });
                            row_divider(ui);
                            ui.row().w_fill().px(14).py(12).children(|ui| {
                                ui.text("开源协议").muted();
                                ui.spacer();
                                ui.text(app.license.as_deref().unwrap_or("未标注")).text_sm();
                            });
                            row_divider(ui);
                            ui.row().w_fill().px(14).py(12).children(|ui| {
                                ui.text("占用空间").muted();
                                ui.spacer();
                                ui.text(format_bytes(app.disk_bytes)).text_sm();
                            });
                            if let Some(ref updated) = app.updated_at {
                                row_divider(ui);
                                ui.row().w_fill().px(14).py(12).children(|ui| {
                                    ui.text("更新时间").muted();
                                    ui.spacer();
                                    ui.text(updated).text_sm().muted();
                                });
                            }
                            if !app.other_versions.is_empty() {
                                row_divider(ui);
                                ui.column().w_fill().px(14).py(12).gap(8).children(|ui| {
                                    ui.row().w_fill().children(|ui| {
                                        ui.text("保留旧版本（可回滚）").muted();
                                        ui.spacer();
                                        if ui
                                            .button("清理旧版")
                                            .icon(IconName::Trash)
                                            .ghost()
                                            .small()
                                            .disabled(busy)
                                            .clicked()
                                        {
                                            ui.close_dialog("app_detail");
                                            pending = Some(UiAction::CleanupOldVersions(Some(
                                                app.name.clone(),
                                            )));
                                        }
                                    });
                                    for ver in &app.other_versions {
                                        ui.row().w_fill().gap(8).children(|ui| {
                                            ui.text(ver).mono().text_sm();
                                            ui.spacer();
                                            if ui
                                                .button("切换至此版本")
                                                .icon(IconName::RotateCcw)
                                                .outline()
                                                .small()
                                                .disabled(busy)
                                                .clicked()
                                            {
                                                ui.close_dialog("app_detail");
                                                pending = Some(UiAction::SwitchVersion {
                                                    name: app.name.clone(),
                                                    version: ver.clone(),
                                                });
                                            }
                                        });
                                    }
                                });
                            }
                        });

                        section_header(ui, "版本与路径");
                        card_group(ui, |ui| {
                            ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                ui.column().w_fill().gap(2).children(|ui| {
                                    ui.text("锁定当前版本").font_medium();
                                    ui.text("开启后执行 scoop hold，防止批量更新时改动此版本")
                                        .text_sm()
                                        .muted();
                                });
                                let mut held = app.held;
                                if ui.switch(&mut held, "").disabled(busy).changed() {
                                    pending = Some(UiAction::ToggleHold {
                                        name: app.name.clone(),
                                        hold: held,
                                    });
                                }
                            });
                            row_divider(ui);
                            if let Some(ref exe) = app.launch_exe {
                                let rel_display = exe
                                    .strip_prefix(&app.install_path)
                                    .unwrap_or(exe)
                                    .display()
                                    .to_string();
                                ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                    ui.column().w_fill().gap(2).children(|ui| {
                                        ui.text("主程序").font_medium();
                                        ui.text(&rel_display).mono().text_sm().muted().truncate();
                                    });
                                    ui.row().gap(6).children(|ui| {
                                        if ui
                                            .button("桌面")
                                            .icon(IconName::Plus)
                                            .ghost()
                                            .small()
                                            .tooltip("创建桌面快捷方式")
                                            .clicked()
                                        {
                                            pending = Some(UiAction::CreateShortcut {
                                                name: app.name.clone(),
                                                exe_path: exe.clone(),
                                                args: app.launch_args.clone(),
                                            });
                                        }
                                        if ui
                                            .button("打开")
                                            .icon(IconName::ExternalLink)
                                            .outline()
                                            .small()
                                            .clicked()
                                        {
                                            pending = Some(UiAction::LaunchApp {
                                                name: app.name.clone(),
                                                exe_path: exe.clone(),
                                                args: app.launch_args.clone(),
                                            });
                                        }
                                    });
                                });
                                row_divider(ui);
                            }
                            if let Some(ref persist) = app.persist_path {
                                ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                    ui.column().w_fill().gap(2).children(|ui| {
                                        ui.row().gap(6).children(|ui| {
                                            ui.text("持久化数据 (persist)").font_medium();
                                            ui.text(format_bytes(app.persist_bytes))
                                                .text_sm()
                                                .muted();
                                        });
                                        ui.text(persist.display().to_string())
                                            .text_sm()
                                            .muted()
                                            .truncate();
                                    });
                                    if ui
                                        .button("打开")
                                        .icon(IconName::FolderOpen)
                                        .outline()
                                        .small()
                                        .clicked()
                                    {
                                        pending = Some(UiAction::OpenDir(persist.clone()));
                                    }
                                });
                                row_divider(ui);
                            }
                            if !app.shims.is_empty() {
                                let shims_joined = app.shims.join(", ");
                                let first_cmd = app.shims[0].clone();
                                ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                    ui.column().w_fill().gap(2).children(|ui| {
                                        ui.text("命令 / Shim 入口").font_medium();
                                        ui.text(&shims_joined).mono().text_sm().muted().truncate();
                                    });
                                    ui.row().gap(6).children(|ui| {
                                        if ui
                                            .button("复制")
                                            .icon(IconName::Copy)
                                            .ghost()
                                            .small()
                                            .tooltip("复制主命令名")
                                            .clicked()
                                        {
                                            ui.copy_text(&first_cmd);
                                            ui.toast(format_args!("已复制命令：{first_cmd}"));
                                        }
                                        if ui
                                            .button("终端")
                                            .icon(IconName::Terminal)
                                            .outline()
                                            .small()
                                            .clicked()
                                        {
                                            pending = Some(UiAction::OpenTerminal {
                                                name: app.name.clone(),
                                                work_dir: app.install_path.clone(),
                                                shims: app.shims.clone(),
                                            });
                                        }
                                    });
                                });
                                row_divider(ui);
                            }
                            ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                ui.column().w_fill().gap(2).children(|ui| {
                                    ui.text("安装目录").font_medium();
                                    ui.text(app.install_path.display().to_string())
                                        .text_sm()
                                        .muted()
                                        .truncate();
                                });
                                if ui
                                    .button("打开")
                                    .icon(IconName::FolderOpen)
                                    .outline()
                                    .small()
                                    .clicked()
                                {
                                    pending = Some(UiAction::OpenDir(app.install_path.clone()));
                                }
                            });
                            if let Some(ref url) = app.homepage {
                                row_divider(ui);
                                ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                    ui.column().w_fill().gap(2).children(|ui| {
                                        ui.text("项目主页").font_medium();
                                        ui.text(url).text_sm().muted().truncate();
                                    });
                                    if ui
                                        .button("访问")
                                        .icon(IconName::ExternalLink)
                                        .outline()
                                        .small()
                                        .clicked()
                                    {
                                        pending = Some(UiAction::OpenUrl(url.clone()));
                                    }
                                });
                            }
                        });

                        if let Some(ref notes) = app.notes {
                            section_header(ui, "安装说明 (Notes)");
                            card_group(ui, |ui| {
                                ui.column().w_fill().p(14).children(|ui| {
                                    ui.text(notes).mono().text_sm().selectable();
                                });
                            });
                        }
                    });

                    ui.row().w_fill().gap(8).justify_end().children(|ui| {
                        if ui
                            .button("卸载")
                            .outline()
                            .disabled(busy)
                            .clicked()
                        {
                            ui.close_dialog("app_detail");
                            pending = Some(UiAction::PromptUninstall(app.name.clone()));
                        }
                        if app.has_update
                            && ui
                                .button("立即更新")
                                .primary()
                                .disabled(busy)
                                .clicked()
                        {
                            ui.close_dialog("app_detail");
                            pending = Some(UiAction::Update(app.name.clone()));
                        }
                        if ui.button("关闭").ghost().clicked() {
                            ui.close_dialog("app_detail");
                        }
                    });
                });
        }

        if let Some(target) = self.uninstall_target.clone() {
            ui.dialog("uninstall_confirm")
                .title(format_args!("卸载 {target}？"))
                .children(|ui| {
                    ui.text("将调用 Scoop 卸载此软件包并移除关联 Shim。")
                        .muted();

                    card_group(ui, |ui| {
                        ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                            ui.column().w_fill().gap(2).children(|ui| {
                                ui.text("彻底清理持久化数据 (-p)").font_medium();
                                ui.text("同时删除 persist 目录中的配置文件与用户数据")
                                    .text_sm()
                                    .muted();
                            });
                            ui.switch(&mut self.uninstall_purge, "");
                        });
                    });

                    ui.row().w_fill().gap(8).justify_end().children(|ui| {
                        if ui.button("取消").outline().clicked() {
                            ui.close_dialog("uninstall_confirm");
                        }
                        if ui.button("确认卸载").danger().disabled(busy).clicked() {
                            let purge = self.uninstall_purge;
                            ui.close_dialog("uninstall_confirm");
                            pending = Some(UiAction::Uninstall {
                                name: target.clone(),
                                purge,
                            });
                        }
                    });
                });
        }

        if let Some((apps, req)) = self.blocked_retry.clone() {
            let app_list = apps.join("、");
            let is_cleanup = req
                .scoop_args
                .first()
                .is_some_and(|a| a.eq_ignore_ascii_case("cleanup"));
            let can_relaunch = !matches!(req.expectation, TaskExpectation::Uninstalled { .. });
            let retry_only_label = if is_cleanup {
                "仅关闭并清理"
            } else {
                "仅关闭并重试"
            };
            let retry_relaunch_label = if is_cleanup {
                "关闭清理并重开"
            } else {
                "关闭重试并重开"
            };
            ui.dialog("running_process_blocked")
                .title(format_args!("{app_list} 正在运行"))
                .children(|ui| {
                    ui.text("检测到目标软件正在后台运行，Scoop 为避免文件占用跳过了本次操作。")
                        .muted();

                    card_group(ui, |ui| {
                        ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                            ui.column().w_fill().gap(2).children(|ui| {
                                ui.text("自动关闭占用进程并重试").font_medium();
                                ui.text(if can_relaunch {
                                    "仅结束该软件安装目录下的运行进程；选择重开将在完成后自动启动最新主程序"
                                } else {
                                    "仅结束该软件安装目录下的运行进程，随后立即重新执行操作"
                                })
                                .text_sm()
                                .muted();
                            });
                            if ui.button("查看输出").ghost().small().clicked() {
                                ui.close_dialog("running_process_blocked");
                                pending = Some(UiAction::SwitchToTasks);
                            }
                        });
                    });

                    ui.row().w_fill().gap(8).justify_end().children(|ui| {
                        if ui.button("取消").ghost().clicked() {
                            ui.close_dialog("running_process_blocked");
                        }
                        if can_relaunch {
                            if ui
                                .button(retry_only_label)
                                .outline()
                                .disabled(busy)
                                .clicked()
                            {
                                ui.close_dialog("running_process_blocked");
                                pending = Some(UiAction::RetryWithKill {
                                    apps: apps.clone(),
                                    request: req.clone(),
                                    relaunch_after: false,
                                });
                            }
                            if ui
                                .button(retry_relaunch_label)
                                .icon(IconName::Play)
                                .primary()
                                .disabled(busy)
                                .clicked()
                            {
                                ui.close_dialog("running_process_blocked");
                                pending = Some(UiAction::RetryWithKill {
                                    apps: apps.clone(),
                                    request: req.clone(),
                                    relaunch_after: true,
                                });
                            }
                        } else if ui
                            .button("关闭进程并重试")
                            .primary()
                            .disabled(busy)
                            .clicked()
                        {
                            ui.close_dialog("running_process_blocked");
                            pending = Some(UiAction::RetryWithKill {
                                apps: apps.clone(),
                                request: req.clone(),
                                relaunch_after: false,
                            });
                        }
                    });
                });
        }

        pending
    }

    fn render_settings_modal(&mut self, ui: &mut Ui<'_>) {
        if self.settings_open && ui.key_pressed(Key::Escape) {
            self.settings_open = false;
        }
        let shown = ui.animate("settings_modal", if self.settings_open { 1.0 } else { 0.0 });
        if shown <= 0.0 {
            return;
        }

        let t = ui.theme();
        let (win_w, win_h) = ui.window_size();
        let modal_w = (win_w - 64.0).clamp(580.0, 780.0);
        let modal_h = (win_h - 64.0).clamp(400.0, 540.0);

        let mut close_requested = false;
        let mut save_app_needed = false;
        let mut apply_theme_needed = false;
        let mut rescan_root: Option<PathBuf> = None;
        let mut save_scoop_cfg = false;
        let mut open_dir_target: Option<PathBuf> = None;
        let mut open_url_target: Option<String> = None;
        let mut reset_defaults = false;
        let mut detect_proxy = false;
        let mut startup_changed = false;
        let mut startup_minimized_changed = false;
        let mut check_app_update_now = false;
        let mut install_app_update_now = false;
        let mut restart_app_now = false;
        let mut open_updates_page = false;
        let self_scoop_app = current_self_scoop_app(&self.scoop_root);

        let aria2_installed = self
            .installed
            .iter()
            .any(|a| a.name.eq_ignore_ascii_case("aria2"));
        let settings_path_str = settings_file_path().display().to_string();
        let scoop_cfg_dir = scoop_config_path()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()));

        let search_q = self.settings_search.trim().to_ascii_lowercase();
        let searching = !search_q.is_empty();
        let matches = |keywords: &str| -> bool {
            !searching || keywords.to_ascii_lowercase().contains(&search_q)
        };

        let scrim = ui
            .overlay(Place::Fill)
            .center()
            .bg(t.scrim)
            .opacity(shown);

        let (panel_clicked_inside, scrim_resp) = scrim.children_with_response(|ui| {
            let modal_style = Style::row()
                .w(modal_w)
                .h(modal_h)
                .items_stretch()
                .bg(content_bg(&t))
                .border(1, t.border_strong)
                .rounded(12)
                .shadow(40, 16, t.shadow)
                .overflow_hidden();

            let (_, panel_resp) = ui.container(modal_style).children_with_response(|ui| {
                // 设置左侧栏（仿 Winc 设置弹窗：顶部搜索 + 分类列表）
                ui.column()
                    .w(188)
                    .h_fill()
                    .p(12)
                    .gap(8)
                    .bg(t.background)
                    .children(|ui| {
                        ui.text_input(&mut self.settings_search)
                            .placeholder("搜索设置")
                            .icon(IconName::Search)
                            .clearable();

                        ui.column().w_fill().gap(2).pt(2).children(|ui| {
                            ui.sidebar_item(&mut self.settings_tab, SettingsTab::General, "通用")
                                .icon(IconName::Settings);
                            ui.sidebar_item(
                                &mut self.settings_tab,
                                SettingsTab::Appearance,
                                "外观",
                            )
                            .icon(IconName::Contrast);
                            ui.sidebar_item(
                                &mut self.settings_tab,
                                SettingsTab::Scoop,
                                "Scoop 与网络",
                            )
                            .icon(IconName::Globe);
                            ui.sidebar_item(
                                &mut self.settings_tab,
                                SettingsTab::Releases,
                                "链接安装与关于",
                            )
                            .icon(IconName::Info);
                        });
                    });

                ui.container(Style::default().w(1).h_fill().bg(t.border));

                // 设置右侧内容区
                ui.column().fill().bg(content_bg(&t)).children(|ui| {
                    let tab_title = if searching {
                        "搜索结果"
                    } else {
                        match self.settings_tab {
                            SettingsTab::General => "通用",
                            SettingsTab::Appearance => "外观",
                            SettingsTab::Scoop => "Scoop 与网络",
                            SettingsTab::Releases => "链接安装与关于",
                        }
                    };

                    ui.row().w_fill().h(48).px(20).gap(8).children(|ui| {
                        ui.text("设置").muted();
                        ui.icon(IconName::ChevronRight)
                            .size(14)
                            .text_color(t.muted_foreground);
                        ui.text(tab_title).font_medium();
                        ui.spacer();
                        if ui
                            .button("关闭")
                            .icon(IconName::Close)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip("关闭 (Esc)")
                            .clicked()
                        {
                            close_requested = true;
                        }
                    });

                    row_divider(ui);

                    ui.scroll().fill().px(20).py(12).gap(6).children(|ui| {
                        let show_general = searching || self.settings_tab == SettingsTab::General;
                        let show_appearance =
                            searching || self.settings_tab == SettingsTab::Appearance;
                        let show_scoop = searching || self.settings_tab == SettingsTab::Scoop;
                        let show_releases =
                            searching || self.settings_tab == SettingsTab::Releases;

                        // ===== 通用 =====
                        if show_general {
                            if matches("开机 自启动 启动 startup 静默 最小化 后台 登录 注册表") {
                                section_header(ui, "开机自启动");
                                card_group(ui, |ui| {
                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("登录 Windows 时自动启动").font_medium();
                                            ui.text("写入当前用户启动项 (HKCU\\...\\Run)，无需管理员权限")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(&mut self.settings.launch_at_startup, "")
                                            .changed()
                                        {
                                            startup_changed = true;
                                        }
                                    });

                                    row_divider(ui);

                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("开机时静默最小化到状态栏").font_medium();
                                            ui.text("自启动时不弹出主窗口，直接驻留在右下角系统托盘 (--minimized)")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(&mut self.settings.start_minimized_to_tray, "")
                                            .disabled(!self.settings.launch_at_startup)
                                            .changed()
                                        {
                                            startup_minimized_changed = true;
                                        }
                                    });
                                });
                            }

                            if matches("状态栏 托盘 tray 后台 隐藏 关闭 最小化 托管") {
                                section_header(ui, "状态栏托管（系统托盘）");
                                card_group(ui, |ui| {
                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("启用状态栏托盘图标").font_medium();
                                            ui.text("在 Windows 右下角任务栏常驻图标，左键呼出窗口，右键快捷操作")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(&mut self.settings.enable_tray, "")
                                            .changed()
                                        {
                                            save_app_needed = true;
                                        }
                                    });

                                    row_divider(ui);

                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("点击关闭按钮时最小化到状态栏").font_medium();
                                            ui.text("开启后点窗口 × 仅隐藏到托盘后台运行；通过托盘右键菜单可彻底退出")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(&mut self.settings.close_to_tray, "")
                                            .disabled(!self.settings.enable_tray)
                                            .changed()
                                        {
                                            save_app_needed = true;
                                        }
                                    });
                                });
                            }

                            if matches("自动 更新 检测 检查 定时 频率 升级 scoop 软件 版本 release") {
                                section_header(ui, "更新与自动更新");
                                card_group(ui, |ui| {
                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("后台定时检测 Scoop 软件更新").font_medium();
                                            ui.text("定期在后台同步软件源并扫描新版本，发现更新时通过提示或托盘气泡提醒")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(&mut self.settings.auto_check_scoop_updates, "")
                                            .changed()
                                        {
                                            save_app_needed = true;
                                        }
                                    });

                                    row_divider(ui);

                                    let interval_opts = [
                                        (60u32, "每 1 小时"),
                                        (180u32, "每 3 小时"),
                                        (360u32, "每 6 小时"),
                                        (720u32, "每 12 小时"),
                                        (1440u32, "每天一次"),
                                    ];
                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("Scoop 后台检测频率").font_medium();
                                            ui.text("控制后台自动执行 scoop update 的间隔时间")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .select(
                                                &mut self.settings.scoop_check_interval_mins,
                                                &interval_opts,
                                            )
                                            .disabled(!self.settings.auto_check_scoop_updates)
                                            .w(124)
                                            .changed()
                                        {
                                            save_app_needed = true;
                                        }
                                    });

                                    row_divider(ui);

                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("自动更新已装 Scoop 软件包").font_medium();
                                            ui.text("后台发现可更新软件时自动静默升级；自动跳过已锁定和正在运行的程序")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(
                                                &mut self.settings.auto_update_scoop_packages,
                                                "",
                                            )
                                            .disabled(!self.settings.auto_check_scoop_updates)
                                            .changed()
                                        {
                                            save_app_needed = true;
                                        }
                                    });

                                    row_divider(ui);

                                    if let Some(ref self_app) = self_scoop_app {
                                        ui.row().w_fill().px(14).py(12).children(|ui| {
                                            ui.row()
                                                .w_fill()
                                                .px(12)
                                                .py(10)
                                                .gap(8)
                                                .rounded(8.0)
                                                .bg(t.muted)
                                                .border(1.0, t.border)
                                                .children(|ui| {
                                                    ui.icon(IconName::Info)
                                                        .size(15)
                                                        .text_color(t.muted_foreground);
                                                    ui.text(format_args!(
                                                        "更新由 Scoop 管理，请在「可更新」页面或运行 \"scoop update {self_app}\" 更新。"
                                                    ))
                                                    .text_sm()
                                                    .muted();
                                                });
                                        });
                                    } else {
                                        ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                            ui.column().w_fill().gap(2).children(|ui| {
                                                ui.text("自动检测 Scoop Manager 新版本").font_medium();
                                                ui.text("启动及后台运行时检查 GitHub Releases 是否有新版本发布")
                                                    .text_sm()
                                                    .muted();
                                            });
                                            if ui
                                                .switch(&mut self.settings.auto_check_app_updates, "")
                                                .changed()
                                            {
                                                save_app_needed = true;
                                            }
                                        });

                                        row_divider(ui);

                                        ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                            ui.column().w_fill().gap(2).children(|ui| {
                                                ui.text("发现软件新版本时自动就地更新").font_medium();
                                                ui.text("下载并校验 SHA-256 后不关闭进程就地替换，完成后提示重启")
                                                    .text_sm()
                                                    .muted();
                                            });
                                            if ui
                                                .switch(&mut self.settings.auto_install_app_updates, "")
                                                .disabled(!self.settings.auto_check_app_updates)
                                                .changed()
                                            {
                                                save_app_needed = true;
                                            }
                                        });
                                    }
                                });
                            }

                            if matches("scoop 根目录 路径 同步 local 更新 清理 cleanup 旧版本") {
                                section_header(ui, "目录与同步");
                                card_group(ui, |ui| {
                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("Scoop 根目录路径").font_medium();
                                            ui.text(format_args!(
                                                "留空自动探测；当前生效：{}",
                                                self.scoop_root.display()
                                            ))
                                            .text_sm()
                                            .muted()
                                            .truncate();
                                        });
                                        ui.row().gap(6).children(|ui| {
                                            ui.text_input(&mut self.settings_root_input)
                                                .placeholder("自动检测")
                                                .w(150);
                                            if ui.button("应用").outline().small().clicked() {
                                                let trimmed =
                                                    self.settings_root_input.trim().to_owned();
                                                let next = if trimmed.is_empty() {
                                                    resolve_scoop_root()
                                                } else {
                                                    PathBuf::from(&trimmed)
                                                };
                                                self.settings.scoop_root_override = trimmed;
                                                save_app_needed = true;
                                                rescan_root = Some(next);
                                            }
                                        });
                                    });

                                    row_divider(ui);

                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("同步软件源时检查 local 源更新").font_medium();
                                            ui.text("点击「同步软件源」时自动执行 checkver.ps1 更新 local 源清单")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(&mut self.settings.sync_local_on_refresh, "")
                                            .changed()
                                        {
                                            save_app_needed = true;
                                        }
                                    });

                                    row_divider(ui);

                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("更新后自动清理旧版本").font_medium();
                                            ui.text("软件包更新成功后自动运行 scoop cleanup 释放磁盘空间")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(
                                                &mut self.settings.auto_cleanup_after_update,
                                                "",
                                            )
                                            .changed()
                                        {
                                            save_app_needed = true;
                                        }
                                    });
                                });
                            }

                            if matches("卸载 持久化 persist 日志 置顶 任务 跳转") {
                                section_header(ui, "默认任务行为");
                                card_group(ui, |ui| {
                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("卸载时默认勾选清理持久化数据 (-p)")
                                                .font_medium();
                                            ui.text("打开卸载确认弹窗时自动开启「彻底清理 persist 数据」")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(&mut self.settings.default_purge_uninstall, "")
                                            .changed()
                                        {
                                            save_app_needed = true;
                                        }
                                    });

                                    row_divider(ui);

                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("任务输出默认最新置顶").font_medium();
                                            ui.text("在「任务输出」页倒序显示日志，最新行始终处于顶部")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(
                                                &mut self.settings.default_logs_newest_first,
                                                "",
                                            )
                                            .changed()
                                        {
                                            self.logs_newest_first =
                                                self.settings.default_logs_newest_first;
                                            save_app_needed = true;
                                        }
                                    });

                                    row_divider(ui);

                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("执行任务时自动跳转「任务输出」").font_medium();
                                            ui.text("触发安装、更新或卸载时立即切换到实时终端输出视图")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(&mut self.settings.auto_open_tasks_on_run, "")
                                            .changed()
                                        {
                                            save_app_needed = true;
                                        }
                                    });
                                });
                            }
                        }

                        // ===== 外观 =====
                        if show_appearance {
                            if matches("外观 深色 浅色 主题 强调色 颜色 紧凑 动画 动效") {
                                section_header(ui, "主题与色彩");
                                card_group(ui, |ui| {
                                    let appearance_opts = [
                                        (AppAppearance::Dark, "深色"),
                                        (AppAppearance::Light, "浅色"),
                                        (AppAppearance::System, "跟随系统"),
                                    ];
                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("界面外观").font_medium();
                                            ui.text("选择深色、浅色或自动跟随 Windows 系统外观")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .select(
                                                &mut self.settings.appearance,
                                                &appearance_opts,
                                            )
                                            .w(124)
                                            .changed()
                                        {
                                            apply_theme_needed = true;
                                        }
                                    });

                                    row_divider(ui);

                                    let accent_opts = [
                                        (AccentPreset::Blue, "钴蓝（默认）"),
                                        (AccentPreset::Green, "翠绿"),
                                        (AccentPreset::Purple, "紫罗兰"),
                                        (AccentPreset::Amber, "琥珀橙"),
                                        (AccentPreset::Rose, "玫瑰红"),
                                    ];
                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("主题强调色").font_medium();
                                            ui.text("作用于主按钮、开关、进度与可更新徽章")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .select(&mut self.settings.accent, &accent_opts)
                                            .w(124)
                                            .changed()
                                        {
                                            apply_theme_needed = true;
                                        }
                                    });
                                });

                                section_header(ui, "布局与动效");
                                card_group(ui, |ui| {
                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("紧凑界面密度").font_medium();
                                            ui.text("缩小控件高度与行间距，在同屏显示更多软件包")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(&mut self.settings.compact, "")
                                            .changed()
                                        {
                                            apply_theme_needed = true;
                                        }
                                    });

                                    row_divider(ui);

                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("界面过渡动画").font_medium();
                                            ui.text("关闭后悬停、开关与弹窗立即响应，无缓动过渡")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(&mut self.settings.enable_motion, "")
                                            .changed()
                                        {
                                            apply_theme_needed = true;
                                        }
                                    });
                                });
                            }
                        }

                        // ===== Scoop 与网络 =====
                        if show_scoop {
                            if matches("代理 proxy github token gh_token aria2 多线程 进程 ignore 网络") {
                                section_header(ui, "网络代理与 GitHub 认证（同步 Scoop config.json）");
                                card_group(ui, |ui| {
                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("网络代理 (proxy)").font_medium();
                                            ui.text("同时用于 Scoop CLI 下载与「链接安装」接口请求，留空则直连")
                                                .text_sm()
                                                .muted();
                                        });
                                        ui.row().gap(6).children(|ui| {
                                            ui.text_input(&mut self.scoop_cli_cfg.proxy)
                                                .placeholder("如 127.0.0.1:7890")
                                                .w(150);
                                            if ui
                                                .button("读系统代理")
                                                .outline()
                                                .small()
                                                .clicked()
                                            {
                                                detect_proxy = true;
                                            }
                                        });
                                    });

                                    row_divider(ui);

                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("GitHub Token (gh_token)").font_medium();
                                            ui.text("提高 Releases 解析与 checkver 限额（5000 次/时）并支持私有库")
                                                .text_sm()
                                                .muted();
                                        });
                                        ui.text_input(&mut self.scoop_cli_cfg.gh_token)
                                            .placeholder("ghp_...（可选）")
                                            .password()
                                            .revealable()
                                            .w(210);
                                    });

                                    row_divider(ui);

                                    ui.row().w_fill().px(14).py(10).gap(8).children(|ui| {
                                        if let Some(ref cfg_dir) = scoop_cfg_dir {
                                            if ui
                                                .button("打开 Scoop 配置目录")
                                                .icon(IconName::FolderOpen)
                                                .ghost()
                                                .small()
                                                .clicked()
                                            {
                                                open_dir_target = Some(cfg_dir.clone());
                                            }
                                        }
                                        ui.spacer();
                                        if ui
                                            .button("保存网络与认证配置")
                                            .primary()
                                            .small()
                                            .clicked()
                                        {
                                            save_scoop_cfg = true;
                                        }
                                    });
                                });

                                section_header(ui, "Scoop 行为开关");
                                card_group(ui, |ui| {
                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("启用 Aria2 多线程下载").font_medium();
                                            let hint = if aria2_installed {
                                                "已检测到本机安装了 aria2，可加速大文件下载"
                                            } else {
                                                "本机尚未安装 aria2，建议先在「搜索安装」中安装 aria2"
                                            };
                                            ui.text(hint).text_sm().muted();
                                        });
                                        if ui
                                            .switch(&mut self.scoop_cli_cfg.aria2_enabled, "")
                                            .changed()
                                        {
                                            save_scoop_cfg = true;
                                        }
                                    });

                                    row_divider(ui);

                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("忽略运行中进程检测").font_medium();
                                            ui.text("关闭后更安全（检测到软件运行时将弹出关闭并重试提示）")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(
                                                &mut self.scoop_cli_cfg.ignore_running_processes,
                                                "",
                                            )
                                            .changed()
                                        {
                                            save_scoop_cfg = true;
                                        }
                                    });
                                });
                            }
                        }

                        // ===== 链接安装与关于 =====
                        if show_releases {
                            if matches("链接安装 shim 快捷方式 autoupdate checkver 默认") {
                                section_header(ui, "链接安装默认选项");
                                card_group(ui, |ui| {
                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("默认自动识别主程序 (.exe) 与快捷方式")
                                                .font_medium();
                                            ui.text("通过 Releases 链接安装压缩包后自动生成 Shim 与快捷方式")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(&mut self.settings.default_auto_shim, "")
                                            .changed()
                                        {
                                            self.draft_auto_shim = self.settings.default_auto_shim;
                                            save_app_needed = true;
                                        }
                                    });

                                    row_divider(ui);

                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("默认写入版本更新追踪 (autoupdate)")
                                                .font_medium();
                                            ui.text("自动为 GitHub Releases 清单生成 checkver 与 autoupdate")
                                                .text_sm()
                                                .muted();
                                        });
                                        if ui
                                            .switch(&mut self.settings.default_autoupdate, "")
                                            .changed()
                                        {
                                            self.draft_autoupdate =
                                                self.settings.default_autoupdate;
                                            save_app_needed = true;
                                        }
                                    });
                                });
                            }

                            if matches("配置文件 重置 恢复默认 关于 版本 github") {
                                section_header(ui, "配置与关于");
                                card_group(ui, |ui| {
                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("软件配置文件").font_medium();
                                            ui.text(&settings_path_str)
                                                .text_sm()
                                                .muted()
                                                .truncate();
                                        });
                                        ui.row().gap(6).children(|ui| {
                                            if ui
                                                .button("打开目录")
                                                .icon(IconName::FolderOpen)
                                                .outline()
                                                .small()
                                                .clicked()
                                            {
                                                open_dir_target = Some(settings_dir());
                                            }
                                            if ui.button("恢复默认").ghost().small().clicked() {
                                                reset_defaults = true;
                                            }
                                        });
                                    });

                                    row_divider(ui);

                                    ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                        let ready_restart_ver = self
                                            .app_update_ready_restart
                                            .as_ref()
                                            .map(|a| a.version.clone());
                                        let status_line = if let Some(ref ver) = ready_restart_ver {
                                            format!(
                                                "已就地更新至 v{ver}（当前运行 v{APP_VERSION}），重启应用后生效"
                                            )
                                        } else if let Some(ref self_app) = self_scoop_app {
                                            format!(
                                                "更新由 Scoop 管理，请运行 \"scoop update {self_app}\" 更新。"
                                            )
                                        } else if self.app_update_installing {
                                            String::from("正在下载并就地替换更新包，完成后将提示重启…")
                                        } else if self.app_update_checking {
                                            String::from("正在向 GitHub Releases 检测新版本…")
                                        } else if let Some(ref info) = self.app_update_info {
                                            if info.has_update {
                                                format!(
                                                    "发现新版本 v{}（当前 v{}），支持不关闭进程就地更新",
                                                    info.latest_version, info.current_version
                                                )
                                            } else if info.no_release_published {
                                                format!(
                                                    "当前 v{APP_VERSION} · 仓库暂未发布 Release 资产"
                                                )
                                            } else {
                                                format!("已是最新版本 (v{APP_VERSION})")
                                            }
                                        } else if let Some(ref err) = self.app_update_error {
                                            format!("检测失败：{err}")
                                        } else {
                                            String::from(
                                                "基于纯 Rust 与 DEEIX-AI/cpui 构建的轻量桌面管理工具",
                                            )
                                        };
                                        let has_app_update = self_scoop_app.is_none()
                                            && ready_restart_ver.is_none()
                                            && self
                                                .app_update_info
                                                .as_ref()
                                                .is_some_and(|i| i.has_update);
                                        let can_direct_update = self
                                            .app_update_info
                                            .as_ref()
                                            .is_some_and(|i| i.has_update && i.download_url.is_some());

                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text(format_args!("Scoop Manager v{APP_VERSION}"))
                                                .font_medium();
                                            ui.text(&status_line).text_sm().muted().truncate();
                                        });
                                        ui.row().gap(6).children(|ui| {
                                            if ready_restart_ver.is_some() {
                                                if ui
                                                    .button("立即重启")
                                                    .icon(IconName::RotateCcw)
                                                    .primary()
                                                    .small()
                                                    .clicked()
                                                {
                                                    restart_app_now = true;
                                                }
                                            } else if self_scoop_app.is_some() {
                                                if ui
                                                    .button("前往可更新")
                                                    .icon(IconName::Refresh)
                                                    .outline()
                                                    .small()
                                                    .clicked()
                                                {
                                                    open_updates_page = true;
                                                }
                                            } else {
                                                if has_app_update {
                                                    let upd_label = if can_direct_update {
                                                        "立即更新"
                                                    } else {
                                                        "前往 Releases"
                                                    };
                                                    if ui
                                                        .button(upd_label)
                                                        .icon(IconName::Download)
                                                        .primary()
                                                        .small()
                                                        .disabled(self.app_update_installing)
                                                        .clicked()
                                                    {
                                                        install_app_update_now = true;
                                                    }
                                                }
                                                if ui
                                                    .button("检查更新")
                                                    .icon(IconName::Refresh)
                                                    .outline()
                                                    .small()
                                                    .disabled(
                                                        self.app_update_checking
                                                            || self.app_update_installing,
                                                    )
                                                    .clicked()
                                                {
                                                    check_app_update_now = true;
                                                }
                                            }
                                            if ui
                                                .button("GitHub")
                                                .icon(IconName::ExternalLink)
                                                .ghost()
                                                .small()
                                                .clicked()
                                            {
                                                open_url_target = Some(APP_REPO_URL.to_owned());
                                            }
                                        });
                                    });
                                });
                            }
                        }
                    });
                });
            });
            panel_resp.clicked() || panel_resp.hovered()
        });

        if close_requested || (scrim_resp.clicked() && !panel_clicked_inside) {
            self.settings_open = false;
        }
        if check_app_update_now {
            self.apply_action(UiAction::CheckAppUpdate { manual: true }, ui);
        }
        if install_app_update_now {
            self.apply_action(UiAction::InstallAppUpdate, ui);
        }
        if restart_app_now {
            self.apply_action(UiAction::RestartApp, ui);
        }
        if open_updates_page {
            self.settings_open = false;
            self.page = NavPage::Updates;
        }
        if detect_proxy {
            match detect_windows_system_proxy() {
                Some(p) => {
                    self.scoop_cli_cfg.proxy = p;
                    ui.toast("已读取系统代理，点击「保存网络与认证配置」生效")
                        .success();
                }
                None => {
                    ui.toast("未检测到 Windows 系统代理配置").danger();
                }
            }
        }
        if save_scoop_cfg {
            match save_scoop_cli_config(&self.scoop_cli_cfg) {
                Ok(()) => {
                    ui.toast("Scoop 配置已保存至 ~/.config/scoop/config.json")
                        .success();
                }
                Err(err) => {
                    ui.toast(err).danger();
                }
            }
        }
        if startup_changed || startup_minimized_changed {
            let target_enabled = self.settings.launch_at_startup;
            let target_minimized = self.settings.start_minimized_to_tray;
            if target_enabled && target_minimized && !self.settings.enable_tray {
                self.settings.enable_tray = true;
            }
            match set_startup_enabled(target_enabled, target_minimized) {
                Ok(()) => {
                    save_app_needed = true;
                    let msg = if !target_enabled {
                        "已关闭开机自启动"
                    } else if startup_minimized_changed && !startup_changed {
                        if target_minimized {
                            "已更新为开机静默驻留状态栏"
                        } else {
                            "已更新为开机显示主窗口"
                        }
                    } else if target_minimized {
                        "已开启开机自启动（静默驻留状态栏）"
                    } else {
                        "已开启开机自启动"
                    };
                    ui.toast(msg).success();
                }
                Err(err) => {
                    if startup_changed {
                        self.settings.launch_at_startup = !target_enabled;
                    }
                    if startup_minimized_changed {
                        self.settings.start_minimized_to_tray = !target_minimized;
                    }
                    ui.toast(err).danger();
                }
            }
        }
        if reset_defaults {
            if self.tray_runtime_allowed && self.settings.launch_at_startup {
                let _ = set_startup_enabled(false, true);
            }
            self.settings = AppSettings::default();
            self.settings_root_input.clear();
            self.logs_newest_first = self.settings.default_logs_newest_first;
            self.draft_auto_shim = self.settings.default_auto_shim;
            self.draft_autoupdate = self.settings.default_autoupdate;
            self.apply_theme_and_save(ui);
            let default_root = resolve_scoop_root();
            if default_root != self.scoop_root {
                self.scoop_root = default_root;
                self.scanning = true;
                spawn_scan(self.scoop_root.clone(), self.tx.clone(), ui.waker());
            }
            ui.toast("已恢复默认应用设置").success();
        } else if apply_theme_needed {
            self.apply_theme_and_save(ui);
        } else if save_app_needed {
            self.persist_settings(ui);
        }
        if let Some(new_root) = rescan_root {
            self.scoop_root = new_root;
            self.scanning = true;
            spawn_scan(self.scoop_root.clone(), self.tx.clone(), ui.waker());
            ui.toast("已更新 Scoop 根目录并开始重新扫描").success();
        }
        if let Some(dir) = open_dir_target {
            open_directory(&dir);
        }
        if let Some(url) = open_url_target {
            open_url(&url);
        }
    }
}

impl App for ScoopApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if !self.initialized {
            self.initialized = true;
            self.scanning = true;
            spawn_scan(self.scoop_root.clone(), self.tx.clone(), ui.waker());
        }

        self.drain_worker_messages(ui);
        self.sync_tray(ui);
        self.tick_auto_updates(ui);
        let tray_action = self.drain_tray_commands(ui);

        let focus_search = ui.action(AppCommand::FocusSearch);
        if ui.action(AppCommand::Refresh) && !self.scanning {
            self.scanning = true;
            spawn_scan(self.scoop_root.clone(), self.tx.clone(), ui.waker());
        }
        if ui.action(AppCommand::ShowTasks) {
            self.page = NavPage::Tasks;
        }
        if ui.action(AppCommand::OpenSettings) {
            if self.settings_open {
                self.settings_open = false;
            } else {
                self.open_settings();
            }
        }
        if ui.action(AppCommand::RestartApp) {
            self.apply_action(UiAction::RestartApp, ui);
        }

        let t = ui.theme();
        let updatable_count = self.installed.iter().filter(|a| a.has_update).count();
        let installed_count = self.installed.len();
        let indexed_count = self.bucket_entries.len();
        let scoop_path_text = self.scoop_root.display().to_string();
        let bucket_count = self.buckets.len();

        let mut sidebar_input_resp: Option<cpui::Response> = None;
        let mut discover_input_resp: Option<cpui::Response> = None;
        let mut git_input_resp: Option<cpui::Response> = None;
        let mut pending_action: Option<UiAction> = None;

        ui.row().fill().items_stretch().children(|ui| {
            // 左侧栏（Winc 风格：#181a1f 底色 + 顶部搜索 + 图标导航 + 底部状态）
            ui.column()
                .w(218)
                .h_fill()
                .p(12)
                .gap(8)
                .bg(t.background)
                .children(|ui| {
                    let resp = ui
                        .text_input(&mut self.sidebar_query)
                        .placeholder("过滤已装软件…")
                        .icon(IconName::Search)
                        .clearable()
                        .response();
                    sidebar_input_resp = Some(resp);

                    ui.column().w_fill().gap(2).pt(4).children(|ui| {
                        ui.sidebar_label("软件包");
                        ui.sidebar_item(&mut self.page, NavPage::Installed, "已安装")
                            .icon(IconName::Package)
                            .badge(installed_count);

                        if updatable_count > 0 {
                            ui.sidebar_item(&mut self.page, NavPage::Updates, "可更新")
                                .icon(IconName::Refresh)
                                .badge(updatable_count);
                        } else {
                            ui.sidebar_item(&mut self.page, NavPage::Updates, "可更新")
                                .icon(IconName::Refresh);
                        }

                        ui.sidebar_item(&mut self.page, NavPage::Discover, "搜索安装")
                            .icon(IconName::Compass)
                            .badge(indexed_count);

                        ui.sidebar_item(&mut self.page, NavPage::GitInstall, "链接安装")
                            .icon(IconName::Link);

                        ui.sidebar_label("维护");
                        ui.sidebar_item(&mut self.page, NavPage::Buckets, "软件源")
                            .icon(IconName::Database)
                            .badge(bucket_count);

                        let reclaimable_count =
                            self.cache_stats.file_count + self.old_versions.len();
                        if reclaimable_count > 0 {
                            ui.sidebar_item(&mut self.page, NavPage::Cleanup, "清理与迁移")
                                .icon(IconName::HardDrive)
                                .badge(reclaimable_count);
                        } else {
                            ui.sidebar_item(&mut self.page, NavPage::Cleanup, "清理与迁移")
                                .icon(IconName::HardDrive);
                        }

                        let checkup_warns = self
                            .checkup_items
                            .iter()
                            .filter(|i| i.status == CheckStatus::Warning)
                            .count();
                        if checkup_warns > 0 {
                            ui.sidebar_item(&mut self.page, NavPage::Checkup, "环境体检")
                                .icon(IconName::ShieldCheck)
                                .badge(checkup_warns);
                        } else {
                            ui.sidebar_item(&mut self.page, NavPage::Checkup, "环境体检")
                                .icon(IconName::ShieldCheck);
                        }

                        ui.sidebar_label("活动");
                        if self.task_running {
                            ui.sidebar_item(&mut self.page, NavPage::Tasks, "任务输出")
                                .icon(IconName::Terminal)
                                .badge("运行中");
                        } else {
                            ui.sidebar_item(&mut self.page, NavPage::Tasks, "任务输出")
                                .icon(IconName::Terminal);
                        }
                    });

                    ui.spacer();

                    let footer_style = Style::column()
                        .w_fill()
                        .p(10)
                        .gap(6)
                        .bg(t.surface)
                        .border(1, t.border)
                        .rounded(t.radius);
                    ui.container(footer_style).children(|ui| {
                        ui.row().w_fill().children(|ui| {
                            ui.text("Scoop 根目录").text_sm().font_medium();
                            ui.spacer();
                            ui.text(format_args!("{bucket_count} 个源"))
                                .text_sm()
                                .muted();
                        });
                        ui.text(&scoop_path_text).text_sm().muted().truncate();
                        if ui
                            .button("打开目录")
                            .icon(IconName::FolderOpen)
                            .ghost()
                            .small()
                            .w_fill()
                            .clicked()
                        {
                            pending_action = Some(UiAction::OpenDir(self.scoop_root.clone()));
                        }
                    });
                });

            // 1px 分隔线
            ui.container(Style::default().w(1).h_fill().bg(t.border));

            // 右侧主内容区（#1c1f26 底色）
            ui.column()
                .fill()
                .bg(content_bg(&t))
                .children(|ui| {
                    // 顶部面包屑导航栏
                    let page_title = match self.page {
                        NavPage::Installed => "已安装",
                        NavPage::Updates => "可更新",
                        NavPage::Discover => "搜索安装",
                        NavPage::GitInstall => "链接安装",
                        NavPage::Buckets => "软件源",
                        NavPage::Cleanup => "清理与迁移",
                        NavPage::Checkup => "环境体检",
                        NavPage::Tasks => "任务输出",
                    };
                    let bucket_opts = self.bucket_select_options();
                    let sort_opts = [
                        (0usize, "按名称"),
                        (1usize, "可更新优先"),
                        (2usize, "按占用空间"),
                        (3usize, "按最近更新"),
                    ];

                    ui.row().w_fill().h(50).px(24).gap(8).children(|ui| {
                        ui.text("Scoop").muted();
                        ui.icon(IconName::ChevronRight)
                            .size(14)
                            .text_color(t.muted_foreground);
                        ui.text(page_title).font_medium();

                        ui.spacer();

                        if self.app_update_installing {
                            ui.row().gap(6).px(8).children(|ui| {
                                ui.spinner().size(14);
                                ui.text("正在更新软件…").text_sm().muted();
                            });
                        } else if self.task_running {
                            ui.row().gap(6).px(8).children(|ui| {
                                ui.spinner().size(14);
                                ui.text(&self.active_task_title).text_sm().muted();
                            });
                        } else if self.scanning {
                            ui.row().gap(6).px(8).children(|ui| {
                                ui.spinner().size(14);
                                ui.text("扫描索引中…").text_sm().muted();
                            });
                        }

                        let ready_restart_ver = self
                            .app_update_ready_restart
                            .as_ref()
                            .map(|a| a.version.clone());
                        let available_app_ver = self
                            .app_update_info
                            .as_ref()
                            .filter(|i| i.has_update)
                            .map(|i| i.latest_version.clone());
                        if let Some(ref ready_ver) = ready_restart_ver {
                            if ui
                                .button(format!("重启生效 v{ready_ver}"))
                                .icon(IconName::RotateCcw)
                                .primary()
                                .small()
                                .tooltip("新版本已就地更新完成，点击立即重启生效")
                                .clicked()
                            {
                                self.apply_action(UiAction::RestartApp, ui);
                            }
                        } else if let Some(ref new_ver) = available_app_ver {
                            if ui
                                .button(format!("新版本 v{new_ver}"))
                                .icon(IconName::Download)
                                .primary()
                                .small()
                                .disabled(self.app_update_installing)
                                .tooltip("点击查看并更新 Scoop Manager")
                                .clicked()
                            {
                                self.open_settings();
                                self.settings_tab = SettingsTab::Releases;
                            }
                        }

                        if self.page == NavPage::Installed {
                            ui.select(&mut self.installed_bucket, &bucket_opts)
                                .small()
                                .w(130);
                            ui.select(&mut self.installed_sort, &sort_opts)
                                .small()
                                .w(118);
                        }

                        if ui
                            .button("刷新")
                            .icon(IconName::Refresh)
                            .ghost()
                            .small()
                            .disabled(self.scanning)
                            .tooltip("重新扫描本地清单 (F5)")
                            .clicked()
                        {
                            self.scanning = true;
                            spawn_scan(self.scoop_root.clone(), self.tx.clone(), ui.waker());
                        }

                        let is_dark = t.is_dark();
                        let theme_icon = if is_dark {
                            IconName::Sun
                        } else {
                            IconName::Moon
                        };
                        if ui
                            .button("切换主题")
                            .icon(theme_icon)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip("切换深色 / 浅色外观")
                            .clicked()
                        {
                            self.settings.appearance = if is_dark {
                                AppAppearance::Light
                            } else {
                                AppAppearance::Dark
                            };
                            self.apply_theme_and_save(ui);
                        }

                        if ui
                            .button("设置")
                            .icon(IconName::Settings)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip("软件设置 (Ctrl+,)")
                            .clicked()
                        {
                            self.open_settings();
                        }
                    });

                    row_divider(ui);

                    // 页面主体
                    let page_action = match self.page {
                        NavPage::Installed => self.render_installed_page(ui),
                        NavPage::Updates => self.render_updates_page(ui),
                        NavPage::Discover => {
                            self.render_discover_page(ui, &mut discover_input_resp)
                        }
                        NavPage::GitInstall => {
                            self.render_git_install_page(ui, &mut git_input_resp)
                        }
                        NavPage::Buckets => self.render_buckets_page(ui),
                        NavPage::Cleanup => self.render_cleanup_page(ui),
                        NavPage::Checkup => self.render_checkup_page(ui),
                        NavPage::Tasks => self.render_tasks_page(ui),
                    };
                    if page_action.is_some() {
                        pending_action = page_action;
                    }
                });
        });

        let modal_action = self.render_modals(ui);
        if modal_action.is_some() {
            pending_action = modal_action;
        }

        self.render_settings_modal(ui);

        if focus_search && !self.settings_open {
            if self.page == NavPage::Discover {
                if let Some(resp) = discover_input_resp {
                    ui.focus(&resp);
                }
            } else if self.page == NavPage::GitInstall {
                if let Some(resp) = git_input_resp {
                    ui.focus(&resp);
                }
            } else if let Some(resp) = sidebar_input_resp {
                ui.focus(&resp);
            }
        }

        if let Some(act) = tray_action.or(pending_action) {
            self.apply_action(act, ui);
        }
    }

    fn close_requested(&mut self, _window: Window) -> bool {
        if self.tray_runtime_allowed
            && self.settings.enable_tray
            && self.settings.close_to_tray
            && !is_force_quit_requested()
            && hide_main_window()
        {
            return false;
        }
        self.tray = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::winc_dark_theme;
    use cpui::{Context, Offscreen};

    #[test]
    fn offscreen_renders_all_pages_without_panic() {
        use crate::scoop::release_parser::{ArchKind, ReleaseAsset};

        let mut target = Offscreen::new(980.0, 660.0, 1.0).expect("offscreen init");
        let mut ctx = Context::new(winc_dark_theme());
        let mut app = ScoopApp::new();

        for page in [
            NavPage::Installed,
            NavPage::Updates,
            NavPage::Discover,
            NavPage::GitInstall,
            NavPage::Buckets,
            NavPage::Cleanup,
            NavPage::Checkup,
            NavPage::Tasks,
        ] {
            app.set_page(page);
            ctx.frame(&mut target, &mut app);
            ctx.frame(&mut target, &mut app);
        }

        // Also render online search mode inside Discover page with long tags/descriptions
        app.set_page(NavPage::Discover);
        app.discover_mode = 1;
        app.online_total = 1;
        app.online_results = vec![OnlineBucketApp {
            name: "neovim-nightly-very-long-package-name".into(),
            version: "0.13.0-dev-20261204-abcdef123456".into(),
            description: "Vim-fork focused on extensibility and usability with an extra long description".into(),
            homepage: Some("https://neovim.io/".into()),
            license: Some("Apache-2.0".into()),
            bucket_name: "very_long_community_owner_scoop_bucket_repo".into(),
            bucket_repo: "https://github.com/very_long_community_owner/scoop_bucket_repo".into(),
            official: false,
            stars: 427,
        }];
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);

        // Also render local manifests tab inside Buckets page
        app.set_page(NavPage::Buckets);
        app.buckets_tab = 1;
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);

        // Also render Backup & Migration tab inside Cleanup page
        app.set_page(NavPage::Cleanup);
        app.cleanup_tab = 1;
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);

        // Also render GitInstall with a populated ParsedRelease
        app.draft_app_name = "demo".into();
        app.parsed_release = Some(ParsedRelease {
            source_kind: "GitHub".into(),
            repo_url: "https://github.com/acme/demo".into(),
            suggested_name: "demo".into(),
            tag_name: "v1.0.0".into(),
            version: "1.0.0".into(),
            description: "Demo app".into(),
            homepage: Some("https://github.com/acme/demo".into()),
            license: Some("MIT".into()),
            assets: vec![ReleaseAsset {
                name: "demo-1.0.0-win64.zip".into(),
                download_url: "https://github.com/acme/demo/releases/download/v1.0.0/demo-1.0.0-win64.zip".into(),
                size: 2048,
                sha256: Some("a".repeat(64)),
                arch: ArchKind::X64,
                score: 120,
            }],
            supports_github_autoupdate: true,
        });
        app.set_page(NavPage::GitInstall);
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);

        // Render Tasks page with blocked cleanup retry banner
        app.blocked_retry = Some((
            vec!["arke".into()],
            TaskRequest {
                title: "清理所有旧版本".into(),
                scoop_args: vec!["cleanup".into(), "*".into()],
                expectation: TaskExpectation::None,
                kill_apps_first: Vec::new(),
                relaunch_apps_after: Vec::new(),
                auto_shim_after_install: false,
                sync_local_checkver: false,
                cleanup_after_update: Vec::new(),
                quiet: false,
            },
        ));
        app.set_page(NavPage::Tasks);
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);

        // Render Settings modal across all 4 tabs
        app.open_settings();
        for tab in [
            SettingsTab::General,
            SettingsTab::Appearance,
            SettingsTab::Scoop,
            SettingsTab::Releases,
        ] {
            app.settings_tab = tab;
            ctx.frame(&mut target, &mut app);
            ctx.frame(&mut target, &mut app);
        }
    }
}
