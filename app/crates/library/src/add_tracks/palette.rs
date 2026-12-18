use luma_core::Luma;
use luma_core::keymap::{Action, SHORTCUTS};
use luma_lib::models::tracks::TrackImportPhase;
use luma_ui::float::{self, Dismiss, RowState};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::shortcut::{self, Keystroke};
use luma_ui::text_input::{Event as FieldEvent, TextInput};
use luma_ui::{fonts, ladder};
use rune::{El, col, el, row, text};

use super::deck_sources::ConnectLegend;
use super::import::TrackImportActivity;
use super::{AddTracks, ImportChoice, Purpose, Route, SUBMIT_KEY};
use crate::library_mut;

/// The body is handed no height: it takes whatever the card has left, which is
/// what keeps a loading, empty or filtered list from resizing the dialog.
pub(super) fn palette(
    s: &Luma,
    state: &AddTracks,
    activity: Option<&TrackImportActivity>,
    route: Route,
    connect: Option<ConnectLegend>,
    body: El,
) -> El {
    let chord = import_keys(s);
    col()
        .w_full()
        .h_full()
        .clip_rounded(0.0)
        .child(header(state, activity, route, chord.clone()))
        .child(row().grow(1.0).min_h(0.0).w_full().child(body))
        .child(footer(state, activity, route, connect, chord))
}

fn import_keys(s: &Luma) -> Option<String> {
    let shortcut = SHORTCUTS
        .iter()
        .find(|row| row.action == Action::ImportTracks)?;
    let keys = s
        .shell
        .shortcuts
        .value()
        .get(shortcut.id)
        .and_then(|keys| keys.first().cloned())
        .or_else(|| shortcut.keys.first().map(|key| (*key).to_string()))?;
    Keystroke::parse(&keys).map(|stroke| shortcut::binding_text(&[stroke]))
}

fn header(
    state: &AddTracks,
    activity: Option<&TrackImportActivity>,
    route: Route,
    chord: Option<String>,
) -> El {
    let mut band = float::header_band();

    // Back sits where ← would take you, at the leading edge.
    if state.parent(route).is_some() {
        band = band.child(
            float::key_cap_pressable(float::key_cap())
                .key("library/add-tracks-back")
                .on_press_tx(move |s: &mut Luma, tx| super::navigation::back(s, route, tx))
                .child(
                    IconName::ArrowLeft
                        .el(luma_ui::rpx(12.5))
                        .color(ladder::foreground_alpha(0.70)),
                )
                .agent_node(Role::Button, "Back"),
        );
    }

    band = band.child(filter_field(state, activity, route));

    if let Some(chip) = submit_chip(state, route, chord) {
        band = band.child(chip);
    }

    band.child(
        float::key_cap_pressable(float::key_cap())
            .key("library/add-tracks-close")
            .on_press_tx(super::close)
            .child(float::cap_text("esc"))
            .agent_node(Role::Button, "Close"),
    )
}

/// The lens has to hand
/// back a field even in the frame after the dialog closed, so it falls back
/// to an orphan that nothing reads.
#[derive(Clone, Copy)]
enum Filter {
    Browser,
    Source,
    Sources,
}

fn field_of(s: &mut Luma, filter: Filter) -> &mut TextInput {
    let tracks = library_mut(s);
    match tracks.dialog.as_mut() {
        Some(state) => match filter {
            Filter::Browser => &mut state.browser_filter,
            Filter::Source => &mut state.source_filter,
            Filter::Sources => &mut state.sources_filter,
        },
        None => &mut tracks.orphan_field,
    }
}

fn filter_field(state: &AddTracks, activity: Option<&TrackImportActivity>, route: Route) -> El {
    let slot = el().grow(1.0).min_w(0.0).shrink();
    let title = |title: String| {
        slot.clone()
            .child(
                text(title.clone())
                    .font(fonts::sans(luma_ui::rpx(14.0), fonts::MEDIUM))
                    .color(ladder::foreground())
                    .truncate(),
            )
            .agent_node(Role::Text, title)
    };
    let (filter, field) = match route {
        Route::Progress => {
            return title(activity.map_or_else(
                || "No import running".to_string(),
                TrackImportActivity::summary,
            ));
        }
        Route::Connect(kind) => return title(kind.label().to_string()),
        Route::TrackBrowser => (Filter::Browser, &state.browser_filter),
        Route::SourceLibrary => (Filter::Source, &state.source_filter),
        Route::Sources => (Filter::Sources, &state.sources_filter),
    };
    let (key, placeholder) = match filter {
        Filter::Browser => ("library/add-tracks-filter", "Search all tracks…"),
        Filter::Source => ("library/add-tracks-source-filter", "Search source…"),
        Filter::Sources => ("library/add-tracks-sources-filter", "Search sources…"),
    };
    slot.child(
        field
            .view(move |s: &mut Luma| field_of(s, filter))
            .key(key)
            .on_key(|s: &mut Luma, event, tx| super::navigation::key(s, event, tx))
            .on_event(move |s: &mut Luma, event, tx| {
                if event == FieldEvent::Edited {
                    match filter {
                        Filter::Browser => super::browser::add_tracks_filter_changed(s, tx),
                        Filter::Source => super::source::source_filter_changed(s, tx),
                        Filter::Sources => sources_filter_changed(s),
                    }
                }
            })
            .build(),
    )
    .agent_node(Role::Input, placeholder)
    .agent_focused(field.is_focused())
}

/// Put the cursor back on the first row: the one under it belonged to the
/// previous results.
fn sources_filter_changed(s: &mut Luma) {
    if let Some(state) = super::dialog_mut(s) {
        state.source_cursor = 0;
    }
}

