use super::*;

/// With stationary haze, two prepaints with equal keys ask for the same
/// picture. Once temporal sampling has settled there is nothing left to render — the
/// stage's prepaint skips the submission and re-presents the frame already on
/// screen, which is what lets a still, paused stage cost zero GPU instead of
/// re-marching the haze at display rate for nobody. The scene's own geometry
/// is deliberately absent: this screen only mutates it during a pointer drag,
/// and a drag holds the gate open (see `interacting` in the prepaint).
#[derive(PartialEq)]
pub(super) struct IdleKey {
    /// `f32::to_bits` — an equality key wants exactness, not float semantics.
    pub(super) time_bits: u32,
    pub(super) camera: Camera,
    pub(super) size: (u32, u32),
    /// Panel visibility is not part of it, because it draws nothing.
    pub(super) controls: RenderControls,
    pub(super) selected: Vec<String>,
    pub(super) selected_pieces: Vec<String>,
    pub(super) gizmo_mode: GizmoMode,
    pub(super) gizmo_hover: Option<GizmoHandle>,
    pub(super) universe: Option<UniverseState>,
    /// The window's luminance range: a switch between SDR and HDR must redraw
    /// a resting stage, whose last frame was made for the other one.
    pub(super) display: luma_render::DisplayRange,
    /// A bake that came in shows with the next frame.
    pub(super) bakes: u64,
}

/// Frames of unchanged inputs before the stage may rest: moved fixture
/// shadow maps are redrawn a budget a frame, and the haze caches settle
/// behind them.
const SETTLE_FRAMES: u32 = 16;

/// Seconds a stage's inputs hold before it counts as one that holds still. A
/// live show repeats a look between its beats, and the meter must remember the
/// flashes there.
const HOLD_S: f64 = 2.0;

/// What a stage has drawn since its inputs last changed. Only what is drawn
/// counts: behind another window nothing settles.
#[derive(Debug, Default)]
pub(super) struct Settle {
    pub(super) frames: u32,
    pub(super) seconds: f64,
}

impl Settle {
    /// A frame of `interval` seconds was submitted.
    fn drew(&mut self, interval: f64) {
        self.frames = self.frames.saturating_add(1);
        self.seconds += interval;
    }

    /// Whether it holds still ([`luma_render::Frame::still`]).
    fn holds(&self) -> bool {
        self.seconds >= HOLD_S
    }

    /// Whether the exposure and the focus are where `look` sends them
    /// ([`luma_render::settles_s`]), and the maps are drawn: a rest before
    /// that freezes them half way.
    fn done(&self, look: &scene_desc::Look) -> bool {
        // The first shows the change.
        self.frames > SETTLE_FRAMES
            && self.seconds >= HOLD_S + f64::from(luma_render::settles_s(look))
    }
}

