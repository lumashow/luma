//! The add menu: a search over every node kind (and the settings a node is
//! often wanted with, "Math › Add"), opened where the pointer is (Shift+A,
//! or a right click on the bare canvas) or under the toolbar's button.
//! Typing filters; the arrow keys and Enter, or a click, place a new node
//! where the menu opened.

use luma_core::Luma;
use luma_patterns::clip_graph::Kind;
use luma_ui::float::{self, Dismiss, Nav, Picker, RowState};
use luma_ui::icons::IconName;
use luma_ui::ladder::{self, Signal};
use luma_ui::node::{AgentNode as _, NodeFlags, Role};
use luma_ui::text_input::{self, TextInput};
use luma_ui::{Borders as _, fonts, glass};
use rune::{El, KeyEvent, ScrollSpec, Tx, col, el, row, text};

use crate::HostRef;
use crate::canvas::{self, CANVAS_KEY, Draft, Pt, canvas_of};

const ID: &str = "arrange-sheet/add";
const SEARCH_KEY: &str = "arrange-sheet/add-search";
const LIST_KEY: &str = "arrange-sheet/add-list";
const WIDTH: f32 = 272.;
const SEARCH_H: f32 = 40.;
const ROW_H: f32 = 30.;
const ROW_GAP: f32 = 2.;
const INSET: f32 = 4.;
/// Rows shown before the list scrolls.
const ROWS: usize = 10;
pub(crate) const PLACEHOLDER: &str = "Search nodes…";

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub label: &'static str,
    pub kind: Kind,
    pub settings: &'static [(&'static str, &'static str)],
}

impl Entry {
    const fn new(label: &'static str, kind: Kind) -> Self {
        Self {
            label,
            kind,
            settings: &[],
        }
    }

    const fn set(
        label: &'static str,
        kind: Kind,
        settings: &'static [(&'static str, &'static str)],
    ) -> Self {
        Self {
            label,
            kind,
            settings,
        }
    }

    pub(crate) fn family(&self) -> &'static str {
        family(self.kind)
    }

    pub(crate) fn signal(&self) -> Signal {
        let kind = self
            .settings
            .iter()
            .find(|(name, _)| *name == "kind")
            .map(|(_, value)| *value);
        canvas::output_signal(self.kind, kind)
    }

    /// Each word of the query starts a word of the label or the family.
    fn matches(&self, query: &str) -> bool {
        let words = words(self.label).chain(words(self.family()));
        let words: Vec<String> = words.collect();
        query
            .split_whitespace()
            .map(str::to_lowercase)
            .all(|typed| words.iter().any(|word| word.starts_with(&typed)))
    }

    /// Lower is nearer: the label itself, then a word of it, then its family.
    fn rank(&self, query: &str) -> u8 {
        let query = query.trim().to_lowercase();
        let label = self.label.to_lowercase();
        if label.starts_with(&query) {
            0
        } else if words(self.label).any(|word| word.starts_with(&query)) {
            1
        } else {
            2
        }
    }
}

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

/// As the node reference sorts the kinds.
pub(crate) fn family(kind: Kind) -> &'static str {
    match kind {
        Kind::Time | Kind::Space | Kind::Random | Kind::Audio | Kind::Control | Kind::Button => {
            "coordinate"
        }
        Kind::Curve | Kind::Mask | Kind::Math | Kind::Value => "value",
        Kind::Mirror | Kind::Shuffle | Kind::Group | Kind::Split => "points",
        Kind::Color | Kind::Aim | Kind::Strobe | Kind::Laser => "output",
    }
}

/// The outputs are left out, since a graph has exactly one.
const CATALOG: [Entry; 24] = [
    Entry::new("Time", Kind::Time),
    Entry::new("Space", Kind::Space),
    Entry::set("Space › Order", Kind::Space, &[("kind", "order")]),
    Entry::set("Space › Radial", Kind::Space, &[("kind", "radial")]),
    Entry::set("Space › Angle", Kind::Space, &[("kind", "angle")]),
    Entry::new("Random", Kind::Random),
    Entry::new("Audio", Kind::Audio),
    Entry::new("Fader", Kind::Control),
    Entry::set("Live color", Kind::Control, &[("kind", "color")]),
    Entry::new("Button", Kind::Button),
    Entry::new("Curve", Kind::Curve),
    Entry::set("Curve › Vector", Kind::Curve, &[("kind", "vector")]),
    Entry::set("Curve › Color", Kind::Curve, &[("kind", "color")]),
    Entry::new("Mask", Kind::Mask),
    Entry::new("Math", Kind::Math),
    Entry::set("Math › Add", Kind::Math, &[("op", "+")]),
    Entry::set("Math › Subtract", Kind::Math, &[("op", "-")]),
    Entry::set("Math › Max", Kind::Math, &[("op", "max")]),
    Entry::set("Math › Min", Kind::Math, &[("op", "min")]),
    Entry::new("Value", Kind::Value),
    Entry::new("Mirror", Kind::Mirror),
    Entry::new("Shuffle", Kind::Shuffle),
    Entry::new("Group", Kind::Group),
    Entry::new("Split", Kind::Split),
];

