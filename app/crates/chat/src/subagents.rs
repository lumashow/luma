//! # Why an identicon and not an icon
//!
//! Every subagent runs the same tool, so a tool mark would draw the same
//! picture for all of them. What a reader needs to tell apart is *which
//! delegation* — a chip in the transcript, a row in the dialog and a face on
//! the floating pill are three sightings of one child, and the identicon is
//! what makes them recognisably the same one. It is seeded by the parent call
//! id rather than by the child thread id because the call id exists from the
//! first frame, before a child thread has been created; the two surfaces would
//! otherwise draw different faces for the same subagent while it started.
//!
//! # Live, never durable
//!
//! [`SubagentSnapshot`] arrives as [`TurnEvent::Subagent`](luma_lib::agent::TurnEvent)
//! and is never persisted — everything durable about a child is already a row
//! in the child's own thread. Reopening a thread mid-run shows the
//! transcript's chips with no pill until the next snapshot arrives, which is
//! the honest reading of live state rather than a remembered one.

use luma_core::Luma;
use luma_core::shell::AreaOverlay;
use luma_lib::agent::subagent::{SubagentPhase, SubagentSnapshot};
use luma_ui::dialog::morph::{self, MorphDialog, MorphSize, RouteDescriptor};
use luma_ui::float::{self, Nav, RowState};
use luma_ui::icons::IconName;
use luma_ui::ladder;
use luma_ui::node::{AgentNode as _, Role as NodeRole};
use rune::{Color, Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::theme::{self, Theme};
use crate::{PanelKey, chat, chat_mut, close_reader, front_key, open_reader, panel};

pub const AVATAR: f32 = 16.0;

/// Odd, so the mirror axis is a column rather than a seam between two.
const GRID: usize = 5;

const PILL_HEIGHT: f32 = 26.0;
const FACE_GAP: f32 = 4.0;

const MAX_FACES: usize = 4;

pub fn avatar(seed: &str, edge: f32) -> El {
    let hash = fnv1a(seed);
    let tint = tint(hash);
    let cell = edge / GRID as f32;
    let mut face = col().size(edge, edge);
    for line in 0..GRID {
        let mut cells = row().h(cell);
        for column in 0..GRID {
            // The mirror: the right half reads the left half's bit, which is
            // what makes an identicon read as a face rather than as noise.
            let source = column.min(GRID - 1 - column);
            let on = (hash >> (line * (GRID / 2 + 1) + source)) & 1 == 1;
            let mut square = el().size(cell, cell);
            if on {
                square = square.fill(tint);
            }
            cells = cells.child(square);
        }
        face = face.child(cells);
    }
    face
}

/// A hash, not a cipher: what it has to be is stable across processes, which
/// `DefaultHasher` explicitly is not.
fn fnv1a(seed: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in seed.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Muted and mid-lightness so a face reads as a mark on the ground rather than
/// as a warning: the danger hue has to stay the loudest thing a chip can say.
fn tint(hash: u64) -> Color {
    luma_ui::color::hsla((hash >> 24 & 0xffff) as f32 / 65_535.0, 0.34, 0.62, 1.0)
}

/// `Merging` counts: a workspace being published is work the reader is still
/// waiting on.
#[must_use]
pub fn working(snapshots: &[SubagentSnapshot]) -> usize {
    snapshots
        .iter()
        .filter(|snapshot| {
            matches!(
                snapshot.phase,
                SubagentPhase::Running | SubagentPhase::Merging
            )
        })
        .count()
}

#[must_use]
pub fn count_label(count: usize) -> String {
    if count == 1 {
        "1 subagent working".into()
    } else {
        format!("{count} subagents working")
    }
}

/// Hung above the footer, which is `footer` (an element key), as a float: the
/// pointer has no say in its life.
pub fn pill(snapshots: &[SubagentSnapshot], key: &PanelKey, footer: &str, theme: &Theme) {
    let count = working(snapshots);
    if count == 0 {
        return;
    }
    let label = count_label(count);
    let mut faces = row().gap(FACE_GAP);
    for snapshot in snapshots
        .iter()
        .filter(|snapshot| {
            matches!(
                snapshot.phase,
                SubagentPhase::Running | SubagentPhase::Merging
            )
        })
        .take(MAX_FACES)
    {
        faces = faces.child(avatar(&snapshot.call_id, AVATAR));
    }
    let button = luma_ui::float::chip()
        .key(format!("{}/subagents-pill", key.scope()))
        .h(PILL_HEIGHT)
        .gap(theme::SPACE_SM)
        .px(theme::SPACE_SM)
        .items_center()
        .cursor(Cursor::Pointer)
        .child(faces)
        .child(
            text(label.clone())
                .font(luma_ui::fonts::sans(12.0, luma_ui::fonts::REGULAR))
                .color(theme.text_muted),
        )
        .on_press_tx(|s: &mut Luma, tx| show(s, None, tx))
        .agent_node(NodeRole::Button, label);
    luma_ui::float::mount(luma_ui::float::anchored_above(
        format!("{}/subagents-float", key.scope()),
        footer,
        luma_ui::float::Dismiss::<Luma>::Never,
        button,
    ));
}

/// A frame that resized between routes would spend the whole morph animating
/// the box instead of the content.
const CARD_SIZE: MorphSize = MorphSize::new(680.0, 520.0);
const ROW_HEIGHT: f32 = 46.0;
/// The header's face, one notch up from the row's so the title band reads as
/// being about *that* child.
const AVATAR_LARGE: f32 = 20.0;

const BACK_KEY: &str = "chat/subagents/back";
const CLOSE_KEY: &str = "chat/subagents/close";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Route {
    List,
    /// One child, by thread id.
    Thread(String),
}

impl Route {
    fn descriptor(&self) -> RouteDescriptor<Self> {
        RouteDescriptor::exact(self.clone(), CARD_SIZE.width, CARD_SIZE.height)
            .with_transition(morph::direction(self.parent().is_some()))
    }

    fn parent(&self) -> Option<Self> {
        match self {
            Self::List => None,
            Self::Thread(_) => Some(Self::List),
        }
    }
}

pub struct Dialog {
    morph: MorphDialog<Route>,
    /// A view cannot ask Rune what has focus.
    focused: Option<String>,
}

const ROW_PREFIX: &str = "chat/subagents/row/";

fn row_key(child: &str) -> String {
    format!("{ROW_PREFIX}{child}")
}

fn focused_child(tx: &Tx) -> Option<&str> {
    tx.focused()?.strip_prefix(ROW_PREFIX)
}

/// Live snapshot state, never persisted: a child delegated in an earlier
/// session is reached from its transcript chip instead.
fn rows(s: &Luma) -> &[SubagentSnapshot] {
    front_key(s)
        .and_then(|key| panel(s, &key))
        .map_or(&[], |p| p.subagents.as_slice())
}

fn snapshot_of<'a>(s: &'a Luma, child: &str) -> Option<&'a SubagentSnapshot> {
    rows(s).iter().find(|row| row.child_thread_id == child)
}

