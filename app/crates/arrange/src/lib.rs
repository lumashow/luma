//! The canvas keeps a fixed set of rounding rules: the 6px beat cull compares
//! against the last *drawn* beat, downbeats are de-duplicated at millisecond
//! precision, bar labels step by `ceil(80 / pixelsPerBar)` and clips are at
//! least 4px wide. A different rounding draws a slightly different timeline
//! for the same track, and no error shows it.
//!
//! Every gesture and every keyboard command edits [`Editor::clips`], the
//! working copy, and nothing else. A duplicate, a split, a region delete or a
//! paste each touch several clips at once, and the states they pass through on
//! the way are ones nobody asked for: fanned out into one call per clip they
//! would be observable, as one write of the whole score they are not. That one
//! write is also what makes undo cheap: an edit *is* a replacement of the whole
//! list, so its inverse is the list it replaced.
//!
//! A clip is named in the automation tree by its *pattern*, and the node's
//! bounds are its header bar rather than its drawn box: a script clicking the
//! centre of the drawn box would land in the clip's body, which does not answer
//! the pointer.

use std::collections::HashMap;

use luma_core::workspace::{Mode, Target};
use luma_core::{Action, Area, Event, Luma};
use rune::{Cx, El, Tx};

mod beat_grid;
mod canvas;
mod commands;
mod comment;
mod composite;
mod document;
mod editor;
mod fades;
mod grid_edit;
mod input;
mod insertion;
mod layout;
mod minimap;
mod navigation;
mod paint;
mod picker;
mod playback;
mod playback_clock;
mod preview;
mod score_switcher;
mod sheet_host;
mod tab;
mod timeline_menu;
mod toolbar;
mod track_tabs;
mod waveform;
mod zoom_motion;

use canvas::live_view;
use editor::Editor;

pub use track_tabs::strip as track_tabs;

pub struct Arrange {
    inspector_hidden: bool,
    pub(crate) editors: HashMap<Target, Editor>,
    pub(crate) held: Vec<Target>,
    pub(crate) switcher: score_switcher::Switcher,
    pub(crate) tab_drag: rune_kit::shell::TabDragState,
    pub(crate) tab_menu: Option<track_tabs::Menu>,
    pub(crate) previewing: bool,
    /// One field: one comment is written at a time.
    pub(crate) comment_field: luma_ui::text_input::TextInput,
}

impl Default for Arrange {
    fn default() -> Self {
        Self {
            inspector_hidden: false,
            editors: HashMap::new(),
            held: Vec::new(),
            switcher: score_switcher::Switcher::default(),
            tab_drag: rune_kit::shell::TabDragState::default(),
            tab_menu: None,
            previewing: false,
            comment_field: comment::field(),
        }
    }
}

pub const AREA: Area = Area::new("arrange")
    .install(install)
    .on_action(on_action)
    .on_event(on_event)
    .on_frame(playback::on_frame);

fn install(s: &mut Luma) {
    s.insert_area(Arrange::default());
    luma_arrange_sheet::picker::install(s);
    s.agent.editor = Some(|s, target| editor(s, target).map(Editor::agent_context));
    s.stage.score_ordinal = Some(|s, score| {
        arrange_ref(s)
            .editors
            .values()
            .find(|editor| editor.score.id == score)
            .map(|editor| editor.score.ordinal)
    });
    s.stage.fullscreen_transport = Some(toolbar::fullscreen_transport);
}

pub(crate) fn arrange(s: &mut Luma) -> &mut Arrange {
    s.area_mut::<Arrange>()
}

pub(crate) fn arrange_ref(s: &Luma) -> &Arrange {
    s.area::<Arrange>()
}

pub(crate) fn active_target(s: &Luma) -> Option<Target> {
    s.workspace
        .active()
        .filter(|target| matches!(target, Target::Score { .. }))
        .cloned()
}

pub(crate) fn arranged(s: &Luma) -> Option<&Editor> {
    let slot = s.workspace.of_mode(Mode::Arrange)?;
    editor(s, &slot.target)
}

pub(crate) fn active(s: &Luma) -> Option<&Editor> {
    editor(s, &active_target(s)?)
}

pub(crate) fn editor<'a>(s: &'a Luma, target: &Target) -> Option<&'a Editor> {
    arrange_ref(s).editors.get(target)
}

pub(crate) fn editor_mut<'a>(s: &'a mut Luma, target: &Target) -> Option<&'a mut Editor> {
    arrange(s).editors.get_mut(target)
}

/// A load or a write that lands after the user navigated away is a no-op.
pub(crate) fn with_active<R>(s: &mut Luma, edit: impl FnOnce(&mut Editor) -> R) -> Option<R> {
    let target = active_target(s)?;
    edit_tab(s, &target, edit)
}