/// What is open: where, the typed query, and the rows it shows.
pub(crate) struct Adding {
    /// Window points: where the menu hangs, and where the node lands.
    pub at: Pt,
    pub search: TextInput,
    pub list: Picker<Entry>,
}

impl Adding {
    fn new(at: Pt) -> Self {
        let mut search = TextInput::search(PLACEHOLDER);
        search.focus();
        let mut list = Picker::new(Entry::matches);
        list.set_rows(CATALOG.to_vec());
        Self { at, search, list }
    }

    /// The nearest matches first, each rank in catalog order.
    fn refilter(&mut self) {
        let query = self.search.text().trim().to_owned();
        if query == self.list.query() {
            return;
        }
        let mut rows = CATALOG.to_vec();
        rows.sort_by_key(|entry| entry.rank(&query));
        self.list.set_rows(rows);
        self.list.set_query(query);
    }
}

pub(crate) fn open(host: &HostRef, s: &mut Luma, at: Pt) {
    if let Some(canvas) = canvas_of(host, s) {
        canvas.card_menu = None;
        canvas.port_menu = None;
        canvas.adding = Some(Adding::new(at));
    }
}

fn close(host: &HostRef, s: &mut Luma, tx: &mut Tx) {
    if let Some(canvas) = canvas_of(host, s) {
        canvas.adding = None;
    }
    tx.focus(CANVAS_KEY, false);
}

/// The node waits as a draft where the menu opened until its output is
/// wired: the graph holds only what the output reaches.
fn choose(host: &HostRef, s: &mut Luma, index: usize, tx: &mut Tx) {
    let Some(canvas) = canvas_of(host, s) else {
        return;
    };
    let Some(adding) = canvas.adding.take() else {
        return;
    };
    let Some(entry) = adding.list.get(index).cloned() else {
        return;
    };
    let at = canvas.world(adding.at);
    canvas.drafts.push(Draft {
        kind: entry.kind,
        settings: entry.settings,
        at: Pt::new(at.x.round(), at.y.round()),
    });
    canvas.selected.clear();
    tx.focus(CANVAS_KEY, false);
}

fn adding_of<'a>(host: &HostRef, s: &'a mut Luma) -> Option<&'a mut Adding> {
    canvas_of(host, s)?.adding.as_mut()
}

fn row_key(index: usize) -> String {
    format!("{ID}/row/{index}")
}

fn step(host: &HostRef, s: &mut Luma, by: isize, tx: &mut Tx) {
    if let Some(at) = adding_of(host, s).and_then(|adding| adding.list.step(by)) {
        tx.scroll_into_view(row_key(at));
    }
}

fn on_key(host: &HostRef, s: &mut Luma, event: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(adding) = adding_of(host, s) else {
        return false;
    };
    match Nav::of(event, adding.search.is_empty()) {
        Some(Nav::Dismiss) => close(host, s, tx),
        Some(Nav::Step(by)) => step(host, s, by, tx),
        Some(Nav::Open | Nav::Submit) => {
            let at = adding.list.cursor();
            choose(host, s, at, tx);
        }
        Some(Nav::Back) | None => return false,
    }
    true
}

pub(crate) fn view(host: &HostRef, adding: &Adding) -> El {
    let shown: Vec<El> = adding
        .list
        .shown()
        .enumerate()
        .map(|(index, entry)| entry_row(host, entry, index, index == adding.list.cursor()))
        .collect();
    let count = shown.len();
    let body = if count == 0 {
        let message = format!("No node matches “{}”", adding.list.query().trim());
        col()
            .h(ROW_H + 2. * INSET)
            .px(12.)
            .justify_center()
            .child(
                text(message.clone())
                    .font(fonts::sans(12., fonts::REGULAR))
                    .color(ladder::muted_foreground()),
            )
            .agent_node(Role::Text, message)
    } else {
        let tall = count.min(ROWS) as f32;
        col()
            .h(tall * ROW_H + (tall - 1.) * ROW_GAP + 2. * INSET)
            .child(
                col()
                    .key(LIST_KEY)
                    .w_full()
                    .h_full()
                    .padding(INSET)
                    .gap(ROW_GAP)
                    .scroll(ScrollSpec::default())
                    .children(shown),
            )
    };
    let card = col()
        .w(WIDTH)
        .child(search_row(host, adding))
        .child(body.fill(glass::ink(0.02)))
        .agent_node(Role::Card, "Add node menu");
    let closer = host.clone();
    float::anchored_at(
        ID,
        (adding.at.x, adding.at.y),
        Dismiss::on_press_out(move |s: &mut Luma, tx: &mut Tx| close(&closer, s, tx)),
        card,
    )
}

