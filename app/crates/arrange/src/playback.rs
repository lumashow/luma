use std::time::{Duration, Instant};

use luma_core::LibraryError;
use luma_core::keymap::context;
use luma_core::workspace::{Mode, Target};
use luma_core::{Action, Luma};
use luma_lib::host_audio::HostAudioSnapshot;
use rune::Tx;

use crate::commands::{
    clear_clip_selection, copy_clips, toggle_loop_region, track_command, track_edit,
};
use crate::editor::{Editor, POLL};
use crate::input::Gesture;

pub(crate) fn on_action(s: &mut Luma, action: Action, tx: &mut Tx) -> bool {
    if s.workspace.mode() != Mode::Arrange {
        return false;
    }
    match action {
        Action::DismissOverlay if s.shell.overlay.is_none() => return dismiss(s, tx),
        Action::PlayPause => toggle(s, tx),
        Action::FollowPlayhead => crate::navigation::toggle_follow(s),
        Action::ToggleLoopRegion => toggle_loop_region(s),
        Action::DeleteClips => track_command(s, tx, Editor::delete),
        Action::SplitClips => track_command(s, tx, Editor::split),
        Action::DuplicateClips => track_command(s, tx, Editor::duplicate),
        Action::MoveClipsUp => track_command(s, tx, |editor| editor.move_lane(false)),
        Action::MoveClipsDown => track_command(s, tx, |editor| editor.move_lane(true)),
        Action::FitLanes => {
            crate::with_active(s, Editor::fit_lanes);
        }
        Action::OpenClipGraph => {
            crate::with_active(s, |editor| editor.graph_open = !editor.selected.is_empty());
        }
        // A field or the chat composer keeps its own edit actions; the keymap's
        // Timeline and Undoable scopes, for actions that come from outside the
        // keymap.
        Action::Undo if undoable(tx) => track_edit(s, tx, |editor| {
            editor.undo();
        }),
        Action::Redo if undoable(tx) => track_edit(s, tx, |editor| {
            editor.redo();
        }),
        Action::Cut if on_timeline(tx) => track_command(s, tx, Editor::cut),
        Action::Copy if on_timeline(tx) => copy_clips(s),
        Action::Paste if on_timeline(tx) => track_command(s, tx, Editor::paste),
        _ => return false,
    }
    true
}

fn on_timeline(tx: &Tx) -> bool {
    !tx.text_focused() && tx.focus_within(context::TRACK_EDITOR)
}

fn undoable(tx: &Tx) -> bool {
    !tx.text_focused()
        && (tx.focus_within(context::TRACK_EDITOR) || tx.focus_within(context::CLIP_GRAPH))
}

fn dismiss(s: &mut Luma, tx: &mut Tx) -> bool {
    if crate::timeline_menu::dismiss(s)
        || crate::comment::dismiss(s)
        || crate::score_switcher::dismiss(s)
    {
        return true;
    }
    let menu = crate::with_active(s, |editor| {
        std::mem::take(&mut editor.beat_reason_menu) || editor.sheet.dismiss_menu()
    });
    if menu == Some(true) {
        return true;
    }
    if crate::grid_edit::cancel(s, tx) || crate::sheet_host::close(s, tx) {
        return true;
    }
    clear_clip_selection(s)
}

pub(crate) fn on_frame(s: &mut Luma, _clock: f64, tx: &mut Tx) -> bool {
    let Some(target) = s
        .workspace
        .of_mode(Mode::Arrange)
        .map(|slot| slot.target.clone())
    else {
        // The track list is up, its tabs open behind it: none of them plays.
        if crate::arrange_ref(s)
            .editors
            .values()
            .any(|editor| editor.transport.playing)
        {
            park(s, None);
        }
        return false;
    };
    sync_audio(s);
    pause_away(s, &target);
    crate::composite::sync(s, &target);
    // The page's keyboard home: the tab holds focus whenever nothing else
    // does (so the graph page still undoes), and a layout change above the page
    // (the stage hidden) drops Rune's focus with the element path it was on.
    // A comment being written is the page's home while it is open.
    if s.workspace.mode() == Mode::Arrange && s.shell.overlay.is_none() {
        let (graph, writing) = crate::active(s).map_or((false, false), |editor| {
            (editor.clip_graph_shown(), editor.comment.is_some())
        });
        match tx.focused() {
            None if graph => tx.focus(context::CLIP_GRAPH, false),
            None if !writing => tx.focus(context::TRACK_EDITOR, false),
            None | Some(context::TRACK_EDITOR) if writing && !graph => {
                tx.focus(crate::comment::FIELD_KEY, false);
            }
            _ => {}
        }
    }
    let picking = luma_arrange_sheet::picker::is_open(s);
    let Some(editor) = crate::editor_mut(s, &target) else {
        return false;
    };
    // The dialog closes itself (Escape, Cancel, a click outside) without
    // telling its host, and the menu is what paints the insertion preview.
    let closed = !picking && editor.menu.take().is_some();
    if closed {
        editor.rev += 1;
    }
    // A view here cannot write, so it is cleared here; a
    // later selection always comes a frame after the one that emptied it.
    if editor.selected.is_empty() {
        editor.graph_open = false;
    }
    let now = Instant::now();
    let zoomed = editor.tick_zoom(now);
    let second = editor.transport.position as u64;
    let mut moved = false;
    if editor.transport.playing && !matches!(editor.gesture, Some(Gesture::Scrub)) {
        if let Some(position) = editor.transport.clock.position(now) {
            editor.transport.position = position.min(f64::from(editor.transport.duration)) as f32;
            editor.follow_playhead();
            moved = true;
        }
    }
    if editor.transport.playing || editor.zoom_motion.is_some() {
        tx.wake_after(Duration::ZERO);
    }
    if zoomed {
        editor.rev += 1;
        editor.redraw();
        return true;
    }
    if moved {
        let rebuild = editor.redraw();
        if rebuild {
            editor.rev += 1;
        }
        return rebuild || closed || editor.transport.position as u64 != second;
    }
    closed
}

