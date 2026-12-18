use std::collections::hash_map::DefaultHasher;
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use luma_core::workspace::{Mode, Target};
use luma_core::{LibraryError, Luma};
use luma_lib::controls::perform::PartKind;
use luma_lib::dispatch::handlers::inputs::{Binding, Mode as InputMode};
use luma_lib::models::perform::{
    CellContent, LightStyle, ListValue, PerformLayout, PerformPattern, PerformSource,
};
use rune::Tx;

use crate::body::{self, HELD_FOR, Perform, StylePick};
use crate::deck_strip::{self, GridKey, Wave, WaveKey, WaveState};
use crate::surface::{self, Edit, Rect};
use crate::{Named, body_mut, live, live_mut};

const POLL: Duration = Duration::from_millis(40);
/// The venue's own controls come from its patterns, which change rarely:
/// read them every this many polls.
const CONTROLS_EVERY: u64 = 25;
const SAVE_COLOR_AFTER: Duration = Duration::from_millis(300);

type Request<T> = Pin<Box<dyn Future<Output = Result<T, LibraryError>> + Send>>;

pub fn after_request(
    s: &Luma,
    what: &'static str,
    pending: impl Future<Output = Result<(), LibraryError>> + Send + 'static,
) {
    s.spawn_if(pending, move |s, done, _| match done {
        Ok(()) => false,
        Err(error) => {
            s.report_failure(what, error);
            true
        }
    });
}

pub fn open(s: &mut Luma, target: Target) {
    s.workspace.open(target.clone(), || ());
    if live(s).bodies.contains_key(&target) {
        if let Some(state) = body_mut(s, &target).filter(|state| state.stale) {
            state.stale = false;
            reload_set(s, &target);
        }
        return;
    }
    let venue = target.venue().to_owned();
    let rev = live(s).frames.rev.clone();
    live_mut(s)
        .bodies
        .insert(target.clone(), Perform::new(venue, rev));
    poll(s, target.clone());
    reload_set(s, &target);
}

/// Following and the controls carry on; the show does not stop because a
/// body did.
pub fn close(s: &Luma, state: &Perform) {
    if state.learning.is_some() {
        let cancel = s.library.input_cancel_learn();
        s.spawn_if(cancel, |_, _, _| false);
    }
}

/// Settings and dialogs sit over the page and change nothing.
fn sync_live_page(s: &mut Luma) {
    let shown = s
        .workspace
        .active()
        .filter(|target| {
            s.workspace.mode() == Mode::Live && matches!(target, Target::Perform { .. })
        })
        .cloned();
    if live(s).live_page == shown {
        return;
    }
    let left = std::mem::replace(&mut live_mut(s).live_page, shown.clone());
    let stopped = left.is_some();
    if let Some(left) = left {
        if let Some(state) = body_mut(s, &left) {
            let source = state.follow.as_ref().and_then(|f| f.source.clone());
            state.away.get_or_insert(source);
        }
        live_mut(s).leaving += 1;
        let leave = s.library.perform_leave();
        s.spawn_if(leave, |s, left, _| {
            if let Err(error) = left {
                log::warn!("Could not stop Live: {error}");
            }
            let area = live_mut(s);
            area.leaving -= 1;
            if area.leaving == 0 {
                if let Some(target) = area.returning.take() {
                    resume(s, target);
                }
            }
            false
        });
    }
    let Some(target) = shown else {
        return;
    };
    let returning = body_mut(s, &target).is_some_and(|state| state.away.is_some());
    if !stopped && !returning {
        return; // Opened for the first time: the page started itself.
    }
    if live(s).leaving > 0 {
        live_mut(s).returning = Some(target);
    } else {
        resume(s, target);
    }
}

fn resume(s: &mut Luma, target: Target) {
    if live(s).live_page.as_ref() != Some(&target) {
        return;
    }
    let source = body_mut(s, &target)
        .and_then(|state| state.away.take())
        .flatten();
    reload_set(s, &target);
    if source.is_some() {
        follow_source(s, &target, source);
    }
}

fn open_inputs(s: &Luma, target: &Target) {
    let opened = s.library.input_open(target.venue());
    let target = target.clone();
    s.spawn(opened, move |s, opened, _| match opened {
        Ok(inputs) => {
            if let Some(state) = body_mut(s, &target) {
                state.inputs = Some(inputs);
            }
        }
        Err(error) => s.report_failure("Could not open the inputs", error),
    });
}

fn poll(s: &mut Luma, target: Target) {
    sync_live_page(s);
    let Some(state) = live_mut(s).bodies.get_mut(&target) else {
        return;
    };
    state.polls += 1;
    let (polls, venue) = (state.polls, state.venue_id.clone());
    let library = &s.library;
    let follow = library.perform_state();
    let inputs = library.input_state();
    let controls = (polls % CONTROLS_EVERY == 1).then(|| library.control_list(&venue));
    let player = library.transport_after(Duration::ZERO);
    let read = async move {
        let follow = follow.await;
        let inputs = inputs.await;
        let player = player.await;
        let controls = match controls {
            Some(controls) => Some(controls.await),
            None => None,
        };
        (follow, inputs, controls, player)
    };
    s.spawn_if(read, move |s, polled, _| {
        let changed = land(s, &target, polls, polled);
        let next = target.clone();
        if body_mut(s, &target).is_some() {
            s.spawn_if(s.library.debounce(POLL), move |s, (), _| {
                poll(s, next);
                false
            });
        }
        changed
    });
}