impl Visualizer {
    pub(crate) fn prepaint(&mut self, library: &Library, slot: crate::Slot) -> crate::Shown {
        let scale = slot.scale;
        self.size = Vec2::new(slot.size.0 as f32, slot.size.1 as f32) / scale;
        self.viewport_origin = Vec2::from(slot.origin);
        if std::mem::take(&mut self.owes_opening_pose) {
            self.camera = self.opening_pose();
            self.posed = true;
        }
        // A new device: whatever the renderer made on the last one is gone.
        if self.device != Some(slot.device) {
            self.device = Some(slot.device);
            self.gpu_lost();
        }
        if self.exporting || !self.gpu_ready() {
            return crate::Shown {
                image: None,
                animating: false,
            };
        }
        // A hitch the last frame noticed, reported one frame later, never on
        // the frame that stuttered. One write, at most once every
        // `HITCH_COOLDOWN`.
        if let Some(run_up) = self.stage.borrow_mut().pending_hitch.take() {
            library.record_telemetry(serde_json::json!({
        "event": "stage-hitch",
        "data": {
            // Read cold, months later, by someone who did not write this.
            // The schema block is not padding: a bare array of numbers with
            // no units and no marker for the offending frame is a capture
            // that has to be decoded before it can be used, and the point
            // of this record is that it arrives from a machine we cannot
            // ask questions of.
            "schema": {
                "units": "every field ending in Ms is milliseconds",
                "order": "frames are oldest first; the last one is the late frame",
                "lateFrameIndex": run_up.len().saturating_sub(1),
                "thresholdMs": HITCH_MS,
                "fields": {
                    "interval_ms": "frame-to-screen spacing; what the eye saw",
                    "ui_frame_gap_ms": "gap between stage prepaints (UI thread cadence)",
                    "request_to_prepaint_ms": "request_animation_frame to this prepaint",
                    "queued_ms": "waited for the renderer to start it",
                    "renders_in_gap": "stage renders during ui_frame_gap_ms; 1 is healthy, 0 means nothing asked for a frame",
                    "input_ms": "input dispatch time during ui_frame_gap_ms (input_events events, input_moves of them mouse moves; input_longest_ms the longest)",
                    "shared_surface": "true = zero-copy (an IOSurface on Metal, a texture on the compositor's own device on wgpu); false = CPU readback, whose copy and map sit inside draw_ms and are invisible to gpu_total_ms",
                    "delivered": "false = a prepaint that got no frame back; interval/draw/queued/gpu are absent on those rows, everything measured before submission is valid",
                    "submitted": "false = this prepaint built and submitted nothing, because a frame started now would only have waited behind the ones in flight; its submitted_serial is an earlier frame's, and its camera and track time were never rendered",
                    "replaced_undelivered": "this submission replaced an older one the renderer had not started",
                    "slots_idle/rendering/ready/reserved": "presentation slots at this prepaint; reserved are held because their surface is still on screen, and one of them may still be rendering: a shared frame is shown while the GPU draws it",
                    "slot_startable": "false = no slot could take this frame, which is what queued_ms then waits on",
                    "draw_ms": "renderer submit to observed completion (latency, not cost) of frame drawn_serial, the last the GPU had finished; until_signalled_ms + until_noticed_ms is the same span, split",
                    "until_signalled_ms": "submit until the driver's completion callback fired — the GPU's share, including any wait to begin executing",
                    "until_noticed_ms": "completion callback until the worker observed it — nobody was looking, not anything slow",
                    "score_ms": "score evaluation, UI thread",
                    "build_ms": "frame assembly, UI thread",
                    "pick_ms": "hit-test rebuild, UI thread",
                    "cpu_encode_ms": "renderer CPU encode and submit; null when this frame carried no timestamps",
                    "gpu_total_ms": "GPU timeline from the first render pass to composite completion, from the most recently profiled frame (one in sixteen) rather than necessarily this one; null until the first lands",
                    "gpu_volumetric_ms": "of gpu_total_ms, the haze passes — the fill-bound term; zero also means the haze passes finished before the scene pass they ran alongside, putting their cost in gpu_scene_ms",
                    "gpu_scene_ms": "of gpu_total_ms, the scene pass plus any shadow passes ahead of it (redrawn_shadow_maps==0 makes it scene alone)",
                    "gpu_composite_ms": "of gpu_total_ms, the composite pass; scene+volumetric+composite are cut at consecutive fragment-stage completions and exhaust the total exactly, with time two concurrent passes shared charged to whichever finished first",
                    "cluster_ms": "clustered-light rebuild; null when untimed, 0 on a cache hit",
                    "submit_total_ms": "renderer worker, slot claim to queue.submit. NEVER null — a wall bracket, not an adapter timestamp. A slot reads Rendering from the moment it is claimed, so this is the only field that can see a worker blocked BEFORE anything reaches the GPU, which is the stall signature (slots rendering, no GPU work, UI thread healthy)",
                    "submit_prepare/clusters/upload/targets/encode_ms": "of submit_total_ms, disjoint and summing to it. targets = acquiring the presentation target including the shared surface the compositor samples; encode = command encoding through queue.submit",
                    "worker_finished": "frames the GPU had finished at this prepaint. Read the delta between rows: through a stall with slots pinned Rendering, flat = the GPU signalled nothing, climbing = frames were made and the window did not show them",
                    "worker_last_signalled_ms": "the last finished frame's submit-to-completion span",
                    "redrawn_shadow_maps": "fixture shadow maps redrawn; 0 is healthy",
                    "track_time_s": "transport position in track seconds — hold this constant when comparing anything else",
                    "window_active": "false = the OS did not consider this window active (switched away); macOS deprioritises background GPU work, so check this against any stall. ALWAYS false in a headless run, which has no OS window — only meaningful in a real session",
                    "lit_cones": "cones the score had lit",
                    "mean_lights_per_tile": "mean broad-phase candidates per 8px light-index tile; near lit_cones means culling is not working and every fragment shades every light",
                    "lights_on_screen": "cones that survived the screen cull",
                    "tile_references": "total (tile, light) mask bits the broad phase set",
                    "camera_radius": "camera distance; how zoomed in the stage was",
                    "width": "physical pixels rendered across",
                    "height": "physical pixels rendered down",
                },
                "reading": "All spans describe the same frame as interval_ms, paired by submission serial, except where a serial of their own is named. Work the late frame in order: renders_in_gap 0 means nothing asked for a frame; ui_frame_gap_ms tracking interval_ms means the UI thread did not produce one, and request_to_prepaint_ms says how much of that belonged to another view before the walk reached the stage; if ui_frame_gap_ms stays at frame rate while interval_ms grows, the frames were made and something downstream held them. Then read the delivered=false rows between two deliveries: with submitted=false the stage was waiting for the frames in flight, which is the GPU taking longer than a refresh; with submitted=true a frame was started, and queued_ms on the row that presents it says how long the renderer left it.",
            },
            "hitchMs": run_up.last().map_or(0.0, |frame| frame.interval_ms),
            "frames": run_up,
        },
    }));
        }

        // The one live read. `render_time` and `sample_universe` are
        // synchronous because a frame's inputs must be this frame's.
        let time = library.render_time();
        let sampled = std::time::Instant::now();
        let universe = library.sample_universe(time);
        let sample_ms = sampled.elapsed().as_secs_f32() * 1_000.0;
        // The frame is one moment on the stage's free-running clock: its strobes
        // show the share of the slice since the last frame their gate is on. The
        // score is sampled at the transport time, which stands still while paused.
        let (clock, interval) = self.stage.borrow().clock.now();
        let playing = library.transport().is_playing;
        // Paused, nothing is coming out of the subs, so nothing shakes — the
        // envelope under a parked playhead is not a sound being played.
        let bass = match &self.bass {
            Some(bass) if playing => bass.bass_at(time),
            _ => 0.0,
        };
        let moment = luma_render::footage::moment(clock, interval, bass);
        // The drawn heads lag the score the way motors would; the output does not.
        let universe = self.motors.step(clock, time, universe);
        self.status = Status::Live;

        let camera = self.camera;
        // Overlay builder expects primary first; Selection keeps primary at the
        // tail for deterministic shift-toggle reassignment.
        let selected_fixture_ids: Vec<String> = self
            .selection
            .selected()
            .iter()
            .filter(|_| !self.presentation)
            .rev()
            .filter_map(|object| match object {
                EditorObject::Fixture(id) => Some(id.clone()),
                EditorObject::StagePiece(_) => None,
            })
            .collect();
        let selected_piece_ids: Vec<String> = self
            .selection
            .selected()
            .iter()
            .filter(|_| !self.presentation)
            .filter_map(|object| match object {
                EditorObject::StagePiece(id) => Some(id.clone()),
                EditorObject::Fixture(_) => None,
            })
            .collect();
        let gizmo_piece_ids: Vec<String> = selected_piece_ids
            .iter()
            .filter(|id| {
                self.build
                    .as_ref()
                    .is_none_or(|build| build.gizmo_space(id).is_some())
            })
            .cloned()
            .collect();
        let gizmo_space = self.selection_gizmo_space();
        let gizmo_mode = self.gizmo_mode;
        let gizmo_hover = self.gizmo_hover;
        // The builder's ghost, measurement and socket beads ride inside
        // `scene.editor`, which `IdleKey` compares whole — so a ghost that
        // moved is a frame the stage owes, without a second flag to remember.
        let build_affordances = self
            .build
            .as_ref()
            .filter(|_| !self.presentation)
            .map_or_else(luma_render::scene_desc::Build::default, |build| {
                let mut editor = scene_desc::Editor::default();
                crate::stage::install(build, &mut editor);
                editor.build
            });
        // A pointer drag holds the idle gate open: camera drags move the key's
        // camera anyway, but a gizmo drag mutates the scene's geometry, which the
        // key deliberately does not carry.
        let interacting = self.drag.is_some()
            || self.editor_drag.is_some()
            || self
                .build
                .as_ref()
                .filter(|_| !self.presentation)
                .is_some_and(|build| build.hand.owns_pointer());
        let key_controls = self.render_controls.clone();
        let people = self.people();
        // They hear what plays, and nothing from a parked playhead.
        let music = self
            .song
            .ready()
            .filter(|_| playing)
            .map(|song| song.at(f64::from(time)));
        let window_active = slot.window_active;
        let spans = {
            let mut stage = self.stage.borrow_mut();
            let now = Instant::now();
            UiSpans {
                frame_gap_ms: stage
                    .prepainted_at
                    .replace(now)
                    .map_or(0.0, |last| (now - last).as_secs_f32() * 1_000.0),
                request_to_prepaint_ms: stage
                    .requested_at
                    .map_or(0.0, |asked| (now - asked).as_secs_f32() * 1_000.0),
                renders: std::mem::take(&mut stage.renders_since_prepaint),
                input_events: 0,
                input_moves: 0,
                input_ms: 0.0,
                input_longest_ms: 0.0,
            }
        };
        // The render size, not the element's: past the pixel budget the
        // stage renders smaller and the compositor upscales it. Everything
        // downstream — the idle key, the renderer, the trace — sees this.
        let (width, height) = render_size(
            key_controls.render_scale_percent,
            key_controls.quality.pixel_budget(),
            self.stage.borrow().dynamic.factor(),
            slot.size,
        );
        // Published for the panel's caption: the budget can clamp below the
        // operator's percent, so the percent alone would mislead and this
        // is the only place the effective answer exists.
        self.stage.borrow_mut().render_size = Some((width, height));
        self.tell_usage(library, (width, height));
        let display = slot.display;
        let headless = rune::is_headless();

        let image = {
            let mut stage = self.stage.borrow_mut();
            let stage = &mut *stage;
            match (stage.scene.as_mut(), stage.gpu.as_mut()) {
                (Some(scene), Some(gpu)) => {
                    let moving_haze = key_controls.settings(camera.fov_y_deg).haze_moves();
                    // A strobe keeps flashing on a paused show, and the
                    // footage look's grain and sway never hold still.
                    let strobing = universe.as_ref().is_some_and(|universe| {
                        universe
                            .primitives
                            .values()
                            .any(|head| head.strobe > 0.0 && head.dimmer > 0.0)
                    });
                    // Whether the inputs have been the same for a while.
                    let mut still = false;
                    let rest = if interacting
                        || strobing
                        // Nobody holds still for long.
                        || people > 0
                        || key_controls.look.footage.enabled
                    {
                        stage.idle = None;
                        false
                    } else {
                        let key = IdleKey {
                            time_bits: time.to_bits(),
                            camera,
                            size: (width, height),
                            controls: key_controls.clone(),
                            selected: selected_fixture_ids.clone(),
                            selected_pieces: selected_piece_ids.clone(),
                            gizmo_mode,
                            gizmo_hover,
                            universe: universe.clone(),
                            display,
                            bakes: luma_render::bakes_landed(),
                        };
                        match &mut stage.idle {
                            Some((held, settle)) if *held == key => {
                                still = settle.holds();
                                settle.done(&key_controls.look) && !moving_haze
                            }
                            slot => {
                                *slot = Some((key, Settle::default()));
                                false
                            }
                        }
                    };
                    // A frame drawn is shown before the stage rests.
                    if rest && !gpu.viewport.owes() {
                        // The pause is declared to the pacing seam so the
                        // first frame after it is not spaced against the
                        // whole rest.
                        if !stage.resting {
                            stage.resting = true;
                            gpu.viewport.rest();
                        }
                        stage.previous.clone().map(|frame| (frame, None))
                    } else {
                        stage.resting = false;
                        scene.camera.position =
                            coords::three_from_world(camera.position()).to_array();
                        scene.camera.target = coords::three_from_world(camera.target).to_array();
                        scene.render = key_controls.settings(camera.fov_y_deg);
                        scene.selected_fixture_ids = selected_fixture_ids.clone();
                        scene.editor = scene_desc::Editor {
                            selected_piece_ids: selected_piece_ids.clone(),
                            gizmo_piece_ids: gizmo_piece_ids.clone(),
                            gizmo: gizmo_mode,
                            gizmo_space,
                            hover: gizmo_hover,
                            build: build_affordances.clone(),
                        };
                        gpu.viewport.set_display_range(display);
                        gpu.hdr = matches!(display, luma_render::DisplayRange::Hdr { .. });
                        // Every window frame shows the next frame the
                        // renderer has for it, and starts one when a frame
                        // started now would not just wait its turn
                        // (`AsyncViewport::wait`). A prepaint that starts
                        // none builds nothing, and the clock, the settle
                        // count and a camera export wait for the prepaint
                        // that does.
                        gpu.pace.drew(spans.frame_gap_ms);
                        if !slot.still && !headless {
                            gpu.viewport.window_draws();
                        }
                        let arrived = gpu.next().and_then(|completed| {
                            let waits = if rest {
                                Some(gpu.viewport.occupancy())
                            } else if slot.still {
                                None
                            } else {
                                gpu.waits()
                            };
                            if let Some(slots) = waits {
                                gpu.held(slots);
                                return Ok(completed);
                            }
                            stage.clock.submitted(clock);
                            if let Some((_, settle)) = &mut stage.idle {
                                settle.drew(interval);
                            }
                            gpu.submit(LiveFrameInputs {
                                scene,
                                definitions: &stage.definitions,
                                lights: &stage.lights,
                                strobes: &mut stage.strobes,
                                moment,
                                still,
                                state: universe.as_ref(),
                                lasers: &stage.lasers,
                                laser_test: stage.laser_test.as_deref(),
                                crowd: &mut stage.crowd,
                                people,
                                music,
                                size: (width, height),
                                camera,
                                spans,
                                export: stage.exports.request.take().map(|request| {
                                    request.context(time, camera, (width, height), scale)
                                }),
                            })?;
                            // A snapshot is one frame, and it must show the
                            // stage: wait for the frame just submitted
                            // (pipelines compile on the first).
                            if slot.still || (headless && completed.is_none()) {
                                let until = Instant::now() + Duration::from_secs(120);
                                let asked = gpu.submission.serial;
                                while Instant::now() < until {
                                    if let Some(next) = gpu.next()?
                                        && (!slot.still || next.serial == asked)
                                    {
                                        return Ok(Some(next));
                                    }
                                    std::thread::sleep(Duration::from_millis(2));
                                }
                            }
                            Ok(completed)
                        });
                        match arrived {
                            Err(error) => {
                                // Drop the last good frame with the error. A
                                // renderer that has stopped must not leave a
                                // stale picture behind that looks like a live
                                // one — the whole failure this reports is a
                                // frozen image nobody can tell from a still
                                // scene.
                                stage.previous = None;
                                stage.error = Some(error);
                                None
                            }
                            outcome => {
                                if let Some((serial, export)) = gpu.exported.take() {
                                    stage.exports.written(serial, &export);
                                }
                                let submitted = gpu.submission.submitted;
                                let work = if submitted {
                                    gpu.work
                                } else {
                                    StageWork::default()
                                };
                                stage.last_work = StageWork {
                                    sample_ms,
                                    ..gpu.work
                                };
                                let lit_cones = universe.as_ref().map_or(0, |state| {
                                    state
                                        .primitives
                                        .values()
                                        .filter(|p| p.dimmer > 0.001)
                                        .count() as u32
                                });
                                // Everything known before the frame was handed
                                // over. True on a delivery and on a prepaint
                                // that got nothing back, which is the point:
                                // the silent ones are what a stall is made of.
                                let mut sample = FrameSample {
                                    submitted,
                                    submitted_serial: gpu.submission.serial,
                                    haze_time_s: gpu.submission.haze_time_s,
                                    delivered: false,
                                    score_ms: sample_ms,
                                    build_ms: work.build_ms,
                                    pick_ms: work.pick_ms,
                                    camera_radius: camera.radius,
                                    // `build_frame_with` converts the scene's
                                    // Y-up camera back to this internal Z-up
                                    // space before rendering. Recording the UI
                                    // camera directly therefore matches the
                                    // `Frame` camera a replay must supply.
                                    camera_eye: camera.position().to_array(),
                                    camera_target: camera.target.to_array(),
                                    camera_fov_y_deg: camera.fov_y_deg,
                                    width,
                                    height,
                                    lit_cones,
                                    track_time_s: time,
                                    window_active,
                                    ui_frame_gap_ms: spans.frame_gap_ms,
                                    request_to_prepaint_ms: spans.request_to_prepaint_ms,
                                    renders_in_gap: spans.renders,
                                    input_events: spans.input_events,
                                    input_moves: spans.input_moves,
                                    input_ms: spans.input_ms,
                                    input_longest_ms: spans.input_longest_ms,
                                    replaced_undelivered: gpu.submission.replaced_undelivered,
                                    slots_idle: gpu.submission.slots.idle,
                                    slots_rendering: gpu.submission.slots.rendering,
                                    slots_ready: gpu.submission.slots.ready,
                                    slots_reserved: gpu.submission.slots.reserved,
                                    slot_startable: gpu.submission.slots.startable,
                                    worker_finished: gpu.submission.finished,
                                    worker_last_signalled_ms: gpu
                                        .submission
                                        .last_signalled
                                        .as_secs_f32()
                                        * 1_000.0,
                                    ..FrameSample::default()
                                };
                                let painted = match outcome {
                                    Ok(Some(completed)) => {
                                        stage.exports.presented(
                                            completed.serial,
                                            &completed.frame,
                                            completed.size,
                                        );
                                        let ms = |span: std::time::Duration| {
                                            span.as_secs_f32() * 1_000.0
                                        };
                                        if let Some(drawn) = completed
                                            .drawn
                                            .as_ref()
                                            .filter(|drawn| drawn.serial != gpu.counted)
                                        {
                                            gpu.counted = drawn.serial;
                                            stage.last_draw_ms = Some(ms(drawn.draw_time));
                                            // A window in the background is
                                            // throttled by the system: its
                                            // frames say nothing about what
                                            // this level can hold. A wait
                                            // behind another frame is none of
                                            // this one's time.
                                            if window_active {
                                                let frame_ms = stage.last_work.total_ms()
                                                    + ms(drawn.encode + drawn.gpu);
                                                let gpu_ms = stage.last_gpu_ms;
                                                let too_much = stage.dynamic.observe(
                                                    frame_ms,
                                                    gpu_ms,
                                                    key_controls.quality.frame_rate(),
                                                );
                                                if too_much && stage.lowering == Lowering::Allowed {
                                                    stage.lowering = Lowering::Due;
                                                }
                                            }
                                            if let Some((_, timings)) = &drawn.profiled {
                                                stage.last_cpu_ms =
                                                    Some(timings.cpu_encode_submit_ms as f32);
                                                stage.last_gpu_ms =
                                                    Some(timings.gpu_total_ms as f32);
                                                stage.last_cluster_ms =
                                                    Some(timings.cpu_cluster_ms as f32);
                                                stage.exposure_ev = timings.exposure_ev;
                                            }
                                        }
                                        stage.last_shadow_maps =
                                            Some(completed.redrawn_shadow_maps);
                                        stage.last_present = completed.pacing;
                                        // The spans that came back with *this*
                                        // frame, not the ones measured a moment
                                        // ago on the prepaint doing the reading.
                                        sample.delivered = true;
                                        stage.told.delivered =
                                            stage.told.delivered.saturating_add(1);
                                        sample.presented_serial = Some(completed.serial);
                                        sample.interval_ms = completed.interval_ms.unwrap_or(0.0);
                                        sample.queued_ms = completed.queued_ms;
                                        sample.shared_surface = completed.shared_surface;
                                        sample.redrawn_shadow_maps = completed.redrawn_shadow_maps;
                                        sample.mean_lights_per_tile =
                                            completed.clusters.mean_lights_per_tile as f32;
                                        sample.lights_on_screen =
                                            completed.clusters.lights_on_screen;
                                        sample.tile_references =
                                            completed.clusters.tile_references as u32;
                                        sample.ui_frame_gap_ms = completed.spans.frame_gap_ms;
                                        sample.request_to_prepaint_ms =
                                            completed.spans.request_to_prepaint_ms;
                                        sample.renders_in_gap = completed.spans.renders;
                                        sample.input_events = completed.spans.input_events;
                                        sample.input_moves = completed.spans.input_moves;
                                        sample.input_ms = completed.spans.input_ms;
                                        sample.input_longest_ms = completed.spans.input_longest_ms;
                                        // Of an earlier frame than this one
                                        // when this one is shown while it is
                                        // drawn, and the profile of an earlier
                                        // one still: each says whose it is.
                                        if let Some(drawn) = completed.drawn {
                                            sample.drawn_serial = Some(drawn.serial);
                                            sample.draw_ms = ms(drawn.draw_time);
                                            sample.until_signalled_ms =
                                                drawn.until_signalled.map(ms);
                                            sample.until_noticed_ms = drawn.until_noticed.map(ms);
                                            if let Some((serial, timings)) = drawn.profiled {
                                                sample.profiled_serial = Some(serial);
                                                sample.cpu_encode_ms =
                                                    Some(timings.cpu_encode_submit_ms as f32);
                                                sample.gpu_total_ms =
                                                    Some(timings.gpu_total_ms as f32);
                                                sample.gpu_volumetric_ms =
                                                    Some(timings.gpu_volumetric_ms as f32);
                                                sample.gpu_scene_ms =
                                                    Some(timings.gpu_scene_ms as f32);
                                                sample.gpu_composite_ms =
                                                    Some(timings.gpu_composite_ms as f32);
                                                sample.cluster_ms =
                                                    Some(timings.cpu_cluster_ms as f32);
                                            }
                                        }
                                        sample.submit_total_ms = ms(completed.cpu.total);
                                        sample.submit_prepare_ms = ms(completed.cpu.prepare);
                                        sample.submit_clusters_ms = ms(completed.cpu.clusters);
                                        sample.submit_upload_ms = ms(completed.cpu.upload);
                                        sample.submit_targets_ms = ms(completed.cpu.targets);
                                        sample.submit_encode_ms = ms(completed.cpu.encode);
                                        Some((completed.frame, Some(completed.pick)))
                                    }
                                    _ => stage.previous.clone().map(|frame| (frame, None)),
                                };
                                let now = Instant::now();
                                if let Some(run_up) = stage.hitches.record(sample, now) {
                                    stage.pending_hitch = Some(run_up);
                                }
                                painted
                            }
                        }
                    }
                }
                _ => None,
            }
        };

        let mut stage = self.stage.borrow_mut();
        if let Some((frame, pick)) = image {
            if let Some(pick) = pick {
                stage.displayed_pick = Some(pick);
            }
            stage.previous = Some(frame);
        }
        let animating = !stage.resting
            || playing
            || self.fly.is_some()
            || self.tour.is_some()
            || self.pivot_dot_at(Instant::now()).is_some();
        crate::Shown {
            image: stage.previous.clone(),
            animating,
        }
    }
}

