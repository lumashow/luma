//! Seconds are a view of the score's beat positions.

use std::collections::HashSet;
use std::rc::Rc;

use luma_arrange_doc::{Clip, ClipId, resolve_document, row_to_z, same_document, settle, z_ladder};
use luma_core::history::History;
use luma_core::library::ScoreContents;
use luma_core::workspace::Target;
use luma_core::{Event, LibraryError, Luma};
use luma_lib::error::CommandError;
use luma_lib::models::tracks::BeatValidationVerdict;
use luma_patterns as p;
use rune::Tx;

use crate::editor::{Cursor, Editor};
use crate::insertion::{InsertChoice, InsertMenu};

/// Pure, and for a score of hundreds of clips not cheap, so it is made off
/// the UI thread.
pub(crate) struct Resolved {
    pub(crate) contents: ScoreContents,
    clips: Result<Vec<Clip>, String>,
    split: bool,
}

impl Resolved {
    pub(crate) fn of(contents: ScoreContents) -> Self {
        // One row is one track. A stored score whose clips overlap in one
        // z_index is shown split into tracks, and the split is written back
        // once. The saved base stays the stored score, so the write sees it.
        let mut tracks = contents.score.clone();
        let split = tracks.separate_tracks();
        let clips = resolve_document(&tracks, contents.beats.as_ref());
        Self {
            contents,
            clips,
            split,
        }
    }
}

/// With a new beat grid every strip needs fresh timing. Otherwise a strip
/// depends only on its own clip. Keep its old pixels until the new ones land.
fn preview_changes(
    previous: Option<&p::Score>,
    next: &p::Score,
    failed: &HashSet<ClipId>,
) -> Vec<ClipId> {
    next.clips
        .iter()
        .filter(|(id, clip)| {
            failed.contains(id.as_str())
                || previous.and_then(|score| score.clips.get(*id)) != Some(*clip)
        })
        .map(|(id, _)| ClipId::from(id.as_str()))
        .collect()
}

impl Editor {
    pub(crate) fn install_contents(&mut self, resolved: Resolved) -> Result<(), String> {
        let Resolved {
            contents: ScoreContents { score, beats },
            clips,
            split,
        } = resolved;
        self.clips = clips?.into();
        self.audition.retain(&self.clips);
        self.beats = beats.map(Rc::new);
        self.previews
            .retain(|id, _| score.clips.contains_key(id.as_ref()));
        self.preview_failed
            .retain(|id| score.clips.contains_key(id.as_ref()));
        self.graph_score = Some(score);
        // Someone else's score is shown split and left as it is stored.
        self.dirty = split && self.score.editable;
        self.composited = Some(self.clips.clone());
        Ok(())
    }

    pub(crate) fn graph_candidate(&self) -> Result<p::Score, String> {
        self.graph_score.as_ref().ok_or("no score is open")?;
        let mut score = p::Score::default();
        if self.clips.is_empty() {
            return Ok(score);
        }
        let clock = self
            .beats
            .as_ref()
            .ok_or("Waiting for the track's beat grid")?
            .timeline()
            .map_err(|error| error.to_string())?;
        for clip in self.clips.iter() {
            let mut authored = clip
                .core
                .as_deref()
                .cloned()
                .ok_or("pattern has no authored body")?;
            // Preserve the exact authored beat when a gesture changed only
            // color/selection. Beat-to-second round trips need not be bit exact.
            if clock
                .seconds_at(authored.start)
                .map_err(|error| error.to_string())?
                != clip.start
            {
                authored.start = clock
                    .beat_at(clip.start)
                    .map_err(|error| error.to_string())?;
            }
            let core = clip.core.as_ref().unwrap();
            let old_end = core.start + core.duration;
            // An untouched span keeps its exact duration: `end - start` need
            // not give it back, and a save sends every clip that differs.
            if clock
                .seconds_at(old_end)
                .map_err(|error| error.to_string())?
                != clip.end
            {
                authored.duration =
                    clock.beat_at(clip.end).map_err(|error| error.to_string())? - authored.start;
            } else if authored.start != core.start {
                authored.duration = old_end - authored.start;
            }
            authored.z_index = clip.z;
            authored.blend_mode = clip.blend;
            score.clips.insert(clip.id.to_string(), authored);
        }
        // Not checked as a whole: one stale clip must not stop the rest from
        // playing, previewing or saving. The backend checks each clip it
        // saves, and a scene leaves out a clip that fails.
        Ok(score)
    }

    pub(crate) fn edit_graph_score(&mut self, score: p::Score) -> Result<(), String> {
        let clips = resolve_document(&score, self.beats.as_deref())?;
        self.graph_score.as_ref().ok_or("no score is open")?;
        self.replace_clips(clips);
        Ok(())
    }

