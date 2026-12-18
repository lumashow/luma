use std::borrow::Cow;
use std::rc::Rc;

use luma_core::Luma;
use luma_core::library::{SourceTrack, TrackImportRequest, TrackSource};
use luma_ui::float::{self, RowState};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{fonts, glass, ladder};
use rune::{
    Cursor, Drag, El, FileDialogOptions, GrowthSpec, Phase, ScrollSpec, Shape, Tx, canvas_with,
    col, el, row, text,
};

use super::rows::{empty_body, loading_body, retry_body, row_shell, source_title};
use super::{
    ART_SIZE, AddTracks, Route, SortKey, SourceFailure, SourceRowScope, dialog, dialog_mut,
};
use crate::library;

pub(super) fn choose_source(s: &mut Luma, engine: bool, tx: &mut Tx) {
    if !engine {
        read_source(s, TrackSource::Rekordbox, tx);
        return;
    }
    let engine_source = s.library.engine_dj_source();
    s.spawn(engine_source, |s, source, tx| match source {
        Ok(source) => read_source(s, source, tx),
        Err(error) => s.report_failure("Could not find the Engine DJ library", error),
    });
}

/// Open the source's page and fill it. The library is read before its tracks,
/// so one that is missing is asked for once.
fn read_source(s: &mut Luma, source: TrackSource, tx: &mut Tx) {
    let Some(state) = dialog_mut(s) else {
        return;
    };
    state.source_generation = state
        .source_generation
        .checked_add(1)
        .expect("source generation exhausted");
    state.source = Some(source.clone());
    state.source_library = None;
    state.playlists = Rc::from(Vec::new());
    state.set_source_rows(Vec::new());
    state.begin_source_row_read(SourceRowScope::All);
    state.request(Route::SourceLibrary, tx);
    let (instance, source_generation, row_generation) = (
        state.instance,
        state.source_generation,
        state.source_row_generation,
    );
    super::preview::reap_preview(s, tx);
    let library = s.library.source_library(source.clone());
    s.spawn(library, move |s, library, _tx| {
        let Some(state) = current(s, instance, source_generation) else {
            return;
        };
        match library {
            Ok(library) => state.source_library = Some(library),
            Err(error) => {
                state.fail_source(&error);
                return;
            }
        }
        let playlists = s.library.source_playlists(source.clone());
        s.spawn(playlists, move |s, playlists, _tx| {
            let Some(state) = current(s, instance, source_generation) else {
                return;
            };
            match playlists {
                Ok(playlists) => state.playlists = playlists.into(),
                Err(error) => state.fail_source(&error),
            }
        });
        let tracks = s.library.source_tracks(source);
        s.spawn(tracks, move |s, tracks, _tx| {
            apply_rows(s, instance, source_generation, row_generation, tracks);
        });
    });
}

/// The dialog, while it still shows the source the read was for.
fn current(s: &mut Luma, instance: u64, source_generation: u64) -> Option<&mut AddTracks> {
    dialog_mut(s)
        .filter(|state| state.instance == instance && state.source_generation == source_generation)
}

/// Read the Engine DJ library in a folder the person picks: it may be on
/// another drive.
fn choose_engine_folder(tx: &mut Tx) {
    let options = FileDialogOptions {
        title: "Choose your Engine Library folder".to_string(),
        ..FileDialogOptions::default()
    };
    tx.open_folder(options, |s: &mut Luma, result, tx| match result {
        Ok(Some(path)) => read_source(s, TrackSource::engine_dj_in(&path), tx),
        Ok(None) => {}
        Err(error) => s.report_failure("Could not open the folder picker", error),
    });
}

