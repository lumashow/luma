use glam::Vec2;
use luma_core::workspace::Mode;
use luma_core::{Action, Event, Luma};
use luma_render::frame::EditorObject;
use luma_scene::venue::NodeKind;
use luma_ui::Borders as _;
use luma_ui::float;
use luma_ui::ladder;
use luma_ui::node::{AgentNode as _, NodeFlags, Role};
use luma_ui::scrub_number::Scrubs;
use rune::{Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};

use super::Build;
use super::fixture_library::FixtureLibrary;
use super::hand::{Hand, Holding};
use super::row::ConfigureView;

/// Almost stateless: what a builder is doing lives on the [`Build`] beside the
/// picture.
pub(crate) struct Page {
    /// The bundle is fifteen thousand definitions, so "what fixtures match this"
    /// is paged, generation-guarded and error-reporting.
    ///
    /// Its field is the dialog's *only* field: [`FixtureLibrary::query`] is
    /// what the catalog section is filtered by too, so one string narrows
    /// both provenances.
    pub(crate) library: FixtureLibrary,
    /// Where the node menu is open, if it is — and which bead opened it, so
    /// the menu can offer that socket's own verbs. On the page and not the
    /// hand: a menu is chrome about the selection, not a thing the hand is
    /// doing.
    pub(crate) menu: Option<NodeMenuAt>,
    pub(crate) scrubs: Scrubs,
    pub(crate) previews: std::cell::RefCell<super::chooser::Previews>,
    pub(crate) polling: bool,
    pub(crate) contribute: super::contribute::State,
    pub(crate) sign_outs: u32,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            library: FixtureLibrary::new("Search elements"),
            menu: None,
            scrubs: Scrubs::default(),
            previews: Default::default(),
            polling: false,
            contribute: Default::default(),
            sign_outs: 0,
        }
    }
}

pub(crate) fn page(s: &Luma) -> &Page {
    &crate::area(s).builder
}

pub(crate) fn page_mut(s: &mut Luma) -> &mut Page {
    &mut crate::area_mut(s).builder
}

pub(crate) fn build_state(s: &Luma) -> Option<&Build> {
    crate::area(s).visualizer.as_ref()?.build.as_ref()
}

pub(crate) fn build_mut(s: &mut Luma) -> Option<&mut Build> {
    crate::visualizer_mut(s)?.build.as_mut()
}

pub(crate) struct NodeMenuAt {
    pub(crate) at: Vec2,
    pub(crate) node: String,
    pub(crate) socket: Option<String>,
}

pub(crate) fn open_menu(s: &mut Luma, at: Vec2, node: String, socket: Option<String>) {
    page_mut(s).menu = Some(NodeMenuAt { at, node, socket });
}

pub(crate) fn close_menu(s: &mut Luma) {
    page_mut(s).menu = None;
}

fn venue(s: &Luma) -> Option<String> {
    crate::area(s)
        .visualizer
        .as_ref()
        .map(|state| state.venue_id.clone())
}

fn share_lights(s: &mut Luma, fixtures: Vec<String>, tx: &mut Tx) {
    if let Some(venue) = venue(s) {
        s.emit(Event::LightsSelected { venue, fixtures }, tx);
    }
}

pub(crate) fn pick_at(s: &mut Luma, at: Vec2, tx: &mut Tx) {
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    let Some(ray) = state.stage_pick_ray(at) else {
        return;
    };
    let origin = luma_scene::coords::three_from_world(ray.origin).as_dvec3();
    let dir = luma_scene::coords::three_from_world(ray.dir)
        .as_dvec3()
        .normalize_or_zero();
    let picked = state
        .build
        .as_ref()
        .and_then(|build| build.room_pick(origin, dir));
    match picked.clone() {
        Some(id) => state.select_object(EditorObject::StagePiece(id)),
        None => state.clear_selection(),
    }
    if let Some(build) = state.build.as_mut() {
        build.select(picked.clone());
    }
    let light = picked.filter(|id| {
        build_state(s)
            .and_then(|build| build.graph.node(id))
            .is_some_and(|node| node.kind == NodeKind::Fixture)
    });
    // TODO(stage builder): blink a single Hue light picked here
    // (`point_out_hue`); rig's `LightsSelected` handler selects it but does
    // not blink it.
    share_lights(s, light.into_iter().collect(), tx);
}