pub(crate) fn show(s: &mut Luma, child: Option<String>, tx: &mut Tx) {
    close_reader(s);
    chat_mut(s).subagents = Some(Dialog {
        morph: MorphDialog::new(Route::List.descriptor()).presses_in_flight(),
        focused: None,
    });
    s.open_overlay(AreaOverlay {
        context: luma_core::keymap::context::SUBAGENTS,
        view,
        dismiss: Some(dismiss),
    });
    match child {
        Some(child) => open_child(s, child, tx),
        None => focus_list(s, tx),
    }
}

fn dismiss(s: &mut Luma, tx: &mut Tx) {
    if to_list(s, tx) {
        return;
    }
    chat_mut(s).subagents = None;
    close_reader(s);
    s.shell.overlay = None;
}

fn open_child(s: &mut Luma, child: String, tx: &mut Tx) {
    open_reader(s, &child);
    let Some(dialog) = chat_mut(s).subagents.as_mut() else {
        return;
    };
    dialog.morph.request(Route::Thread(child).descriptor());
    dialog.focused = None;
    tx.focus_when_shown(BACK_KEY, false);
}

fn to_list(s: &mut Luma, tx: &mut Tx) -> bool {
    let Some(dialog) = chat_mut(s).subagents.as_mut() else {
        return false;
    };
    if dialog.morph.target_key().parent().is_none() {
        return false;
    }
    dialog.morph.request(Route::List.descriptor());
    // A dialog left on the list holds no transcript; reopening the child
    // re-reads it from the thread.
    close_reader(s);
    focus_list(s, tx);
    true
}