fn select_source_playlist(s: &mut Luma, playlist_id: Option<String>, tx: &mut Tx) {
    let Some(state) = dialog_mut(s) else {
        return;
    };
    let Some(source) = state.source.clone() else {
        return;
    };
    let (instance, source_generation) = (state.instance, state.source_generation);
    let row_generation = state.begin_source_row_read(match &playlist_id {
        Some(id) => SourceRowScope::Playlist(id.clone()),
        None => SourceRowScope::All,
    });
    // The scope that was just chosen replaces the filter, so the field has to
    // stop showing a query that is no longer being applied.
    state.source_active = 0;
    state.source_filter.set_text("");
    tx.scroll_to_y(SCROLL_KEY, 0.0);
    let pending = match playlist_id.as_deref() {
        None => futures_one(s.library.source_tracks(source)),
        Some(id) => futures_one(s.library.source_playlist_tracks(source, id)),
    };
    s.spawn(pending, move |s, result, _tx| {
        apply_rows(s, instance, source_generation, row_generation, result);
    });
}

type RowsResult = Result<Vec<SourceTrack>, luma_core::LibraryError>;

/// One boxed read, so the two shapes of track read share a call site.
fn futures_one(
    read: impl std::future::Future<Output = RowsResult> + Send + 'static,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = RowsResult> + Send>> {
    Box::pin(read)
}

fn apply_rows(
    s: &mut Luma,
    instance: u64,
    source_generation: u64,
    row_generation: u64,
    result: RowsResult,
) {
    let Some(state) = current(s, instance, source_generation)
        .filter(|state| state.source_row_generation == row_generation)
    else {
        return;
    };
    state.source_loaded = true;
    match result {
        Ok(rows) => state.set_source_rows(rows),
        Err(error) => state.fail_source(&error),
    }
}

/// The source library filters server-side, so an edit starts a fresh read
/// rather than narrowing what is already in hand.
pub(super) fn source_filter_changed(s: &mut Luma, tx: &mut Tx) {
    let Some(state) = dialog_mut(s) else {
        return;
    };
    let query = state.source_filter.text().to_string();
    // An edit that lands on the query already in force is not a new read:
    // emptying the filter while a playlist is chosen keeps that playlist,
    // not silently widening to every track in the source.
    if query == state.source_query() {
        return;
    }
    let Some(source) = state.source.clone() else {
        return;
    };
    let (instance, source_generation) = (state.instance, state.source_generation);
    state.source_active = 0;
    state.source_navigating = false;
    tx.scroll_to_y(SCROLL_KEY, 0.0);
    let row_generation = state.begin_source_row_read(if query.is_empty() {
        SourceRowScope::All
    } else {
        SourceRowScope::Search(query.clone())
    });
    let pending = if query.is_empty() {
        futures_one(s.library.source_tracks(source))
    } else {
        futures_one(s.library.search_source_tracks(source, &query))
    };
    s.spawn(pending, move |s, result, _tx| {
        apply_rows(s, instance, source_generation, row_generation, result);
    });
}

fn sort_source(s: &mut Luma, key: SortKey, tx: &mut Tx) {
    if let Some(state) = dialog_mut(s) {
        state.source_sort = state.source_sort.choose(key);
        state.resort_source();
        state.source_active = 0;
        tx.scroll_to_y(SCROLL_KEY, 0.0);
    }
}

pub(super) fn toggle_source_track(s: &mut Luma, track_id: &str) {
    if let Some(state) = dialog_mut(s)
        && !state.selected.remove(track_id)
    {
        state.selected.insert(track_id.to_string());
    }
}

pub(super) fn import_source_selection(s: &mut Luma, tx: &mut Tx) {
    if library(s)
        .import
        .as_ref()
        .is_some_and(|activity| activity.active)
    {
        return;
    }
    let Some(state) = dialog_mut(s) else {
        return;
    };
    let Some(source) = state.source.clone() else {
        return;
    };
    if state.selected.is_empty() {
        return;
    }
    let selected: Vec<String> = state.selected.iter().cloned().collect();
    state.source_failure = None;
    super::import::begin_track_import(
        s,
        TrackImportRequest::Source {
            source,
            track_ids: selected,
        },
        tx,
    );
}

const SCROLL_KEY: &str = "library/source-tracks-scroll";

