use std::rc::Rc;

use luma_arrange_doc::{Clip, ClipId, MIN_CLIP, clear_region, row_to_z, settle, z_ladder};
use luma_core::Luma;
use rune::Tx;

use crate::beat_grid::shift_time;
use crate::editor::{Cursor, Editor};

/// The clips are whole rows so a paste can mint real clips from them.
pub(crate) struct Clipboard {
    /// The row is relative to the topmost copied clip.
    items: Vec<(usize, Clip)>,
    origin: f64,
    end: f64,
}

/// The selection and the cursor travel with the clips because they point into
/// them: an undo that restored a deleted clip but left the selection naming
/// what was there instead would put the next command somewhere the eye is not.
///
/// Whole snapshots rather than a log of inverse edits, because the whole list
/// is already the unit this screen edits *and* writes. A command is a
/// replacement, so its inverse is the list it replaced, and every command gets
/// undo for free instead of owing an inverse of its own. A clip list is a few
/// hundred small structs behind an `Rc`, so a step costs one clone of the
/// list's spine.
#[derive(Clone)]
pub(crate) struct Snapshot {
    clips: Rc<[Clip]>,
    selected: Vec<ClipId>,
    cursor: Option<Cursor>,
}

/// A 1 ms tolerance.
const LOOP_EPSILON: f64 = 0.001;