pub(crate) fn select_element(s: &mut Luma, id: String, tx: &mut Tx) {
    escape(s, tx);
    if let Some(state) = crate::visualizer_mut(s) {
        state.replace_selection([EditorObject::StagePiece(id.clone())]);
        if let Some(build) = state.build.as_mut() {
            build.select(Some(id));
        }
    }
}

pub(crate) fn escape(s: &mut Luma, tx: &mut Tx) {
    close_menu(s);
    let mut was_choosing = false;
    if let Some(build) = build_mut(s) {
        was_choosing = matches!(build.hand, Hand::Choosing(_));
        build.hand = std::mem::take(&mut build.hand).escape();
        // Escape empties the hand *and* the head: whatever mode it left,
        // nothing stays selected — coming out of place mode with the last
        // selection still lit read as the editor holding a grudge.
        build.select(None);
    }
    if let Some(state) = crate::visualizer_mut(s) {
        state.clear_selection();
    }
    share_lights(s, Vec::new(), tx);
    if was_choosing {
        // The search field held focus and leaves with the dialog: the
        // keyboard goes back to the room, where the stage's own keys route
        // from.
        tx.blur();
        tx.focus("stage/viewport", false);
    }
}

fn escapable(s: &Luma) -> bool {
    page(s).menu.is_some()
        || build_state(s).is_some_and(|build| {
            !matches!(build.hand, Hand::Idle)
                || (s.workspace.mode() == Mode::Rig && build.selected.is_some())
        })
}

pub(crate) struct StageView {
    pub(crate) elements: Vec<(String, String, String)>,
    pub(crate) selected: Option<String>,
    pub(crate) choosing: Option<(super::hand::Offer, usize, i32)>,
    pub(crate) configuring: Option<ConfigureView>,
}

pub(crate) fn stage_view(build: &Build) -> StageView {
    StageView {
        elements: build
            .graph
            .nodes()
            .filter(|node| !matches!(node.kind, NodeKind::Venue | NodeKind::Fixture))
            .map(|node| {
                (
                    node.id.clone(),
                    build.label_of(&node.id),
                    build
                        .graph
                        .edge(&node.id)
                        .map_or_else(String::new, |edge| build.label_of(&edge.parent)),
                )
            })
            .collect(),
        selected: build.selected.clone(),
        choosing: build.hand.choosing().map(|c| (c.offer, c.cursor, c.turn)),
        configuring: build.hand.configuring().map(|row| ConfigureView {
            host: format!("{} {}", row.host_label, row.host_socket),
            what: row.what.label().to_string(),
            at: row.at,
            count: row.count,
            even: matches!(row.layout, luma_scene::distribute::Layout::Even),
            fits: match &row.preview {
                Ok(stations) => Ok(stations.len()),
                Err(luma_scene::distribute::Fit::TooLong {
                    needed_m,
                    available_m,
                }) => Err(format!(
                    "Needs {needed_m:.2} m; the face is {available_m:.2} m"
                )),
            },
            // Named off the length it would set, not off a refusal's prose:
            // the button says what pressing it does, and the line above it
            // already says why it is there.
            offer: match &row.preview {
                Err(luma_scene::distribute::Fit::TooLong { needed_m, .. }) => {
                    Some(format!("Extend to {needed_m:.2} m"))
                }
                Ok(_) => None,
            },
            ready: row.preview.is_ok()
                && matches!(&row.what, Holding::Fixture { mode, .. } if mode.is_some()),
        }),
    }
}

pub(crate) fn controls(s: &Luma, cx: &mut Cx<Luma>) -> Option<El> {
    if s.workspace.mode() != Mode::Rig {
        return None;
    }
    let Some(build) = build_state(s) else {
        return Some(el());
    };
    let view = stage_view(build);
    if let Some(dialog) = super::contribute::dialog(s, cx) {
        float::mount(dialog);
    } else if let Some(choosing) = view.choosing {
        float::mount(super::chooser::chooser(page(s), choosing, cx));
    }
    if let Some(row) = view.configuring.as_ref() {
        float::mount(super::row::configure_card(row));
    }
    if let Some(menu) = page(s).menu.as_ref() {
        float::mount(node_menu(menu));
    }
    Some(el())
}