pub(super) fn row_key(track_id: &str) -> String {
    format!("library/add-tracks-source-track-{track_id}")
}

pub(super) fn source_library(s: &Luma, state: &AddTracks) -> El {
    let list = if let Some(failure) = &state.source_failure {
        failed_library(state.source.as_ref(), failure)
    } else if !state.source_loaded {
        loading_body(
            "library/add-tracks-source-skeleton",
            "Loading source library…",
        )
    } else if state.source_rows.is_empty() {
        empty_body("No source tracks")
    } else {
        source_rows(s, state)
    };
    row()
        .w_full()
        .h_full()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .shrink()
                .h_full()
                .children(
                    (state.source_loaded && state.source_failure.is_none())
                        .then(|| sort_header(state)),
                )
                .child(list),
        )
        .child(source_rail(state))
}

fn failed_library(source: Option<&TrackSource>, failure: &SourceFailure) -> El {
    let message = match failure {
        SourceFailure::Missing(message) => message.clone(),
        SourceFailure::Unreadable => "Could not read this library".to_string(),
    };
    let choose = matches!(source, Some(TrackSource::EngineDj { .. }))
        .then(|| choose_folder_btn("library/add-tracks-engine-folder"));
    retry_body(
        message,
        |s: &mut Luma, tx: &mut Tx| {
            if let Some(source) = dialog(s).and_then(|state| state.source.clone()) {
                read_source(s, source, tx);
            }
        },
        choose,
    )
}

fn source_rows(s: &Luma, state: &AddTracks) -> El {
    let _ = s;
    float::viewport().child(
        col()
            .key(SCROLL_KEY)
            .w_full()
            .h_full()
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .px(8.0)
            .child(
                col()
                    .key("library/source-tracks")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        state.source_shown.len(),
                        super::rows::ROW_HEIGHT,
                        |s: &Luma, index| {
                            Cow::Owned(
                                dialog(s)
                                    .and_then(|state| {
                                        state
                                            .source_shown
                                            .get(index)
                                            .map(|&at| &state.source_rows[at])
                                    })
                                    .map_or_else(String::new, |track| row_key(&track.id)),
                            )
                        },
                        |s: &Luma, index| match dialog(s) {
                            Some(state) if index < state.source_shown.len() => {
                                source_row(s, state, index)
                            }
                            _ => el(),
                        },
                    )
                    .virtual_rows_version(state.version),
            ),
    )
}

fn source_row(s: &Luma, state: &AddTracks, index: usize) -> El {
    let position = state.source_shown[index];
    let track = &state.source_rows[position];
    let id = track.id.clone();
    let checked = state.selected.contains(&id);
    let title = source_title(track);
    let key = row_key(&id);
    // Asked for here, at layout, so only rows the list actually lays out —
    // the visible ones — are read.
    let cover = library(s).art.lookup(track);
    if cover.asked {
        super::art::pump_source_art(s);
    }
    let previewing = library(s)
        .preview
        .as_ref()
        .filter(|preview| preview.track_id == id);
    let subtitle = match previewing {
        Some(preview) => Some(scrub_line(preview)),
        None => track.artist.clone().map(float::row_subtitle),
    };
    let toggle = id.clone();
    row_shell(
        RowState::of(checked, index == state.source_active),
        &key,
        true,
    )
    .on_press(move |s: &mut Luma| toggle_source_track(s, &toggle))
    .child(column_text(NUMBER_WIDTH, format!("{}", position + 1)))
    .child(preview_art(cover.image, previewing, &key, &id, &title))
    .child(
        el().grow(1.0)
            .min_w(0.0)
            .shrink()
            .child(float::row_text_with(title.clone(), subtitle)),
    )
    .child(column_text(
        VALUE_WIDTH,
        track
            .bpm
            .filter(|bpm| bpm.is_finite() && *bpm > 0.0)
            .map(|bpm| format!("{bpm:.0}"))
            .unwrap_or_default(),
    ))
    .child(column_text(
        VALUE_WIDTH,
        track
            .duration_seconds
            .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
            .map(|seconds| clock(seconds as f32))
            .unwrap_or_default(),
    ))
    .agent_node(Role::Row, title)
}

