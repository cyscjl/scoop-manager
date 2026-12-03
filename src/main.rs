#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use cpui::{Appearance, Keymap, Locale, Options};
use scoop_manager::app::{AppCommand, ScoopApp};
use scoop_manager::icon::app_icon_bitmap;
use scoop_manager::theme::{winc_dark_theme, winc_light_theme};

fn main() -> Result<(), cpui::Error> {
    let keymap = Keymap::new()
        .bind("mod-k", AppCommand::FocusSearch)
        .bind("mod-f", AppCommand::FocusSearch)
        .bind("f5", AppCommand::Refresh)
        .bind("mod-r", AppCommand::Refresh)
        .bind("mod-j", AppCommand::ShowTasks);

    let options = Options::new("Scoop Manager")
        .size(980, 660)
        .min_size(760, 520)
        .icon(app_icon_bitmap(64))
        .appearance(Appearance::Dark)
        .themes(winc_light_theme(), winc_dark_theme())
        .locale(Locale::zh_cn())
        .keymap(keymap);

    cpui::run(options, ScoopApp::new())
}
