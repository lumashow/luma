use std::borrow::Cow;

use luma_core::Luma;
use luma_lib::models::background::step_label;
use luma_ui::float::{self, RowState};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{fonts, glass, ladder};
use rune::{Color, El, GrowthSpec, ScrollSpec, col, el, row, text};

use super::import::{ItemStatus, TrackImportActivity};
use super::rows::{ROW_HEIGHT, empty_body, loading_body, track_row};
use crate::library;

struct ProgressRow {
    id: String,
    title: String,
    art: Option<String>,
    status: ItemStatus,
}

/// The rejected come first: they
/// are what needs a look, and a long list of good rows would otherwise bury
/// them.
fn progress_rows(activity: &TrackImportActivity) -> impl Iterator<Item = ProgressRow> + '_ {
    let rejected = activity
        .rejected
        .iter()
        .enumerate()
        .map(|(index, track)| ProgressRow {
            id: format!("rejected-{index}"),
            title: track.name.clone(),
            art: None,
            status: ItemStatus::Failed(track.reason.clone()),
        });
    rejected.chain(activity.items.iter().map(|item| ProgressRow {
        id: item.track_id.clone(),
        title: item.title.clone(),
        art: item.art.clone(),
        status: item.analysis.status(),
    }))
}

fn nth_row(s: &Luma, index: usize) -> Option<ProgressRow> {
    library(s)
        .import
        .as_ref()
        .and_then(|activity| progress_rows(activity).nth(index))
}

fn row_key(id: &str) -> String {
    format!("library/import-{id}")
}

pub(super) fn import_progress(s: &Luma, activity: Option<&TrackImportActivity>) -> El {
    let Some(activity) = activity else {
        return empty_body("No import running");
    };
    if activity.items.is_empty() && activity.rejected.is_empty() {
        if activity.active {
            return loading_body(
                "library/add-tracks-import-skeleton",
                "Copying tracks into the library…",
            );
        }
        let message = activity
            .error
            .clone()
            .unwrap_or_else(|| "Nothing was imported".to_string());
        return float::viewport()
            .child(float::list().child(el().padding(8.0).child(luma_ui::notice::line(message))));
    }
    let _ = s;
    let count = activity.rejected.len() + activity.items.len();
    float::viewport().child(
        col()
            .key("library/track-import-progress-scroll")
            .w_full()
            .h_full()
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .px(8.0)
            .child(
                col()
                    .key("library/track-import-progress")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        count,
                        ROW_HEIGHT,
                        |s: &Luma, index| {
                            Cow::Owned(
                                nth_row(s, index).map_or_else(String::new, |row| row_key(&row.id)),
                            )
                        },
                        |s: &Luma, index| match nth_row(s, index) {
                            Some(row) => progress_row(s, &row),
                            None => el(),
                        },
                    )
                    .virtual_rows_version(activity.version),
            ),
    )
}

fn progress_row(s: &Luma, row: &ProgressRow) -> El {
    let key = row_key(&row.id);
    let (label, subtitle) = import_status_words(&row.status);
    track_row(
        s,
        RowState::Rest,
        &key,
        row.art.as_deref(),
        &row.title,
        subtitle.as_deref(),
        false,
    )
    .child(import_status_mark(&row.status, &label))
    .agent_node(Role::Row, format!("{}: {label}", row.title))
}

/// The word is what the row's automation label carries, so a script reads
/// the same sentence a person does: `Analyzing · beats, stems (2 of 8)`.
fn import_status_words(status: &ItemStatus) -> (String, Option<String>) {
    match status {
        ItemStatus::Queued => ("Queued".to_string(), None),
        ItemStatus::Analyzing {
            running,
            settled,
            total,
        } => {
            let stages = running
                .iter()
                .map(|stage| step_label(stage))
                .collect::<Vec<_>>()
                .join(", ");
            let label = if stages.is_empty() {
                format!("Analyzing ({settled} of {total})")
            } else {
                format!("Analyzing · {stages} ({settled} of {total})")
            };
            let subtitle = (!stages.is_empty()).then(|| capitalized(&stages));
            (label, subtitle)
        }
        ItemStatus::Ready => ("Ready".to_string(), None),
        ItemStatus::Failed(reason) => ("Failed".to_string(), Some(reason.clone())),
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Width of the trailing status column, so the stage bar under a word has
/// one length on every row and rows that change state do not shift.
const STATUS_WIDTH: f32 = 96.0;
/// The stage bar's thickness: a hairline you can read a fill on.
const STATUS_BAR_HEIGHT: f32 = 3.0;

/// Stage-count rather
/// than a percentage because no stage reports fractional progress — a bar
/// that crept inside a stage would be inventing it.
fn import_status_mark(status: &ItemStatus, label: &str) -> El {
    let (word, color): (&str, Color) = match status {
        ItemStatus::Queued => ("Queued", ladder::muted_foreground()),
        ItemStatus::Analyzing { .. } => ("Analyzing", ladder::foreground_alpha(0.7)),
        ItemStatus::Ready => ("Ready", ladder::muted_foreground()),
        ItemStatus::Failed(_) => ("Failed", ladder::muted_foreground()),
    };
    let fraction = match status {
        ItemStatus::Analyzing { settled, total, .. } if *total > 0 => {
            Some(*settled as f32 / *total as f32)
        }
        _ => None,
    };
    let mut words = row().items_center().gap(5.0);
    if *status == ItemStatus::Ready {
        words = words.child(IconName::Check.el(11.0).color(color));
    }
    if matches!(status, ItemStatus::Failed(_)) {
        words = words.child(luma_ui::notice::mark());
    }
    words = words
        .child(
            text(word)
                .font(fonts::sans(11.0, fonts::REGULAR))
                .color(color),
        )
        .agent_node(Role::Text, format!("Import status: {label}"));
    col()
        .w(STATUS_WIDTH)
        .items_end()
        .gap(5.0)
        .child(words)
        .children(fraction.map(|fraction| {
            let fraction = fraction.clamp(0.0, 1.0);
            row()
                .w_full()
                .h(STATUS_BAR_HEIGHT)
                .radius(STATUS_BAR_HEIGHT / 2.0)
                .fill(glass::ink(0.08))
                .child(
                    el().h_full()
                        .w(STATUS_WIDTH * fraction)
                        .radius(STATUS_BAR_HEIGHT / 2.0)
                        .fill(glass::ink(0.55)),
                )
        }))
}

pub fn import_status(s: &Luma) -> Option<String> {
    let activity = library(s).import.as_ref()?;
    let failed = !activity.active && (activity.failed() > 0 || activity.error.is_some());
    if !activity.active && (!failed || activity.seen) {
        return None;
    }
    Some(activity.summary())
}