/// The width of the leading `#` column: room for four digits.
const NUMBER_WIDTH: f32 = 28.0;
const VALUE_WIDTH: f32 = 40.0;

fn column_text(width: f32, content: String) -> El {
    row().w(luma_ui::rpx(width)).justify_end().child(
        text(content)
            .font(fonts::mono(luma_ui::rpx(11.0), fonts::REGULAR))
            .color(ladder::muted_foreground()),
    )
}

fn sort_header(state: &AddTracks) -> El {
    let sort = state.source_sort;
    let cell = |key: SortKey, label: &'static str, width: Option<f32>| {
        let chosen = sort.key == key;
        let ink = if chosen {
            ladder::foreground()
        } else {
            ladder::muted_foreground()
        };
        let mut cell = row()
            .key(format!("library/add-tracks-sort-{label}"))
            .items_center()
            .gap(luma_ui::rpx(2.0))
            .cursor(Cursor::Pointer)
            .hover_group()
            .on_press_tx(move |s: &mut Luma, tx| sort_source(s, key, tx))
            .child(
                text(label)
                    .font(fonts::sans(luma_ui::rpx(11.0), fonts::REGULAR))
                    .color(ink)
                    .group_opacity(1.0, 1.0),
            );
        if let Some(width) = width {
            cell = cell.w(luma_ui::rpx(width)).justify_end();
        }
        if chosen {
            let arrow = if sort.descending {
                IconName::ArrowDown
            } else {
                IconName::ArrowUp
            };
            cell = cell.child(arrow.el(luma_ui::rpx(10.0)).color(ink));
        }
        cell.agent_node(Role::Button, format!("Sort by {label}"))
    };
    row()
        .w_full()
        .items_center()
        .gap(luma_ui::rpx(10.0))
        .pt(luma_ui::rpx(8.0))
        .px(luma_ui::rpx(8.0 + float::ROW_INSET))
        // The rows' check box, then their cover, hold these places.
        .child(el().w(15.0))
        .child(cell(SortKey::Order, "#", Some(NUMBER_WIDTH)))
        .child(el().w(ART_SIZE))
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .gap(luma_ui::rpx(12.0))
                .child(cell(SortKey::Title, "Title", None))
                .child(cell(SortKey::Artist, "Artist", None)),
        )
        .child(cell(SortKey::Bpm, "BPM", Some(VALUE_WIDTH)))
        .child(cell(SortKey::Length, "Time", Some(VALUE_WIDTH)))
}

const ART_SCRIM: f32 = 0.45;
/// The playing row's scrim: lighter, because it stays up while the row plays
/// and should read as a state of the cover, not a cover over it.
const ART_SCRIM_ACTIVE: f32 = 0.32;
const ART_GLYPH: f32 = 13.0;

