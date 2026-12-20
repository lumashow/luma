use luma_core::keymap::context;
use luma_core::runtime::Runtime;
use std::rc::Rc;

use luma_core::shell::{Confirm, Overlay};
use luma_core::workspace::{Mode, Target};
use luma_core::{Action, Area, Event, Luma};
use luma_lib::agent::Page;
use luma_ui::dialog::{Host, ScrimDismiss};
use luma_ui::glass;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::pane;
use rune::{CloseResponse, Color, Cx, El, QuitResponse, Tx, col, el, row};

use crate::panes::{self, Panes, SEAM_WIDTH};
use crate::quit::{self, QuitSync};
use crate::seat::{self, Seat};
use crate::status::{self, Status};
use crate::{chrome, confirm, pages, status_bar, usage};

/// Listed last so an area can take a verb first (Live asking before it is left).
pub const AREA: Area = Area::new("shell")
    .install(|s| {
        s.insert_area(Status::default());
        s.insert_area(QuitSync::default());
        s.insert_area(Seat::default());
        s.insert_area(Panes::default());
        s.insert_area(usage::Usage::default());
    })
    .on_action(on_action)
    .on_event(|s, event, _| match event {
        Event::OpenVenue(venue) => {
            s.venues.name(&venue.id, &venue.name);
            s.library.usage(luma_lib::usage::Event::venue_opened());
        }
        Event::TracksImported => status::look_at_background(s),
        _ => {}
    })
    .on_frame(|s, clock, tx| {
        seat::take_focus(s, clock, tx);
        usage::frame(s);
        panes::frame(s, clock, tx)
    });

/// Named states for `--scene`, so a headless run can show a screen without
/// clicking to it.
pub const SCENES: &[(&str, fn(&mut Luma))] = &[
    ("settings", |s| s.shell.settings_open = true),
    ("agent-hidden", |s| s.shell.agent_hidden = true),
    ("failure", |s| {
        s.shell.failure.text = Some("Haze was not saved".into())
    }),
    ("rig", |s| scene_mode(s, Mode::Rig)),
    ("arrange", |s| scene_mode(s, Mode::Arrange)),
    ("live", |s| scene_mode(s, Mode::Live)),
    ("confirm", |s| {
        scene_mode(s, Mode::Rig);
        s.ask(Confirm {
            title: "Delete score?".into(),
            body: "Its clips go with it.".into(),
            verb: "Delete score".into(),
            destructive: true,
            then: Rc::new(|_, _| {}),
        });
    }),
];

/// The id names no real venue, so each page shows what it shows with nothing
/// loaded.
fn scene_mode(s: &mut Luma, mode: Mode) {
    s.venues.focus(Some("scene-venue".into()), &mut s.workspace);
    s.workspace.set_mode(mode);
}

pub fn start(s: &mut Luma) {
    s.shell.on_shortcuts = Some(crate::menus::rebuild);
    s.load_shortcuts();
    panes::load(s);
    status::watch_sync(s);
    status::watch_background(s);
    let replica = s.library.replica_changed();
    s.watch(replica, |s, tables, tx| {
        s.emit(Event::ReplicaChanged(tables), tx)
    });
    let shows = s.library.agent_shows();
    s.watch(shows, |s, show, tx| {
        // A turn on a venue the window has since left moves nobody.
        if s.venues.current() != Some(show.venue_id.as_str()) {
            return;
        }
        let leaves_live = show.page != Page::Live;
        let follow = move |s: &mut Luma, tx: &mut Tx| {
            s.shell.settings_open = false;
            luma_chat::show(s, show.clone(), tx);
        };
        if leaves_live {
            leaving_live(s, tx, follow);
        } else {
            follow(s, tx);
        }
    });
}

/// False when nothing of the shell's is up, so the areas after the shell, and
/// a float's own Escape, get the key.
fn escape(s: &mut Luma, tx: &mut Tx) -> bool {
    let status = s.area_mut::<Status>();
    if status.refusals_open || status.work_open {
        status.refusals_open = false;
        status.work_open = false;
        return true;
    }
    if s.shell.overlay.is_some() {
        s.dismiss_overlay(tx);
        return true;
    }
    if s.shell.settings_open {
        s.shell.settings_open = false;
        return true;
    }
    false
}

