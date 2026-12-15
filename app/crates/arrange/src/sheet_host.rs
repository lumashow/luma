use std::sync::Arc;

use luma_arrange_doc::{Clip, MIN_CLIP, blend_modes};
use luma_arrange_sheet::{self as sheet, Host, HostRef, Subject};
use luma_core::Luma;
use luma_core::workspace::Target;
use luma_patterns::{BlendMode, ClipPreset, Selection};
use rune::{Cx, El, Tx, col};

use crate::beat_grid::{SNAP_CAPTURE, bars_after, snap};
use crate::commands::track_command;
use crate::editor::Editor;
use crate::insertion::{InsertChoice, InsertMenu};

const PLACE_BARS: usize = 4;

struct TrackHost {
    target: Target,
}

pub(crate) fn host(target: &Target) -> HostRef {
    Arc::new(TrackHost {
        target: target.clone(),
    })
}

fn primary_clip(editor: &Editor) -> Option<&Clip> {
    let id = editor.selected.first()?;
    editor.clips.iter().find(|clip| &clip.id == id)
}

fn selected_clips(editor: &Editor) -> impl Iterator<Item = &Clip> {
    editor
        .clips
        .iter()
        .filter(|clip| editor.selected.contains(&clip.id))
}

fn shared_shape(editor: &Editor) -> Option<String> {
    let mut shapes = selected_clips(editor).map(|clip| {
        clip.core
            .as_ref()
            .map(|core| sheet::edit::shape(&core.graph))
    });
    let first = shapes.next()??;
    shapes
        .all(|shape| shape.as_ref() == Some(&first))
        .then_some(first)
}

fn target_selection(editor: &Editor) -> Selection {
    let time = f64::from(editor.transport.position);
    let distance = |clip: &Clip| {
        if time < clip.start {
            clip.start - time
        } else {
            (time - clip.end).max(0.)
        }
    };
    editor
        .cursor
        .and_then(|cursor| {
            editor
                .clips
                .iter()
                .filter(|clip| clip.row == cursor.row)
                .min_by(|a, b| distance(a).total_cmp(&distance(b)))
        })
        .and_then(|clip| clip.core.as_ref().map(|core| core.selection.clone()))
        .unwrap_or_else(Selection::all)
}

impl TrackHost {
    fn editor<'a>(&self, s: &'a Luma) -> Option<&'a Editor> {
        crate::editor(s, &self.target)
    }
}