fn preview_art(
    cover: Option<rune::Pixels>,
    preview: Option<&super::SourcePreview>,
    key: &str,
    track_id: &str,
    title: &str,
) -> El {
    let playing = preview.is_some_and(|preview| preview.playing);
    let held = preview.is_some_and(|preview| !preview.failed);
    let loading = preview.is_some_and(|preview| preview.loaded.is_none() && !preview.failed);
    let label = if playing {
        format!("Pause preview of {title}")
    } else {
        format!("Play preview of {title}")
    };
    let glyph = if playing {
        IconName::Pause
    } else {
        IconName::Play
    };
    let scrim = if held { ART_SCRIM_ACTIVE } else { ART_SCRIM };
    let glyph_alpha = if loading { 0.55 } else { 0.95 };
    let overlay = el()
        .absolute(0.0, 0.0)
        .size(ART_SIZE, ART_SIZE)
        .center()
        .radius(luma_ui::radius::CHIP)
        .fill(glass::scrim(scrim))
        .group_opacity(if held { 1.0 } else { 0.0 }, 1.0)
        .child(glyph.el(ART_GLYPH).color(glass::ink(glyph_alpha)));
    let mut image = el()
        .absolute(0.0, 0.0)
        .size(ART_SIZE, ART_SIZE)
        .radius(luma_ui::radius::CHIP);
    if let Some(cover) = &cover {
        image = image
            .clip_rounded(luma_ui::radius::CHIP)
            .pixels_fit(cover, rune::SurfaceFit::Fill)
            .agent_node(Role::Text, format!("Cover of {title}"));
    }
    let track_id = track_id.to_string();
    let mut art = el()
        .key(format!("{key}-art"))
        .size(ART_SIZE, ART_SIZE)
        .radius(luma_ui::radius::CHIP)
        .fill(glass::wash(glass::WASH_SUBTLE))
        .hover_group()
        .cursor(Cursor::Pointer)
        // The cover plays; the row around it selects. Rune presses do not
        // bubble, so one press is one of the two.
        .on_press_tx(move |s: &mut Luma, tx| {
            focus_filter(s);
            super::preview::toggle_source_preview(s, &track_id, tx);
        });
    if held {
        art = art.border(1.0, glass::hairline(0.35));
    }
    art.child(image)
        .child(overlay)
        .agent_node(Role::Button, label)
}

/// A press on a cover or a scrub bar is a pointer gesture inside a
/// keyboard-first list: it hands focus back to the search field, or the
/// arrows and space would stop reaching the list the moment you clicked.
fn focus_filter(s: &mut Luma) {
    if let Some(state) = dialog_mut(s) {
        state.source_filter.focus();
    }
}

/// The scrub line's height: the subtitle's line, so a row does not change
/// height when it starts previewing.
const SCRUB_HEIGHT: f32 = 14.0;

fn scrub_line(preview: &super::SourcePreview) -> El {
    let line = row().h(SCRUB_HEIGHT).w_full().items_center().gap(6.0);
    let small = |content: String| {
        text(content)
            .font(fonts::sans(10.0, fonts::REGULAR).lh(SCRUB_HEIGHT))
            .color(ladder::muted_foreground())
    };
    if preview.failed {
        return line
            .child(small("Cannot play this track".into()).truncate())
            .agent_node(Role::Text, "Cannot play this track");
    }
    let Some(loaded) = &preview.loaded else {
        return line
            .child(small("Loading preview…".into()))
            .agent_node(Role::Text, "Loading preview");
    };
    let elapsed = clock(preview.position);
    let remaining = format!("-{}", clock(loaded.duration - preview.position));
    let label = format!("Preview position: {elapsed} of {}", clock(loaded.duration));
    let time = |content: String| {
        el().min_w(28.0).child(
            text(content)
                .font(fonts::mono(10.0, fonts::REGULAR).lh(SCRUB_HEIGHT))
                .color(ladder::muted_foreground()),
        )
    };
    line.child(time(elapsed))
        .child(
            scrub_bar(
                Rc::clone(&loaded.overview),
                preview.fraction(),
                loaded.duration,
            )
            .agent_node(Role::Slider, label),
        )
        .child(time(remaining))
}

