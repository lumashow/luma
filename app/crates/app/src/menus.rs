//! Rune's standard items give Edit (each sent to the window as its key, so
//! the keymap answers it) and Window › Minimize and Close; winit's app menu
//! gives Services, Hide, Show All and Quit.
//!
//! Linux has no menu bar: Rune refuses the items there.

use luma_core::Luma;
use luma_core::keymap::{self, Action, Overrides, Shortcut};
use rune::{App, MenuError, MenuItem, Tx};

use crate::keys;

/// Linux, the web: no native menu bar to put them in.
fn report(error: MenuError) {
    if error != MenuError::Unsupported {
        log::warn!("[menus] could not set the menu bar: {error}");
    }
}

pub fn install(app: App<Luma>) -> App<Luma> {
    items(&Overrides::new())
        .into_iter()
        .fold(app.standard_menus(), App::menu_item)
}

pub fn rebuild(s: &Luma) {
    if let Err(error) = s.handle().set_menu(items(s.shell.shortcuts.value())) {
        report(error);
    }
}

fn items(overrides: &Overrides) -> Vec<MenuItem<Luma>> {
    let act = |title: &str, id: &str, action: Action| {
        MenuItem::with_action(title, move |s: &mut Luma, tx: &mut Tx| {
            keys::pick(s, action, tx)
        })
        .id(id)
    };
    let key = |title: &str, id: &'static str| {
        let row = Shortcut::by_id(id).unwrap_or_else(|| panic!("no shortcut row {id}"));
        let item = act(title, id, row.action).keys_first();
        match row.keys(overrides).into_iter().find_map(keymap::menu_key) {
            Some(shortcut) => item.key_equivalent(shortcut),
            None => item,
        }
    };
    let file = |item: MenuItem<Luma>| item.menu("File");
    let view = |item: MenuItem<Luma>| item.menu("View");
    vec![
        MenuItem::about("About Luma", |s, tx| keys::pick(s, Action::About, tx)),
        act(
            "Check for Updates…",
            "check-for-updates",
            Action::CheckForUpdates,
        ),
        MenuItem::separator(),
        key("Settings…", "app.settings"),
        MenuItem::separator(),
        file(key("New Tab", "tabs.new")),
        file(act("Add Songs…", "add-songs", Action::AddSongs)),
        file(act("New Score", "new-score", Action::NewScore)),
        view(key("Rig", "mode.rig")),
        view(key("Arrange", "mode.arrange")),
        view(key("Live", "mode.live")),
        view(MenuItem::separator()),
        view(key("Agent Panel", "view.agent")),
        view(key("Song List", "view.song_list")),
        view(key("Visualizer", "view.visualizer")),
        view(key("Fullscreen Visualizer", "view.fullscreen")),
        view(MenuItem::separator()),
        view(key("Enter Full Screen", "window.fullscreen")),
        act("Zoom", "zoom", Action::Zoom).menu("Window"),
        act(
            "Report a Problem…",
            "report-problem",
            Action::ReportProblem,
        )
        .menu("Help"),
        act("Luma on GitHub", "source", Action::OpenSource).menu("Help"),
    ]
}