type Polled = (
    Result<luma_lib::models::perform::PerformState, LibraryError>,
    Result<luma_lib::dispatch::handlers::inputs::InputState, LibraryError>,
    Option<Result<Vec<luma_lib::controls::Control>, LibraryError>>,
    Result<luma_lib::host_audio::HostAudioSnapshot, LibraryError>,
);

/// What only moves between polls is painted from the clock without a
/// rebuild.
fn land(
    s: &mut Luma,
    target: &Target,
    polled: u64,
    (follow, inputs, controls, player): Polled,
) -> bool {
    let frames = live(s).frames.clone();
    let Some(state) = body_mut(s, target) else {
        return false;
    };
    if let Ok(player) = player {
        state.player = Some(player);
    }
    // A failed read keeps what we knew: dropping to `None` would flash the
    // chooser to Off until the next poll.
    let mut installed = false;
    if let Ok(follow) = follow {
        if state
            .choosing
            .as_ref()
            .is_some_and(|choice| body::same_source(choice.as_ref(), follow.source.as_ref()))
        {
            state.choosing = None;
        }
        installed = follow.bank.installs != state.installs;
        state.installs = follow.bank.installs;
        state.follow = Some(follow);
        state.polled_at = Instant::now();
    }
    if let Ok(inputs) = inputs {
        // Learning ended somewhere other than here: a binding landed, or it
        // was cancelled.
        if inputs.learning.is_none() && polled > state.learning_since {
            state.learning = None;
        }
        state.inputs = Some(inputs);
    }
    match controls {
        Some(Ok(controls)) => state.controls = controls,
        // A background read: keep what we knew, as above.
        Some(Err(error)) => log::warn!("could not read the controls: {error}"),
        None => {}
    }
    let held = state.held.len();
    state.held.retain(|_, (_, at)| at.elapsed() < HELD_FOR);
    let released = held != state.held.len();
    let (new_waves, new_grids, new_clips) = state.sync_deck_views();
    // The set was installed anew: read it, for what changed in it without
    // this page, such as Select's blends.
    let reread = installed && state.patterns.is_some();
    if let Some(follow) = &state.follow {
        let tap_beat = state
            .look(luma_lib::controls::perform::TAP)
            .and_then(|look| look.beat)
            .map(usize::from);
        state
            .ticks
            .land(follow, state.bpm(), state.deck_span, tap_beat);
        for deck in &follow.decks {
            if let Some(Some(WaveState::Ready(wave))) =
                deck_strip::wave_key(deck).map(|key| state.waves.get(&key))
            {
                state.ticks.set_text(
                    &format!("remaining-{}", deck.id),
                    deck_strip::remaining(wave.duration, deck.position),
                );
            }
        }
        if let Some((_, Some(beat))) = state.tempo() {
            state
                .ticks
                .set_text("tempo-meta", deck_strip::tempo_meta(beat));
        }
    }
    frames
        .moving
        .store(state.ticks.clock.borrow().moving(), Ordering::Relaxed);
    let shown = fingerprint(state);
    let changed = shown != state.shown || released;
    state.shown = shown;
    let loads = !new_waves.is_empty() || !new_grids.is_empty() || !new_clips.is_empty();
    for key in new_waves {
        load_wave(s, target, key);
    }
    for key in new_grids {
        load_grid(s, target, key);
    }
    for track in new_clips {
        load_clips(s, target, track);
    }
    if reread {
        read_set(s, target, false);
    }
    changed || loads
}

fn fingerprint(state: &Perform) -> u64 {
    let mut hasher = DefaultHasher::new();
    if let Some(follow) = &state.follow {
        let mut value = serde_json::to_value(follow).unwrap_or_default();
        if let Some(object) = value.as_object_mut() {
            object.remove("buttons");
            object.remove("colors");
            object.remove("clock");
            // The Tap cell's beat is painted from the clock.
            if let Some(surface) = object.get_mut("surface").and_then(|v| v.as_object_mut()) {
                surface.remove(luma_lib::controls::perform::TAP);
            }
            object.insert(
                "lastHeardMs".into(),
                serde_json::Value::Bool(follow.last_heard_ms.is_some()),
            );
            if let Some(decks) = object.get_mut("decks").and_then(|d| d.as_array_mut()) {
                for deck in decks.iter_mut().filter_map(|d| d.as_object_mut()) {
                    deck.remove("position");
                }
            }
        }
        value.to_string().hash(&mut hasher);
        for deck in &follow.decks {
            let beats =
                deck_strip::grid_key(deck).and_then(|key| state.grids.get(&key).cloned().flatten());
            deck_strip::card_label(deck, beats.as_deref()).hash(&mut hasher);
            (deck.position <= 0.05).hash(&mut hasher);
        }
        match state.tempo() {
            Some((bpm, _)) => format!("{bpm:.1}").hash(&mut hasher),
            None => 0.hash(&mut hasher),
        }
        for name in follow.bank.buttons.keys() {
            (state.value(name, 0.) > 0.5).hash(&mut hasher);
        }
        for name in follow.bank.colors.keys() {
            body::hex(state.color(name)).hash(&mut hasher);
        }
    }
    if let Some(inputs) = &state.inputs {
        serde_json::to_string(inputs)
            .unwrap_or_default()
            .hash(&mut hasher);
    }
    if let Some(player) = &state.player {
        (player.is_loaded, player.is_playing, player.session).hash(&mut hasher);
    }
    for control in &state.controls {
        (&control.name, control.value.to_bits()).hash(&mut hasher);
    }
    hasher.finish()
}