fn on_action(s: &mut Luma, action: Action, tx: &mut Tx) -> bool {
    match action {
        Action::ToggleAgent => toggle_agent(s, tx),
        Action::ShowRig => set_mode(s, Mode::Rig, tx),
        Action::ShowArrange => set_mode(s, Mode::Arrange, tx),
        Action::ShowLive => set_mode(s, Mode::Live, tx),
        Action::OpenSettings => s.shell.settings_open = true,
        Action::ToggleVisualizer => s.shell.visualizer_hidden = !s.shell.visualizer_hidden,
        Action::DismissOverlay => return escape(s, tx),
        Action::Quit | Action::CloseWindow => quit::request(s, tx),
        Action::Minimize => tx.minimize(),
        Action::Zoom => tx.toggle_maximized(),
        Action::ToggleFullScreen => tx.toggle_full_screen(),
        Action::OpenSource => {
            if let Err(error) = tx.open_url("https://github.com/lumashow/luma") {
                log::warn!("could not open the repository: {error}");
            }
        }
        _ => return false,
    }
    true
}

pub fn set_mode(s: &mut Luma, mode: Mode, tx: &mut Tx) {
    if mode == Mode::Live {
        show_mode(s, mode, tx);
    } else {
        leaving_live(s, tx, move |s, tx| show_mode(s, mode, tx));
    }
}

/// Do what takes the window away from Live, asking first while Live runs.
fn leaving_live(s: &mut Luma, tx: &mut Tx, then: impl Fn(&mut Luma, &mut Tx) + 'static) {
    if !live_running(s) {
        return then(s, tx);
    }
    s.ask(Confirm {
        title: "Leave Live?".into(),
        body: "Luma stops following the decks until you come back.".into(),
        verb: "Leave".into(),
        destructive: false,
        then: Rc::new(then),
    });
}

/// Live runs while its page is on screen.
fn live_running(s: &Luma) -> bool {
    s.workspace.mode() == Mode::Live && matches!(s.workspace.active(), Some(Target::Perform { .. }))
}

/// Rig and Live always have something to show, so the first visit asks their
/// area to open the body; Arrange with no score open shows the track list.
pub fn show_mode(s: &mut Luma, mode: Mode, tx: &mut Tx) {
    let Some(venue) = s.venues.current().map(str::to_owned) else {
        return;
    };
    s.shell.settings_open = false;
    s.workspace.set_mode(mode);
    if s.workspace.active().is_none() {
        let target = match mode {
            Mode::Rig => Target::Venue { venue },
            Mode::Live => Target::Perform { venue },
            Mode::Arrange => return,
        };
        s.emit(
            Event::Open {
                target,
                thread: None,
            },
            tx,
        );
    }
}

pub fn track_list_shown(s: &Luma) -> bool {
    s.venues.current().is_some()
        && s.workspace.mode() == Mode::Arrange
        && s.workspace.active().is_none()
}

/// Settings is the one page without an agent panel: it is not put away
/// there, it is not part of it.
pub fn page_has_agent(s: &Luma) -> bool {
    !s.shell.settings_open
}

/// The one change that slides the panel. The shell moves it frame by frame,
/// so it slides whether or not input in the window caused it (a script's
/// action).
pub fn toggle_agent(s: &mut Luma, _: &mut Tx) {
    if page_has_agent(s) {
        s.shell.agent_hidden = !s.shell.agent_hidden;
        panes::slide_agent(s);
    }
}

/// macOS's Quit, logout and shutdown.
pub fn quit_request(s: &mut Luma, tx: &mut Tx) -> QuitResponse {
    quit::request(s, tx);
    QuitResponse::Defer
}

/// The window's close button and Alt+F4: closing the one window quits.
pub fn close_request(s: &mut Luma, tx: &mut Tx) -> CloseResponse {
    quit::request(s, tx);
    CloseResponse::Defer
}

