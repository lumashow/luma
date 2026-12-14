use luma_core::Luma;
use luma_core::shell::AreaOverlay;
use luma_lib::agent::{History, HistoryHit, ThreadEntry};
use luma_ui::dialog::morph::{self, MorphSize};
use luma_ui::float::{self, Nav, Picker, RowState};
use luma_ui::icons::IconName;
use luma_ui::ladder;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::{self, TextInput};
use rune::{Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::{chat, chat_mut, front_key, panel};

const CARD_SIZE: MorphSize = MorphSize::new(680.0, 460.0);
const THREAD_ROW_HEIGHT: f32 = 46.0;
const HIT_ROW_HEIGHT: f32 = 28.0;
const SEARCH_KEY: &str = "chat/history/search";

enum Row {
    Thread(usize),
    Hit { hit: HistoryHit, first: bool },
}

impl Row {
    fn entry(&self) -> usize {
        match self {
            Row::Thread(at) => *at,
            Row::Hit { hit, .. } => hit.entry,
        }
    }
}

pub struct ChatHistory {
    /// Which read is current, so a refresh's older answer cannot land over a
    /// newer one.
    generation: u64,
    history: Option<History>,
    picker: Picker<Row>,
    load_failed: bool,
    search: TextInput,
}

impl ChatHistory {
    fn loading(generation: u64) -> Self {
        Self {
            generation,
            history: None,
            picker: Picker::new(|_, _| true),
            load_failed: false,
            search: TextInput::search("Search chats…"),
        }
    }

    fn rebuild_rows(&mut self) {
        let Some(history) = &self.history else {
            return;
        };
        let query = self.picker.query().trim();
        let rows: Vec<Row> = if query.is_empty() {
            (0..history.entries().len()).map(Row::Thread).collect()
        } else {
            let mut last = None;
            history
                .search(query)
                .into_iter()
                .map(|hit| {
                    let first = last != Some(hit.entry);
                    last = Some(hit.entry);
                    Row::Hit { hit, first }
                })
                .collect()
        };
        self.picker.set_rows(rows);
    }

    fn entry(&self, row: &Row) -> &ThreadEntry {
        &self
            .history
            .as_ref()
            .expect("rows exist only once the history has loaded")
            .entries()[row.entry()]
    }
}

fn state(s: &Luma) -> Option<&ChatHistory> {
    chat(s).history.as_ref()
}

fn state_mut(s: &mut Luma) -> Option<&mut ChatHistory> {
    chat_mut(s).history.as_mut()
}

/// The history button lives on a body's chat, so a body is in front whenever
/// this runs.
pub(crate) fn show(s: &mut Luma, tx: &mut Tx) {
    if front_key(s).is_none() {
        return;
    }
    let generation = chat(s)
        .history
        .as_ref()
        .map_or(0, |state| state.generation)
        .wrapping_add(1);
    chat_mut(s).history = Some(ChatHistory::loading(generation));
    s.open_overlay(AreaOverlay {
        context: luma_core::keymap::context::CHAT_HISTORY,
        view,
        dismiss: Some(dismiss),
    });
    tx.focus(SEARCH_KEY, false);
    read(s, generation);
}

fn dismiss(s: &mut Luma, _tx: &mut Tx) {
    chat_mut(s).history = None;
    s.shell.overlay = None;
}

/// Read the list again: rows arrived from another device.
pub(crate) fn refresh(s: &mut Luma) {
    let Some(state) = state_mut(s) else {
        return;
    };
    state.generation = state.generation.wrapping_add(1);
    let generation = state.generation;
    read(s, generation);
}

fn read(s: &mut Luma, generation: u64) {
    let Some(key) = front_key(s) else {
        return;
    };
    let (Some(p), crate::PanelKey::Body(target)) = (panel(s, &key), &key) else {
        return;
    };
    let pending = p.agent.history(crate::scope(target));
    s.spawn(pending, move |s, listed, _| {
        let Some(state) = state_mut(s) else {
            return;
        };
        if state.generation != generation {
            return;
        }
        match listed {
            Ok(history) => {
                state.history = Some(history);
                state.load_failed = false;
                state.rebuild_rows();
            }
            Err(error) => {
                log::warn!("Could not load the chats: {error}");
                state.load_failed = true;
                state.history = Some(History::default());
            }
        }
    });
}

fn query_changed(s: &mut Luma) {
    let Some(state) = state_mut(s) else {
        return;
    };
    let query = state.search.text().to_string();
    if state.picker.query() == query {
        return;
    }
    state.picker.set_query(query);
    state.rebuild_rows();
}

fn open_current(s: &mut Luma, tx: &mut Tx) {
    let id = state(s).and_then(|state| {
        state
            .picker
            .current()
            .map(|row| state.entry(row).thread.id.clone())
    });
    if let Some(id) = id {
        open(s, &id, tx);
    }
}

fn open(s: &mut Luma, thread: &str, tx: &mut Tx) {
    if let Some(key) = front_key(s) {
        crate::panel::open_thread(s, &key, thread);
    }
    s.dismiss_overlay(tx);
}

fn on_key(s: &mut Luma, event: &rune::KeyEvent, tx: &mut Tx) -> bool {
    let Some(state) = state_mut(s) else {
        return false;
    };
    match Nav::of(event, state.search.is_empty()) {
        Some(Nav::Step(delta)) => {
            state.picker.step(delta);
            true
        }
        Some(Nav::Open) => {
            open_current(s, tx);
            true
        }
        _ => false,
    }
}

pub(crate) fn view(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let Some(state) = state(s) else {
        return el();
    };
    morph::fixed_card(
        "Chat history dialog",
        CARD_SIZE,
        col()
            .w_full()
            .h_full()
            .child(header(state))
            .child(col().grow(1.0).min_h(0.0).child(list(s, state)))
            .child(footer()),
    )
}

fn header(state: &ChatHistory) -> El {
    let value = state.picker.query();
    let label = if value.is_empty() {
        "Search chats…".to_string()
    } else {
        value.to_string()
    };
    let field = state
        .search
        .view(|s: &mut Luma| {
            &mut chat_mut(s)
                .history
                .get_or_insert_with(|| ChatHistory::loading(0))
                .search
        })
        .key(SEARCH_KEY)
        .on_key(on_key)
        .on_event(|s: &mut Luma, event, _| {
            if event == text_input::Event::Edited {
                query_changed(s);
            }
        })
        .build();
    float::header_band()
        .child(
            el().grow(1.0)
                .min_w(0.0)
                .child(field)
                .agent_node(Role::Input, label),
        )
        .child(
            float::key_cap_pressable(float::key_cap().child(float::cap_text("esc")))
                .key("chat/history/close")
                .focusable(true)
                .on_press_tx(|s: &mut Luma, tx| {
                    s.dismiss_overlay(tx);
                })
                .agent_node(Role::Button, "Close"),
        )
}

fn footer() -> El {
    float::footer_band()
        .child(float::key_hint_pair(
            IconName::ArrowUp,
            IconName::ArrowDown,
            "Navigate",
        ))
        .child(float::key_hint(IconName::ArrowRight, "Open"))
        .child(el().grow(1.0))
}

fn list(s: &Luma, state: &ChatHistory) -> El {
    if state.load_failed {
        return float::viewport()
            .child(float::list().child(float::empty_row("Could not load the chats")));
    }
    let Some(history) = &state.history else {
        return float::viewport().child(
            float::list().child(
                float::skeleton_rows(5)
                    // Named, or a driver cannot tell a still-loading list from
                    // an empty one.
                    .agent_node(Role::Text, "Loading chats…"),
            ),
        );
    };
    if state.picker.is_empty() {
        let message = if history.is_empty() {
            "No chats yet"
        } else {
            "No matches"
        };
        return float::viewport()
            .child(float::list().child(float::empty_row(message).agent_node(Role::Text, message)));
    }
    // Every result is built so keyboard traversal can reach off-screen rows.
    let mut rows = float::list()
        .key("chat/history/list")
        .scroll(ScrollSpec::default());
    for (index, item) in state.picker.shown().enumerate() {
        let entry = state.entry(item);
        let cursor = index == state.picker.cursor();
        rows = rows.child(match item {
            Row::Thread(_) => {
                let running = chat(s).running.is_running(&entry.thread.id);
                thread_row(entry, cursor, running)
            }
            Row::Hit { hit, first } => hit_row(entry, hit, index, *first, cursor),
        });
    }
    float::viewport().child(rows)
}

fn pressable(entry: &ThreadEntry, key: String, cursor: bool) -> El {
    let id = entry.thread.id.clone();
    float::menu_row(RowState::of(false, cursor), format!("chat/history/{key}"))
        .focusable(true)
        .w_full()
        .px(10.0)
        .gap(12.0)
        .items_center()
        .on_press_tx(move |s: &mut Luma, tx| open(s, &id, tx))
}

fn age(entry: &ThreadEntry) -> El {
    text(relative_age(&entry.thread.updated_at))
        .font(luma_ui::fonts::sans(11.0, luma_ui::fonts::REGULAR))
        .color(ladder::muted_foreground())
}

fn thread_row(entry: &ThreadEntry, cursor: bool, running: bool) -> El {
    let headline = entry.headline();
    let mut column = col().grow(1.0).shrink().min_w(0.0).gap(2.0).child(
        text(headline.clone())
            .font(luma_ui::fonts::sans(14.0, luma_ui::fonts::MEDIUM))
            .color(ladder::foreground())
            .truncate(),
    );
    if let Some(latest) = entry.latest.clone() {
        column = column.child(
            text(latest)
                .font(luma_ui::fonts::sans(12.0, luma_ui::fonts::REGULAR))
                .color(ladder::muted_foreground())
                .truncate(),
        );
    }
    let mut line = pressable(entry, entry.thread.id.clone(), cursor)
        .h(THREAD_ROW_HEIGHT)
        .child(column);
    if running {
        line = line.child(crate::working::spinner().agent_node(Role::Text, "Running"));
    }
    line.child(age(entry)).agent_node(Role::Card, headline)
}

fn hit_row(entry: &ThreadEntry, hit: &HistoryHit, ordinal: usize, first: bool, cursor: bool) -> El {
    let style = luma_ui::fonts::sans(13.0, luma_ui::fonts::REGULAR);
    let before = hit.excerpt[..hit.span.start].to_string();
    let matched = hit.excerpt[hit.span.clone()].to_string();
    let after = hit.excerpt[hit.span.end..].to_string();
    let mut column = col();
    if first {
        column = column.child(
            float::section_heading(format!(
                "{} · {}",
                relative_age(&entry.thread.updated_at),
                entry.headline()
            ))
            .pt(6.0),
        );
    }
    column.child(
        pressable(entry, format!("hit-{ordinal}"), cursor)
            .h(HIT_ROW_HEIGHT)
            .child(
                row()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .child(
                        text(before)
                            .font(style.clone())
                            .color(ladder::muted_foreground()),
                    )
                    .child(
                        text(matched)
                            .font(luma_ui::fonts::sans(13.0, luma_ui::fonts::BOLD))
                            .color(ladder::foreground()),
                    )
                    .child(
                        text(after)
                            .font(style)
                            .color(ladder::muted_foreground())
                            .truncate()
                            .shrink(),
                    ),
            )
            .agent_node(Role::Card, hit.excerpt.clone()),
    )
}

fn relative_age(timestamp: &str) -> String {
    let Some(then) = parse_utc(timestamp) else {
        return local_date(timestamp);
    };
    let elapsed = chrono::Utc::now().signed_duration_since(then);
    let minutes = elapsed.num_minutes().max(0);
    let hours = minutes / 60;
    let days = hours / 24;
    if minutes < 1 {
        "now".into()
    } else if hours < 1 {
        format!("{minutes}m")
    } else if days < 1 {
        format!("{hours}h")
    } else if days < 14 {
        format!("{days}d")
    } else if days < 60 {
        format!("{}w", days / 7)
    } else if days < 365 {
        format!("{}mo", days / 30)
    } else {
        format!("{}y", days / 365)
    }
}

/// Rows written by the app carry RFC 3339; rows whose column took SQLite's
/// `CURRENT_TIMESTAMP` default carry `YYYY-MM-DD HH:MM:SS`, which is UTC with
/// the offset left off.
fn parse_utc(timestamp: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::TimeZone as _;
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(timestamp) {
        return Some(parsed.with_timezone(&chrono::Utc));
    }
    let naive = chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H:%M:%S").ok()?;
    chrono::Utc.from_local_datetime(&naive).single()
}

fn local_date(timestamp: &str) -> String {
    let date = timestamp.get(..10).unwrap_or(timestamp);
    let mut parts = date.split('-');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(year), Some(month), Some(day)) if year.len() == 4 => format!(
            "{}/{}/{year}",
            month.trim_start_matches('0'),
            day.trim_start_matches('0')
        ),
        _ => date.to_string(),
    }
}
