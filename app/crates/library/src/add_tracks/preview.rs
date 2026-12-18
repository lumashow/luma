//! One preview at a time, on the app's one player — the same host session
//! machinery the track editor plays through (`Library::load_file_audio`), so a
//! preview and a track cannot sound together: starting one parks the editor's
//! audio, and stopping one hands it back.
//!
//! # When a preview ends
//!
//! A preview belongs to one dialog, on the source route, browsing the source
//! it was started in. [`reap_preview`] checks exactly that on every frame and
//! stops a preview that has lost any of the three — which is what makes
//! "stops when the dialog closes, the source changes, or an import starts"
//! one rule rather than a call remembered at each of those places.

use std::rc::Rc;
use std::time::Duration;

use luma_core::{Event, Luma};
use rune::Tx;

use super::{Route, dialog};
use crate::{library, library_mut};

/// Where a preview starts, as a fraction of the track: past the intro, into
/// the body of the track.
const PREVIEW_START: f32 = 0.35;
pub(super) const SEEK_STEP: f32 = 10.0;
/// How often a playing preview reads the transport. The scrub bar is a few
/// hundred pixels for minutes of audio, so this is several frames per pixel.
const POLL: Duration = Duration::from_millis(100);

pub(crate) struct SourcePreview {
    /// The dialog instance, and the source generation inside it, this preview
    /// was started from.
    dialog: u64,
    source_generation: u64,
    pub(super) track_id: String,
    session: u64,
    /// `None` while the file decodes.
    pub(super) loaded: Option<Loaded>,
    pub(super) playing: bool,
    /// Playhead, in seconds of the file.
    pub(super) position: f32,
    /// A pointer is dragging the scrub bar: the transport's own position is
    /// stale until it lets go, so polls do not move the playhead meanwhile.
    pub(super) scrubbing: bool,
    pub(super) failed: bool,
    poll: u64,
}

pub(super) struct Loaded {
    pub(super) duration: f32,
    /// Peaks in `0..=1`, start to end — the scrub bar's waveform.
    pub(super) overview: Rc<[f32]>,
}

impl SourcePreview {
    pub(super) fn fraction(&self) -> f32 {
        match &self.loaded {
            Some(loaded) if loaded.duration > 0.0 => {
                (self.position / loaded.duration).clamp(0.0, 1.0)
            }
            _ => 0.0,
        }
    }
}

fn preview_mut(s: &mut Luma) -> Option<&mut SourcePreview> {
    library_mut(s).preview.as_mut()
}

pub(super) fn toggle_source_preview(s: &mut Luma, track_id: &str, tx: &mut Tx) {
    let current = library(s)
        .preview
        .as_ref()
        .filter(|preview| preview.track_id == track_id && !preview.failed)
        .map(|preview| {
            (
                preview.session,
                preview.playing,
                preview.position,
                preview.loaded.as_ref().map(|l| l.duration),
            )
        });
    let Some((session, playing, position, duration)) = current else {
        start_source_preview(s, track_id, tx);
        return;
    };
    let Some(duration) = duration else {
        // Still decoding: a second press means "never mind".
        stop_source_preview(s, tx);
        return;
    };
    if playing {
        if let Some(preview) = preview_mut(s) {
            preview.playing = false;
        }
        sent(s.library.pause(session));
    } else {
        // Finished playing: a press plays it again from the top.
        let from = if position >= duration - 0.05 {
            0.0
        } else {
            position
        };
        if let Some(preview) = preview_mut(s) {
            preview.position = from;
            preview.playing = true;
        }
        sent(s.library.play(session, from));
        poll_source_preview(s, session);
    }
}