pub fn set_value(s: &mut Luma, target: &Target, name: &str, value: f32) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    let value = f64::from(value.clamp(0., 1.));
    state.held.insert(name.to_owned(), (value, Instant::now()));
    let set = s.library.perform_control(name, value);
    after_request(s, "The value was not set", set);
}

pub fn press_part(s: &mut Luma, target: &Target, name: &str, kind: PartKind, down: bool) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    match state.pressed.take() {
        _ if down => state.pressed = Some(name.to_owned()),
        Some(pressed) if pressed == name => {}
        pressed => {
            state.pressed = pressed;
            return;
        }
    }
    state.presses.push_back((name.to_owned(), kind, down));
    if !state.pressing {
        send_press(s, target.clone());
    }
}

fn send_press(s: &mut Luma, target: Target) {
    let Some(state) = body_mut(s, &target) else {
        return;
    };
    let Some((name, kind, down)) = state.presses.pop_front() else {
        state.pressing = false;
        return;
    };
    state.pressing = true;
    let request: Request<()> = match kind {
        PartKind::Tap => Box::pin(s.library.perform_control(&name, f64::from(u8::from(down)))),
        _ => Box::pin(s.library.perform_press(vec![(name, down)])),
    };
    s.spawn_if(request, move |s, done, _| {
        let failed = done.is_err();
        if let Err(error) = done {
            s.report_failure("The press did not go through", error);
        }
        send_press(s, target);
        failed
    });
}

pub fn learn(s: &mut Luma, target: &Target, name: &str, mode: InputMode) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    if state.learning.as_deref() == Some(name) {
        return stop_learning(s, target);
    }
    state.learning = Some(name.to_owned());
    state.learning_since = state.polls;
    let learn = s.library.input_learn(target.venue(), name, mode);
    let (target, name) = (target.clone(), name.to_owned());
    s.spawn(learn, move |s, learned, _| {
        let Some(state) = body_mut(s, &target) else {
            return;
        };
        if state.learning.as_deref() == Some(name.as_str()) {
            state.learning = None;
            if let Err(error) = learned {
                s.report_failure("Nothing was learned", error);
            }
        }
    });
}

pub fn stop_learning(s: &mut Luma, target: &Target) {
    if let Some(state) = body_mut(s, target) {
        if state.learning.take().is_some() {
            let cancel = s.library.input_cancel_learn();
            after_request(s, "Could not stop learning", cancel);
        }
    }
}

pub fn map_page(s: &mut Luma, target: &Target, controller_id: &str) {
    let Some(page) = body_mut(s, target)
        .and_then(|state| state.page())
        .map(|page| page.id.clone())
    else {
        return;
    };
    let map = s
        .library
        .input_map_page(target.venue(), controller_id, &page);
    after_request(s, "The page was not mapped to the controller", map);
}

pub fn edit_surface(s: &mut Luma, target: &Target, edit: Edit, _tx: &mut Tx) {
    if matches!(
        edit,
        Edit::View(_) | Edit::Page(_) | Edit::Select(_) | Edit::Adding(_)
    ) {
        stop_learning(s, target);
        if let Some(state) = body_mut(s, target) {
            state.group_menu = false;
            state.value = None;
        }
    }
    apply_surface(s, target, edit);
}

pub fn apply_surface(s: &mut Luma, target: &Target, edit: Edit) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    let Some(layout) = state.layout.as_mut() else {
        return;
    };
    let changed = match state.surface.apply(layout, edit) {
        Ok(true) => Some(layout.clone()),
        Ok(false) => None,
        // The surface's refusals are already said for a person.
        Err(message) => return s.report(message),
    };
    if let Some(layout) = changed {
        state.edits += 1;
        let save = s.library.save_perform_layout(target.venue(), layout);
        after_request(s, "The layout was not saved", save);
    }
}

#[derive(Clone, Copy)]
pub enum BindingChange {
    NextMode,
    Invert,
    Remove,
}