impl Editor {
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            clips: Rc::clone(&self.clips),
            selected: self.selected.clone(),
            cursor: self.cursor,
        }
    }

    pub(crate) fn checkpoint(&mut self) {
        let now = self.snapshot();
        self.history.record(now);
    }

    /// [`Self::replace_clips`] is the only thing that swaps the list and it
    /// always swaps in a fresh allocation, so pointer identity answers exactly
    /// the question "did anything run".
    pub(crate) fn abandon_checkpoint(&mut self) {
        let clips = Rc::clone(&self.clips);
        self.history
            .abandon_if(|was| Rc::ptr_eq(&was.clips, &clips));
    }

    pub(crate) fn undo(&mut self) -> bool {
        let Some(was) = self.history.undo(self.snapshot()) else {
            return false;
        };
        self.restore(was);
        true
    }

    pub(crate) fn redo(&mut self) -> bool {
        let Some(next) = self.history.redo(self.snapshot()) else {
            return false;
        };
        self.restore(next);
        true
    }

    /// A restore is a rewrite of the working copy like any other and owes a
    /// write like any other.
    fn restore(&mut self, snapshot: Snapshot) {
        self.selected = snapshot.selected;
        self.cursor = snapshot.cursor;
        self.replace_clips(snapshot.clips.to_vec());
    }

    /// One key does both, and which one it does is a comparison rather than a
    /// mode: a cursor with no range has no loop to describe, and a cursor
    /// describing the loop already running is a request to stop it.
    pub(crate) fn toggle_loop(&mut self) -> Option<(f64, f64)> {
        let asked = self
            .cursor
            .and_then(Cursor::span)
            .filter(|(from, to)| to - from > LOOP_EPSILON);
        let same = matches!(
            (asked, self.loop_region),
            (Some(asked), Some(running))
                if (asked.0 - running.0).abs() <= LOOP_EPSILON
                    && (asked.1 - running.1).abs() <= LOOP_EPSILON
        );
        self.loop_region = asked.filter(|_| !same);
        self.loop_region
    }

    /// The cursor follows a drag, so the range a later command acts on is the
    /// one the eye can see rather than the one the press left behind.
    pub(crate) fn sync_cursor(&mut self) {
        let mut rows = self
            .clips
            .iter()
            .filter(|clip| self.selected.contains(&clip.id))
            .map(|clip| clip.row);
        let Some(first) = rows.next() else {
            return;
        };
        let (row, row_end) = rows.fold((first, first), |(low, high), row| {
            (low.min(row), high.max(row))
        });
        let selected = || {
            self.clips
                .iter()
                .filter(|clip| self.selected.contains(&clip.id))
        };
        self.cursor = Some(Cursor {
            row,
            row_end: (row_end != row).then_some(row_end),
            start: selected().map(|clip| clip.start).fold(f64::MAX, f64::min),
            end: Some(selected().map(|clip| clip.end).fold(f64::MIN, f64::max)),
            audio: false,
        });
    }

    // Each one is a pure rewrite of the working copy. None of them talks to
    // the seam — publishing is `Luma::commit_clips`, once, for whatever the
    // gesture left behind. That is what makes a command that touches five
    // clips a single atomic write rather than five that can half land.

    /// The two are one command because that is what one key does: a range on
    /// screen means "clear this rectangle", and no range means "remove what is
    /// selected".
    pub(crate) fn delete(&mut self) {
        if self.cursor.is_some_and(|cursor| cursor.audio) {
            self.cursor = None;
            return;
        }
        match self.cursor.and_then(Cursor::span) {
            Some(span) => {
                let rows = self.cursor.unwrap().rows();
                let clips = clear_region(&self.clips, span, |clip| {
                    (rows.0..=rows.1).contains(&clip.row)
                });
                self.replace_clips(clips);
                self.selected.clear();
                self.cursor = None;
            }
            None => {
                if self.selected.is_empty() {
                    return;
                }
                let clips = self
                    .clips
                    .iter()
                    .filter(|clip| !self.selected.contains(&clip.id))
                    .cloned()
                    .collect();
                self.replace_clips(clips);
                self.selected.clear();
            }
        }
    }

    /// A split that would leave either half shorter than [`MIN_CLIP`] is
    /// skipped rather than clamped — a clip too short to see is not what the
    /// gesture asked for.
    pub(crate) fn split(&mut self) {
        let Some(cursor) = self.cursor.filter(|cursor| !cursor.audio) else {
            return;
        };
        let at = cursor.start;
        let (first, last) = cursor.rows();
        let mut clips: Vec<Clip> = self.clips.iter().cloned().collect();
        let mut halves = Vec::new();
        for clip in &mut clips {
            if !(first..=last).contains(&clip.row) || at <= clip.start || at >= clip.end {
                continue;
            }
            if at - clip.start < MIN_CLIP || clip.end - at < MIN_CLIP {
                continue;
            }
            halves.push(clip.copy(at, clip.end, clip.z));
            clip.end = at;
        }
        if halves.is_empty() {
            return;
        }
        self.selected = halves.iter().map(|clip| clip.id.clone()).collect();
        clips.extend(halves);
        self.replace_clips(clips);
    }

    /// Up is all-or-nothing: if any selected clip is already in the first
    /// lane the whole command is a no-op, so a multi-lane selection cannot
    /// collapse into one lane by being pushed against it.
    pub(crate) fn move_lane(&mut self, down: bool) {
        if self.selected.is_empty() {
            return;
        }
        let layers = z_ladder(&self.clips);
        let held = |clip: &Clip| self.selected.contains(&clip.id);
        if !down && self.clips.iter().any(|clip| held(clip) && clip.row == 0) {
            return;
        }
        let step = if down { 1 } else { -1 };
        let mut clips: Vec<Clip> = self.clips.iter().cloned().collect();
        for clip in clips.iter_mut().filter(|clip| held(clip)) {
            clip.z = row_to_z(&layers, clip.row as i32 + step);
        }
        let clips = settle(&clips, &self.selected, &[]).unwrap_or(clips);
        self.replace_clips(clips);
        self.sync_cursor();
    }

    /// Region mode *clips* what it partly covers, so what is copied is exactly
    /// the rectangle on screen; object mode takes whole clips. Both need a
    /// cursor, because both store their offsets relative to one.
    pub(crate) fn copy(&mut self) {
        let Some(cursor) = self.cursor.filter(|cursor| !cursor.audio) else {
            return;
        };
        let items: Vec<(usize, Clip)> = match cursor.span() {
            Some((from, to)) => {
                let (top, bottom) = cursor.rows();
                self.clips
                    .iter()
                    .filter(|clip| {
                        (top..=bottom).contains(&clip.row) && clip.start < to && clip.end > from
                    })
                    .filter_map(|clip| {
                        let (start, end) = (clip.start.max(from), clip.end.min(to));
                        (end - start >= MIN_CLIP)
                            .then(|| (clip.row.saturating_sub(top), clip.copy(start, end, clip.z)))
                    })
                    .collect()
            }
            None => {
                let held: Vec<&Clip> = self
                    .clips
                    .iter()
                    .filter(|clip| self.selected.contains(&clip.id))
                    .collect();
                let top = held.iter().map(|clip| clip.row).min().unwrap_or(0);
                held.iter()
                    .map(|clip| (clip.row - top, clip.copy(clip.start, clip.end, clip.z)))
                    .collect()
            }
        };
        if items.is_empty() {
            return;
        }
        let (origin, end) = match cursor.span() {
            Some(span) => span,
            None => (
                cursor.start,
                items
                    .iter()
                    .map(|(_, clip)| clip.end)
                    .fold(cursor.start, f64::max),
            ),
        };
        self.clipboard = Some(Clipboard { items, origin, end });
    }

    pub(crate) fn cut(&mut self) {
        self.copy();
        if self.clipboard.is_some() {
            self.delete();
        }
    }

    /// The destination rectangle is cleared first: a paste is a replacement,
    /// not an overlay.
    pub(crate) fn paste(&mut self) {
        let (Some(cursor), Some(board)) = (
            self.cursor.filter(|cursor| !cursor.audio),
            self.clipboard.as_ref(),
        ) else {
            return;
        };
        let at = cursor.span().map_or(cursor.start, |(from, _)| from);
        let clock = self.beats.as_deref().and_then(|grid| grid.timeline().ok());
        let shift = |time: f64| shift_time(clock.as_ref(), time, board.origin, at);
        let end = shift(board.end);
        let duration = f64::from(self.transport.duration).max(0.);
        let layers = z_ladder(&self.clips);
        let top = cursor.rows().0;

        let minted: Vec<Clip> = board
            .items
            .iter()
            .filter_map(|(row, clip)| {
                let (start, end) = (shift(clip.start), shift(clip.end));
                (end <= duration)
                    .then(|| clip.copy(start, end, row_to_z(&layers, (top + row) as i32)))
            })
            .collect();
        if minted.is_empty() {
            return;
        }
        let bottom = top + board.items.iter().map(|(row, _)| *row).max().unwrap_or(0);
        let mut clips = clear_region(&self.clips, (at, end), |clip| {
            (top..=bottom).contains(&clip.row)
        });
        self.selected = minted.iter().map(|clip| clip.id.clone()).collect();
        clips.extend(minted);
        self.replace_clips(clips);
        self.cursor = Some(Cursor {
            row: top,
            row_end: None,
            start: at,
            end: Some(end),
            audio: false,
        });
    }

    pub(crate) fn duplicate(&mut self) {
        self.copy();
        let Some(board) = self.clipboard.as_ref() else {
            return;
        };
        let Some(cursor) = self.cursor.filter(|cursor| !cursor.audio) else {
            return;
        };
        let clock = self.beats.as_deref().and_then(|grid| grid.timeline().ok());
        let end = cursor
            .span()
            .map_or(cursor.start, |(_, to)| to)
            .max(shift_time(
                clock.as_ref(),
                board.end,
                board.origin,
                cursor.start,
            ));
        // Re-derived from the topmost *selected* clip rather than kept from
        // the cursor, which may still be sitting where a drag started.
        let row = self
            .clips
            .iter()
            .filter(|clip| self.selected.contains(&clip.id))
            .map(|clip| clip.row)
            .min()
            .unwrap_or(cursor.rows().0);
        self.cursor = Some(Cursor {
            row,
            row_end: None,
            start: end,
            end: None,
            audio: false,
        });
        self.paste();
    }

    /// The clips that move away are the originals and the copies stay put. On
    /// release the originals cut the copies where they still cover them.
    pub(crate) fn clone_in_place(&mut self, ids: &[ClipId]) {
        let copies: Vec<Clip> = self
            .clips
            .iter()
            .filter(|clip| ids.contains(&clip.id))
            .map(|clip| clip.copy(clip.start, clip.end, clip.z))
            .collect();
        if copies.is_empty() {
            return;
        }
        let mut clips: Vec<Clip> = self.clips.iter().cloned().collect();
        clips.extend(copies);
        self.replace_clips(clips);
    }
}