pub fn view(s: &Luma, cx: &mut Cx<Luma>) -> El {
    cx.reduced_motion(Runtime::with(|runtime| runtime.reduced_motion));
    // There is no default keyboard focus ring; a control that shows focus draws its own.
    cx.focus_ring(0.0, 0.0, Color::TRANSPARENT);
    // A gate is the window's own frame with its screen on the page, so the
    // window is the same shape before anyone is signed in as after.
    let gated = s.shell.gate.is_some();
    let bare = gated || (pages::welcoming(s) && !s.shell.settings_open);
    let page = if gated {
        page_plate(pages::gate(s, cx), false)
    } else {
        let content = if s.shell.settings_open {
            pages::settings(s, cx)
        } else if bare {
            pages::welcome(s, cx)
        } else {
            working_row(s, cx)
        };
        page_plate(content, true)
    };
    let foot = if gated {
        el().w_full()
            .h(status_bar::HEIGHT)
            .fill(glass::window_trim())
    } else {
        status_bar::bar(s, cx)
    };
    // Rune fades and springs by default; the shell lands every change at once.
    let mut root = col()
        .key(context::ROOT)
        .w_full()
        .h_full()
        .instant_changes()
        .on_any_press(usage::pressed);
    if !gated && luma_onboarding::mvr::ENABLED {
        root = root.on_drop_files(luma_onboarding::mvr::drop_files);
    }
    // Under a fullscreen stage that has grown over the window the regions
    // are not drawn: their controls are not
    // there to be pressed or found.
    if !luma_stage::fullscreen_covers(s) {
        root = root
            .child(chrome::band(s, cx, bare))
            .child(page)
            .child(foot);
    }
    if !bare
        && !s.shell.settings_open
        && s.shell.overlay.is_none()
        && track_list_shown(s)
        && !luma_stage::fullscreen_presented(s)
    {
        root = root.children(
            luma_settings::invite(s)
                .map(|card| card.pin(None, None, Some(18.), Some(status_bar::HEIGHT + 16.))),
        );
    }
    if let Some(stage) = luma_stage::fullscreen(s, cx).filter(|_| !gated) {
        root = root.child(stage);
    }
    if let Some(overlay) = s.shell.overlay.as_ref().filter(|_| !gated) {
        root = root.child(overlay_plane(s, overlay, cx).animated_changes());
    }
    // The fullscreen stage hides them.
    let controls = chrome::window_controls().filter(|_| !luma_stage::fullscreen_presented(s));
    root.children(controls).children(
        luma_ui::float::take_mounted()
            .into_iter()
            .map(El::animated_changes),
    )
}

fn page_plate(content: El, named: bool) -> El {
    let plate = col()
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .radius(glass::PAGE_RADIUS)
        .clip_rounded(glass::PAGE_RADIUS)
        .fill(glass::page_ground())
        .child(content);
    let plate = if named {
        plate.agent_node(Role::Card, "Page")
    } else {
        plate
    };
    col()
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .fill(glass::window_trim())
        .px(glass::WINDOW_TRIM)
        .child(plate)
}

fn working_row(s: &Luma, cx: &mut Cx<Luma>) -> El {
    let window_width = cx.window_size().0;
    let agent = panes::agent_width(s, window_width);
    let openness = panes::agent_openness(s);
    let mut row = row().key("working-row").grow(1.0).min_h(0.0).w_full();
    let open = panes::agent_open_width(s, window_width).filter(|_| openness > 0.0);
    if let Some(open) = open {
        // Laid out at its open width throughout, so a slide reveals the
        // chat rather than re-wrapping it.
        let panel = pane::driven_pane(openness, open, pages::agent_panel(s, cx))
            .key(context::THREAD)
            .agent_node(Role::Card, "Agent");
        row = row
            .child(panel)
            .child(el().w(SEAM_WIDTH).h_full().fill(glass::window_trim()));
    }
    row.child(
        col()
            .key(context::WORKSPACE)
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .child(content(s, cx)),
    )
    .children(agent.map(|width| panes::agent_grip(width, panes::page_width(window_width))))
}