/// A menu and not a toolbar: these three act on *this* node, so they belong
/// where the node is. A bar at the top of the screen carrying "Flip" while the
/// thing it would flip is four hundred pixels away is a control that has lost
/// its subject.
fn node_menu(menu_at: &NodeMenuAt) -> El {
    let mut menu = luma_ui::menu::ContextMenu::new("stage-node-menu", (menu_at.at.x, menu_at.at.y));
    if let Some(socket) = menu_at.socket.clone() {
        let node = menu_at.node.clone();
        menu = menu
            .item("Extend run", move |s: &mut Luma, _tx: &mut Tx| {
                super::placing::extend_from(s, node.clone(), socket.clone());
            })
            .separator();
    }
    menu.item("Duplicate", |s: &mut Luma, _tx: &mut Tx| {
        super::placing::duplicate(s)
    })
    .item("Flip", |s: &mut Luma, _tx: &mut Tx| super::placing::flip(s))
    .separator()
    .destructive("Delete", |s: &mut Luma, _tx: &mut Tx| {
        super::edit::delete(s)
    })
    .render(|s: &mut Luma, _tx: &mut Tx| close_menu(s))
}

/// The chooser asks for this layout to learn whether Rig's Stage tab is up.
pub(crate) const ELEMENTS_KEY: &str = "stage/elements";

pub fn elements(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let view = build_state(s).map(stage_view);
    let head = row()
        .h(30.0)
        .px(12.0)
        .items_center()
        .gap(10.0)
        .border_b(1.0, luma_ui::glass::hairline(0.10))
        .child(el().grow(1.0).min_w(0.0).child(float::label("Element")))
        .child(el().grow(1.0).min_w(0.0).child(float::label("On")));
    let mut rows = col()
        .key("venue-element-rows")
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default());
    match &view {
        None => rows = rows.child(float::empty_row("The stage is not up.")),
        Some(view) if view.elements.is_empty() => {
            rows = rows.child(float::empty_row("No stage elements yet. Add one."));
        }
        Some(view) => {
            for (id, label, parent) in &view.elements {
                let selected = view.selected.as_ref() == Some(id);
                let pressed = id.clone();
                let mut line = luma_ui::instant_paint(row())
                    .key(format!("venue-element-{id}"))
                    .h(34.0)
                    .px(12.0)
                    .items_center()
                    .gap(10.0)
                    .border_b(1.0, luma_ui::glass::hairline(0.10))
                    .fill(if selected {
                        luma_ui::glass::card_selected_bg()
                    } else {
                        luma_ui::glass::wash(0.0)
                    })
                    .cursor(Cursor::Pointer)
                    .on_press_tx(move |s: &mut Luma, tx: &mut Tx| {
                        select_element(s, pressed.clone(), tx);
                    });
                if !selected {
                    line =
                        luma_ui::motion::fade_hover(line.hover_fill(luma_ui::glass::glass_hover()));
                }
                rows = rows.child(
                    line.child(
                        text(label.clone())
                            .font(luma_ui::fonts::sans(13.0, luma_ui::fonts::REGULAR))
                            .color(ladder::foreground())
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        text(parent.clone())
                            .font(luma_ui::fonts::sans(12.0, luma_ui::fonts::REGULAR))
                            .color(ladder::foreground_alpha(0.62))
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .agent_node_with(
                        Role::Row,
                        format!("Element {label}"),
                        NodeFlags::focused(selected),
                    ),
                );
            }
        }
    }
    col()
        .key(ELEMENTS_KEY)
        .grow(1.0)
        .min_h(0.0)
        .child(head)
        .child(rows)
        .agent_node(Role::Card, "Stage elements")
}

/// The fly takes W, A, S, D, Q and E, so the stage's own letters are off while
/// the right button is held.
fn flying(s: &Luma) -> bool {
    crate::area(s)
        .visualizer
        .as_ref()
        .is_some_and(crate::Visualizer::flying)
}