    pub(crate) fn insert_preset(
        &mut self,
        menu: InsertMenu,
        choice: &InsertChoice,
        selection: p::Selection,
    ) -> Result<(), String> {
        let clock = self
            .beats
            .as_ref()
            .ok_or("Waiting for the track's beat grid")?
            .timeline()
            .map_err(|e| e.to_string())?;
        let start = clock.beat_at(menu.start).map_err(|e| e.to_string())?;
        let duration = clock.beat_at(menu.end).map_err(|e| e.to_string())? - start;
        let mut score = self.graph_candidate()?;
        let id = uuid::Uuid::new_v4().to_string();
        let z = row_to_z(&z_ladder(&self.clips), menu.row as i32);
        if menu.insert {
            for clip in score.clips.values_mut() {
                if clip.z_index >= z {
                    clip.z_index += 1;
                }
            }
        }
        score.clips.insert(id.clone(), choice.clip(start, duration));
        let clip = score.clips.get_mut(&id).unwrap();
        clip.z_index = z;
        clip.selection = selection;
        clip.seed = uuid::Uuid::new_v4().as_u64_pair().0;
        p::Score::validate_clip(&p::standard_library(), &id, clip)
            .map_err(|error| error.to_string())?;
        self.edit_graph_score(score)?;
        let id: ClipId = id.into();
        if let Some(clips) = settle(&self.clips, std::slice::from_ref(&id), &[]) {
            self.replace_clips(clips);
        }
        self.menu = None;
        self.selected = vec![id];
        self.cursor = Some(Cursor {
            row: menu.row,
            row_end: None,
            start: menu.start,
            end: Some(menu.end),
            audio: false,
        });
        Ok(())
    }
}

/// **The only write this screen makes.** A gesture that moves five clips,
/// splits three and deletes one is one write, so it cannot half land and the
/// score never passes through a state the editor's own rules forbid.
pub(crate) fn commit_clips(s: &mut Luma, tx: &mut Tx) {
    let Some(target) = crate::active_target(s) else {
        return;
    };
    commit(s, target, tx);
}

pub(crate) fn commit(s: &mut Luma, target: Target, _tx: &mut Tx) {
    let Some(editor) = crate::editor_mut(s, &target) else {
        return;
    };
    if editor.saving || !editor.dirty {
        return;
    }
    let score_id = editor.score.id.clone();
    let candidate = match editor.graph_candidate() {
        Ok(score) => score,
        Err(error) => {
            editor.dirty = false;
            s.report_failure("Could not save the score", error);
            return;
        }
    };
    editor.dirty = false;
    let Some(base) = editor.graph_score.as_ref() else {
        return;
    };
    let edit = p::ScoreEdit::between(base, &candidate);
    if edit.is_empty() {
        return;
    }
    editor.saving = true;
    editor.rev += 1;
    let pending = s.library.edit_score_document(&score_id, &edit);
    s.spawn(pending, move |s, result, tx| {
        let saved = result.is_ok();
        let mut again = false;
        let mut previews = Vec::new();
        let mut failed = None;
        crate::edit_tab(s, &target, |editor| {
            editor.saving = false;
            editor.writes += 1;
            let Some(base) = editor.graph_score.as_mut() else {
                return;
            };
            // The timeline pictures the clips as the editor holds them, which
            // a failed write leaves in place for the next one to send.
            previews = preview_changes(Some(base), &candidate, &editor.preview_failed);
            match result {
                Ok(()) => {
                    editor
                        .previews
                        .retain(|id, _| candidate.clips.contains_key(id.as_ref()));
                    *base = candidate;
                }
                Err(error) => failed = Some(error),
            }
            again = editor.dirty;
        });
        if let Some(error) = failed {
            s.report_failure("Could not save the score", error);
        }
        if saved {
            s.emit(Event::ScoreSaved, tx);
        }
        crate::preview::refresh_for(s, target.clone(), previews);
        if again {
            commit(s, target, tx);
        } else {
            reload_held(s, tx);
        }
    });
}

pub(crate) fn reload_held(s: &mut Luma, tx: &mut Tx) {
    let held = std::mem::take(&mut crate::arrange(s).held);
    for target in held {
        reload(s, target, tx);
    }
}

/// A read that found no score: it was deleted, here or on another device, so
/// its tab closes as one deleted here does. True when it closed.
pub(crate) fn close_if_gone(
    s: &mut Luma,
    target: &Target,
    error: &LibraryError,
    tx: &mut Tx,
) -> bool {
    if !matches!(error.command(), Some(CommandError::NotFound(_))) {
        return false;
    }
    s.close_where(|open| open != target, tx);
    true
}