fn submit_chip(state: &AddTracks, route: Route, chord: Option<String>) -> Option<El> {
    // Choosing a track to play imports nothing, and nor does adding a source.
    if matches!(state.purpose, Purpose::PlayVirtual | Purpose::AddSource) {
        return None;
    }
    let (label, enabled, node) = match route {
        Route::TrackBrowser => ("Import tracks".to_string(), true, "Import tracks"),
        Route::SourceLibrary => (
            if state.selected.is_empty() {
                "Import".to_string()
            } else {
                format!("Import {}", state.selected.len())
            },
            !state.selected.is_empty(),
            "Import selected",
        ),
        Route::Progress => ("Done".to_string(), true, "Done"),
        Route::Sources | Route::Connect(_) => return None,
    };
    let mut chip = float::btn_primary_chip().key(SUBMIT_KEY);
    if enabled {
        chip = chip
            .focusable(true)
            .on_press_tx(move |s: &mut Luma, tx| super::navigation::submit(s, route, tx));
    } else {
        chip = chip.opacity(float::INERT_OPACITY);
    }
    // The chord's keys rather than an icon: this chip's whole job is to say
    // "the chord in the legend below does this".
    if let Some(chord) = chord {
        chip = chip.child(float::primary_text(chord, 12.0).opacity(0.6));
    }
    if route == Route::TrackBrowser && state.source_menu {
        float::mount(source_menu());
    }
    Some(
        chip.child(float::primary_text(label, 12.0))
            .agent_node(Role::Button, node)
            .agent_disabled(!enabled),
    )
}

/// An actions menu, not a value picker: each row goes somewhere.
fn source_menu() -> El {
    let mut card = float::popover_card().w(248.0);
    for choice in ImportChoice::ALL {
        card = card.child(
            float::menu_row(RowState::Rest, choice.id())
                .on_press_tx(move |s: &mut Luma, tx| {
                    super::navigation::choose_import_source(s, choice, tx)
                })
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .shrink()
                        .gap(2.0)
                        .child(
                            text(choice.label())
                                .font(fonts::sans(13.0, fonts::REGULAR))
                                .color(ladder::foreground()),
                        )
                        .child(
                            text(choice.description())
                                .font(fonts::sans(11.0, fonts::REGULAR))
                                .color(ladder::muted_foreground())
                                .truncate(),
                        ),
                )
                .agent_node(Role::Row, choice.label()),
        );
    }
    float::anchored_below(
        "library/add-tracks-source-menu",
        SUBMIT_KEY,
        Dismiss::on_press_out(|s: &mut Luma, _tx| super::navigation::toggle_source_menu(s)),
        card,
    )
}

/// Import status lives *here* rather than in a band of its own: a
/// strip that appears and disappears mid-flow shifts everything under it, and
/// the footer is already reserved space on every route.
fn footer(
    state: &AddTracks,
    activity: Option<&TrackImportActivity>,
    route: Route,
    connect: Option<ConnectLegend>,
    chord: Option<String>,
) -> El {
    if route == Route::Sources {
        return float::nav_legend("Choose");
    }
    if let Some(legend) = connect {
        return float::footer_band()
            .child(float::key_hint(IconName::ArrowLeft, "Sources"))
            .children(
                legend
                    .keep
                    .map(|word| float::key_hint(IconName::Return, word)),
            )
            .child(el().grow(1.0).min_w(0.0))
            .children(legend.actions);
    }
    if route == Route::Progress {
        // The page is the progress, so the footer does not repeat it.
        return float::footer_band()
            .child(float::key_hint(IconName::ArrowLeft, "Add more"))
            .children(chord.map(|keys| shortcut::hint_of(keys, "Done")));
    }
    let picking = !matches!(state.purpose, Purpose::AddToVenue);
    let mut band = float::nav_legend(match route {
        Route::SourceLibrary => "Select",
        _ if picking => "Play",
        _ => "Open",
    });
    if route == Route::SourceLibrary {
        band = band.child(float::key_hint_text("space", "Preview"));
    }
    if !picking {
        band = band.children(chord.map(|keys| shortcut::hint_of(keys, "Import")));
    }
    band = band.child(el().grow(1.0).min_w(0.0));
    // A route's own failure is shown where its rows would have been, by
    // `retry_body` — the footer would be a second copy of the same sentence.
    // What lands here is import progress, which belongs to no list.
    if let Some(activity) = activity {
        band = band.child(import_line(activity));
    }
    band
}

fn import_line(activity: &TrackImportActivity) -> El {
    let phase = activity
        .progress
        .as_ref()
        .map(|progress| match progress.phase {
            TrackImportPhase::Importing => "importing",
            TrackImportPhase::Analyzing => "analyzing",
            TrackImportPhase::Complete => "complete",
        })
        .unwrap_or("importing");
    let phase_label = format!("Track import phase: {phase}");
    let small = |content: String| {
        text(content)
            .font(fonts::sans(10.5, fonts::REGULAR))
            .color(ladder::muted_foreground())
    };
    let mut line = row().items_center().gap(8.0).child(
        el().child(small(phase_label.clone()))
            .agent_node(Role::Chip, phase_label),
    );
    if let Some(progress) = &activity.progress {
        let count = format!(
            "Track import progress: {}/{}",
            progress.done, progress.total
        );
        line = line.child(
            el().child(small(count.clone()))
                .agent_node(Role::Text, count),
        );
    }
    if let Some(error) = &activity.error {
        line = line.child(
            el().max_w(200.0)
                .clip_rounded(0.0)
                .child(luma_ui::notice::line(error.clone())),
        );
    }
    line
}
