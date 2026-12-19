use luma_core::{Action, Area, Event, Luma};
use luma_ui::text_input::TextInput;
use rune::Tx;

mod community;
mod export;
mod page;
mod report;
mod shortcuts;
mod update;
#[cfg(target_os = "linux")]
pub use update::exec_installed_update;

pub use community::invite;
pub use page::{back, view};
pub use update::{check_for_updates, fetch_required_update, required, update_item, update_put_off};

pub const AREA: Area = Area::new("settings")
    .install(install)
    .on_action(on_action)
    .on_event(on_event)
    .on_frame(|s, _, tx| page::on_frame(s, tx) | update::on_frame(s) | report::on_frame(s));

struct Settings {
    page: page::Page,
    update: update::AutoUpdate,
    invite: community::State,
    ready: Option<update::Ready>,
    export: Option<export::ExportDialog>,
    report: Option<report::Report>,
    /// A report a chat drafted, until no other dialog is up.
    report_draft: Option<String>,
    /// Apart from [`Self::report`]: a field's lens cannot fail.
    report_note: TextInput,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            page: page::Page::default(),
            update: update::AutoUpdate::default(),
            invite: community::State::default(),
            ready: None,
            export: None,
            report: None,
            report_draft: None,
            report_note: report::note_field(),
        }
    }
}

fn me(s: &Luma) -> &Settings {
    s.area::<Settings>()
}

fn me_mut(s: &mut Luma) -> &mut Settings {
    s.area_mut::<Settings>()
}

fn install(s: &mut Luma) {
    s.insert_area(Settings::default());
    page::load_display_settings(s);
    update::watch_updates(s);
    report::watch_drafts(s);
}

fn on_action(s: &mut Luma, action: Action, tx: &mut Tx) -> bool {
    match action {
        Action::OpenSettings => {
            page::open(s);
            true
        }
        Action::About => {
            page::open_about(s, tx);
            true
        }
        Action::ReportProblem => {
            report::open(s, "");
            true
        }
        Action::CheckForUpdates => {
            check_for_updates(s, tx);
            true
        }
        Action::DismissOverlay if s.shell.overlay.is_none() => page::dismiss(s),
        _ => false,
    }
}

fn on_event(s: &mut Luma, event: &Event, _: &mut Tx) {
    match event {
        Event::ExportShow(source) => export::open(s, source.clone()),
        Event::SignedOut => {
            page::close(s);
        }
        _ => {}
    }
}
