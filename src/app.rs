use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use cpui::{App, Appearance, IconName, Side, Style, Ui};

use crate::scoop::models::{
    BucketApp, CachedBucketEntry, InstalledApp, LogLine, TaskExpectation, TaskRequest,
    WorkerMessage,
};
use crate::scoop::release_parser::{
    generate_manifest_json, looks_like_release_url, sanitize_app_name,
    save_manifest_to_local_bucket, ParsedRelease,
};
use crate::scoop::runner::{
    open_directory, open_url, spawn_parse_release, spawn_scan, spawn_scoop_task, validate_token,
};
use crate::scoop::scanner::{resolve_scoop_root, search_bucket_entries};
use crate::theme::{card_group, content_bg, row_divider, section_header};

cpui::actions! {
    pub enum AppCommand {
        FocusSearch = "focus_search",
        Refresh = "refresh",
        ShowTasks = "show_tasks",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavPage {
    Installed,
    Updates,
    Discover,
    GitInstall,
    Tasks,
}

#[derive(Debug, Clone)]
enum UiAction {
    Install {
        name: String,
        bucket: String,
    },
    Update(String),
    UpdateAll(Vec<String>),
    RefreshBuckets,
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
    OpenDetail(InstalledApp),
    PromptUninstall(String),
    GoToDiscoverWithQuery(String),
    RetryWithKill {
        apps: Vec<String>,
        request: TaskRequest,
    },
    SwitchToTasks,
    ParseReleaseUrl(String),
    SaveLocalManifest {
        install: bool,
    },
}

pub struct ScoopApp {
    page: NavPage,
    dark_mode: bool,
    initialized: bool,

    scoop_root: PathBuf,
    last_update: Option<String>,
    buckets: Vec<String>,
    installed: Vec<InstalledApp>,
    bucket_entries: Vec<CachedBucketEntry>,
    scanning: bool,

    sidebar_query: String,
    installed_bucket: String,
    installed_sort: usize,

    discover_query: String,
    discover_bucket: String,
    last_search_query: String,
    last_search_bucket: String,
    search_dirty: bool,
    search_results: Vec<BucketApp>,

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
}

impl Default for ScoopApp {
    fn default() -> Self {
        Self::new()
    }
}

impl ScoopApp {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let scoop_root = resolve_scoop_root();
        Self {
            page: NavPage::Installed,
            dark_mode: true,
            initialized: false,
            scoop_root,
            last_update: None,
            buckets: Vec::new(),
            installed: Vec::new(),
            bucket_entries: Vec::new(),
            scanning: false,
            sidebar_query: String::new(),
            installed_bucket: String::from("all"),
            installed_sort: 0,
            discover_query: String::new(),
            discover_bucket: String::from("all"),
            last_search_query: String::new(),
            last_search_bucket: String::from("all"),
            search_dirty: true,
            search_results: Vec::new(),
            detail_app: None,
            uninstall_target: None,
            uninstall_purge: false,
            git_url_input: String::new(),
            parsing_release: false,
            git_parse_error: None,
            parsed_release: None,
            draft_app_name: String::new(),
            draft_asset_idx: 0,
            draft_custom_bin: String::new(),
            draft_auto_shim: true,
            draft_autoupdate: true,
            task_running: false,
            active_task_title: String::new(),
            last_task_title: None,
            last_task_success: None,
            last_exit_code: None,
            last_failure_reason: None,
            blocked_retry: None,
            logs: Vec::new(),
            logs_newest_first: false,
            tx,
            rx,
        }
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
                    self.installed = snap.installed;
                    self.bucket_entries = snap.bucket_entries;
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
                            self.draft_auto_shim = true;
                            self.draft_autoupdate = parsed.supports_github_autoupdate;
                            self.git_parse_error = None;
                            self.parsed_release = Some(parsed);
                        }
                        Err(err) => {
                            self.git_parse_error = Some(err);
                            self.parsed_release = None;
                        }
                    }
                }
                WorkerMessage::TaskStarted { title } => {
                    self.task_running = true;
                    self.active_task_title = title.clone();
                    self.last_task_title = Some(title.clone());
                    self.last_task_success = None;
                    self.last_exit_code = None;
                    self.last_failure_reason = None;
                    self.blocked_retry = None;
                    self.logs.clear();
                    ui.toast(format_args!("正在执行：{title}"))
                        .key("running_task")
                        .persistent()
                        .action("查看输出", AppCommand::ShowTasks);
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
                } => {
                    self.task_running = false;
                    self.active_task_title.clear();
                    self.last_task_success = Some(success);
                    self.last_exit_code = exit_code;
                    self.last_failure_reason = failure_reason.clone();
                    ui.close_toast("running_task");
                    if success {
                        ui.toast(format_args!("{title} 已完成"))
                            .success()
                            .action("查看输出", AppCommand::ShowTasks);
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
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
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
                let req = TaskRequest {
                    title: format!("更新 {name}"),
                    scoop_args: vec!["update".into(), name.clone()],
                    expectation: TaskExpectation::Updated {
                        targets: vec![(name, old_ver)],
                    },
                    kill_apps_first: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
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
                let count = valid.len();
                let mut args = vec!["update".into()];
                args.extend(valid);
                let req = TaskRequest {
                    title: format!("更新全部软件 ({count} 个)"),
                    scoop_args: args,
                    expectation: TaskExpectation::Updated { targets },
                    kill_apps_first: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
            }
            UiAction::RefreshBuckets => {
                if self.task_running {
                    return;
                }
                let req = TaskRequest {
                    title: "同步 Scoop 软件源".into(),
                    scoop_args: vec!["update".into()],
                    expectation: TaskExpectation::None,
                    kill_apps_first: Vec::new(),
                    auto_shim_after_install: false,
                    sync_local_checkver: true,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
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
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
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
                    auto_shim_after_install: false,
                    sync_local_checkver: false,
                };
                spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
            }
            UiAction::OpenDir(path) => open_directory(&path),
            UiAction::OpenUrl(url) => open_url(&url),
            UiAction::OpenDetail(app) => {
                self.detail_app = Some(app);
                ui.open_dialog("app_detail");
            }
            UiAction::PromptUninstall(name) => {
                self.uninstall_target = Some(name);
                self.uninstall_purge = false;
                ui.open_dialog("uninstall_confirm");
            }
            UiAction::GoToDiscoverWithQuery(q) => {
                self.discover_query = q;
                self.search_dirty = true;
                self.page = NavPage::Discover;
            }
            UiAction::RetryWithKill { apps, mut request } => {
                if self.task_running {
                    return;
                }
                request.kill_apps_first = apps;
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
                        auto_shim_after_install: self.draft_auto_shim,
                        sync_local_checkver: false,
                    };
                    spawn_scoop_task(self.scoop_root.clone(), req, self.tx.clone(), ui.waker());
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

        if self.installed_sort == 1 {
            list.sort_by(|a, b| {
                b.has_update
                    .cmp(&a.has_update)
                    .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            });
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
            card_group(ui, |ui| {
                for (idx, app) in list.iter().enumerate() {
                    if idx > 0 {
                        row_divider(ui);
                    }
                    ui.key(&app.name, |ui| {
                        ui.row().w_fill().px(16).py(13).gap(16).children(|ui| {
                            ui.column().w_fill().gap(4).children(|ui| {
                                ui.row().gap(8).children(|ui| {
                                    ui.text(&app.name).font_medium();
                                    if let Some(ref latest) = app.latest_version {
                                        if !app.held {
                                            ui.badge(format_args!("{} → {}", app.version, latest))
                                                .primary();
                                        } else {
                                            ui.badge(&app.version);
                                        }
                                    } else {
                                        ui.badge(&app.version);
                                    }
                                    if let Some(ref b) = app.bucket {
                                        ui.badge(b);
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
                                    ui.row().gap(8).children(|ui| {
                                        ui.text(&app.name).font_medium();
                                        if let Some(ref latest) = app.latest_version {
                                            ui.badge(format_args!("{} → {}", app.version, latest))
                                                .primary();
                                        }
                                        if let Some(ref b) = app.bucket {
                                            ui.badge(b);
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
            card_group(ui, |ui| {
                ui.row().w_fill().px(12).py(10).gap(10).children(|ui| {
                    let resp = ui
                        .text_input(&mut self.discover_query)
                        .placeholder("输入软件名、描述，或直接粘贴 Git Releases 链接…")
                        .icon(IconName::Search)
                        .clearable()
                        .response();
                    *discover_input_out = Some(resp);
                    ui.select(&mut self.discover_bucket, &bucket_opts).w(140);
                });
            });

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
                                    ui.row().gap(8).children(|ui| {
                                        ui.text(&item.name).font_medium();
                                        ui.badge(&item.version);
                                        ui.badge(&item.bucket);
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

    fn render_tasks_page(&mut self, ui: &mut Ui<'_>) {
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
                                    ui.badge(&app.version);
                                }
                            });
                            row_divider(ui);
                            ui.row().w_fill().px(14).py(12).children(|ui| {
                                ui.text("所属软件源").muted();
                                ui.spacer();
                                ui.badge(app.bucket.as_deref().unwrap_or("未知"));
                            });
                            row_divider(ui);
                            ui.row().w_fill().px(14).py(12).children(|ui| {
                                ui.text("开源协议").muted();
                                ui.spacer();
                                ui.text(app.license.as_deref().unwrap_or("未标注")).text_sm();
                            });
                            if !app.other_versions.is_empty() {
                                row_divider(ui);
                                ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                                    ui.text("保留旧版本").muted();
                                    ui.spacer();
                                    ui.text(app.other_versions.join(", ")).mono().text_sm();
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
            ui.dialog("running_process_blocked")
                .title(format_args!("{app_list} 正在运行"))
                .children(|ui| {
                    ui.text("检测到目标软件正在后台运行，Scoop 为避免文件占用跳过了本次操作。")
                        .muted();

                    card_group(ui, |ui| {
                        ui.row().w_fill().px(14).py(12).gap(12).children(|ui| {
                            ui.column().w_fill().gap(2).children(|ui| {
                                ui.text("自动关闭占用进程并重试").font_medium();
                                ui.text("仅结束该软件安装目录下的运行进程，随后立即重新执行操作")
                                    .text_sm()
                                    .muted();
                            });
                        });
                    });

                    ui.row().w_fill().gap(8).justify_end().children(|ui| {
                        if ui.button("查看输出").ghost().clicked() {
                            ui.close_dialog("running_process_blocked");
                            pending = Some(UiAction::SwitchToTasks);
                        }
                        if ui.button("取消").outline().clicked() {
                            ui.close_dialog("running_process_blocked");
                        }
                        if ui
                            .button("关闭进程并重试")
                            .primary()
                            .disabled(busy)
                            .clicked()
                        {
                            ui.close_dialog("running_process_blocked");
                            pending = Some(UiAction::RetryWithKill {
                                apps: apps.clone(),
                                request: req.clone(),
                            });
                        }
                    });
                });
        }

        pending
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

        let focus_search = ui.action(AppCommand::FocusSearch);
        if ui.action(AppCommand::Refresh) && !self.scanning {
            self.scanning = true;
            spawn_scan(self.scoop_root.clone(), self.tx.clone(), ui.waker());
        }
        if ui.action(AppCommand::ShowTasks) {
            self.page = NavPage::Tasks;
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
                        NavPage::Tasks => "任务输出",
                    };
                    let bucket_opts = self.bucket_select_options();
                    let sort_opts = [(0usize, "按名称"), (1usize, "可更新优先")];

                    ui.row().w_fill().h(50).px(24).gap(8).children(|ui| {
                        ui.text("Scoop").muted();
                        ui.icon(IconName::ChevronRight)
                            .size(14)
                            .text_color(t.muted_foreground);
                        ui.text(page_title).font_medium();

                        ui.spacer();

                        if self.task_running {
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

                        let theme_icon = if self.dark_mode {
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
                            self.dark_mode = !self.dark_mode;
                            ui.set_appearance(if self.dark_mode {
                                Appearance::Dark
                            } else {
                                Appearance::Light
                            });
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
                        NavPage::Tasks => {
                            self.render_tasks_page(ui);
                            None
                        }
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

        if focus_search {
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

        if let Some(act) = pending_action {
            self.apply_action(act, ui);
        }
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
            NavPage::Tasks,
        ] {
            app.set_page(page);
            ctx.frame(&mut target, &mut app);
            ctx.frame(&mut target, &mut app);
        }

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
    }
}