/// `m:ss`, rounding down — a playhead at 9.99 s has not reached 0:10.
fn clock(seconds: f32) -> String {
    let seconds = seconds.max(0.0) as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn scrub_bar(overview: Rc<[f32]>, fraction: f32, duration: f32) -> El {
    let played = glass::ink(0.78);
    let ahead = glass::ink(0.22);
    let head = ladder::playhead();
    canvas_with(move |[width, height], _scale| {
        let width = width.max(1.0);
        let mut shape = Shape::new();
        if overview.is_empty() {
            let y = height / 2.0 - 1.0;
            shape = shape
                .rect([0.0, y, width, 2.0], ahead)
                .rect([0.0, y, width * fraction, 2.0], played);
        } else {
            let step = width / overview.len() as f32;
            let bar = (step - 1.0).max(1.0);
            for (index, peak) in overview.iter().enumerate() {
                let x = index as f32 * step;
                let h = (peak * height).clamp(1.0, height.max(1.0));
                let lit = (x + bar / 2.0) / width <= fraction;
                shape = shape.rect(
                    [x, (height - h) / 2.0, bar, h],
                    if lit { played } else { ahead },
                );
            }
        }
        shape.rect([width * fraction - 0.5, 0.0, 1.0, height], head)
    })
    .grow(1.0)
    .min_w(0.0)
    .h_full()
    .cursor(Cursor::Pointer)
    .on_drag(move |s: &mut Luma, drag: &mut Drag, _tx| {
        let seconds = (drag.x / drag.w.max(1.0)).clamp(0.0, 1.0) * duration;
        match drag.phase {
            Phase::Down => {
                focus_filter(s);
                super::preview::set_source_preview_scrubbing(s, true);
                super::preview::seek_source_preview(s, seconds);
            }
            Phase::Move => super::preview::seek_source_preview(s, seconds),
            Phase::Up => super::preview::set_source_preview_scrubbing(s, false),
        }
    })
}

fn source_rail(state: &AddTracks) -> El {
    let playlists = col()
        .key("library/add-tracks-source-rail")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .gap(luma_ui::rpx(2.0))
        .child(float::section_heading("Playlists"))
        .child(
            float::nav_row_on(
                float::Surface::Dialog,
                RowState::of(state.active_playlist().is_none(), false),
                "library/add-tracks-source-all",
            )
            .on_press_tx(|s: &mut Luma, tx| select_source_playlist(s, None, tx))
            .child(
                el().grow(1.0)
                    .min_w(0.0)
                    .shrink()
                    .child(float::nav_label("All tracks")),
            )
            .agent_node(Role::Row, "All tracks"),
        )
        .children(state.playlists.iter().map(|playlist| {
            let id = playlist.id.clone();
            let label = playlist.name.clone();
            let active = state.active_playlist() == Some(id.as_str());
            float::nav_row_on(
                float::Surface::Dialog,
                RowState::of(active, false),
                format!("library/add-tracks-playlist-{id}"),
            )
            .on_press_tx(move |s: &mut Luma, tx| select_source_playlist(s, Some(id.clone()), tx))
            .child(
                el().grow(1.0)
                    .min_w(0.0)
                    .shrink()
                    .child(float::nav_label(label.clone())),
            )
            .child(
                text(format!("{}", playlist.track_count))
                    .font(fonts::sans(11.0, fonts::REGULAR))
                    .color(ladder::muted_foreground()),
            )
            .agent_node(Role::Row, label)
        }));
    float::rail()
        .h_full()
        .child(playlists)
        .children(match &state.source {
            Some(TrackSource::EngineDj { library_path }) => Some(library_folder(library_path)),
            Some(TrackSource::Rekordbox) | None => None,
        })
}

/// Which library is listed, and the way to another: one may be in Music and
/// one on a drive.
fn library_folder(path: &str) -> El {
    col()
        .w_full()
        .items_start()
        .pt(luma_ui::rpx(8.0))
        .child(float::section_heading("Library folder"))
        .child(
            text(path.to_string())
                .wrap_anywhere()
                .w_full()
                .px(luma_ui::rpx(8.0))
                .pb(luma_ui::rpx(4.0))
                .font(fonts::sans(luma_ui::rpx(11.0), fonts::REGULAR))
                .color(ladder::muted_foreground())
                .agent_node(Role::Text, path.to_string()),
        )
        .child(choose_folder_btn("library/add-tracks-library-folder"))
}

fn choose_folder_btn(key: &'static str) -> El {
    float::btn("Choose folder…", key)
        .on_press_tx(|_: &mut Luma, tx: &mut Tx| choose_engine_folder(tx))
        .agent_node(Role::Button, "Choose folder…")
}