/// The track plays for the page it is arranged on; any other page stops it.
/// Marked paused at once, so the frames until the transport answers do not
/// ask again.
fn pause_away(s: &mut Luma, target: &Target) {
    if s.workspace.mode() == Mode::Arrange {
        return;
    }
    let Some(editor) = crate::editor_mut(s, target) else {
        return;
    };
    // On return the stage installs the saved score without playback filters.
    if editor.audition.active() {
        editor.invalidate_composite();
    }
    if !editor.transport.playing {
        return;
    }
    editor.transport.playing = false;
    let position = editor.transport.position;
    set_playback(s, false, position);
}

fn sync_audio(s: &mut Luma) {
    if crate::arrange_ref(s).previewing {
        return;
    }
    let Some(front) = s
        .workspace
        .of_mode(Mode::Arrange)
        .map(|slot| slot.target.clone())
    else {
        return;
    };
    match crate::editor(s, &front) {
        Some(editor) if editor.transport.session.is_none() => {}
        _ => return,
    }
    park(s, Some(&front));
    activate(s, &front);
}

pub(crate) fn park(s: &mut Luma, keep: Option<&Target>) {
    let targets: Vec<Target> = crate::arrange_ref(s)
        .editors
        .keys()
        .filter(|target| Some(*target) != keep)
        .cloned()
        .collect();
    for target in targets {
        let Some(editor) = crate::editor_mut(s, &target) else {
            continue;
        };
        if editor.audition.active() {
            editor.invalidate_composite();
        }
        editor.transport.polling += 1;
        editor.transport.playing = false;
        editor.transport.ready = false;
        editor.transport.clock.reset();
        if let Some(session) = editor.transport.session.take() {
            s.spawn_if(s.library.pause(session), |_, _, _| false);
        }
    }
}

pub(crate) fn release(s: &mut Luma, editor: &Editor) {
    if let Some(session) = editor.transport.session {
        s.spawn_if(s.library.release_audio(session), |_, _, _| false);
    }
}

fn activate(s: &mut Luma, target: &Target) {
    let Some(editor) = crate::editor_mut(s, target) else {
        return;
    };
    if editor.transport.session.is_some() {
        return;
    }
    let track = editor.track_id.clone();
    let (session, pending) = s.library.load_audio(&track);
    let Some(editor) = crate::editor_mut(s, target) else {
        return;
    };
    editor.transport.session = Some(session);
    editor.transport.ready = false;
    editor.transport.playing = false;
    editor.transport.polling += 1;
    editor.transport.clock.reset();
    let target = target.clone();
    s.spawn(pending, move |s, result, _| {
        let Some(editor) = crate::editor_mut(s, &target) else {
            return;
        };
        if editor.transport.session != Some(session) {
            return;
        }
        if let Err(error) = result {
            editor.transport.ready = false;
            s.report_failure("Could not load the track for playback", error);
            return;
        }
        let (position, region) = (
            editor.transport.position,
            editor.loop_region.map(|(a, b)| (a as f32, b as f32)),
        );
        let setup = s.library.restore_audio(session, position, region);
        s.spawn(setup, move |s, result, _| {
            let Some(editor) = crate::editor_mut(s, &target) else {
                return;
            };
            if editor.transport.session != Some(session) {
                return;
            }
            editor.transport.ready = result.is_ok();
            editor.rev += 1;
            if let Err(error) = result {
                s.report_failure("Could not load the track for playback", error);
            }
            poll(s, &target, session);
        });
    });
}