impl Visualizer {
    pub(crate) fn shut_down(&mut self) {
        let Some(gpu) = self.stage.borrow_mut().gpu.take() else {
            return;
        };
        if !gpu.viewport.close(Duration::from_secs(2)) {
            log::warn!("the stage renderer did not stop within two seconds");
        }
    }

    /// Whether this window frame started a stage frame that waits for
    /// [`Self::window_drew`].
    pub(crate) fn starts_after_window(&self) -> bool {
        let stage = self.stage.borrow();
        !stage.resting
            && stage
                .gpu
                .as_ref()
                .is_some_and(|gpu| gpu.submission.submitted)
    }

    pub(crate) fn window_drew(&self) {
        if let Some(gpu) = &self.stage.borrow().gpu {
            gpu.viewport.window_drew();
        }
    }

    pub(crate) fn frame(&mut self, presentation: bool, tx: &mut Tx) -> bool {
        let shift = tx.mods().shift;
        self.presentation = presentation;
        self.sync_pointer_lock(tx);
        {
            let mut stage = self.stage.borrow_mut();
            stage.requested_at = Some(Instant::now());
            stage.renders_since_prepaint = stage.renders_since_prepaint.saturating_add(1);
        }
        self.fly_tick(Instant::now(), shift);
        let tour_changed = self.tour_tick(Instant::now());
        let bottom_bar_visible = !self.presentation
            && matches!(self.status, Status::Live)
            && self.selection_gizmo_space() != luma_scene::gizmo::GizmoSpace::DISABLED;
        let changed = bottom_bar_visible != self.bottom_bar_visible;
        self.bottom_bar_visible = bottom_bar_visible;
        let lowered = self.lower_quality();
        let expired = self.stage.borrow_mut().exports.expire(tx);
        changed || expired || tour_changed || lowered
    }
}