fn content(s: &Luma, cx: &mut Cx<Luma>) -> El {
    if track_list_shown(s) {
        return col()
            .key(context::TRACKS)
            .grow(1.0)
            .min_h(0.0)
            .child(pages::track_list(s, cx));
    }
    let body = match s.workspace.mode() {
        // The Rig body carries the Stage, Visualizer and Patch contexts on
        // one region, so the stage's keys answer anywhere on the page; the
        // rig page keys none of its own, so the shell's region is the one
        // focus takes.
        Mode::Rig => col().key(context::STAGE).grow(1.0).min_h(0.0).child(
            col().key(context::VISUALIZER).grow(1.0).min_h(0.0).child(
                col()
                    .key(seat::body_context(Mode::Rig))
                    .focusable(true)
                    .tab_index(-1)
                    .grow(1.0)
                    .min_h(0.0)
                    .child(pages::rig(s, cx)),
            ),
        ),
        Mode::Arrange => pages::arrange(s, cx),
        Mode::Live => pages::live(s, cx),
    };
    let stage = (!s.shell.visualizer_hidden)
        .then(|| pages::stage_pane(s, cx))
        .flatten();
    // The page keeps one keyed path whether or not the stage is over it: a
    // remounted page loses the keyboard, and Rune hands it to another
    // focusable (the chat composer took the timeline's keys).
    let mut column = col().key("content").grow(1.0).min_h(0.0);
    let mut grip = None;
    if let Some(stage) = stage {
        let (width, height) = cx.window_size();
        let available = panes::content_height(height);
        let live_controls = pages::live_controls_height(s);
        let room =
            panes::page_width(width) - panes::agent_width(s, width).map_or(0., |w| w + SEAM_WIDTH);
        let decks = pages::deck_panel(s, cx);
        let inspecting = s.workspace.mode() == Mode::Arrange && panes::effects_fit(room);
        // Measured with the inspector's seat whether or not it is open, so
        // opening it or adjusting the grid does not move the timeline.
        let beside = match (&decks, inspecting) {
            (Some(_), _) => Some(panes::Panel::Deck),
            (None, true) => Some(panes::Panel::Effects),
            (None, false) => None,
        };
        let stage_width = beside.map_or(room, |panel| room - panel.resolve(s, room) - SEAM_WIDTH);
        let stage_height = panes::stage_height(s, live_controls, stage_width, available);
        let mut band = row().key("stage-band").w_full().h(stage_height);
        let visualizer = col()
            .key(context::VISUALIZER)
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .child(stage);
        let trim = || el().w(SEAM_WIDTH).h_full().fill(glass::window_trim());
        if let Some(decks) = decks {
            let panel = panes::Panel::Deck;
            let deck_width = panel.resolve(s, room);
            band = band
                .child(col().key("deck-panel").w(deck_width).h_full().child(decks))
                .child(trim())
                .child(visualizer)
                .child(panel.grip(deck_width, room));
        } else {
            band = band.child(visualizer);
            if inspecting {
                if let Some(controls) = luma_arrange::effect_controls(s) {
                    let panel = panes::Panel::Effects;
                    let width = panel.resolve(s, room);
                    band = band
                        .child(trim())
                        .child(col().w(width).h_full().child(controls))
                        .child(panel.grip(width, room));
                }
            } else if s.workspace.mode() == Mode::Rig {
                band = band.children(luma_stage::environment_panel(s, cx));
            }
        }
        column = column.child(band).child(
            el().key("stage-seam")
                .w_full()
                .h(SEAM_WIDTH)
                .fill(glass::window_trim()),
        );
        grip = Some(panes::stage_grip(
            stage_height,
            stage_width,
            live_controls.is_some(),
            available,
        ));
    }
    column
        .child(col().key("page-body").grow(1.0).min_h(0.0).child(body))
        .children(grip)
}

fn overlay_plane(s: &Luma, overlay: &Overlay, cx: &mut Cx<Luma>) -> El {
    let card = match overlay {
        Overlay::Confirm(question) => confirm::card(question),
        Overlay::Area(area) => (area.view)(s, cx),
    }
    // The root's observer does not see a press inside a modal card.
    .on_any_press(usage::pressed);
    // A running export is closed by its own Cancel, never by a stray click,
    // and the venue picker stays until a venue is open: with none, there is
    // nothing behind it to go back to.
    let required = overlay.context() == context::VENUES && s.venues.current().is_none();
    let scrim_dismiss = if s.shell.exporting_show || required {
        ScrimDismiss::Disabled
    } else {
        ScrimDismiss::enabled(|s: &mut Luma, tx: &mut Tx| {
            s.dismiss_overlay(tx);
        })
    };
    Host {
        key: format!("{}-host", overlay.context()),
        viewport: cx.window_size(),
        label: dialog_label(overlay.context()).into(),
        scrim_dismiss,
    }
    .render(card)
}

/// The name a screen reader announces for each dialog's card, and the one an
/// agent on the inspect socket finds it by.
fn dialog_label(at: &str) -> &'static str {
    match at {
        context::MVR => "MVR dialog",
        context::VENUES => "Venue dialog",
        context::ADD_TRACKS => "Add tracks dialog",
        context::CHAT_HISTORY => "Chat history dialog",
        context::SUBAGENTS => "Subagents dialog",
        context::PATTERN_INSERT => "Insert pattern dialog",
        context::FIXTURE_PICKER => "Fixture picker dialog",
        context::SHOW_EXPORT => "Export show dialog",
        context::REPORT => "Report a problem dialog",
        context::CONFIRM => "Confirm dialog",
        context::UPDATE_READY => "Update ready dialog",
        context::QUIT_SYNC => "Quit sync dialog",
        context::OUTPUT => "Output dialog",
        _ => "Dialog",
    }
}
