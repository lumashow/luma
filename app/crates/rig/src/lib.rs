use std::collections::HashMap;

use luma_core::workspace::Target;
use luma_core::{Area, Event, Luma};
use luma_ui::scrub_number::Scrubs;
use luma_ui::text_input::TextInput;
use rune::{Cx, El, Tx};

mod fixture_picker;
mod footprint;
mod groups;
mod hue;
mod lasers;
mod output_status;
mod outputs;
mod page;
mod picker_preview;
mod table;

pub use output_status::{footer_items, lasers_on, stop_lasers};
pub use page::View;

/// The shell passes it in because one area cannot name another.
pub type StageElements = fn(&Luma, &mut Cx<Luma>) -> El;

#[derive(Default)]
pub struct Rig {
    pages: HashMap<String, page::Patch>,
    output: output_status::OutputStatus,
    picker: Option<fixture_picker::FixturePicker>,
    /// Venue names by id, from `Event::OpenVenue`: the page shows its name
    /// without reading the whole venue list again.
    names: HashMap<String, String>,
    /// What a field lens lands on when its page has gone: a lens cannot
    /// return nothing, and the field it was drawn for is no longer shown.
    spare: TextInput,
    spare_scrubs: Scrubs,
    spare_number: Option<luma_ui::arg::number::DraftedNumber>,
}

pub const AREA: Area = Area::new("rig")
    .install(|s| s.insert_area(Rig::default()))
    .on_action(groups::on_action)
    .on_event(on_event);

pub(crate) fn rig(s: &mut Luma) -> &mut Rig {
    s.area_mut::<Rig>()
}

pub(crate) fn rig_ref(s: &Luma) -> &Rig {
    s.area::<Rig>()
}

pub(crate) fn page_mut<'a>(s: &'a mut Luma, venue: &str) -> Option<&'a mut page::Patch> {
    rig(s).pages.get_mut(venue)
}

pub fn view(s: &Luma, cx: &mut Cx<Luma>, stage: StageElements) -> El {
    page::view(s, cx, stage)
}

fn on_event(s: &mut Luma, event: &Event, tx: &mut Tx) {
    match event {
        Event::OpenVenue(venue) => {
            rig(s).names.insert(venue.id.clone(), venue.name.clone());
            if let Some(page) = page_mut(s, &venue.id) {
                page.venue_name.clone_from(&venue.name);
            }
        }
        Event::Open {
            target: target @ Target::Venue { venue },
            ..
        } => {
            if let Some(replaced) = s.workspace.open(target.clone(), || ())
                && replaced.target != *target
            {
                s.emit(Event::Closed(replaced.target), tx);
            }
            page::open(s, venue.clone());
        }
        Event::VenueFocused(Some(venue)) => {
            page::open(s, venue.clone());
            output_status::watch(s);
        }
        Event::Closed(Target::Venue { venue }) => {
            rig(s).pages.remove(venue);
        }
        // A download of `drafts` alone is a subagent's scratch copy.
        Event::ReplicaChanged(tables) if tables.iter().all(|table| table == "drafts") => {}
        Event::DocumentsChanged | Event::ReplicaChanged(_) => {
            let venues: Vec<String> = rig_ref(s).pages.keys().cloned().collect();
            for venue in venues {
                page::reload(s, venue);
            }
        }
        Event::VenueWritten { venue } => page::reload(s, venue.clone()),
        Event::SignedOut => *rig(s) = Rig::default(),
        Event::SettingsRead(values) => output_status::settings_landed(s, values),
        Event::ShowStage(venue) => page::show_view(s, venue.clone(), page::View::Stage),
        Event::OpenRigOutput => output_status::open_rig_output(s, tx),
        _ => {}
    }
    fixture_picker::on_event(s, event, tx);
    page::on_event(s, event, tx);
}