pub(crate) fn on_action(s: &mut Luma, action: Action, tx: &mut Tx) -> bool {
    let at_stage = tx.focus_within(luma_core::keymap::context::STAGE);
    match action {
        Action::AddStageElement if !flying(s) => {
            super::chooser::open_chooser_focused(tx);
            true
        }
        Action::DuplicateSubtree => {
            super::placing::duplicate(s);
            true
        }
        Action::DeleteStageElement => {
            super::edit::delete(s);
            true
        }
        Action::CancelBuild => {
            if !s.dismiss_overlay(tx) {
                if escapable(s) {
                    escape(s, tx);
                } else if s.shell.settings_open {
                    s.shell.settings_open = false;
                }
            }
            true
        }
        Action::Undo if at_stage => {
            super::edit::time_travel(s, false, tx);
            true
        }
        Action::Redo if at_stage => {
            super::edit::time_travel(s, true, tx);
            true
        }
        _ => false,
    }
}

pub(crate) fn on_event(s: &mut Luma, event: &Event, tx: &mut Tx) {
    match event {
        Event::DocumentsChanged => reload_current(s),
        Event::ReplicaChanged(tables) if affects_stage(tables) => reload_current(s),
        Event::VenueWritten { venue } => super::edit::reload_venue(s, venue.clone(), |_, _| {}),
        // The builder reloads its graph on the `VenueWritten` that follows,
        // so what it holds here is still the venue before the edit.
        Event::RememberVenue { venue } => {
            if let Some(build) = build_mut(s).filter(|build| &build.venue_id == venue) {
                let step = build.snapshot();
                build.remember(step);
            }
        }
        Event::SignedOut => super::contribute::signed_out(s),
        Event::OpenStageChooser => super::chooser::open_chooser_focused(tx),
        Event::LightsSelected { venue, fixtures } => highlight_lights(s, venue, fixtures),
        _ => {}
    }
}

fn reload_current(s: &mut Luma) {
    let Some(venue) = crate::area(s)
        .visualizer
        .as_ref()
        .map(|state| state.venue_id.clone())
    else {
        return;
    };
    super::edit::reload_venue(s, venue, |_, _| {});
}

/// Only tables `Library::venue_rig` and `Library::venue_models` read: agent
/// transcript rows and clip edits also pass through `ReplicaChanged` and have
/// nothing for the stage to rebuild.
fn affects_stage(tables: &[String]) -> bool {
    tables.iter().any(|table| {
        let name = table.as_str();
        name == "venues"
            || name == "venue_files"
            || name == "laser_limits"
            || luma_lib::database::local::venue_graph::RIG_TABLES.contains(&name)
    })
}

/// An event the stage sent itself names the lights already selected, and
/// changes nothing.
fn highlight_lights(s: &mut Luma, venue: &str, fixtures: &[String]) {
    let Some(state) = crate::visualizer_mut(s).filter(|state| state.venue_id == venue) else {
        return;
    };
    let mut lit: Vec<&String> = state
        .selected_objects()
        .iter()
        .filter_map(|object| match object {
            EditorObject::Fixture(id) => Some(id),
            EditorObject::StagePiece(_) => None,
        })
        .collect();
    let mut asked: Vec<&String> = fixtures.iter().collect();
    lit.sort();
    asked.sort();
    if lit == asked {
        return;
    }
    state.replace_selection(fixtures.iter().cloned().map(EditorObject::Fixture));
    if let Some(build) = state.build.as_mut() {
        build.select(match fixtures {
            [only] => Some(only.clone()),
            _ => None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::affects_stage;

    #[test]
    fn replica_filter_reloads_stage_only_for_venue_and_rig_tables() {
        for table in [
            "venues",
            "fixtures",
            "fixture_groups",
            "fixture_group_members",
            "venue_nodes",
            "venue_node_params",
            "venue_constraints",
            "venue_files",
            "laser_limits",
        ] {
            assert!(
                affects_stage(&[table.to_owned()]),
                "{table} should reload stage"
            );
        }
        assert!(!affects_stage(&[
            "drafts".into(),
            "agent_thread_messages".into(),
            "clips".into(),
            "scores".into(),
        ]));
    }
}
