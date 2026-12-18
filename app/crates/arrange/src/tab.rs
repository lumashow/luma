use std::rc::Rc;

use luma_arrange_doc::Score;
use luma_core::workspace::{Mode, Target};
use luma_core::{Event, LibraryError, Luma};
use rune::Tx;

use crate::document::{self, Resolved};
use crate::editor::Editor;

/// The score's name, number and whether the reader may write it are read
/// with everything else: an open names only the target. Until they land the
/// score is shown read-only, so nothing is written against a score whose
/// owner is not known yet.
pub(crate) fn open(s: &mut Luma, target: Target, _thread: Option<String>, tx: &mut Tx) {
    let Target::Score { track, score, .. } = target.clone() else {
        return;
    };
    tx.focus_when_shown(luma_core::keymap::context::TRACK_EDITOR, false);
    let replaced = s.workspace.open(target.clone(), || ());
    if let Some(replaced) = replaced {
        if replaced.target != target {
            document::commit(s, replaced.target.clone(), tx);
            s.emit(Event::Closed(replaced.target), tx);
        }
    }
    if crate::editor(s, &target).is_some() {
        crate::edit_tab(s, &target, |_| ());
        return;
    }
    let placeholder = Score {
        id: score.clone(),
        ordinal: 0,
        name: None,
        editable: false,
    };
    crate::arrange(s)
        .editors
        .insert(target.clone(), Editor::new(&target, placeholder));
    crate::waveform::load_gpu(s, &target, track.clone(), 0);

    let scores = s.library.scores_across_venues(&track);
    let summary = {
        let score = score.clone();
        async move {
            scores
                .await
                .map(|rows| rows.into_iter().find(|row| row.id == score))
        }
    };
    let waveform = s.library.track_waveform(&track);
    let validation = s.library.track_beat_validation(&track);
    let verdicts = s.library.score_clip_feedback(&score);
    let contents = s.library.score_contents(&score, &track);
    // The reads do not depend on each other and each is already its own
    // task, so awaiting them in order costs nothing and keeps the assignment
    // in one place.
    let load = async move {
        let summary = summary.await;
        let waveform = waveform.await;
        let validation = validation.await;
        let verdicts = verdicts.await;
        let contents = contents.await.map(Resolved::of);
        (summary, waveform, validation, verdicts, contents)
    };
    // Where the keyboard was as the load began: the load may take it only
    // from there.
    let before = tx.focused_path().map(str::to_owned);
    s.spawn(
        load,
        move |s, (summary, waveform, validation, verdicts, contents), tx| {
            if let Err(error) = &summary {
                log::warn!("Could not read the score's name: {error}");
            }
            crate::edit_tab(s, &target, |editor| {
                if let Ok(Some(summary)) = summary {
                    editor.score.ordinal = summary.ordinal;
                    editor.score.name = summary.name;
                    editor.score.editable = summary.editable;
                }
                editor.loaded = true;
                match waveform {
                    Ok(waveform) => {
                        editor.transport.duration = waveform.duration_seconds as f32;
                        editor.peaks = crate::waveform::Peaks::of(&waveform).map(Rc::new);
                        editor.waveform = Some(Rc::new(waveform));
                    }
                    Err(error) => {
                        log::warn!("Could not open the track's waveform: {error}");
                        editor.load_failed = true;
                    }
                }
                if let Ok(resolved) = &contents {
                    editor.beats = resolved.contents.beats.clone().map(Rc::new);
                }
                match validation {
                    Ok(grid) => {
                        if let Some(validation) = grid
                            .filter(|validation| Some(&validation.grid) == editor.beats.as_deref())
                        {
                            editor.beat_verdict = validation.verdict;
                            editor.beat_reason = validation.reason;
                        }
                    }
                    // The verdict is a nicety on a timeline that works without it.
                    Err(error) => log::warn!("Could not read the beat check: {error}"),
                }
                match verdicts {
                    Ok(verdicts) => editor.bad_clips = crate::timeline_menu::bad_clips(verdicts),
                    // Only the timeline menu's wording depends on it.
                    Err(error) => log::warn!("Could not read the clips' feedback: {error}"),
                }
            });
            // The press that opened the score may have left the keyboard on
            // whatever it pressed; the timeline takes it once it is up. A
            // late load must not take it from what the person moved on to: a
            // field, a float, a dialog (a model picker lost its arrows, a
            // composer its typing).
            let unmoved = tx
                .focused_path()
                .is_none_or(|now| Some(now) == before.as_deref());
            if crate::active_target(s).as_ref() == Some(&target)
                && s.workspace.mode() == Mode::Arrange
                && s.shell.overlay.is_none()
                && !tx.text_focused()
                && unmoved
            {
                tx.focus(luma_core::keymap::context::TRACK_EDITOR, false);
            }
            install(s, target, contents, tx);
        },
    );
}

fn install(s: &mut Luma, target: Target, contents: Result<Resolved, LibraryError>, tx: &mut Tx) {
    if let Err(error) = &contents
        && document::close_if_gone(s, &target, error, tx)
    {
        return;
    }
    let mut previews = Vec::new();
    let mut split = false;
    let mut failed = None;
    crate::edit_tab(s, &target, |editor| match contents {
        Ok(resolved) => match editor.install_contents(resolved) {
            Ok(()) => {
                previews = editor.clips.iter().map(|clip| clip.id.clone()).collect();
                split = editor.dirty;
            }
            Err(error) => failed = Some(error),
        },
        Err(error) => failed = Some(error.to_string()),
    });
    if let Some(error) = failed {
        s.report_failure("Could not open this score", error);
    }
    crate::preview::refresh_for(s, target.clone(), previews);
    crate::composite::sync(s, &target);
    if split {
        document::commit(s, target, tx);
    }
}