pub(crate) fn reload(s: &mut Luma, target: Target, _tx: &mut Tx) {
    let Target::Score { track, score, .. } = &target else {
        return;
    };
    let Some(editor) = crate::editor(s, &target) else {
        return;
    };
    let writes = editor.writes;
    let pending = s.library.score_contents(score, track);
    s.spawn(
        async move { pending.await.map(Resolved::of) },
        move |s, result, tx| {
            if let Err(error) = &result
                && close_if_gone(s, &target, error, tx)
            {
                return;
            }
            let mut previews = Vec::new();
            let mut changed = false;
            let mut split = false;
            let mut held = None;
            let mut failed = None;
            crate::edit_tab(s, &target, |editor| {
                // A read that overlapped a local edit or save may be older
                // than it: installing it would drop the selection and can put
                // back the old value. Storage still moved, so read again once
                // the editor's own write is in. A beat grid adjustment holds a
                // read off the same way until it is left; the read of one
                // just saved is what ends it.
                let adjusted = editor.grid_saved();
                let adjusting = editor.adjusting_grid() && !adjusted;
                if editor.dirty || editor.saving || editor.writes != writes || adjusting {
                    held = Some(editor.dirty || editor.saving || adjusting);
                    return;
                }
                match result {
                    Ok(resolved) => {
                        // An unchanged document must not discard this track's
                        // local edits, selection, previews, or undo history.
                        // The grid is part of what is read: the same clips on
                        // another grid are somewhere else in the track.
                        let regridded =
                            adjusted || editor.beats.as_deref() != resolved.contents.beats.as_ref();
                        if !regridded
                            && editor
                                .graph_score
                                .as_ref()
                                .is_some_and(|base| same_document(base, &resolved.contents.score))
                        {
                            previews.extend(editor.preview_failed.iter().cloned());
                            return;
                        }
                        // The preview of a saved adjustment gives way to what
                        // was saved.
                        editor.end_grid_edit();
                        // Keep the actual installed baseline so the rig
                        // recompiles changed clips.
                        let composited = editor.composited.clone();
                        // After a failed save the strips reflect the local edits,
                        // even though graph_score still holds the stored base.
                        let pictured = (!regridded)
                            .then(|| editor.graph_candidate().ok())
                            .flatten();
                        let updates = preview_changes(
                            pictured.as_ref(),
                            &resolved.contents.score,
                            &editor.preview_failed,
                        );
                        if let Err(error) = editor.install_contents(resolved) {
                            failed = Some(error);
                            return;
                        }
                        changed = true;
                        split = editor.dirty;
                        editor.composited = Some(composited.unwrap_or_else(|| Rc::from([])));
                        editor.history = History::default();
                        if regridded {
                            // A review is of one grid, and this is another.
                            editor.beat_verdict = BeatValidationVerdict::Unreviewed;
                            editor.beat_reason = None;
                        }
                        // A clip that is still there stays selected: the sheet
                        // is the selection, and a remote edit to another clip
                        // must not close it.
                        let clips = &editor.clips;
                        editor
                            .selected
                            .retain(|id| clips.iter().any(|clip| &clip.id == id));
                        editor.clipboard = None;
                        previews = updates;
                    }
                    Err(error) => {
                        if adjusted {
                            editor.end_grid_edit();
                        }
                        failed = Some(error.to_string());
                    }
                }
            });
            if let Some(error) = failed {
                s.report_failure("Could not reload the score", error);
            }
            crate::preview::refresh_for(s, target.clone(), previews);
            if changed {
                crate::composite::sync(s, &target);
            }
            match held {
                // The write's return reads it.
                Some(true) => {
                    let held = &mut crate::arrange(s).held;
                    if !held.contains(&target) {
                        held.push(target);
                    }
                }
                Some(false) => reload(s, target, tx),
                None if split => commit(s, target, tx),
                None => {}
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reload_refreshes_only_added_or_changed_clips_until_the_grid_changes() {
        let mut base = p::Score::default();
        for id in ["same", "edit", "gone"] {
            base.clips.insert(
                id.into(),
                p::Clip {
                    name: id.into(),
                    label: None,
                    start: 0.,
                    duration: 4.,
                    seed: 0,
                    selection: p::Selection::all(),
                    z_index: 0,
                    blend_mode: p::BlendMode::Replace,
                    graph: Default::default(),
                },
            );
        }
        let mut next = base.clone();
        next.clips.get_mut("edit").unwrap().duration = 8.;
        let added = next.clips.remove("gone").unwrap();
        next.clips.insert("added".into(), added);
        assert_eq!(
            preview_changes(Some(&base), &next, &HashSet::new()),
            ["added", "edit"].map(ClipId::from)
        );
        assert_eq!(
            preview_changes(None, &next, &HashSet::new()),
            ["added", "edit", "same"].map(ClipId::from)
        );
        // A failed local edit is reverted while another clip changes remotely.
        let mut pictured = base.clone();
        pictured.clips.get_mut("same").unwrap().duration = 12.;
        assert_eq!(
            preview_changes(Some(&pictured), &next, &HashSet::new()),
            ["added", "edit", "same"].map(ClipId::from)
        );
        let failed = ["same", "edit", "gone"]
            .map(ClipId::from)
            .into_iter()
            .collect();
        assert_eq!(
            preview_changes(Some(&base), &next, &failed),
            ["added", "edit", "same"].map(ClipId::from)
        );
        assert!(preview_changes(Some(&next), &next, &HashSet::new()).is_empty());
    }
}