/// The first row, or Close when there is none: the obvious next gesture.
fn focus_list(s: &Luma, tx: &mut Tx) {
    let wanted = rows(s).first().map_or_else(
        || CLOSE_KEY.to_string(),
        |row| row_key(&row.child_thread_id),
    );
    tx.focus_when_shown(wanted, false);
}

fn on_key(s: &mut Luma, event: &rune::KeyEvent, tx: &mut Tx) -> bool {
    // Escape is the keymap's DismissOverlay, which reaches `dismiss`; handling
    // it here too would step back *and* close.
    match Nav::of(event, true) {
        Some(Nav::Back) => {
            if !to_list(s, tx) {
                s.dismiss_overlay(tx);
            }
            true
        }
        Some(Nav::Step(delta)) => step(s, delta, tx),
        Some(Nav::Open | Nav::Submit) => open_focused(s, tx),
        Some(Nav::Dismiss) | None => false,
    }
}

fn step(s: &mut Luma, delta: isize, tx: &mut Tx) -> bool {
    let Some(dialog) = chat(s).subagents.as_ref() else {
        return false;
    };
    let rows = rows(s);
    if *dialog.morph.target_key() != Route::List || rows.is_empty() {
        return false;
    }
    let at = focused_child(tx)
        .and_then(|focused| rows.iter().position(|row| row.child_thread_id == focused))
        .map_or(0, |at| {
            (at as isize + delta).rem_euclid(rows.len() as isize) as usize
        });
    tx.focus(row_key(&rows[at].child_thread_id), false);
    true
}

fn open_focused(s: &mut Luma, tx: &mut Tx) -> bool {
    let on_list = chat(s)
        .subagents
        .as_ref()
        .is_some_and(|dialog| *dialog.morph.target_key() == Route::List);
    let child = focused_child(tx).filter(|_| on_list).map(str::to_string);
    match child {
        Some(child) => {
            open_child(s, child, tx);
            true
        }
        None => false,
    }
}

pub(crate) fn view(s: &Luma, cx: &mut Cx<Luma>) -> El {
    let Some(dialog) = chat(s).subagents.as_ref() else {
        return el();
    };
    morph::card(&dialog.morph, "Subagents dialog", |route| {
        col()
            .key("chat/subagents")
            .w_full()
            .h_full()
            .on_key(on_key)
            .child(header(s, route))
            .child(
                col().grow(1.0).min_h(0.0).child(match route {
                    Route::List => list(s, dialog),
                    Route::Thread(_) => el()
                        .w_full()
                        .h_full()
                        .child(crate::panel::reader_view(s, cx)),
                }),
            )
            .child(footer(route))
    })
}

fn header(s: &Luma, route: &Route) -> El {
    // The list carries running *and* finished children, so it is not titled
    // by a count: counting is the pill's job, and the pill counts only what
    // is still in flight.
    let (title, call) = match route {
        Route::List => ("Subagents".to_string(), None),
        Route::Thread(child) => match snapshot_of(s, child) {
            Some(row) => (row.description.clone(), Some(row.call_id.clone())),
            None => ("Subagent".to_string(), None),
        },
    };
    let mut band = float::header_band();
    if route.parent().is_some() {
        band = band.child(
            float::key_cap_pressable(
                float::key_cap().child(IconName::ArrowLeft.el(12.0).color(ladder::foreground())),
            )
            .key(BACK_KEY)
            .focusable(true)
            .on_press_tx(|s: &mut Luma, tx| {
                to_list(s, tx);
            })
            .agent_node(NodeRole::Button, "Back"),
        );
    }
    // The header's face and its row's face are the same subagent.
    if let Some(call) = call {
        band = band.child(avatar(&call, AVATAR_LARGE));
    }
    band.child(
        text(title.clone())
            .font(luma_ui::fonts::sans(14.0, luma_ui::fonts::MEDIUM))
            .color(ladder::foreground())
            .truncate()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .agent_node(NodeRole::Text, title),
    )
    .child(
        float::key_cap_pressable(float::key_cap().child(float::cap_text("esc")))
            .key(CLOSE_KEY)
            .focusable(true)
            .on_press_tx(|s: &mut Luma, tx| {
                s.dismiss_overlay(tx);
            })
            .agent_node(NodeRole::Button, "Close"),
    )
}