pub fn change_binding(s: &mut Luma, target: &Target, binding: &Binding, change: BindingChange) {
    let venue = target.venue();
    let pending = match change {
        BindingChange::NextMode => s.library.input_update_binding(
            venue,
            &binding.id,
            body::next_mode(binding.mode),
            binding.invert,
        ),
        BindingChange::Invert => {
            s.library
                .input_update_binding(venue, &binding.id, binding.mode, !binding.invert)
        }
        BindingChange::Remove => {
            let unbind = s.library.input_unbind(venue, &binding.id);
            return after_request(s, "The binding was not removed", unbind);
        }
    };
    after_request(s, "The binding was not changed", pending);
}

pub fn follow_source(s: &mut Luma, target: &Target, source: Option<PerformSource>) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    state.choosing = Some(source.clone());
    let request: Request<()> = match source {
        Some(source) => Box::pin(s.library.perform_start(target.venue(), source)),
        None => Box::pin(s.library.perform_stop()),
    };
    let target = target.clone();
    s.spawn_if(request, move |s, done, _| {
        let Err(error) = done else {
            return false;
        };
        // The backend fell back to not following; show that.
        if let Some(state) = body_mut(s, &target) {
            state.choosing = None;
        }
        s.report_failure("Could not follow that source", error);
        true
    });
}

/// A waveform built before the stage adopts the window's device would sit on
/// a device the window cannot sample, so a GPU build waits for it.
const GPU_READY_WAIT: Duration = Duration::from_millis(250);
const GPU_READY_TRIES: u32 = 40;

fn wave_signal(s: &Luma, key: &WaveKey) -> Request<luma_lib::models::waveforms::WaveformSignal> {
    match key {
        WaveKey::Media(hash) => Box::pin(s.library.perform_media_signal(hash)),
        WaveKey::Track(track_id) => Box::pin(s.library.track_waveform_signal(track_id)),
    }
}

/// The CPU's peaks, and the GPU's waveform from the same read when the stage
/// can take it now; otherwise [`load_gpu_wave`] builds that once it can.
fn load_wave(s: &Luma, target: &Target, key: WaveKey) {
    let signal = wave_signal(s, &key);
    let gpu = s
        .stage
        .waveform
        .as_ref()
        .map(|link| (link.ready, link.build));
    let built = async move {
        signal.await.map(|signal| {
            let mut wave = Wave::build(&signal, f64::from(luma_lib::audio::SAMPLE_RATE));
            if let Some((_, build)) = gpu.filter(|(ready, _)| ready()) {
                wave.gpu = build(&signal)
                    .inspect_err(|error| {
                        log::warn!("Could not build a deck's GPU waveform: {error}")
                    })
                    .ok();
            }
            wave
        })
    };
    let target = target.clone();
    s.spawn(built, move |s, built, _| {
        let Some(state) = body_mut(s, &target) else {
            return;
        };
        // A deck moved on while this was read: nothing shows it now.
        let Some(slot) = state.waves.get_mut(&key) else {
            return;
        };
        let mut late = false;
        *slot = match built {
            Ok(wave) => {
                late = wave.gpu.is_none() && gpu.is_some_and(|(ready, _)| !ready());
                WaveState::Ready(Rc::new(wave))
            }
            Err(error) => {
                log::warn!("Could not build a deck's waveform: {error}");
                WaveState::Failed
            }
        };
        if late {
            load_gpu_wave(s, &target, key, 1);
        }
    });
}

/// The GPU waveform for a wave the CPU already draws, once the stage can
/// take it.
fn load_gpu_wave(s: &Luma, target: &Target, key: WaveKey, tries: u32) {
    let Some(link) = s.stage.waveform.as_ref() else {
        return;
    };
    if !(link.ready)() {
        if tries < GPU_READY_TRIES {
            let target = target.clone();
            s.after_if(GPU_READY_WAIT, move |s, _| {
                load_gpu_wave(s, &target, key, tries + 1);
                false
            });
        }
        return;
    }
    let (signal, build) = (wave_signal(s, &key), link.build);
    let built = async move {
        let signal = signal.await.map_err(|error| error.to_string())?;
        build(&signal)
    };
    let target = target.clone();
    s.spawn(built, move |s, built, _| {
        let gpu = match built {
            Ok(gpu) => gpu,
            Err(error) => {
                log::warn!("Could not build a deck's GPU waveform: {error}");
                return;
            }
        };
        let Some(state) = body_mut(s, &target) else {
            return;
        };
        if let Some(WaveState::Ready(wave)) = state.waves.get_mut(&key) {
            let mut with_gpu = (**wave).clone();
            with_gpu.gpu = Some(gpu);
            *wave = Rc::new(with_gpu);
        }
    });
}