impl Host for TrackHost {
    fn sheet<'a>(&self, s: &'a Luma) -> Option<&'a sheet::State> {
        self.editor(s).map(|editor| &editor.sheet)
    }

    fn sheet_mut<'a>(&self, s: &'a mut Luma) -> Option<&'a mut sheet::State> {
        crate::editor_mut(s, &self.target).map(|editor| &mut editor.sheet)
    }

    fn venue(&self, _s: &Luma) -> Option<String> {
        Some(self.target.venue().to_owned())
    }

    fn subject<'a>(&self, s: &'a Luma) -> Option<Subject<'a>> {
        let clip = primary_clip(self.editor(s)?)?;
        let core = clip.core.as_ref()?;
        Some(Subject {
            id: &clip.id,
            name: &core.name,
            summary: Some(&clip.summary),
            selection: &core.selection,
            seed: core.seed,
            graph: &core.graph,
            blend: clip.blend,
        })
    }

    fn count(&self, s: &Luma) -> usize {
        self.editor(s).map_or(0, |editor| editor.selected.len())
    }

    fn shape(&self, s: &Luma) -> Option<String> {
        shared_shape(self.editor(s)?)
    }

    fn beats(&self, s: &Luma) -> Option<sheet::Beats> {
        let editor = self.editor(s)?;
        let clip = primary_clip(editor)?;
        let timeline = editor.beats.as_deref()?.timeline().ok()?;
        let start = timeline.beat_at(clip.start).ok()?;
        let now = timeline
            .beat_at(f64::from(editor.transport.position))
            .ok()?;
        Some(sheet::Beats {
            start,
            length: timeline.beat_at(clip.end).ok()? - start,
            elapsed: now - start,
            playing: editor.transport.playing,
        })
    }

    /// The first edit of a burst records the undo checkpoint, so a whole
    /// picker drag is one step. The clips' pictures on the timeline are drawn
    /// again once the burst's write lands ([`crate::document::commit`]), as a
    /// timeline gesture's are when it ends: the page hides the timeline.
    fn live(
        &self,
        s: &mut Luma,
        first: bool,
        edit: &mut dyn FnMut(&mut luma_patterns::Clip),
        _tx: &mut Tx,
    ) -> sheet::Live {
        let library = luma_patterns::standard_library();
        let mut previews = Vec::new();
        let mut refused = None;
        let changed = crate::edit_tab(s, &self.target, |editor| {
            if editor.selected.is_empty() {
                return false;
            }
            let mut changed = false;
            let mut clips: Vec<Clip> = editor.clips.iter().cloned().collect();
            for clip in &mut clips {
                if !editor.selected.contains(&clip.id) {
                    continue;
                }
                let Some(core) = clip.core.as_mut() else {
                    continue;
                };
                match sheet::edited(&library, &clip.id, core, &mut *edit) {
                    Ok(Some(edited)) => {
                        *core = Arc::new(edited);
                        previews.push(clip.id.clone());
                        clip.refresh();
                        changed = true;
                    }
                    Ok(None) => {}
                    Err(error) => refused = Some(error),
                }
            }
            if changed {
                if first {
                    editor.checkpoint();
                }
                editor.replace_clips(clips);
            }
            changed
        })
        .unwrap_or_default();
        if changed {
            crate::preview::refresh_for(s, self.target.clone(), previews);
        }
        sheet::Live { changed, refused }
    }

    fn flush(&self, s: &mut Luma, tx: &mut Tx) {
        crate::document::commit(s, self.target.clone(), tx);
    }

    fn blend(&self, s: &mut Luma, mode: BlendMode, tx: &mut Tx) {
        track_command(s, tx, move |editor| {
            if editor.selected.is_empty() {
                return;
            }
            let mut clips: Vec<Clip> = editor.clips.iter().cloned().collect();
            for clip in &mut clips {
                if editor.selected.contains(&clip.id) && blend_modes(&clip.output).contains(&mode) {
                    clip.blend = mode;
                }
            }
            editor.replace_clips(clips);
        });
    }

    /// A pattern needs a name: a cleared field names it after its summary.
    fn rename(&self, s: &mut Luma, name: String, tx: &mut Tx) -> bool {
        let named = |summary: &str| {
            if name.is_empty() {
                summary.to_owned()
            } else {
                name.clone()
            }
        };
        let unchanged = self.editor(s).is_none_or(|editor| {
            selected_clips(editor).all(|clip| {
                clip.core
                    .as_ref()
                    .is_some_and(|core| core.name == named(&clip.summary))
            })
        });
        if unchanged {
            return false;
        }
        track_command(s, tx, |editor| {
            let mut clips: Vec<Clip> = editor.clips.iter().cloned().collect();
            for clip in &mut clips {
                if !editor.selected.contains(&clip.id) {
                    continue;
                }
                let name = named(&clip.summary);
                if let Some(core) = clip.core.as_mut() {
                    Arc::make_mut(core).name = name;
                }
                clip.refresh();
            }
            editor.replace_clips(clips);
        });
        true
    }

    fn place_preset(&self, s: &mut Luma, preset: &'static ClipPreset, tx: &mut Tx) {
        let Some(editor) = self.editor(s) else {
            return;
        };
        let beats = editor.beats.as_deref();
        let playhead = f64::from(editor.transport.position);
        let start = snap(beats, playhead, editor.view.zoom, SNAP_CAPTURE).max(0.);
        let end = bars_after(beats, start, PLACE_BARS).min(f64::from(editor.transport.duration));
        if end - start < MIN_CLIP {
            return;
        }
        let menu = InsertMenu {
            start,
            end,
            row: editor.cursor.map_or(1, |cursor| cursor.row),
            insert: false,
        };
        let selection = target_selection(editor);
        crate::insertion::insert_pattern(s, menu, InsertChoice::Preset(preset), selection, tx);
    }
}

/// The page is under the clip graph's key context: the timeline's letters
/// and Delete act on the selected clips, and over the page the selection is
/// the clip being edited.
pub(crate) fn page(s: &Luma, editor: &Editor, cx: &mut Cx<Luma>) -> El {
    let host = host(&editor.target());
    let back = sheet::back(
        "clip-graph-back",
        "Timeline",
        "Back to timeline",
        |s, tx| {
            close(s, tx);
        },
    );
    col()
        .key(luma_core::keymap::context::CLIP_GRAPH)
        .focusable(true)
        .no_focus_ring()
        .w_full()
        .h_full()
        .child(sheet::panel(&host, s, cx, Some(back)))
}

pub(crate) fn close(s: &mut Luma, tx: &mut Tx) -> bool {
    let Some(target) = crate::active_target(s) else {
        return false;
    };
    if !crate::editor(s, &target).is_some_and(Editor::clip_graph_shown) {
        return false;
    }
    sheet::flush_now(&host(&target), s, tx);
    crate::edit_tab(s, &target, |editor| editor.graph_open = false);
    true
}
