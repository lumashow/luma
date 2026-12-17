use luma_core::Luma;
use luma_core::library::SourceTrack;
use luma_lib::models::tracks::TrackBrowserRow;
use luma_ui::float::{self, RowState};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{glass, ladder};
use rune::{El, Tx, col, el, row};

use super::ART_SIZE;

/// The virtual list estimates on it, so this
/// is a layout fact rather than a style choice.
pub(super) const ROW_HEIGHT: f32 = 44.0;

/// `selectable` adds the leading check glyph that makes a
/// multi-select list say so before anything is selected — without it, a
/// selected row and a merely-highlighted row differ only by a fill the user
/// has no reason to read as "chosen".
pub(super) fn track_row(
    s: &Luma,
    state: RowState,
    key: &str,
    art: Option<&str>,
    title: &str,
    subtitle: Option<&str>,
    selectable: bool,
) -> El {
    // The same square whether or not there is art to put in it, so a list
    // where only some tracks have covers keeps one left edge.
    row_shell(state, key, selectable)
        .child(s.songs.cover(art, ART_SIZE, true))
        .child(float::row_text(title.to_string(), subtitle))
}

pub(super) fn row_shell(state: RowState, key: &str, selectable: bool) -> El {
    let row = float::menu_row_on(float::Surface::Dialog, state, key.to_string())
        .h(ROW_HEIGHT)
        .w_full();
    if !selectable {
        return row;
    }
    let checked = state == RowState::Selected;
    let mut check = el()
        .size(15.0, 15.0)
        .center()
        .radius(luma_ui::radius::CHIP)
        .border(1.0, glass::hairline(if checked { 0.0 } else { 0.18 }));
    if checked {
        check = check
            .fill(glass::ink(0.92))
            .child(IconName::Check.el(11.0).color(ladder::background()));
    }
    row.child(check)
}

/// Named, like
/// [`loading_body`], because "empty" is a state a driver has to be able to
/// tell apart from "still loading".
pub(super) fn empty_body(message: &'static str) -> El {
    float::viewport()
        .child(float::list().child(float::empty_row(message).agent_node(Role::Text, message)))
}

/// The skeleton is a paint, but the
/// *state* still has to be nameable: a driver has no way to tell "loading"
/// from "empty" by looking at grey bars, so the label rides along.
pub(super) fn loading_body(key: &'static str, label: &'static str) -> El {
    float::viewport().child(
        float::list().child(
            float::skeleton_rows(6)
                .key(key)
                .agent_node(Role::Text, label),
        ),
    )
}

/// `other` is another way on, beside Retry.
pub(super) fn retry_body(
    message: String,
    retry: fn(&mut Luma, &mut Tx),
    other: Option<El>,
) -> El {
    float::viewport().child(
        float::list().child(
            col()
                .gap(6.0)
                .px(14.0)
                .py(10.0)
                .child(luma_ui::notice::line(message))
                .child(
                    row()
                        .gap(6.0)
                        .child(
                            float::btn("Retry", "library/add-tracks-retry")
                                .on_press_tx(retry)
                                .agent_node(Role::Button, "Retry"),
                        )
                        .children(other),
                ),
        ),
    )
}

pub(super) fn track_title(track: &TrackBrowserRow) -> String {
    track
        .title
        .clone()
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| {
            std::path::Path::new(&track.file_path)
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or("Untitled")
                .to_string()
        })
}

pub(super) fn source_title(track: &SourceTrack) -> String {
    track
        .title
        .clone()
        .or_else(|| track.filename.clone())
        .unwrap_or_else(|| "Untitled".to_string())
}