pub(crate) fn toggle(s: &mut Luma, tx: &mut Tx) {
    let Some(editor) = crate::arranged(s) else {
        return;
    };
    let (playing, position) = (!editor.transport.playing, editor.transport.position);
    set_playback(s, playing, position);
    tx.wake_after(Duration::ZERO);
}

fn set_playback(s: &mut Luma, playing: bool, seconds: f32) {
    let Some(target) = s
        .workspace
        .of_mode(Mode::Arrange)
        .map(|slot| slot.target.clone())
    else {
        return;
    };
    let Some(editor) = crate::editor(s, &target) else {
        return;
    };
    let Some(session) = editor.transport.session.filter(|_| editor.transport.ready) else {
        return;
    };
    let done = move |s: &mut Luma, result: Result<(), LibraryError>, _: &mut Tx| {
        if crate::editor(s, &target).and_then(|editor| editor.transport.session) != Some(session) {
            return;
        }
        match result {
            Ok(()) => poll(s, &target, session),
            Err(error) if playing => s.report_failure("Could not start playback", error),
            Err(error) => s.report_failure("Could not pause playback", error),
        }
    };
    if playing {
        s.spawn(s.library.play(session, seconds), done);
    } else {
        s.spawn(s.library.pause(session), done);
    }
}

/// The playhead is already there.
pub(crate) fn seek(s: &mut Luma, seconds: f32) {
    let Some(session) = crate::active(s).and_then(|editor| editor.transport.session) else {
        return;
    };
    s.spawn(s.library.seek(session, seconds), |s, result, _| {
        if let Err(error) = result {
            s.report_failure("Could not move the playhead", error);
        }
    });
}

fn poll(s: &mut Luma, target: &Target, session: u64) {
    let Some(editor) = crate::editor_mut(s, target) else {
        return;
    };
    editor.transport.polling += 1;
    let generation = editor.transport.polling;
    next(s, target.clone(), session, generation, Duration::ZERO);
}

fn next(s: &mut Luma, target: Target, session: u64, generation: u64, after: Duration) {
    let pending = s.library.transport_after(after);
    s.spawn_if(pending, move |s, snapshot, tx| {
        let current =
            crate::editor(s, &target).is_some_and(|editor| editor.transport.polling == generation);
        if !current {
            return false;
        }
        let Polled { playing, rebuild } = apply(s, &target, session, snapshot, tx);
        if playing {
            next(s, target, session, generation, POLL);
        }
        rebuild
    });
}

/// What one transport reading did.
struct Polled {
    /// The transport plays on, so it is read again.
    playing: bool,
    /// The view reads what changed. A playing transport whose second and
    /// span did not change moves only live values, and an update that says
    /// it changed state runs the view whatever its `Tx` asks.
    rebuild: bool,
}

impl Polled {
    /// A reading for a session or a track no longer open: nothing to show.
    const UNHEARD: Self = Self {
        playing: false,
        rebuild: false,
    };
}

fn apply(
    s: &mut Luma,
    target: &Target,
    session: u64,
    snapshot: Result<HostAudioSnapshot, LibraryError>,
    tx: &mut Tx,
) -> Polled {
    let Some(editor) = crate::editor_mut(s, target) else {
        return Polled::UNHEARD;
    };
    let Ok(snapshot) = snapshot else {
        return Polled::UNHEARD;
    };
    if editor.transport.session != Some(session)
        || snapshot.session != session
        || snapshot.track_id.as_deref() != Some(editor.track_id.as_str())
    {
        return Polled::UNHEARD;
    }
    let status_second = snapshot.current_time.max(0.) as u64;
    let status = editor.transport.playing != snapshot.is_playing
        || editor.transport.status_second != status_second
        || editor.transport.duration != snapshot.duration_seconds;
    editor.transport.status_second = status_second;
    editor.transport.playing = snapshot.is_playing;
    if !matches!(editor.gesture, Some(Gesture::Scrub)) {
        let now = Instant::now();
        editor
            .transport
            .clock
            .observe(now, f64::from(snapshot.current_time), snapshot.is_playing);
        editor.transport.position = editor
            .transport
            .clock
            .position(now)
            .unwrap_or(f64::from(snapshot.current_time)) as f32;
    }
    if snapshot.is_loaded && snapshot.duration_seconds > 0. {
        editor.transport.duration = snapshot.duration_seconds;
    }
    editor.follow_playhead();
    // The toolbar is built with the view; the timeline's subtree only when
    // the scroll left the span its elements were built for.
    let redrawn = editor.redraw();
    if redrawn {
        editor.rev += 1;
    }
    if snapshot.is_playing {
        tx.wake_after(Duration::ZERO);
    }
    Polled {
        playing: snapshot.is_playing,
        rebuild: redrawn || status || !snapshot.is_playing,
    }
}