/// Every keyboard verb goes through here, so "a command is a rewrite of the
/// clip list followed by exactly one write" is stated once instead of at
/// eleven call sites. The checkpoint is here for the same reason: undo is a
/// property of *being* a command, not something each command has to remember.
pub(crate) fn track_command(s: &mut Luma, tx: &mut Tx, command: impl FnOnce(&mut Editor)) {
    track_edit(s, tx, |editor| {
        editor.checkpoint();
        command(editor);
        editor.abandon_checkpoint();
    });
}

/// The step an undo takes is one of these that does *not* record a
/// checkpoint: it is already moving along the stack.
pub(crate) fn track_edit(s: &mut Luma, tx: &mut Tx, edit: impl FnOnce(&mut Editor)) {
    // No command edits the clips while the beat grid is being adjusted, and
    // an undo that changed nothing would still walk the history.
    if crate::active(s).is_none_or(Editor::adjusting_grid) {
        return;
    }
    crate::with_active(s, edit);
    crate::document::commit_clips(s, tx);
}

/// Clearing the clip selection is what brings the preset browser back into
/// the inspector. Reported so `Escape` knows the key was spent.
pub(crate) fn clear_clip_selection(s: &mut Luma) -> bool {
    let cleared = crate::active(s).is_some_and(|editor| !editor.selected.is_empty());
    if cleared {
        crate::with_active(s, Editor::deselect);
    }
    cleared
}

/// Not a command: a loop belongs to the transport rather than to the
/// score, so it writes nothing and undoes nothing.
pub(crate) fn toggle_loop_region(s: &mut Luma) {
    let Some((region, session)) = crate::with_active(s, |editor| {
        (editor.toggle_loop(), editor.transport.session.unwrap_or(0))
    }) else {
        return;
    };
    let pending = s
        .library
        .set_loop_region(session, region.map(|(from, to)| (from as f32, to as f32)));
    s.spawn_if(pending, |_, _, _| false);
}

/// Not a write: copying somebody else's score is reading it.
pub(crate) fn copy_clips(s: &mut Luma) {
    crate::with_active(s, Editor::copy);
}
