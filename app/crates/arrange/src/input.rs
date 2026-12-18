use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use luma_arrange_doc::{Clip, ClipId, row_to_z, settle, z_ladder};
use luma_core::Luma;
use rune::{Drag as Pointer, Mods, Phase, PointerButton, Tx};

use crate::beat_grid::{SNAP_CAPTURE, SNAP_CAPTURE_DRAG, shift_time, snap};
use crate::editor::{Cursor, Editor};
use crate::fades;
use crate::layout::{CLIP_HEADER, HANDLE, HEADER_HEIGHT, TRACK_AREA_Y};

const SEEK_THROTTLE: Duration = Duration::from_millis(32);

/// Not `MIN_CLIP` (0.05 s): a resize is held to 0.1 s, and the smaller floor
/// is for splits, pastes and insertions.
const MIN_RESIZE: f64 = 0.1;

/// A clip whose edge was snapped to the same beat as the sweep's still counts
/// as inside.
const CONTAINED_EPSILON: f64 = 0.001;

pub(crate) enum Gesture {
    Scrub,
    Marquee {
        row: usize,
        start: f64,
    },
    AudioMarquee {
        start: f64,
    },
    Clips {
        pressed: ClipId,
        drag: Drag,
        origin: [f32; 2],
        initial: Rc<[Initial]>,
        /// A drag is recomputed from the press on every move, so every input
        /// to that arithmetic has to be the press's. Read from the working copy
        /// instead, a drag that mints a new layer would renumber the ladder it
        /// is measured against and walk a clip a further lane on each move.
        layers: Rc<[i64]>,
        moved: bool,
        cloned: bool,
    },
    Alpha {
        clip: ClipId,
        grab: fades::Grab,
        origin: [f32; 2],
        /// The line's travel from alpha 0 to 1, in pixels.
        travel: f32,
    },
    Pan {
        last: [f32; 2],
    },
    Grid {
        last: f32,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Drag {
    Move,
    Resize(Edge),
}

/// Every move is computed from the press rather than from the last frame, so
/// a drag out and back lands exactly where it started.
pub(crate) struct Initial {
    pub(crate) id: ClipId,
    pub(crate) start: f64,
    pub(crate) end: f64,
    pub(crate) row: usize,
    pub(crate) fades: Option<fades::Fades>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edge {
    Start,
    End,
}

impl Edge {
    pub(crate) fn suffix(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::End => "end",
        }
    }
}

impl Editor {
    /// The body below the header bar is inert, and a press there is an
    /// empty-lane press: that is what leaves the body free to be a preview
    /// surface.
    fn clip_at(&self, time: f64, row: usize, y: f32) -> Option<&Clip> {
        if y >= self.layout().top(row) + 1. + CLIP_HEADER {
            return None;
        }
        self.clips
            .iter()
            .find(|clip| clip.row == row && time >= clip.start && time < clip.end)
    }

    pub(crate) fn snapped(&self, time: f64) -> f64 {
        snap(self.beats.as_deref(), time, self.view.zoom, SNAP_CAPTURE)
    }

    pub(crate) fn put_cursor(&mut self, row: usize, start: f64) {
        self.selected.clear();
        self.cursor = Some(Cursor {
            row,
            row_end: None,
            start,
            end: None,
            audio: false,
        });
    }

    pub(crate) fn put_audio_cursor(&mut self, start: f64) {
        self.selected.clear();
        self.graph_open = false;
        self.cursor = Some(Cursor::audio_at(start));
    }

    pub(crate) fn clip_under(&self, [x, y]: [f32; 2]) -> Option<&Clip> {
        let time = self.view.time_at(x);
        let row = self.layout().row_at(y)?;
        self.clips
            .iter()
            .find(|clip| clip.row == row && time >= clip.start && time < clip.end)
    }

    /// One function for a move and a resize because the difference is three
    /// lines of arithmetic over the same captured positions, and the guards
    /// (never below zero, never past the track, never shorter than
    /// [`MIN_RESIZE`]) are shared. Snapping is computed from the *pressed*
    /// clip alone and applied to the rest as a delta, which is what keeps a
    /// group's relative spacing exact.
    fn drag_clips(&mut self, gesture: &Gesture, delta: f64, rows: i32) {
        let Gesture::Clips {
            pressed,
            drag,
            initial,
            layers,
            ..
        } = gesture
        else {
            return;
        };
        let Some(anchor) = initial.iter().find(|clip| &clip.id == pressed) else {
            return;
        };
        let duration = f64::from(self.transport.duration).max(0.);
        let beats = self.beats.as_deref();
        let zoom = self.view.zoom;
        // A drag with no sideways motion keeps its time: a clip lifted to
        // another lane must not also jump to a grid line.
        let snap = |time: f64| {
            if delta == 0. {
                time
            } else {
                snap(beats, time, zoom, SNAP_CAPTURE_DRAG)
            }
        };
        let clock = beats.and_then(|grid| grid.timeline().ok());
        let clock = clock.as_ref();

        // A `None` where the pressed clip's guard refused the move refuses it
        // for the whole group rather than letting the others slide without it.
        let shift = match drag {
            Drag::Move => Some((anchor.start, snap(anchor.start + delta).max(0.))),
            Drag::Resize(Edge::Start) => {
                let start = snap(anchor.start + delta);
                (start < anchor.end - MIN_RESIZE).then_some((anchor.start, start))
            }
            Drag::Resize(Edge::End) => {
                let end = snap(anchor.end + delta);
                (end > anchor.start + MIN_RESIZE).then_some((anchor.end, end))
            }
        };
        let Some((from, to)) = shift else { return };
        let shift = |time: f64| shift_time(clock, time, from, to);

        let rows = match drag {
            Drag::Move => {
                let highest = initial.iter().map(|clip| clip.row).min().unwrap_or(0);
                rows.max(-(highest as i32))
            }
            Drag::Resize(_) => 0,
        };

        let held: HashMap<&str, &Initial> = initial
            .iter()
            .map(|clip| (clip.id.as_ref(), clip))
            .collect();
        let mut clips: Vec<Clip> = self.clips.iter().cloned().collect();
        for clip in &mut clips {
            let Some(was) = held.get(clip.id.as_ref()) else {
                continue;
            };
            match drag {
                Drag::Move => {
                    clip.start = shift(was.start).max(0.);
                    // The length stays the same number of beats, not seconds.
                    clip.end = shift_time(clock, was.end, was.start, clip.start);
                    // Applied for real rather than as a paint offset: the
                    // whole lane change is a function of the row the press
                    // captured, so recomputing it every move is idempotent.
                    clip.z = row_to_z(layers, was.row as i32 + rows);
                }
                Drag::Resize(Edge::Start) => {
                    let moved = shift(was.start).max(0.);
                    if moved < was.end - MIN_RESIZE {
                        clip.start = moved;
                    }
                }
                Drag::Resize(Edge::End) => {
                    let moved = shift(was.end).min(duration);
                    if moved > was.start + MIN_RESIZE {
                        clip.end = moved;
                    }
                }
            }
            if let (Drag::Resize(_), Some(faded)) = (drag, was.fades) {
                fades::refit(clip, faded, was.end - was.start);
            }
        }
        self.replace_clips(clips);
    }

    fn settle(&mut self, held: &[Initial], kept: &[ClipId]) {
        let placed: Vec<ClipId> = held.iter().map(|clip| clip.id.clone()).collect();
        if let Some(clips) = settle(&self.clips, &placed, kept) {
            self.replace_clips(clips);
        }
    }

    /// A sweep selects what it covered, not what it touched.
    fn select_within(&mut self, rows: (usize, usize), span: (f64, f64)) {
        self.selected = self
            .clips
            .iter()
            .filter(|clip| {
                (rows.0..=rows.1).contains(&clip.row)
                    && clip.start >= span.0 - CONTAINED_EPSILON
                    && clip.end <= span.1 + CONTAINED_EPSILON
            })
            .map(|clip| clip.id.clone())
            .collect();
    }

    /// The waveform clears the selection, which is the behaviour that reads as
    /// surprising and is the one a person relies on to get back to nothing
    /// selected.
    fn press(&mut self, at: [f32; 2], keys: Mods) -> Option<f32> {
        let [x, y] = at;
        self.zoom_motion = None;
        let time = self.view.time_at(x);
        self.menu = None;

        if y < HEADER_HEIGHT {
            self.gesture = Some(Gesture::Scrub);
            self.transport.clock.reset();
            self.transport.position = time.clamp(0., f64::from(self.transport.duration)) as f32;
            self.follow_playhead();
            return Some(self.transport.position);
        }

        if self.adjusting_grid() {
            self.gesture = Some(Gesture::Grid { last: x });
            return None;
        }

        if y < TRACK_AREA_Y {
            let start = self
                .snapped(time)
                .clamp(0., f64::from(self.transport.duration));
            self.put_audio_cursor(start);
            self.gesture = Some(Gesture::AudioMarquee { start });
            return None;
        }

        let Some(row) = self.layout().row_at(y) else {
            self.deselect();
            return None;
        };

        if self.press_alpha(at) {
            return None;
        }

        let Some(clip) = self.clip_at(time, row, y) else {
            let start = self.snapped(time);
            self.put_cursor(row, start);
            self.gesture = Some(Gesture::Marquee { row, start });
            return None;
        };

        let (id, start, end) = (clip.id.clone(), clip.start, clip.end);
        let over = Cursor::over(clip);
        self.pressed_clip = Some((id.clone(), at));
        let already = self.selected.contains(&id);
        match (already, keys.shift) {
            (false, false) => self.selected = vec![id.clone()],
            (false, true) => self.selected.push(id.clone()),
            (true, true) => self.selected.retain(|selected| selected != &id),
            // An already-selected clip pressed without a modifier keeps the
            // whole selection, which is what lets a group be dragged by any
            // one of its members.
            (true, false) => {}
        }
        // One clip is its own region. Several are not: a range around the
        // last one pressed would make copy, cut and delete act on it alone, so
        // the cursor becomes a point at the selection's top-left corner and
        // those commands take the whole selection.
        let held: Vec<&Clip> = self
            .clips
            .iter()
            .filter(|clip| self.selected.contains(&clip.id))
            .collect();
        self.cursor = Some(if held.len() > 1 {
            Cursor {
                row: held.iter().map(|clip| clip.row).min().unwrap_or(row),
                row_end: None,
                start: held
                    .iter()
                    .map(|clip| clip.start)
                    .fold(f64::INFINITY, f64::min),
                end: None,
                audio: false,
            }
        } else {
            over
        });
        // Within a handle's width of either end, in *pixels*: a handle is a
        // fixed size on screen, so what it covers in seconds is a function of
        // the zoom.
        let handle = f64::from(HANDLE / self.view.zoom);
        let drag = if time - start < handle {
            Drag::Resize(Edge::Start)
        } else if end - time < handle {
            Drag::Resize(Edge::End)
        } else {
            Drag::Move
        };
        let held: Vec<ClipId> = if already {
            self.selected.clone()
        } else {
            vec![id.clone()]
        };
        // The point an undo comes back to is where the clips stood when the
        // pointer took hold, not wherever a move last left them. Dropped again
        // on release if the gesture turned out to be a press.
        self.checkpoint();
        // Alt on a move duplicates: the copies are minted where the clips
        // stand *now* and the originals are what the pointer takes away, so
        // the picture under the cursor is continuous and the copy is the thing
        // left behind.
        let cloned = keys.alt && drag == Drag::Move;
        if cloned {
            self.clone_in_place(&held);
        }
        let initial: Rc<[Initial]> = self
            .clips
            .iter()
            .filter(|clip| held.contains(&clip.id))
            .map(|clip| Initial {
                id: clip.id.clone(),
                start: clip.start,
                end: clip.end,
                row: clip.row,
                fades: fades::faded(clip),
            })
            .collect();
        self.gesture = Some(Gesture::Clips {
            pressed: id,
            drag,
            origin: at,
            initial,
            layers: z_ladder(&self.clips).into(),
            moved: false,
            cloned,
        });
        None
    }

    fn drag_to(&mut self, at: [f32; 2]) -> Option<f32> {
        let [x, y] = at;
        let time = self.view.time_at(x);
        // Taken out for the duration: a gesture describes what to do to the
        // editor, and doing it needs the editor whole.
        let mut gesture = self.gesture.take()?;
        let mut seek = None;
        match &mut gesture {
            Gesture::Clips { moved, .. } => *moved = true,
            Gesture::Pan { last } => {
                let delta = [x - last[0], y - last[1]];
                *last = at;
                self.anchor = None;
                self.zoom_motion = None;
                self.set_scroll(self.view.scroll - delta[0]);
                self.set_lane_scroll(self.view.scroll_y - delta[1]);
            }
            Gesture::Grid { last } => {
                let seconds = f64::from((x - *last) / self.view.zoom);
                *last = x;
                // A slide the grid cannot take leaves it where it was.
                self.adjust_grid(luma_lib::models::beat_grid::GridAdjustment::Slide(seconds))
                    .ok();
            }
            _ => {}
        }
        match &gesture {
            Gesture::Scrub => {
                self.transport.position = time.clamp(0., f64::from(self.transport.duration)) as f32;
                // The playhead moved, so a following eye owes it a re-centre:
                // the transport poll does this while playing, and stopped
                // there is no poll to do it.
                self.follow_playhead();
                seek = Some(self.transport.position);
            }
            &Gesture::AudioMarquee { start } => {
                let end = snap(self.beats.as_deref(), time, self.view.zoom, SNAP_CAPTURE)
                    .clamp(0., f64::from(self.transport.duration));
                self.cursor = Some(Cursor {
                    row: 0,
                    row_end: None,
                    start,
                    end: Some(end),
                    audio: true,
                });
            }
            &Gesture::Marquee { row, start } => {
                let end = snap(self.beats.as_deref(), time, self.view.zoom, SNAP_CAPTURE);
                let current = self.layout().nearest_row(y);
                let cursor = Cursor {
                    row,
                    row_end: (current != row).then_some(current),
                    start,
                    end: Some(end),
                    audio: false,
                };
                self.cursor = Some(cursor);
                // A sweep brought back to zero width holds no clips, so it
                // drops what its wider moments had selected.
                match cursor.span() {
                    Some(span) => self.select_within(cursor.rows(), span),
                    None => self.selected.clear(),
                }
            }
            &Gesture::Clips { origin, .. } => {
                let delta = f64::from((x - origin[0]) / self.view.zoom);
                let rows = ((y - origin[1]) / self.layout().lane).round() as i32;
                self.drag_clips(&gesture, delta, rows);
                self.sync_cursor();
            }
            Gesture::Alpha { .. } => self.drag_alpha(&gesture, at),
            Gesture::Pan { .. } | Gesture::Grid { .. } => {}
        }
        self.gesture = Some(gesture);
        seek
    }
}

pub(crate) fn drag(s: &mut Luma, pointer: &mut Pointer, tx: &mut Tx) {
    let at = [pointer.x, pointer.y];
    let button = tx.button();
    match pointer.phase {
        Phase::Down => {
            tx.focus(luma_core::keymap::context::TRACK_EDITOR, false);
            let keys = pointer.press_mods();
            let pans = button == PointerButton::Middle || (keys.cmd && keys.alt);
            if pans {
                crate::with_active(s, |editor| {
                    if editor.gesture.is_none() {
                        editor.gesture = Some(Gesture::Pan { last: at });
                    }
                });
                return;
            }
            if pointer.clicks == 2 && open_pattern(s, at) {
                return;
            }
            let seek = crate::with_active(s, |editor| editor.press(at, keys)).flatten();
            if let Some(seconds) = seek {
                crate::playback::seek(s, seconds);
            }
        }
        Phase::Move => {
            let Some(target) = crate::active_target(s) else {
                return;
            };
            let panning = matches!(
                crate::editor(s, &target).and_then(|editor| editor.gesture.as_ref()),
                Some(Gesture::Pan { .. })
            );
            if panning {
                crate::live_view(s, &target, tx, |editor| {
                    editor.drag_to(at);
                });
                return;
            }
            let scrubbing = matches!(
                crate::editor(s, &target).and_then(|editor| editor.gesture.as_ref()),
                Some(Gesture::Scrub)
            );
            let seek = if scrubbing {
                // The playhead and a following view ride live values; only
                // the toolbar's clock, by the whole second, needs the view.
                let Some(editor) = crate::editor_mut(s, &target) else {
                    return;
                };
                let second = editor.transport.position as u64;
                let seek = editor.drag_to(at);
                if editor.redraw() {
                    editor.rev += 1;
                } else if editor.transport.position as u64 == second {
                    tx.live_only();
                }
                seek
            } else {
                crate::edit_tab(s, &target, |editor| editor.drag_to(at)).flatten()
            };
            if let Some(seconds) = seek {
                scrub_seek(s, seconds);
            }
        }
        Phase::Up => release(s, tx),
    }
}

/// With no button held, only the cursor over an alpha line can change.
pub(crate) fn hover(s: &mut Luma, at: [f32; 2], tx: &mut Tx) {
    let Some(target) = crate::active_target(s) else {
        return;
    };
    let changed = crate::editor_mut(s, &target)
        .is_some_and(|editor| editor.gesture.is_none() && editor.hover_alpha(at));
    if changed {
        crate::edit_tab(s, &target, |_| ());
    } else {
        tx.live_only();
    }
}

/// A double-click on a clip selects it, which brings up its inputs: in Program
/// the inspector beside the timeline shows them already, and in Direct the
/// clip's graph takes the timeline's place.
///
/// The hit test is the whole lane row, not the header band: this is the one
/// clip gesture that is not a drag, so there is nothing for the inert body to
/// leave room for. The first press's clip wins when the second lands within
/// 5px of it: selecting can open the inspector and move the canvas.
fn open_pattern(s: &mut Luma, at: [f32; 2]) -> bool {
    let Some(editor) = crate::active(s) else {
        return false;
    };
    if editor.adjusting_grid() {
        return false;
    }
    let pressed = editor
        .pressed_clip
        .as_ref()
        .filter(|(_, point)| (point[0] - at[0]).abs() <= 5. && (point[1] - at[1]).abs() <= 5.)
        .and_then(|(id, _)| editor.clips.iter().find(|clip| clip.id == *id));
    let Some(clip) = pressed.or_else(|| editor.clip_under(at)) else {
        return false;
    };
    let id = clip.id.clone();
    crate::with_active(s, |editor| {
        editor.gesture = None;
        editor.selected = vec![id];
        editor.graph_open = true;
    });
    true
}

fn release(s: &mut Luma, tx: &mut Tx) {
    let mut save = false;
    let mut flush = None;
    let mut touched = Vec::new();
    crate::with_active(s, |editor| match editor.gesture.take() {
        Some(Gesture::Clips {
            drag,
            initial,
            moved,
            cloned,
            ..
        }) => {
            // A crossfade lives on the overlap of two clips in one layer, so
            // the clips it crossed are not cut.
            if drag == Drag::Move && moved {
                touched = editor.crossfade(&initial);
            }
            // A press that only selected places nothing, unless Alt left
            // copies under the held clips.
            if moved || cloned {
                editor.settle(&initial, &touched);
            }
            editor.abandon_checkpoint();
            save = editor.dirty;
        }
        Some(Gesture::Alpha { clip, .. }) => {
            editor.abandon_checkpoint();
            touched.push(clip);
            save = editor.dirty;
        }
        // A scrub owes the transport whatever the throttle was still holding:
        // the last position the pointer reached is the one the audio has to
        // land on, and it is the one most likely to have been swallowed.
        Some(Gesture::Scrub) => flush = editor.seek_pending.take(),
        _ => {}
    });
    if let Some(seconds) = flush {
        crate::playback::seek(s, seconds);
    }
    crate::preview::refresh(s, touched);
    if save {
        crate::document::commit_clips(s, tx);
    }
}

/// The playhead is already where the pointer put it; what is being rationed is
/// the round trip to the audio host, which a pointer walk would otherwise issue
/// once a frame.
fn scrub_seek(s: &mut Luma, seconds: f32) {
    let send = crate::with_active(s, |editor| {
        let now = Instant::now();
        match editor.seek_at {
            Some(last) if now.duration_since(last) < SEEK_THROTTLE => {
                editor.seek_pending = Some(seconds);
                false
            }
            _ => {
                editor.seek_at = Some(now);
                editor.seek_pending = None;
                true
            }
        }
    });
    if send == Some(true) {
        crate::playback::seek(s, seconds);
    }
}