fn search_row(host: &HostRef, adding: &Adding) -> El {
    let (lens, keys, edits) = (host.clone(), host.clone(), host.clone());
    let query = adding.search.text().to_owned();
    let field = adding
        .search
        .view(move |s: &mut Luma| {
            let sheet = crate::sheet_of(&lens, s);
            match sheet.canvas.adding.as_mut() {
                Some(adding) => &mut adding.search,
                None => &mut sheet.spares.name,
            }
        })
        .key(SEARCH_KEY)
        .on_key(move |s: &mut Luma, event: &KeyEvent, tx: &mut Tx| on_key(&keys, s, event, tx))
        .on_event(move |s: &mut Luma, event, tx: &mut Tx| {
            if event != text_input::Event::Edited {
                return;
            }
            if let Some(adding) = adding_of(&edits, s) {
                adding.refilter();
                tx.scroll_to_instant(LIST_KEY, 0., 0.);
            }
        })
        .build();
    row()
        .items_center()
        .gap(8.)
        .h(SEARCH_H)
        .px(12.)
        .border_b(1., glass::hairline(0.08))
        .child(IconName::Search.el(14.).color(ladder::muted_foreground()))
        .child(el().grow(1.).min_w(0.).child(field))
        .child(
            text("Esc")
                .font(fonts::mono(11., fonts::REGULAR))
                .color(ladder::muted_foreground()),
        )
        .agent_node_with(
            Role::Input,
            if query.is_empty() {
                PLACEHOLDER.to_owned()
            } else {
                query
            },
            NodeFlags::focused(adding.search.is_focused()),
        )
}

fn entry_row(host: &HostRef, entry: &Entry, index: usize, active: bool) -> El {
    let (hover, press) = (host.clone(), host.clone());
    let label = entry.label;
    float::menu_row(RowState::of(false, active), row_key(index))
        .h(ROW_H)
        .w_full()
        .gap(10.)
        .child(
            el().size(9., 9.)
                .radius(2.5)
                .fill(ladder::signal(entry.signal())),
        )
        .child(
            text(entry.label)
                .font(fonts::sans(13., fonts::REGULAR))
                .color(ladder::foreground())
                .grow(1.)
                .min_w(0.)
                .truncate(),
        )
        .child(
            text(entry.family())
                .font(fonts::mono(11., fonts::REGULAR))
                .color(ladder::muted_foreground())
                .agent_node(Role::Text, entry.family()),
        )
        .on_hover(move |s: &mut Luma| {
            if let Some(adding) = adding_of(&hover, s) {
                let _ = adding.list.seek(|shown| shown.label == label);
            }
        })
        .on_press_tx(move |s: &mut Luma, tx: &mut Tx| choose(&press, s, index, tx))
        .agent_node(Role::Button, entry.label)
}

/// Every kind the menu offers, for a check that none is missing.
#[cfg(test)]
pub(crate) fn kinds() -> std::collections::BTreeSet<Kind> {
    CATALOG.iter().map(|entry| entry.kind).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(query: &str) -> Vec<&'static str> {
        let mut adding = Adding::new(Pt::default());
        adding.search.set_text(query);
        adding.refilter();
        adding.list.shown().map(|entry| entry.label).collect()
    }

    #[test]
    fn every_kind_but_the_outputs_is_offered() {
        let missing: Vec<Kind> = Kind::ALL
            .into_iter()
            .filter(|kind| !kind.is_output() && !kinds().contains(kind))
            .collect();
        assert!(missing.is_empty(), "{missing:?}");
    }

    #[test]
    fn a_query_matches_word_starts_nearest_first() {
        let math = shown("ma");
        assert_eq!(math.first(), Some(&"Mask"));
        assert!(math.contains(&"Math › Add"));
        assert!(!math.contains(&"Time"));
        assert_eq!(shown("add"), ["Math › Add"]);
        assert!(
            shown("points").contains(&"Mirror"),
            "a family finds its kinds"
        );
        assert!(shown("zzz").is_empty());
    }
}