pub(super) fn body(state: &Visualizer) -> El {
    if !state.gpu_enabled {
        return plate("Stage rendering is off".to_string()).agent_node(Role::Card, "Stage");
    }
    if state.exporting {
        return plate("Exporting the show…".to_string());
    }
    // Compiling every pipeline is the one wait at launch long enough to need
    // naming. Saying so beats a blank rectangle, which is indistinguishable
    // from a stage with nothing in it.
    match luma_render::warming() {
        luma_render::Warming::Compiling | luma_render::Warming::Cold => {
            return plate("Compiling shaders…".to_string());
        }
        luma_render::Warming::Unavailable(_) => {
            return plate("The GPU is unavailable".to_string());
        }
        luma_render::Warming::Ready { .. } => {}
    }
    let stage = state.stage.borrow();
    if let Some(error) = &stage.error {
        log::warn!("the stage stopped drawing: {error}");
        return plate("The stage stopped drawing".to_string());
    }
    if matches!(state.status, Status::Empty(_))
        || stage.scene.is_none()
        || matches!(stage.assets, Some(Warming::Loading))
    {
        return plate(match &state.status {
            Status::Loading => "Loading the rig…".to_string(),
            Status::Empty(why) => why.clone(),
            Status::Live if stage.assets.is_some() => "Loading the rig…".to_string(),
            Status::Live => "Nothing to draw".to_string(),
        });
    }
    drop(stage);
    let camera = state.camera;
    rune::effect(crate::SLOT)
        .key("stage/viewport")
        .w_full()
        .h_full()
        .focusable(true)
        .pointer_buttons([
            rune::PointerButton::Primary,
            rune::PointerButton::Secondary,
            rune::PointerButton::Middle,
        ])
        .on_drag(|s: &mut Luma, drag: &mut rune::Drag, tx: &mut Tx| pointer(s, drag, tx))
        .on_pointer_move_local(|s: &mut Luma, at: rune::PointerEvent, tx: &mut Tx| {
            hover(s, Vec2::new(at.x, at.y), tx)
        })
        .on_wheel(|s: &mut Luma, wheel: rune::WheelEvent, tx: &mut Tx| {
            let Some(state) = crate::visualizer_mut(s) else {
                return false;
            };
            let at = state.viewport_origin + Vec2::new(wheel.x, wheel.y);
            state.wheel(wheel.dy, at);
            tx.live_only();
            true
        })
        .on_key(|s: &mut Luma, key: &rune::KeyEvent, tx: &mut Tx| fly_key(s, key, true, tx))
        .on_key_up(|s: &mut Luma, key: &rune::KeyEvent, tx: &mut Tx| fly_key(s, key, false, tx))
        .agent_node(Role::Card, "Stage")
        // Where the camera is, as a reading. What a gesture did to it is
        // otherwise only visible in pixels, which makes "this drag must
        // not move the camera" a screenshot diff of a scene that has its
        // own reasons to change. Six numbers, because the orbit's two
        // angles and its distance are only half a pose: a pan moves the
        // target and nothing else, and a reading that cannot see that is
        // one a pan test would pass without moving.
        .child(
            el().key("stage/camera")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .agent_node(
                    Role::Text,
                    format!(
                        "CAMERA {:.4} {:.4} {:.4} {:.4} {:.4} {:.4}",
                        camera.azimuth,
                        camera.polar,
                        camera.radius,
                        camera.target.x,
                        camera.target.y,
                        camera.target.z
                    ),
                ),
        )
}