fn load_clips(s: &Luma, target: &Target, track: String) {
    let read = s.library.deck_scores(&track, target.venue());
    let laid = async move {
        match read.await {
            Ok(scores) => {
                let mut clips = Vec::new();
                let mut below = 0;
                for contents in scores {
                    match luma_arrange_doc::clip_spans(&contents.score, contents.beats.as_ref()) {
                        Ok(spans) => {
                            let rows = spans.iter().map(|span| span.row + 1).max().unwrap_or(0);
                            clips.extend(spans.into_iter().map(|mut span| {
                                span.row += below;
                                span
                            }));
                            below += rows;
                        }
                        Err(error) => log::warn!("could not lay out a deck's clips: {error}"),
                    }
                }
                Some(clips)
            }
            Err(error) => {
                log::warn!("could not read a deck's scores: {error}");
                None
            }
        }
    };
    let target = target.clone();
    s.spawn(laid, move |s, clips, _| {
        if let Some(slot) = body_mut(s, &target).and_then(|state| state.clips.get_mut(&track)) {
            *slot = clips.map(Rc::new);
        }
    });
}

fn load_grid(s: &Luma, target: &Target, key: GridKey) {
    let beats: Request<Option<luma_lib::models::beat_grid::BeatGrid>> = match &key {
        GridKey::Media(hash, _) => Box::pin(s.library.perform_media_beats(hash)),
        GridKey::Track(track_id) => Box::pin(s.library.track_beats(track_id, None)),
    };
    let target = target.clone();
    s.spawn(beats, move |s, beats, _| {
        if let Some(slot) = body_mut(s, &target).and_then(|state| state.grids.get_mut(&key)) {
            *slot = beats.ok().flatten().map(Rc::new);
        }
    });
}

pub fn reload_set(s: &mut Luma, target: &Target) {
    open_inputs(s, target);
    read_set(s, target, true);
}

fn read_set(s: &mut Luma, target: &Target, open: bool) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    let venue_id = state.venue_id.clone();
    let edits = state.edits;
    let library = &s.library;
    let patterns = library.perform_patterns(&venue_id);
    let layout = library.perform_layout(&venue_id);
    let controls = library.control_list(&venue_id);
    let groups = library.venue_groups(&venue_id);
    let open = open.then(|| library.perform_open_set(&venue_id));
    let read = async move {
        let (patterns, layout) = (patterns.await, layout.await);
        let controls = controls.await.unwrap_or_default();
        let groups = groups.await.unwrap_or_default();
        let opened = match open {
            Some(open) => open.await,
            None => Ok(()),
        };
        (patterns, layout, controls, groups, opened)
    };
    let target = target.clone();
    s.spawn(
        read,
        move |s, (patterns, layout, controls, groups, opened), _| {
            let Some(state) = body_mut(s, &target) else {
                return;
            };
            state.groups = groups
                .into_iter()
                .filter(|group| group.name.as_ref().is_some_and(|name| !name.is_empty()))
                .collect();
            state.controls = controls;
            let mut generated = None;
            let mut failed = None;
            match (patterns, layout) {
                // Edited here since the read left: what is here is newer.
                (Ok(_), Ok(_)) if state.edits != edits => {}
                (Ok(patterns), Ok(layout)) => {
                    let layout = layout.unwrap_or_else(|| {
                        let made = PerformLayout::generated(&patterns);
                        generated = Some(made.clone());
                        made
                    });
                    state.patterns = Some(patterns);
                    state.layout = Some(layout);
                }
                (Err(error), _) | (_, Err(error)) => {
                    failed = Some(("Could not load the Perform set", error));
                }
            }
            if let Err(error) = opened {
                failed = Some(("The Perform set did not start playing", error));
            }
            if let Some((what, error)) = failed {
                s.report_failure(what, error);
            }
            if let Some(layout) = generated {
                let save = s.library.keep_generated_layout(target.venue(), layout);
                after_request(s, "The layout was not saved", save);
            }
        },
    );
}

pub fn store_pattern(s: &mut Luma, target: &Target, pattern: PerformPattern) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    state.edits += 1;
    if let Some(patterns) = state.patterns.as_mut() {
        match patterns.iter_mut().find(|one| one.id == pattern.id) {
            Some(one) => *one = pattern.clone(),
            None => patterns.push(pattern.clone()),
        }
        patterns.sort_by(|a, b| b.z_index.cmp(&a.z_index));
    }
    let save = s.library.save_perform_pattern(target.venue(), pattern);
    let target = target.clone();
    s.spawn_if(save, move |s, saved, _| {
        let Err(error) = saved else {
            return false;
        };
        s.report_failure("The pattern was not saved", error);
        // What was stored is what stands.
        reload_set(s, &target);
        true
    });
}

fn top_of_set(state: &Perform) -> i64 {
    state
        .patterns
        .iter()
        .flatten()
        .map(|pattern| pattern.z_index)
        .max()
        .map_or(0, |z| z + 1)
}

fn new_place(state: &Perform) -> Option<Rect> {
    match &state.surface.adding {
        Some(adding) => Some(Rect::at(adding.column, adding.row)),
        None => surface::room(state.page()?, 1, 1),
    }
}

