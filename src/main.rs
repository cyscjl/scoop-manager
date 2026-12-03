#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use cpui::{Keymap, Locale, Options};
use scoop_manager::app::{AppCommand, ScoopApp};
use scoop_manager::icon::app_icon_bitmap;
use scoop_manager::settings::load_app_settings;
use scoop_manager::theme::build_themes;
use scoop_manager::updater::cleanup_old_executable;

fn main() -> Result<(), cpui::Error> {
    cleanup_old_executable();
    let start_minimized = std::env::args().any(|a| a == "--minimized" || a == "-m");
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