fn footer(route: &Route) -> El {
    let band = match route {
        Route::List => float::footer_band()
            .child(float::key_hint_pair(
                IconName::ArrowUp,
                IconName::ArrowDown,
                "Navigate",
            ))
            .child(float::key_hint(IconName::ArrowRight, "Open")),
        Route::Thread(_) => {
            float::footer_band().child(float::key_hint(IconName::ArrowLeft, "Back"))
        }
    };
    band.child(el().grow(1.0).min_w(0.0))
}

fn list(s: &Luma, dialog: &Dialog) -> El {
    let rows = rows(s);
    if rows.is_empty() {
        let message = "No subagents on this conversation";
        return float::viewport().child(
            float::list().child(float::empty_row(message).agent_node(NodeRole::Text, message)),
        );
    }
    // Every row is built, not virtualized: a turn delegates to at most four
    // children at a time, and the keyboard has to reach off-screen rows.
    let mut list = float::list()
        .key("chat/subagents/list")
        .scroll(ScrollSpec::default());
    for row in rows {
        let focused = dialog.focused.as_deref() == Some(row.child_thread_id.as_str());
        list = list.child(subagent_row(row, focused));
    }
    float::viewport().child(list)
}

fn subagent_row(row: &SubagentSnapshot, focused: bool) -> El {
    let child = row.child_thread_id.clone();
    let opened = child.clone();
    let phase = phase_line(row);
    float::menu_row(RowState::of(false, focused), row_key(&child))
        .focusable(true)
        .w_full()
        .h(ROW_HEIGHT)
        .px(10.0)
        .gap(12.0)
        .on_press_tx(move |s: &mut Luma, tx| open_child(s, opened.clone(), tx))
        .on_focus_change(move |s: &mut Luma, focused, _| {
            let Some(dialog) = chat_mut(s).subagents.as_mut() else {
                return;
            };
            if focused {
                dialog.focused = Some(child.clone());
            } else if dialog.focused.as_deref() == Some(child.as_str()) {
                dialog.focused = None;
            }
        })
        .child(avatar(&row.call_id, AVATAR_LARGE))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(row.description.clone())
                        .font(luma_ui::fonts::sans(14.0, luma_ui::fonts::MEDIUM))
                        .color(ladder::foreground())
                        .truncate(),
                )
                .child(
                    text(phase.clone())
                        .font(luma_ui::fonts::sans(12.0, luma_ui::fonts::REGULAR))
                        .color(ladder::muted_foreground())
                        .truncate(),
                ),
        )
        .agent_node(NodeRole::Card, format!("{} · {phase}", row.description))
}

/// `activity` is `None` before a child's first tool call and between calls,
/// and a row that went blank in those gaps would read as a stalled subagent.
fn phase_line(row: &SubagentSnapshot) -> String {
    match row.phase {
        SubagentPhase::Running => row.activity.clone().unwrap_or_else(|| "Working…".into()),
        SubagentPhase::Merging => "Publishing its work…".into(),
        SubagentPhase::Completed => "Finished".into(),
        SubagentPhase::Failed => "Failed — nothing was applied".into(),
        // `SubagentPhase` is `#[non_exhaustive]`: a phase this build does not
        // know is still a child doing something.
        _ => "Working…".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(call: &str, phase: SubagentPhase) -> SubagentSnapshot {
        SubagentSnapshot {
            child_thread_id: format!("child-{call}"),
            call_id: call.to_string(),
            description: "Fitting the ramp".into(),
            phase,
            activity: None,
        }
    }

    #[test]
    fn only_unfinished_children_are_counted() {
        let snapshots = [
            snapshot("a", SubagentPhase::Running),
            snapshot("b", SubagentPhase::Merging),
            snapshot("c", SubagentPhase::Completed),
            snapshot("d", SubagentPhase::Failed),
        ];
        assert_eq!(working(&snapshots), 2);
        assert_eq!(count_label(working(&snapshots)), "2 subagents working");
        assert_eq!(count_label(1), "1 subagent working");
    }

    /// The face is the only thing tying three surfaces to one child, so its
    /// seeding has to be stable across processes — see [`fnv1a`].
    #[test]
    fn a_seed_always_draws_the_same_face() {
        assert_eq!(fnv1a("call-1"), fnv1a("call-1"));
        assert_ne!(fnv1a("call-1"), fnv1a("call-2"));
    }
}
