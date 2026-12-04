#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use cpui::{Keymap, Locale, Options};
use scoop_manager::app::{AppCommand, ScoopApp};
use scoop_manager::icon::app_icon_bitmap;
use scoop_manager::settings::load_app_settings;
use scoop_manager::theme::build_themes;
use scoop_manager::tray::{acquire_single_instance, wait_for_process_exit};
use scoop_manager::updater::{cleanup_old_executable, parse_relaunch_wait_pid};

fn main() -> Result<(), cpui::Error> {
    let args: Vec<String> = std::env::args().collect();
    let relaunch_wait_pid = parse_relaunch_wait_pid(&args);
    if let Some(prev_pid) = relaunch_wait_pid {
        wait_for_process_exit(prev_pid, 10_000);
    }

    let wait_retries = if relaunch_wait_pid.is_some() { 30 } else { 0 };
    let Some(_single_instance_guard) = acquire_single_instance(wait_retries) else {
        return Ok(());
    };

    cleanup_old_executable();
    let start_minimized = args.iter().any(|a| a == "--minimized" || a == "-m");
    let settings = load_app_settings();
    let (light, dark) = build_themes(&settings);

    let keymap = Keymap::new()
        .bind("mod-k", AppCommand::FocusSearch)
        .bind("mod-f", AppCommand::FocusSearch)
        .bind("f5", AppCommand::Refresh)
        .bind("mod-r", AppCommand::Refresh)
        .bind("mod-j", AppCommand::ShowTasks)
        .bind("mod-,", AppCommand::OpenSettings);

    let options = Options::new("Scoop Manager")
        .size(980, 660)
        .min_size(760, 520)
        .icon(app_icon_bitmap(64))
        .appearance(settings.appearance.to_cpui())
        .themes(light, dark)
        .locale(Locale::zh_cn())
        .keymap(keymap);

    cpui::run(
        options,
        ScoopApp::with_settings_and_args(settings, start_minimized),
    )
}