/// The async loads come through here so a waveform landing late cannot write
/// into whichever score happens to be visible.
pub(crate) fn edit_tab<R>(
    s: &mut Luma,
    target: &Target,
    edit: impl FnOnce(&mut Editor) -> R,
) -> Option<R> {
    let editor = editor_mut(s, target)?;
    let result = edit(editor);
    editor.rev += 1;
    editor.redraw();
    Some(result)
}

pub fn view(s: &Luma, cx: &mut Cx<Luma>) -> El {
    score_switcher::mount(s);
    match arranged(s) {
        Some(editor) if editor.clip_graph_shown() => sheet_host::page(s, editor, cx),
        Some(editor) => canvas::screen(s, editor, cx),
        None => canvas::empty(),
    }
}

fn on_action(s: &mut Luma, action: Action, tx: &mut Tx) -> bool {
    if track_tabs::on_action(s, action, tx) {
        return true;
    }
    if active(s).is_none() {
        return false;
    }
    playback::on_action(s, action, tx)
}

fn on_event(s: &mut Luma, event: &Event, tx: &mut Tx) {
    match event {
        Event::Open { target, thread } if matches!(target, Target::Score { .. }) => {
            tab::open(s, target.clone(), thread.clone(), tx);
        }
        Event::Closed(target) => {
            if let Some(editor) = arrange(s).editors.remove(target) {
                playback::release(s, &editor);
            }
        }
        Event::CatalogueLoaded { venue, .. } => score_switcher::arrived(s, venue, tx),
        Event::PreviewPlayer(previewing) => {
            arrange(s).previewing = *previewing;
            if *previewing {
                playback::park(s, None);
            }
        }
        // Rows from another device or another writer: what is on screen was
        // read from rows that have since changed under it. A download of
        // `drafts` alone is a subagent's scratch copy.
        Event::ReplicaChanged(tables) if tables.iter().all(|table| table == "drafts") => {}
        Event::DocumentsChanged => {
            invalidate_composites(s, None);
            reload_all(s, tx);
        }
        Event::ReplicaChanged(tables) => {
            if affects_rig(tables) {
                invalidate_composites(s, None);
            }
            reload_all(s, tx);
        }
        // The beat grid comes out of an analysis that may still be running
        // when the track is opened.
        Event::AnalysisMoved(tracks) => {
            let targets: Vec<Target> = arrange_ref(s)
                .editors
                .keys()
                .filter(|target| {
                    matches!(target, Target::Score { track, .. } if tracks.contains(track))
                })
                .cloned()
                .collect();
            for target in targets {
                document::reload(s, target, tx);
            }
        }
        Event::VenueWritten { venue } => invalidate_composites(s, Some(venue)),
        Event::GpuLost => waveform::gpu_lost(s),
        Event::ScoreRenamed { score, name } => {
            for editor in arrange(s).editors.values_mut() {
                if editor.score.id == *score {
                    editor.score.name = Some(name.clone());
                    editor.rev += 1;
                }
            }
        }
        Event::FixturesPicked(chosen) => {
            if let Some(target) = active_target(s) {
                luma_arrange_sheet::fixtures_picked(&sheet_host::host(&target), s, chosen, tx);
            }
        }
        Event::Quitting => {
            let targets: Vec<Target> = arrange_ref(s).editors.keys().cloned().collect();
            for target in targets {
                luma_arrange_sheet::flush_now(&sheet_host::host(&target), s, tx);
                document::commit(s, target, tx);
            }
        }
        _ => {}
    }
}

fn reload_all(s: &mut Luma, tx: &mut Tx) {
    let targets: Vec<Target> = arrange_ref(s).editors.keys().cloned().collect();
    for target in targets {
        document::reload(s, target, tx);
    }
}

/// Force the next frame to re-composite open scores when the venue's fixtures,
/// groups, graph or lasers moved under unchanged clips.
fn invalidate_composites(s: &mut Luma, venue: Option<&str>) {
    for editor in arrange(s).editors.values_mut() {
        if venue.is_none_or(|id| editor.venue_id == id) {
            editor.invalidate_composite();
        }
    }
}

fn affects_rig(tables: &[String]) -> bool {
    tables.iter().any(|table| {
        let name = table.as_str();
        name == "laser_limits" || luma_lib::database::local::venue_graph::RIG_TABLES.contains(&name)
    })
}

pub fn effect_controls(s: &Luma) -> Option<El> {
    let editor = active(s)?;
    if arrange_ref(s).inspector_hidden
        || !editor.score.editable
        || editor.clip_graph_shown()
        || editor.adjusting_grid()
    {
        return None;
    }
    let host = sheet_host::host(&editor.target());
    Some(luma_arrange_sheet::inspector(
        host,
        s,
        toolbar::inspector_footer(editor),
        |s, tx| {
            if let Some(target) = active_target(s) {
                luma_arrange_sheet::flush_now(&sheet_host::host(&target), s, tx);
                with_active(s, |editor| editor.graph_open = true);
            }
        },
    ))
}