fn start_source_preview(s: &mut Luma, track_id: &str, tx: &mut Tx) {
    let Some(state) = dialog(s) else {
        return;
    };
    let Some(track) = state
        .source_rows
        .iter()
        .find(|track| track.id == track_id)
        .cloned()
    else {
        return;
    };
    let (dialog, source_generation) = (state.instance, state.source_generation);
    // Handing the player from one preview to the next, not back to the
    // editor — giving the editor its audio only to take it away again would
    // leave it holding a session that is already gone.
    end_source_preview(s);
    let mut preview = SourcePreview {
        dialog,
        source_generation,
        track_id: track.id.clone(),
        session: 0,
        loaded: None,
        playing: false,
        position: 0.0,
        scrubbing: false,
        failed: false,
        poll: 0,
    };
    let Some(path) = track.file_path.clone() else {
        preview.failed = true;
        library_mut(s).preview = Some(preview);
        return;
    };
    let (session, pending) = s.library.load_file_audio(&path);
    preview.session = session;
    library_mut(s).preview = Some(preview);
    s.emit(Event::PreviewPlayer(true), tx);
    s.spawn(pending, move |s, result, _tx| {
        let Some(preview) = preview_mut(s).filter(|preview| preview.session == session) else {
            return;
        };
        let play = match result {
            Ok(Some(file)) => {
                preview.position = file.duration_seconds * PREVIEW_START;
                preview.playing = true;
                preview.loaded = Some(Loaded {
                    duration: file.duration_seconds,
                    overview: file.overview.into(),
                });
                preview.position
            }
            // A newer load took the player first.
            Ok(None) => return,
            Err(error) => {
                log::warn!("Could not load the track to preview: {error}");
                preview.failed = true;
                return;
            }
        };
        let pending = s.library.play(session, play);
        s.spawn(pending, move |s, result, _tx| {
            let Some(preview) = preview_mut(s).filter(|preview| preview.session == session) else {
                return;
            };
            match result {
                Ok(()) => poll_source_preview(s, session),
                Err(error) => {
                    log::warn!("Could not play the track preview: {error}");
                    preview.playing = false;
                    preview.failed = true;
                }
            }
        });
    });
}

fn poll_source_preview(s: &mut Luma, session: u64) {
    let Some(preview) = preview_mut(s).filter(|preview| preview.session == session) else {
        return;
    };
    preview.poll = preview.poll.wrapping_add(1);
    let poll = preview.poll;
    read_transport(s, session, poll, Duration::ZERO);
}

fn read_transport(s: &Luma, session: u64, poll: u64, after: Duration) {
    let pending = s.library.transport_after(after);
    s.spawn_if(pending, move |s, snapshot, tx| {
        let Some(preview) =
            preview_mut(s).filter(|preview| preview.session == session && preview.poll == poll)
        else {
            return false;
        };
        let Ok(snapshot) = snapshot else {
            return false;
        };
        if snapshot.session != session {
            library_mut(s).preview = None;
            s.emit(Event::PreviewPlayer(false), tx);
            return true;
        }
        if !preview.scrubbing {
            preview.position = snapshot.current_time;
            preview.playing = snapshot.is_playing;
        }
        if preview.playing || preview.scrubbing {
            read_transport(s, session, poll, POLL);
        }
        true
    });
}

pub(super) fn seek_source_preview(s: &mut Luma, seconds: f32) {
    let Some(preview) = preview_mut(s) else {
        return;
    };
    let Some(loaded) = &preview.loaded else {
        return;
    };
    let seconds = seconds.clamp(0.0, loaded.duration);
    preview.position = seconds;
    let (session, playing) = (preview.session, preview.playing);
    if playing {
        sent(s.library.play(session, seconds));
    } else {
        sent(s.library.seek(session, seconds));
    }
}

/// Shift+←/→: `false` when there is no preview to move, so the key can fall
/// through to the field.
pub(super) fn nudge_source_preview(s: &mut Luma, delta: f32) -> bool {
    let Some(position) = library(s)
        .preview
        .as_ref()
        .filter(|preview| preview.loaded.is_some())
        .map(|preview| preview.position)
    else {
        return false;
    };
    seek_source_preview(s, position + delta);
    true
}

pub(super) fn set_source_preview_scrubbing(s: &mut Luma, scrubbing: bool) {
    let Some(preview) = preview_mut(s) else {
        return;
    };
    preview.scrubbing = scrubbing;
    let (session, playing) = (preview.session, preview.playing);
    if !scrubbing && playing {
        poll_source_preview(s, session);
    }
}

/// Releasing stops it: the host unloads the session's audio.
fn end_source_preview(s: &mut Luma) -> bool {
    match library_mut(s).preview.take() {
        Some(preview) => {
            sent(s.library.release_audio(preview.session));
            true
        }
        None => false,
    }
}

/// Stop the preview and give the open score its audio back.
pub(crate) fn stop_source_preview(s: &mut Luma, tx: &mut Tx) {
    if end_source_preview(s) {
        s.emit(Event::PreviewPlayer(false), tx);
    }
}

/// Library commands start
/// on its runtime when they are called; the future only carries the reply,
/// and a control the host refuses (a session that is already gone) has
/// nothing to report to anyone.
fn sent<T>(command: impl std::future::Future<Output = T>) {
    drop(command);
}

pub(super) fn reap_preview(s: &mut Luma, tx: &mut Tx) -> bool {
    let Some(preview) = &library(s).preview else {
        return false;
    };
    let alive = dialog(s).is_some_and(|state| {
        state.instance == preview.dialog
            && state.source_generation == preview.source_generation
            && state.route() == Route::SourceLibrary
    });
    if alive {
        return false;
    }
    stop_source_preview(s, tx);
    true
}