pub fn add_pattern(s: &mut Luma, target: &Target, preset: &luma_patterns::ClipPreset) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    let Some(place) = new_place(state) else {
        return s.report("No room on this page, make it bigger or clear a place");
    };
    let selection = luma_lib::controls::selection(
        &state
            .surface
            .adding
            .as_ref()
            .map(|adding| adding.group.clone())
            .into_iter()
            .collect::<Vec<_>>(),
    );
    let pattern = PerformPattern {
        id: uuid::Uuid::new_v4().to_string(),
        venue_id: state.venue_id.clone(),
        name: preset.name.clone(),
        selection,
        z_index: top_of_set(state),
        blend_mode: preset.blend_mode,
        seed: uuid::Uuid::new_v4().as_u64_pair().0,
        graph: preset.graph.clone().with_pad(),
    };
    // Picked in the browser: nothing was edited there to save.
    if state
        .pattern_sheet
        .as_ref()
        .is_some_and(|sheet| sheet.pattern.is_none())
    {
        state.pattern_sheet = None;
    }
    let content = CellContent::Pattern {
        pattern_id: pattern.id.clone(),
    };
    store_pattern(s, target, pattern);
    apply_surface(s, target, Edit::Place(place, content));
}

/// It goes after the set's pages.
pub fn add_busk_page(s: &mut Luma, target: &Target) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    let index = state.layout.as_ref().map_or(0, |layout| layout.pages.len());
    let made = s.library.perform_add_busk_page(target.venue());
    let target = target.clone();
    s.spawn(made, move |s, made, _| {
        let Some(state) = body_mut(s, &target) else {
            return;
        };
        match made {
            Ok(_) => {
                state.surface.page = index;
                state.surface.selected = None;
                state.surface.adding = None;
                reload_set(s, &target);
            }
            Err(error) => s.report_failure("The busk page was not added", error),
        }
    });
}

pub fn add_cell(s: &mut Luma, target: &Target, content: CellContent) {
    let Some(place) = body_mut(s, target).and_then(|state| new_place(state)) else {
        return;
    };
    apply_surface(s, target, Edit::Place(place, content));
}

pub fn duplicate_cell(s: &mut Luma, target: &Target, cell_id: &str) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    let (Some(cell), Some(page)) = (state.cell(cell_id), state.page()) else {
        return;
    };
    let Some(original) = cell.pattern_id().and_then(|id| state.pattern(id)) else {
        return;
    };
    let place = surface::room(page, cell.width, cell.height).or_else(|| surface::room(page, 1, 1));
    let Some(place) = place else {
        return s.report("No room on this page for a copy");
    };
    let copy = PerformPattern {
        id: uuid::Uuid::new_v4().to_string(),
        name: format!("{} copy", original.name),
        z_index: top_of_set(state),
        ..original.clone()
    };
    let content = CellContent::Pattern {
        pattern_id: copy.id.clone(),
    };
    store_pattern(s, target, copy);
    apply_surface(s, target, Edit::Place(place, content));
}

pub fn ask_delete_pattern(s: &mut Luma, target: &Target, pattern_id: &str) {
    let Some(name) = body_mut(s, target)
        .and_then(|state| state.pattern(pattern_id))
        .map(|pattern| pattern.name.clone())
    else {
        return;
    };
    let (target, pattern_id) = (target.clone(), pattern_id.to_owned());
    s.ask(luma_core::shell::Confirm {
        title: format!("Delete {name}?"),
        body: "The pattern and its cell go. This can't be undone.".into(),
        verb: "Delete pattern".into(),
        destructive: true,
        then: Rc::new(move |s, _| delete_pattern(s, &target, &pattern_id)),
    });
}

fn delete_pattern(s: &mut Luma, target: &Target, pattern_id: &str) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    state.edits += 1;
    state
        .patterns
        .iter_mut()
        .for_each(|list| list.retain(|pattern| pattern.id != pattern_id));
    if let Some(layout) = state.layout.as_mut() {
        layout.forget(pattern_id);
    }
    if state
        .surface
        .selected
        .as_deref()
        .is_some_and(|id| state.cell(id).is_none())
    {
        state.surface.selected = None;
    }
    if state
        .pattern_sheet
        .as_ref()
        .is_some_and(|sheet| sheet.pattern_id() == pattern_id)
    {
        state.pattern_sheet = None;
    }
    let delete = s.library.delete_perform_pattern(target.venue(), pattern_id);
    after_request(s, "The pattern was not deleted", delete);
}

pub fn start_draft(s: &mut Luma, target: &Target, of: Named, tx: &mut Tx) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    let (placeholder, text) = match &of {
        Named::Page(id) => (
            "Page name",
            state
                .layout
                .iter()
                .flat_map(|layout| layout.pages.iter())
                .find(|page| page.id == *id)
                .map(|page| page.name.clone()),
        ),
        Named::Pattern(id) => ("Pattern name", state.pattern(id).map(|p| p.name.clone())),
        Named::Controller(id) => (
            "Controller name",
            state.controller(id).map(|c| c.name.clone()),
        ),
        Named::Label(id) => (
            "Name",
            state.cell(id).and_then(|cell| match &cell.content {
                CellContent::Fader { label, .. }
                | CellContent::List { label, .. }
                | CellContent::Group { label, .. } => Some(label.clone()),
                _ => None,
            }),
        ),
    };
    let Some(text) = text else {
        return;
    };
    let mut field = luma_ui::text_input::TextInput::search(placeholder);
    field.set_text(text);
    field.focus();
    live_mut(s).draft = Some(crate::Draft {
        target: target.clone(),
        of,
        field,
    });
    tx.focus(crate::grid::DRAFT_KEY, false);
}

