//! An LD who has never typed `front_wash | back_movers` chooses exactly that
//! by ticking two boxes.
//!
//! Ticking a row is what says "replace this"; opening and closing the dialog
//! is not.
//!
//! A highlight does not move: [`luma_lib::stage_render::highlight`] opens
//! the matched heads white and leaves everything else dark, with no strobe, no
//! motion and no clock. So the preview is one still per selection.

use std::sync::Arc;

use luma_core::keymap::context;
use luma_core::shell::AreaOverlay;
use luma_core::{Event, Luma};
use luma_lib::models::selection::Selection;
use luma_lib::stage_render::{Continuity, Sequence};
use luma_ui::Borders as _;
use luma_ui::dialog::morph::{self, MorphSize};
use luma_ui::float::{self, RowState, Surface};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::{self, TextInput};
use luma_ui::{fonts, ladder, rpx};
use rune::{Cx, El, Key, KeyEvent, Pixels, ScrollSpec, Tx, col, el, row, text};

use crate::{rig, rig_ref};

/// Wide enough for a landscape frame beside a column of group names, tall
/// enough for a dozen rows without the list becoming the whole dialog.
const CARD_SIZE: MorphSize = MorphSize::new(880.0, 540.0);
/// The renderer is asked for this box at the window's scale factor, so the
/// frame fills it exactly and costs no more GPU time than the pixels shown.
///
/// The height is taken from the bands themselves: the footer's height is a
/// consequence of its padding.
const PREVIEW_W: f32 = 520.0;
/// Fixed so the frame's box is known.
const PREVIEW_LABEL_H: f32 = 44.0;
const PREVIEW_H: f32 =
    CARD_SIZE.height - float::HEADER_HEIGHT - float::FOOTER_HEIGHT - PREVIEW_LABEL_H;
const ROW_HEIGHT: f32 = 26.0;

const SEARCH_KEY: &str = "fixture-picker-search";
const LIST_KEY: &str = "fixture-picker-groups";

#[derive(Clone, PartialEq, Eq)]
struct Group {
    id: String,
    name: String,
}

/// The list's rows: the whole venue first, then each group.
#[derive(Clone, PartialEq, Eq)]
enum Row {
    All,
    Group(Group),
}

impl Row {
    fn label(&self) -> &str {
        match self {
            Self::All => "All",
            Self::Group(group) => &group.name,
        }
    }

    fn key(&self) -> String {
        match self {
            Self::All => "fixture-picker-all".into(),
            Self::Group(group) => format!("group-{}", group.name),
        }
    }

    /// What the row previews under the pointer: itself, alone.
    fn selection(&self) -> Selection {
        match self {
            Self::All => Selection::All,
            Self::Group(group) => Selection::groups([group.id.as_str()]),
        }
    }
}

pub(crate) struct FixturePicker {
    /// Which opening an answer from the renderer belongs to.
    generation: u64,
    search: TextInput,
    venue_id: String,
    groups: Vec<Group>,
    /// Ticked rows, by group id, in tick order, because that is the order the
    /// selection lists them in.
    checked: Vec<String>,
    opened_on: Selection,
    /// An untouched selection is applied as itself: closing a dialog must not
    /// rewrite a selection nobody edited, and one that names a deleted group
    /// cannot be ticked back.
    touched: bool,
    /// The row under the pointer. The picture previews that row *alone*, so
    /// the answer to "what is this one?" costs no clicks.
    hovered: Option<Row>,
    preview: Preview,
}

#[derive(Default)]
struct Preview {
    /// `None` until the rig lands; dropping it uninstalls.
    sequence: Option<Arc<Sequence>>,
    /// One handle for every frame, so each new one replaces the last in the
    /// same atlas slot.
    pixels: Pixels,
    shown: Option<Selection>,
    /// At most one at a time: a hover that arrives mid-render is picked up
    /// when this one lands, which is what keeps a sweep down the list from
    /// queueing twenty frames.
    inflight: Option<Selection>,
    attempted: Option<Selection>,
    error: Option<String>,
}

impl FixturePicker {
    /// The rows whose label holds the search.
    fn filtered(&self) -> Vec<Row> {
        let query = self.search.text().to_lowercase();
        std::iter::once(Row::All)
            .chain(self.groups.iter().cloned().map(Row::Group))
            .filter(|row| row.label().to_lowercase().contains(&query))
            .collect()
    }

    fn wanted(&self) -> Selection {
        self.hovered
            .as_ref()
            .map_or_else(|| self.selection(), Row::selection)
    }