fn fly_key(s: &mut Luma, key: &rune::KeyEvent, down: bool, tx: &mut Tx) -> bool {
    if down && key.key == rune::Key::Escape {
        return crate::visualizer_mut(s).is_some_and(|state| {
            if state.fly.is_none() {
                return false;
            }
            state.end_drag();
            state.sync_pointer_lock(tx);
            true
        });
    }
    let rune::Key::Text(name) = &key.key else {
        return false;
    };
    crate::visualizer_mut(s).is_some_and(|state| state.fly_key(name, down))
}

fn hover(s: &mut Luma, local: Vec2, tx: &mut Tx) {
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    let at = state.viewport_origin + local;
    if state.fly.is_some() || state.drag.is_some() || state.editor_drag.is_some() {
        return;
    }
    let hover = state.hover_gizmo(at);
    let aim = !state.presentation
        && state
            .build
            .as_ref()
            .is_some_and(|build| build.hand.aims_with_pointer());
    if state.gizmo_hover != hover {
        state.gizmo_hover = hover;
    } else if !aim {
        tx.live_only();
    }
    if aim {
        crate::stage::aim_from_pointer(s, at, tx);
    }
}

fn pointer(s: &mut Luma, drag: &mut rune::Drag, tx: &mut Tx) {
    let button = tx.button();
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    let at = state.viewport_origin + Vec2::new(drag.x, drag.y);
    match drag.phase {
        rune::Phase::Down => {
            tx.focus("stage/viewport", false);
            if button == rune::PointerButton::Primary {
                state.editor_press(at, drag.press_mods().shift);
            } else if let Some(gesture) = Drag::of(button) {
                state.begin_drag(gesture, at);
                state.sync_pointer_lock(tx);
            }
        }
        rune::Phase::Move => {
            if button == rune::PointerButton::Primary {
                if state.editor_drag.is_some() {
                    state.editor_moved(at);
                }
            } else if let Some((gesture, was)) = state.drag {
                state.drag = Some((gesture, at));
                state.dragged(at - was);
            }
            if !state.input_redraws() {
                tx.live_only();
            }
        }
        rune::Phase::Up => {
            if button == rune::PointerButton::Primary && drag.cancelled() {
                state.cancel_edit();
            } else if button == rune::PointerButton::Primary {
                let selecting = state.editor_drag.is_some();
                let place = state.editor_release(at);
                let crowd_open = state.crowd_open();
                let venue = state.venue_id.clone();
                let selected: Option<Vec<String>> = selecting.then(|| {
                    state
                        .selection
                        .selected()
                        .iter()
                        .filter_map(|object| match object {
                            EditorObject::Fixture(id) => Some(id.clone()),
                            EditorObject::StagePiece(_) => None,
                        })
                        .collect()
                });
                // Rig's table follows, and one light picked in the room is
                // pointed out in the real one.
                if let Some(fixtures) = selected {
                    s.emit(luma_core::Event::LightsSelected { venue, fixtures }, tx);
                }
                match place {
                    Some(ReleaseAct::Reveal(id)) => {
                        tx.scroll_into_view(format!("venue-element-{id}"));
                        if crowd_open {
                            tx.scroll_into_view("environment-Crowd");
                        }
                    }
                    Some(ReleaseAct::Place(at)) => crate::stage::click_room(s, at, tx),
                    Some(ReleaseAct::CommitPose(pieces)) => {
                        crate::stage::commit_pose(s, pieces, tx)
                    }
                    None => {}
                }
            } else if state.should_end_drag_on_up(
                drag.cancelled(),
                drag.escaped(),
                tx.pointer_mode().grab,
            ) {
                state.end_drag();
                state.sync_pointer_lock(tx);
            }
        }
    }
}