pub fn finish_draft(s: &mut Luma, save: bool) {
    let Some(draft) = live_mut(s).draft.take() else {
        return;
    };
    let typed = draft.field.text().trim().to_owned();
    if !save || typed.is_empty() {
        return;
    }
    let target = &draft.target;
    match draft.of {
        Named::Page(id) => {
            let shown = body_mut(s, target)
                .and_then(|state| state.page())
                .is_some_and(|page| page.id == id);
            if shown {
                apply_surface(s, target, Edit::RenamePage(typed));
            }
        }
        Named::Pattern(id) => {
            let renamed = body_mut(s, target)
                .and_then(|state| state.pattern(&id))
                .filter(|pattern| pattern.name != typed)
                .map(|pattern| PerformPattern {
                    name: typed,
                    ..pattern.clone()
                });
            if let Some(pattern) = renamed {
                store_pattern(s, target, pattern);
            }
        }
        Named::Label(id) => {
            let content = body_mut(s, target)
                .and_then(|state| state.cell(&id))
                .and_then(|cell| {
                    let mut content = cell.content.clone();
                    match &mut content {
                        CellContent::Fader { label, .. }
                        | CellContent::List { label, .. }
                        | CellContent::Group { label, .. } => {
                            *label = typed;
                            Some(content)
                        }
                        _ => None,
                    }
                });
            if let Some(content) = content {
                apply_surface(s, target, Edit::SetContent(id, content));
            }
        }
        Named::Controller(id) => {
            let rename = s
                .library
                .input_rename_controller(target.venue(), &id, typed);
            after_request(s, "The name was not saved", rename);
        }
    }
}

pub fn ask_agent(s: &mut Luma, prompt: &str, tx: &mut Tx) {
    s.shell.agent_hidden = false;
    s.emit(luma_core::Event::SuggestToAgent(prompt.to_owned()), tx);
}

pub fn open_value(s: &mut Luma, target: &Target, cell: &str, index: Option<usize>) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    let value = index.and_then(|index| match &state.cell(cell)?.content {
        CellContent::List { values, .. } => values.get(index).copied(),
        _ => None,
    });
    let (Some(index), Some(value)) = (index, value) else {
        state.value = None;
        return;
    };
    use luma_ui::arg::color::{ColorArg, ColorArgEditor};
    let picker = match value {
        ListValue::Color(rgb) => Some(
            ColorArgEditor::new(
                format!("Value {}", index + 1),
                ColorArg::decode(rgb.map(|c| c as f32), 1.),
            )
            .rgb_only(),
        ),
        ListValue::Number(_) | ListValue::Below => None,
    };
    state.value = Some(body::ValueEditor {
        cell: cell.to_owned(),
        index,
        picker,
    });
}

pub fn set_value_color(s: &mut Luma, target: &Target, cell: &str, index: usize, rgb: [f64; 3]) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    let value = state
        .layout
        .iter_mut()
        .flat_map(|layout| layout.pages.iter_mut())
        .flat_map(|page| page.cells.iter_mut())
        .find(|one| one.id == cell)
        .and_then(|one| match &mut one.content {
            CellContent::List { values, .. } => values.get_mut(index),
            _ => None,
        });
    let Some(value) = value else {
        return;
    };
    *value = ListValue::Color(rgb);
    state.edits += 1;
    state.color_owed = true;
    let edits = state.edits;
    let target = target.clone();
    s.spawn_if(s.library.debounce(SAVE_COLOR_AFTER), move |s, (), _| {
        // A later edit saves the layout, this color in it.
        if body_mut(s, &target).is_some_and(|state| state.edits == edits) {
            save_owed_color(s, &target);
        }
        false
    });
}

pub fn flush_owed_colors(s: &mut Luma) {
    let owed: Vec<Target> = live(s)
        .bodies
        .iter()
        .filter(|(_, state)| state.color_owed)
        .map(|(target, _)| target.clone())
        .collect();
    for target in owed {
        save_owed_color(s, &target);
    }
}

fn save_owed_color(s: &mut Luma, target: &Target) {
    let Some(state) = body_mut(s, target).filter(|state| state.color_owed) else {
        return;
    };
    state.color_owed = false;
    if let Some(layout) = state.layout.clone() {
        let save = s.library.save_perform_layout(target.venue(), layout);
        after_request(s, "The color was not saved", save);
    }
}