    fn selection(&self) -> Selection {
        if !self.touched {
            return self.opened_on.clone();
        }
        if self.checked.is_empty() {
            return Selection::All;
        }
        Selection::groups(self.checked.iter().map(String::as_str))
    }

    /// As the clip's selection control reads it: All, or the names of the
    /// groups it unions, a deleted one still listed.
    fn spelled(&self, selection: &Selection) -> String {
        let Selection::Groups(ids) = selection else {
            return "All".into();
        };
        if ids.is_empty() {
            return "Nothing".into();
        }
        ids.iter()
            .map(|id| {
                self.groups
                    .iter()
                    .find(|group| &group.id == id)
                    .map_or("Deleted group", |group| group.name.as_str())
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn deleted(&self) -> usize {
        self.opened_on
            .group_ids()
            .iter()
            .filter(|id| !self.groups.iter().any(|group| &group.id == *id))
            .count()
    }

    fn is_checked(&self, row: &Row) -> bool {
        match row {
            Row::All => self.selection() == Selection::All,
            Row::Group(group) => self.checked.contains(&group.id),
        }
    }

    /// No group ticked is the whole venue, so All clears the ticks and a
    /// ticked group unticks All.
    fn toggle(&mut self, row: &Row) {
        self.touched = true;
        let Row::Group(group) = row else {
            self.checked.clear();
            return;
        };
        if let Some(at) = self.checked.iter().position(|id| *id == group.id) {
            self.checked.remove(at);
        } else {
            self.checked.push(group.id.clone());
        }
    }
}

fn picker(s: &mut Luma) -> Option<&mut FixturePicker> {
    rig(s).picker.as_mut()
}

pub(crate) fn on_event(s: &mut Luma, event: &Event, tx: &mut Tx) {
    let Event::OpenFixturePicker {
        venue,
        groups,
        selection,
    } = event
    else {
        return;
    };
    let groups: Vec<Group> = groups
        .iter()
        .map(|(id, name)| Group {
            id: id.clone(),
            name: name.clone(),
        })
        .collect();
    let generation = rig_ref(s)
        .picker
        .as_ref()
        .map_or(0, |picker| picker.generation + 1);
    rig(s).picker = Some(FixturePicker {
        generation,
        search: TextInput::search("Search groups…"),
        venue_id: venue.clone(),
        checked: selection
            .group_ids()
            .iter()
            .filter(|id| groups.iter().any(|group| &group.id == *id))
            .cloned()
            .collect(),
        opened_on: selection.clone(),
        groups,
        touched: false,
        hovered: None,
        preview: Preview::default(),
    });
    s.open_overlay(AreaOverlay {
        context: context::FIXTURE_PICKER,
        view,
        dismiss: Some(close),
    });
    tx.focus(SEARCH_KEY, false);
    install_preview(s, venue, generation, tx.scale());
}

fn install_preview(s: &mut Luma, venue: &str, generation: u64, scale: f32) {
    let size = luma_core::preview::pixels(rpx(PREVIEW_W), rpx(PREVIEW_H), scale);
    let installing = luma_core::preview::install(s, venue, size);
    s.spawn(installing, move |s, installed, _| {
        let Some(state) = picker(s).filter(|state| state.generation == generation) else {
            return;
        };
        match installed {
            Ok(sequence) => state.preview.sequence = Some(sequence),
            Err(error) => {
                log::warn!("the selection preview could not load the rig: {error}");
                state.preview.error = Some(error);
            }
        }
        refresh_preview(s);
    });
}

fn refresh_preview(s: &mut Luma) {
    let Some(state) = picker(s) else {
        return;
    };
    let wanted = state.wanted();
    let generation = state.generation;
    if state.preview.inflight.is_some() || state.preview.attempted.as_ref() == Some(&wanted) {
        return;
    }
    let Some(sequence) = state.preview.sequence.clone() else {
        return;
    };
    let venue = state.venue_id.clone();
    state.preview.inflight = Some(wanted.clone());
    state.preview.attempted = Some(wanted.clone());
    state.preview.error = None;
    let pending = s.library.highlight_selection(&venue, &wanted);
    let tokio = s.library.tokio();
    let drawing = async move {
        let lit = pending.await.map_err(|error| error.to_string())?;
        let (width, height) = sequence.size();
        // `Sequence::frame` blocks on the offscreen render thread's reply.
        // The live budget, not the goldens': the preview shares the GPU
        // with the window, and 16 subframes froze it for about 300 ms on
        // every hovered row.
        let rgba = tokio
            .spawn_blocking(move || {
                sequence.frame(
                    Some(&lit),
                    0.0,
                    luma_render::LIVE_SUBFRAMES,
                    Continuity::Cut,
                )
            })
            .await
            .map_err(|error| error.to_string())??;
        Ok::<_, String>((width, height, rgba))
    };
    s.spawn(drawing, move |s, frame, _| {
        let Some(state) = picker(s).filter(|state| state.generation == generation) else {
            return;
        };
        state.preview.inflight = None;
        if state.wanted() != wanted {
            return refresh_preview(s);
        }
        match frame {
            Ok((width, height, rgba)) => {
                state.preview.error = None;
                state.preview.pixels.set(width, height, rgba);
                state.preview.shown = Some(wanted);
            }
            Err(error) => {
                log::warn!("the selection preview could not draw: {error}");
                state.preview.error = Some(error);
            }
        }
    });
}

fn close(s: &mut Luma, _: &mut Tx) {
    rig(s).picker = None;
    s.shell.overlay = None;
}

fn apply(s: &mut Luma, tx: &mut Tx) {
    let Some(chosen) = rig_ref(s).picker.as_ref().map(FixturePicker::selection) else {
        return;
    };
    close(s, tx);
    s.emit(Event::FixturesPicked(chosen), tx);
}

fn hover(s: &mut Luma, row: Option<Row>) {
    let Some(state) = picker(s) else {
        return;
    };
    if state.hovered == row {
        return;
    }
    state.hovered = row;
    refresh_preview(s);
}

fn toggle(s: &mut Luma, row: &Row) {
    if let Some(state) = picker(s) {
        state.toggle(row);
    }
    refresh_preview(s);
}

fn key(s: &mut Luma, event: &KeyEvent, tx: &mut Tx) -> bool {
    if event.key == Key::Enter && event.mods.primary() {
        apply(s, tx);
        return true;
    }
    let Some(state) = picker(s) else {
        return false;
    };
    let rows = state.filtered();
    match event.key {
        Key::Up | Key::Down => {
            if rows.is_empty() {
                return true;
            }
            let current = state
                .hovered
                .as_ref()
                .and_then(|hovered| rows.iter().position(|row| row == hovered));
            let next = match (current, event.key == Key::Down) {
                (Some(index), true) => (index + 1).min(rows.len() - 1),
                (Some(index), false) => index.saturating_sub(1),
                (None, _) => 0,
            };
            let row = rows[next].clone();
            tx.scroll_into_view(row.key());
            hover(s, Some(row));
        }
        Key::Enter => {
            if let Some(row) = state.hovered.clone() {
                toggle(s, &row);
            }
        }
        _ => return false,
    }
    true
}

fn edited(s: &mut Luma, event: text_input::Event, tx: &mut Tx) {
    if event != text_input::Event::Edited {
        return;
    }
    let Some(state) = picker(s) else {
        return;
    };
    let first = state.filtered().into_iter().next();
    if let Some(row) = &first {
        tx.scroll_into_view(row.key());
    }
    hover(s, first);
}

fn view(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let Some(state) = rig_ref(s).picker.as_ref() else {
        return el();
    };
    morph::fixed_card("Fixture picker dialog", CARD_SIZE, body(state))
}

fn body(state: &FixturePicker) -> El {
    col()
        .w_full()
        .h_full()
        .child(header(state))
        .child(
            row()
                .grow(1.0)
                .min_h(0.0)
                .child(rows(state))
                .child(preview(state)),
        )
        .child(footer(state))
}

/// The actions live *here*, not in the footer, because that is where every
/// other dialog in the app keeps them.
fn header(state: &FixturePicker) -> El {
    let title = "Fixtures";
    let mut band = float::header_band()
        .child(
            text(title)
                .font(fonts::sans(rpx(14.0), fonts::MEDIUM))
                .color(ladder::foreground())
                .agent_node(Role::Text, title),
        )
        .child(el().grow(1.0).min_w(0.0));
    // A group that was deleted is said rather than hidden: it is what the
    // clip currently names, and applying without touching a row leaves it
    // alone.
    if state.deleted() > 0 && !state.touched {
        let note = "Selects a deleted group — tick a group to replace it";
        band = band.child(
            text(note)
                .max_w(rpx(360.0))
                .truncate()
                .font(fonts::sans(rpx(11.0), fonts::REGULAR))
                .color(ladder::muted_foreground())
                .agent_node(Role::Text, note),
        );
    }
    band.child(
        float::btn_primary_chip()
            .key("fixture-picker-apply")
            .focusable(true)
            .on_press_tx(apply)
            .child(float::primary_text("Apply", 12.0))
            .agent_node(Role::Button, "Apply"),
    )
    .child(
        float::key_cap_pressable(float::key_cap())
            .key("fixture-picker-cancel")
            .focusable(true)
            .on_press_tx(close)
            .child(float::cap_text("esc"))
            .agent_node(Role::Button, "Cancel"),
    )
}

fn preview(state: &FixturePicker) -> El {
    let label = format!("Preview: {}", state.spelled(&state.wanted()));
    let shown = state.preview.shown.as_ref().map(|_| &state.preview.pixels);
    col()
        .w(rpx(PREVIEW_W))
        .h_full()
        .fill(ladder::background())
        .child(
            row()
                .h(rpx(PREVIEW_LABEL_H))
                .px(rpx(10.0))
                .items_center()
                .justify_between()
                .child(
                    text(label.clone())
                        .font(fonts::sans(rpx(12.0), fonts::REGULAR))
                        .color(ladder::foreground())
                        .agent_node(Role::Text, label),
                )
                .child(
                    luma_ui::button("Preview selection", luma_ui::Enabled::Yes)
                        .el()
                        .key("preview-combined-selection")
                        .on_press(|s: &mut Luma| hover(s, None)),
                ),
        )
        .child(
            el().grow(1.0)
                .min_h(0.0)
                .child(crate::picker_preview::image(
                    "Selection preview",
                    shown,
                    state.preview.error.is_some(),
                )),
        )
}

fn rows(state: &FixturePicker) -> El {
    let filtered = state.filtered();
    let mut list = float::list().children(filtered.iter().map(|row| list_row(state, row)));
    if !filtered.iter().any(|row| matches!(row, Row::Group(_))) {
        let message = if state.groups.is_empty() {
            "This venue has no groups yet"
        } else {
            "No matching groups"
        };
        list = list.child(float::empty_row(message).agent_node(Role::Text, message));
    }
    let search = state
        .search
        .view(|s: &mut Luma| {
            // Blur can arrive after Escape or Apply has closed the picker.
            let rig = rig(s);
            rig.picker
                .as_mut()
                .map(|picker| &mut picker.search)
                .unwrap_or(&mut rig.spare)
        })
        .key(SEARCH_KEY)
        .on_key(key)
        .on_event(edited)
        .build();
    col()
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .border_edges([0.0, 1.0, 0.0, 0.0], ladder::trim())
        .child(
            el().padding(rpx(10.0))
                .child(search)
                .agent_node(Role::Input, "Search groups…"),
        )
        // The viewport has the room, so it scrolls; the list is as tall as
        // its rows.
        .child(
            float::viewport()
                .key(LIST_KEY)
                .scroll(ScrollSpec::default())
                .child(list),
        )
}

fn list_row(state: &FixturePicker, row: &Row) -> El {
    let checked = state.is_checked(row);
    let (hovered, toggled) = (row.clone(), row.clone());
    float::menu_row_on(
        Surface::Dialog,
        RowState::of(checked, state.hovered.as_ref() == Some(row)),
        row.key(),
    )
    .w_full()
    .h(rpx(ROW_HEIGHT))
    .px(rpx(10.0))
    .gap(rpx(10.0))
    // Hovering previews this row alone: the answer to "which ones are
    // these?" without spending a tick to ask it.
    .on_hover(move |s: &mut Luma| hover(s, Some(hovered.clone())))
    .child(
        text(row.label().to_owned())
            .grow(1.0)
            .min_w(0.0)
            .truncate()
            .font(fonts::sans(rpx(12.5), fonts::REGULAR))
            .color(ladder::foreground()),
    )
    // The float tier's chosen-mark, the same one an open menu's rows wear:
    // a ticked row here is a chosen row there.
    .child(float::check(checked))
    .on_press(move |s: &mut Luma| toggle(s, &toggled))
    .agent_node(Role::Checkbox, row.label().to_owned())
}

/// The readout is not an action, so it sits on the quiet side of the band rather
/// than competing with the chip above it.
fn footer(state: &FixturePicker) -> El {
    let summary = state.spelled(&state.selection());
    float::footer_band()
        .child(float::key_hint_pair(
            IconName::ArrowUp,
            IconName::ArrowDown,
            "Navigate",
        ))
        .child(float::key_hint(IconName::Return, "Toggle"))
        .child(float::key_hint_chord("Ctrl/Cmd", IconName::Return, "Apply"))
        .child(el().grow(1.0).min_w(0.0))
        .child(
            text(summary.clone())
                .min_w(0.0)
                .truncate()
                .font(fonts::sans(rpx(11.0), fonts::REGULAR))
                .color(ladder::muted_foreground())
                .agent_node(Role::Text, summary),
        )
}