/// Keyed as the viewport it stands in for, so the stage keeps the keyboard
/// while the renderer is off, loading or lost.
fn plate(message: String) -> El {
    col()
        .key("stage/viewport")
        .focusable(true)
        .w_full()
        .h_full()
        .center()
        .child(luma_ui::caption(message.clone()))
        .agent_node(Role::Text, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A slow stage settles for as long as a fast one, and neither rests
    /// before its shadow maps are drawn.
    #[test]
    fn a_stage_rests_when_it_has_drawn_both_the_frames_and_the_time() {
        let mut look = scene_desc::Look::STAGE;
        look.exposure.metering = scene_desc::Metering::Eye;
        let drawn = |look: &scene_desc::Look, interval: f64| {
            let mut settle = Settle::default();
            let mut metered_alone = 0.0;
            while !settle.done(look) {
                metered_alone += if settle.holds() { interval } else { 0.0 };
                settle.drew(interval);
            }
            (settle.frames, metered_alone)
        };
        let settles = f64::from(luma_render::settles_s(&look));
        for interval in [1.0 / 120.0, 1.0 / 15.0] {
            let (_, alone) = drawn(&look, interval);
            assert!((settles - interval..settles + 2.0 * interval).contains(&alone));
        }
        look.exposure.metering = scene_desc::Metering::Manual;
        look.optics.focus = scene_desc::Focus::Everything;
        assert!(drawn(&look, 1.0).0 > SETTLE_FRAMES);
    }

    /// A look held between the beats of a live show is not a stage that holds
    /// still.
    #[test]
    fn a_look_held_for_a_beat_does_not_hold_still() {
        let mut settle = Settle::default();
        for _ in 0..60 {
            settle.drew(1.0 / 60.0);
            assert!(!settle.holds());
        }
    }
}