pub fn zoom_decks(s: &mut Luma, target: &Target, factor: f64) {
    if let Some(state) = body_mut(s, target) {
        state.deck_span = deck_strip::zoomed(state.deck_span, factor);
        state.ticks.clock.borrow_mut().span = state.deck_span;
    }
}

pub fn toggle_group_menu(s: &mut Luma, target: &Target) {
    if let Some(state) = body_mut(s, target) {
        state.group_menu = !state.group_menu;
    }
}

pub fn toggle_light_menu(s: &mut Luma, target: &Target) {
    if let Some(state) = body_mut(s, target) {
        state.light_menu = !state.light_menu;
    }
}

/// The light model a deck with no score is lit by.
pub fn choose_light_model(s: &mut Luma, target: &Target, model: &str) {
    if let Some(state) = body_mut(s, target) {
        state.light_menu = false;
    }
    let choose = s.library.perform_light_model(model);
    after_request(s, "Could not change the light model", choose);
}

/// The style light is made in from here on; `None` leaves it to the model.
/// One pick is on its way to the library at a time, since two calls race on
/// the runtime, and the newest goes after it.
pub fn style_light(s: &mut Luma, target: &Target, style: Option<LightStyle>) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    if state.light_style() == style.as_ref() {
        return;
    }
    let idle = !matches!(state.style_pick, StylePick::Sending { .. });
    state.style_pick = StylePick::Sending { newest: style };
    if idle {
        send_style(s, target.clone());
    }
}

fn send_style(s: &mut Luma, target: Target) {
    let Some(state) = body_mut(s, &target) else {
        return;
    };
    let StylePick::Sending { newest: style } = &state.style_pick else {
        return;
    };
    let style = style.clone();
    let send = s.library.perform_light_style(style.clone());
    s.spawn_if(send, move |s, done, _| {
        let failed = done.is_err();
        if let Err(error) = done {
            s.report_failure("Could not change how light is made", error);
        }
        let Some(state) = body_mut(s, &target) else {
            return failed;
        };
        let newer = matches!(&state.style_pick, StylePick::Sending { newest } if *newest != style);
        if failed {
            state.style_pick = StylePick::Polled;
        } else if newer {
            send_style(s, target);
        } else {
            state.style_pick = StylePick::Held {
                style,
                at: Instant::now(),
            };
        }
        failed
    });
}

pub fn set_latency(s: &mut Luma, latency_ms: f64) {
    let set = s.library.perform_set_latency(latency_ms.round() as f32);
    after_request(s, "The latency was not set", set);
}

pub fn set_group(s: &mut Luma, target: &Target, id: &str, chosen: luma_patterns::Selection) {
    let Some(state) = body_mut(s, target) else {
        return;
    };
    let Some(content) = state.cell(id).map(|cell| cell.content.clone()) else {
        return;
    };
    match content {
        CellContent::Pattern { pattern_id } => {
            let regrouped = state
                .pattern(&pattern_id)
                .filter(|pattern| pattern.selection != chosen)
                .map(|pattern| PerformPattern {
                    selection: chosen,
                    ..pattern.clone()
                });
            if let Some(pattern) = regrouped {
                store_pattern(s, target, pattern);
            }
        }
        CellContent::Group { label, group } => {
            let held = match &chosen {
                luma_patterns::Selection::All => luma_lib::controls::ALL,
                luma_patterns::Selection::Groups(groups) => match &groups[..] {
                    [group] => group.as_str(),
                    _ => return,
                },
            };
            if held == group {
                return;
            }
            let content = CellContent::Group {
                label,
                group: held.to_owned(),
            };
            apply_surface(s, target, Edit::SetContent(id.to_owned(), content));
        }
        _ => {}
    }
}

pub fn release_all(s: &mut Luma, target: &Target) {
    let release = s.library.perform_release_all(target.venue());
    after_request(s, "The effects were not released", release);
}

pub fn set_tap_bpm(s: &mut Luma, target: &Target, bpm: f64) {
    let set = s.library.perform_set_bpm(target.venue(), bpm);
    after_request(s, "The tempo was not set", set);
}

#[derive(Clone, Copy)]
pub enum Transport {
    PlayFrom(f32),
    Pause,
    SeekTo(f32),
}

/// The play is asked for once the load has landed: asked beside it, it found
/// no audio.
pub fn play_virtual(s: &mut Luma, track_id: &str) {
    let (session, load) = s.library.load_audio(track_id);
    s.spawn_if(load, move |s, loaded, _| match loaded {
        Ok(()) => {
            after_request(
                s,
                "The song did not start playing",
                s.library.play(session, 0.),
            );
            false
        }
        Err(error) => {
            s.report_failure("The song did not start playing", error);
            true
        }
    });
}

pub fn virtual_transport(s: &mut Luma, session: u64, transport: Transport) {
    let request: Request<()> = match transport {
        Transport::PlayFrom(at) => Box::pin(s.library.play(session, at)),
        Transport::Pause => Box::pin(s.library.pause(session)),
        Transport::SeekTo(at) => Box::pin(s.library.seek(session, at)),
    };
    after_request(s, "The player did not respond", request);
}
