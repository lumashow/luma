use luma_core::keymap::context;
use luma_core::shell::{Gate, Overlay};
use luma_core::{Action, Area, Event, Luma};
use rune::{Cx, El, Tx};

mod about_you;
mod age;
mod door;
mod menu;
pub mod mvr;
mod pick_agent;
mod picker;
mod saved_venues;
mod signin;
mod splash;
mod terms;

pub use menu::{venue_crumb, welcome_sign_out};
pub use picker::{sync_overlay as restore_picker, welcome_page};

pub const AREA: Area = Area::new("onboarding")
    .install(install)
    .on_action(on_action)
    .on_event(on_event)
    .on_frame(on_frame);

#[derive(Default)]
pub(crate) struct Onboarding {
    transfer: mvr::Transfer,
    pub(crate) door: door::Door,
    pub(crate) picker: Option<picker::VenuePicker>,
    pub(crate) picker_generation: u64,
    /// The venue menu is up.
    pub(crate) menu: bool,
    /// The venues as last read, so the dialog lists them the moment it opens
    /// while they are read again.
    pub(crate) catalogue: Option<Vec<luma_lib::models::venues::Venue>>,
    pub(crate) arriving: Option<String>,
    pub(crate) open: Option<menu::OpenVenue>,
    pub(crate) saved: saved_venues::SavedVenues,
    /// Where a field's late event lands once its screen has gone: Rune can
    /// deliver a blur or a selection after the state that owned the field
    /// was dropped.
    pub(crate) scratch: luma_ui::text_input::TextInput,
}

pub(crate) fn me(s: &Luma) -> &Onboarding {
    s.area::<Onboarding>()
}

pub(crate) fn me_mut(s: &mut Luma) -> &mut Onboarding {
    s.area_mut::<Onboarding>()
}

fn install(s: &mut Luma) {
    s.insert_area(Onboarding::default());
    door::launch(s);
}

fn on_action(s: &mut Luma, action: Action, tx: &mut Tx) -> bool {
    if action == Action::DismissOverlay
        && s.shell.overlay.is_none()
        && std::mem::take(&mut me_mut(s).menu)
    {
        return true;
    }
    if !picker::is_up(s) {
        return false;
    }
    let chord = match action {
        Action::CreateVenue => picker::Chord::Create,
        Action::JoinVenue => picker::Chord::Join,
        Action::ShareVenue => picker::Chord::Share,
        Action::CopyShareCode => picker::Chord::CopyCode,
        _ => return false,
    };
    picker::chord(s, chord, tx);
    true
}

fn on_event(s: &mut Luma, event: &Event, tx: &mut Tx) {
    match event {
        Event::SignOut => door::sign_out(s),
        Event::SignedOut => {
            mvr::reset(s);
            door::show_sign_in(s, false, tx);
        }
        Event::OpenVenue(venue) => picker::opened(s, venue, tx),
        Event::VenueFocused(Some(venue)) => saved_venues::restore_modes(s, venue, tx),
        Event::CatalogueLoaded {
            venue,
            tracks,
            restore_score,
        } => saved_venues::catalogue_loaded(s, venue, tracks, *restore_score, tx),
        Event::ReplicaChanged(tables) => {
            if tables
                .iter()
                .any(|table| table == "venues" || table == "venue_members")
            {
                menu::check_open_venue(s);
            }
            if picker::is_up(s) {
                picker::refresh(s);
            }
        }
        _ => {}
    }
    door::derive_gate(s);
}

pub fn gate(s: &Luma, cx: &mut Cx<Luma>) -> El {
    let body = match s.shell.gate {
        Some(Gate::Splash(label)) => splash::splash(label),
        Some(Gate::RefreshError) => splash::refresh_error(),
        Some(Gate::SignIn { .. }) => signin::screen(s, cx),
        Some(Gate::Terms) => terms::screen(s, cx),
        Some(Gate::PickAgent) => pick_agent::screen(s, cx),
        Some(Gate::AboutYou) => about_you::screen(s, cx),
        Some(Gate::UpdateRequired) | None => rune::el(),
    };
    body.key(context::SIGN_IN)
}

pub fn welcoming(s: &Luma) -> bool {
    s.venues.current().is_none() && picker::picker(s).is_some_and(|state| state.welcoming())
}

// The store writes the snapshot only on a change,
// once a burst of them settles.
fn on_frame(s: &mut Luma, now: f64, tx: &mut Tx) -> bool {
    saved_venues::save(s);
    picker::on_frame(s, now, tx)
}

pub(crate) fn picker_overlay_up(s: &Luma) -> bool {
    matches!(&s.shell.overlay, Some(Overlay::Area(area)) if area.context == context::VENUES)
}
