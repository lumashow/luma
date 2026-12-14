use super::*;

pub(super) struct SubmittedFrame {
    pick: PickSnapshot,
    spans: UiSpans,
}

pub(super) type PickTimeline = SerialPairing<SubmittedFrame>;

/// The DMX engine writes those fixtures a strobe rate and lets them flash, so
/// the stage view simulates the fixture's clock instead of flashing them on
/// the shared one: a rate that changes faster than the fixture adopts it
/// flashes on screen as rarely as it does on the rig. Every other fixture's
/// strobe is the engine pulsing its dimmer on the shared clock, which the
/// renderer already draws.
#[derive(Default)]
pub(super) struct FixtureStrobes {
    own_clock: std::collections::HashSet<String>,
    clocks: HashMap<(String, usize), FixtureClock>,
}

impl FixtureStrobes {
    pub(super) fn new(rig: &Rig) -> Self {
        let own_clock = rig
            .fixtures
            .iter()
            .filter(|fixture| {
                rig.definitions
                    .get(&fixture.fixture_path)
                    .is_some_and(|def| {
                        luma_lib::fixtures::engine::strobes_on_own_clock(def, &fixture.mode_name)
                    })
            })
            .map(|fixture| fixture.id.clone())
            .collect();
        Self {
            own_clock,
            clocks: HashMap::new(),
        }
    }

    fn apply(
        &mut self,
        id: &str,
        head: usize,
        mut state: scene_desc::PrimitiveState,
        slice: luma_scene::strobe::Slice,
    ) -> scene_desc::PrimitiveState {
        if self.own_clock.contains(id) {
            let clock = self.clocks.entry((id.to_string(), head)).or_default();
            state.dimmer *= clock.gain(state.strobe, slice);
            state.strobe = 0.0;
        }
        state
    }
}

/// The air drifts and the strobes flash on it, and the DMX engine gates its
/// strobes on the same clock, so the screen flashes in phase with the rig.
#[derive(Default)]
pub(super) struct StageClock {
    submitted: Option<f64>,
}

impl StageClock {
    /// After a pause in drawing, the next frame does not answer for everything
    /// missed.
    const LONGEST_S: f64 = 1.0 / 15.0;

    /// The clock now, and the seconds since the last submitted frame.
    pub(super) fn now(&self) -> (f64, f64) {
        let now = luma_scene::strobe::clock();
        let interval = self
            .submitted
            .map_or(luma_render::footage::FRAME_S, |last| {
                (now - last).clamp(1e-4, Self::LONGEST_S)
            });
        (now, interval)
    }

    pub(super) fn submitted(&mut self, clock: f64) {
        self.submitted = Some(clock);
    }
}

pub(super) struct Gpu {
    pub(super) viewport: AsyncViewport,
    /// The camera export recorded with the last submission, and its serial.
    pub(super) exported: Option<(u64, luma_render::camera_export::CameraExport)>,
    /// Held here rather than returned because these phases run on every call
    /// while a *completed* frame arrives only sometimes, and a measurement
    /// that existed only on the frames that finished would miss precisely the
    /// frames that did not.
    pub(super) work: StageWork,
    /// Held here for the same reason as `work`, and it is the half that was
    /// missing: a delivery happens only sometimes, and the prepaints that
    /// delivered nothing are exactly the ones a stall is made of.
    pub(super) submission: Submission,
    pub(super) assets: assets::Library,
    pub(super) picks: PickTimeline,
    pub(super) pick_cache: PickCache,
    /// How long the GPU has lately worked on a frame, milliseconds, smoothed
    /// ([`luma_render::AsyncPresentation::gpu`]). `None` before a frame has
    /// come home.
    pub(super) gpu_ms: Option<f32>,
    /// How long the renderer's worker has lately taken to prepare and encode
    /// a frame, milliseconds, smoothed. `None` before a frame has come home.
    pub(super) encode_ms: Option<f32>,
    /// How long the window has lately taken over a frame that carried a
    /// stage frame, milliseconds, smoothed. Those are the frames a stage
    /// that overlaps would be made of; one that builds nothing is shorter.
    pub(super) frame_ms: Option<f32>,
    /// The display range frames are drawn for: an HDR frame read back is
    /// half-float linear, not BGRA8.
    pub(super) hdr: bool,
}

/// Whether a stage of the renderer that takes `stage_ms` over a frame, its
/// worker or the GPU, finishes one inside every `frame_ms`. Then a frame
/// started behind another reaches that stage as the other leaves it, and
/// the stage never holds two. The GPU's time runs to when the worker saw the
/// frame finish, a little late, which is the margin.
fn keeps_up(stage_ms: Option<f32>, frame_ms: Option<f32>) -> bool {
    matches!((stage_ms, frame_ms), (Some(stage), Some(frame)) if stage < frame)
}

fn smooth(smoothed: Option<f32>, latest: f32) -> Option<f32> {
    Some(smoothed.map_or(latest, |smoothed| smoothed + 0.2 * (latest - smoothed)))
}

#[derive(Clone, Copy, Default)]
pub(super) struct Submission {
    /// A prepaint submits no frame while an earlier one is still in flight, and
    /// then `serial` and `haze_time_s` are still that earlier frame's.
    pub(super) submitted: bool,
    pub(super) serial: u64,
    pub(super) haze_time_s: f32,
    pub(super) replaced_undelivered: bool,
    pub(super) slots: luma_render::Occupancy,
    /// Worker completions at this submit, paired with the census so the two
    /// are read at the same instant — a count sampled a frame later would not
    /// say whether the slots this census calls `Rendering` were moving.
    pub(super) finished: u64,
    pub(super) last_signalled: std::time::Duration,
}

pub(super) struct LiveFrameInputs<'a> {
    pub(super) scene: &'a scene_desc::Scene,
    pub(super) definitions: &'a BTreeMap<String, luma_scene::definition::Definition>,
    pub(super) lights: &'a stage_render::StageLights,
    pub(super) strobes: &'a mut FixtureStrobes,
    pub(super) moment: Moment,
    pub(super) state: Option<&'a UniverseState>,
    pub(super) lasers: &'a luma_lib::laser::LaserRig,
    pub(super) laser_test: Option<&'a str>,
    pub(super) size: (u32, u32),
    pub(super) camera: Camera,
    /// Measured in the prepaint that is submitting this frame, so they come
    /// back paired with its own presentation interval.
    pub(super) spans: UiSpans,
    pub(super) export: Option<luma_render::camera_export::Context>,
}

/// [`FrameTimings`] is the renderer's half and [`luma_render::Pacing`] the
/// presentation seam's. This is the half that runs on the UI thread inside the
/// window's frame, and it is the only one whose cost freezes the window rather than merely slowing
/// the picture: a stalled worker still leaves the app answering the pointer.
///
/// Split by phase because the three have nothing to do with each other and
/// different fixes. A profiler that renders frames in a loop sees none of
/// them, which is why an isolated benchmark can look healthy while playback is
/// unusable.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct StageWork {
    pub(super) sample_ms: f32,
    pub(super) build_ms: f32,
    pub(super) pick_ms: f32,
}

impl StageWork {
    pub(super) fn total_ms(self) -> f32 {
        self.sample_ms + self.build_ms + self.pick_ms
    }
}

pub(super) struct CompletedFrame {
    pub(super) serial: u64,
    /// Physical pixels of `frame`.
    pub(super) size: (u32, u32),
    pub(super) timings_serial: Option<u64>,
    pub(super) frame: StageFrame,
    pub(super) pick: PickSnapshot,
    pub(super) draw_ms: f32,
    pub(super) timings: Option<FrameTimings>,
    /// Spacing of the frames that have reached the screen, which is the only
    /// number here that reflects what the operator is actually seeing —
    /// `timings` describes a frame, this describes the stream of them.
    pub(super) pacing: Option<MetricSummary>,
    /// This frame's own spacing from the one before it. `pacing` summarises the
    /// stream and so cannot name the frame that broke it; a hitch report needs
    /// the individual interval.
    pub(super) interval_ms: Option<f32>,
    pub(super) redrawn_shadow_maps: u32,
    pub(super) clusters: luma_render::LightIndexStats,
    pub(super) queued_ms: f32,
    /// Always present — see `FrameSample::submit_total_ms`.
    pub(super) cpu: luma_render::CpuSpans,
    pub(super) until_signalled_ms: Option<f32>,
    pub(super) until_noticed_ms: Option<f32>,
    pub(super) shared_surface: bool,
    /// The UI-thread spans measured when *this* frame was submitted, not when
    /// it came back — which is what makes them comparable with `interval_ms`.
    pub(super) spans: UiSpans,
}

impl Gpu {
    /// Frame assembly stays on the caller because it samples current evaluator
    /// state. Device submission, mapping and its blocking wait are owned by
    /// [`AsyncViewport`]'s renderer thread.
    ///
    /// The caller submits when [`AsyncViewport::in_flight`] says no earlier
    /// frame is, or [`Self::may_overlap`] says one may start behind it, and
    /// calls [`Self::held`] on the prepaints in between.
    #[profiling::function]
    pub(super) fn submit(&mut self, input: LiveFrameInputs<'_>) -> Result<(), String> {
        let LiveFrameInputs {
            scene,
            definitions,
            lights,
            strobes,
            moment,
            state,
            lasers,
            laser_test,
            size: (width, height),
            camera,
            spans,
            export,
        } = input;
        let built = std::time::Instant::now();
        let strobes = RefCell::new(strobes);
        let lights = lights.frame(state, moment.slice);
        let mut frame = build_frame_at(
            scene,
            definitions,
            &|id, head| {
                let primitive = lights.primitive(id, head)?;
                Some(
                    strobes
                        .borrow_mut()
                        .apply(id, head, primitive, moment.slice),
                )
            },
            moment,
            &mut self.assets,
        )
        .map_err(|error| format!("Could not assemble the frame: {error}"))?;
        // A test pattern shows with no score playing: over a dark rig.
        if state.is_some() || laser_test.is_some() {
            let dark = UniverseState::default();
            frame.lasers =
                stage_render::laser_scans(lasers, state.unwrap_or(&dark), laser_test, moment.time);
        }
        let haze_time_s = frame.time;
        self.work.build_ms = built.elapsed().as_secs_f32() * 1_000.0;
        let picked = std::time::Instant::now();
        // The stored camera, not `frame.camera`: the footage look's shake
        // turns only the picture, so a click aims where the camera points.
        // The camera export below keeps the shake.
        let pick = PickSnapshot::from_frame(&frame, scene, camera, &mut self.pick_cache);
        self.work.pick_ms = picked.elapsed().as_secs_f32() * 1_000.0;
        let exported = export
            .map(|context| luma_render::camera_export::CameraExport::capture(&frame, context));
        let (serial, outcome, occupancy) = self.viewport.submit_numbered(frame, width, height);
        self.exported = exported.map(|export| (serial, export));
        let (finished, last_signalled) = self.viewport.finished();
        self.submission = Submission {
            submitted: true,
            serial,
            haze_time_s,
            replaced_undelivered: matches!(outcome, SubmitOutcome::Replaced { .. }),
            slots: occupancy,
            finished,
            last_signalled,
        };
        self.picks
            .submitted(serial, SubmittedFrame { pick, spans }, outcome);
        Ok(())
    }

    /// One at a time, the UI's build, the worker's encoding and the GPU's
    /// rendering run back to back, and the stage shows a frame every second
    /// or third time the window draws though each of the three is idle most
    /// of that time. So while one frame is in flight, no other waits behind
    /// it, and the worker and the GPU each keep up with the window, the next
    /// one starts: its build overlaps the first one's encoding, and its
    /// encoding the first one's rendering. A worker or a GPU that does not
    /// keep up is left its one frame, as [`AsyncViewport::in_flight`] says
    /// why.
    pub(super) fn may_overlap(&self, slots: luma_render::Occupancy) -> bool {
        use luma_render::Ahead;
        let ahead = self.viewport.ahead();
        // Each reason not to is a span of its own, so a profile counts how
        // often the stage waited on what (`luma-perf` reports them).
        if slots.rendering != 1 || !slots.startable || ahead == Ahead::Waiting {
            profiling::scope!("stage waits: frames in flight");
            false
        } else if ahead == Ahead::Encoding && !keeps_up(self.encode_ms, self.frame_ms) {
            profiling::scope!("stage waits: renderer behind");
            false
        } else if !keeps_up(self.gpu_ms, self.frame_ms) {
            profiling::scope!("stage waits: GPU behind");
            false
        } else {
            true
        }
    }

    /// The time since the last prepaint was that frame's length. Call on every
    /// prepaint, before it submits or holds.
    pub(super) fn paced(&mut self, frame_gap_ms: f32) {
        if self.submission.submitted && frame_gap_ms > 0.0 {
            self.frame_ms = smooth(self.frame_ms, frame_gap_ms);
        }
    }

    pub(super) fn held(&mut self, slots: luma_render::Occupancy) {
        let (finished, last_signalled) = self.viewport.finished();
        self.submission = Submission {
            submitted: false,
            replaced_undelivered: false,
            slots,
            finished,
            last_signalled,
            ..self.submission
        };
    }

    pub(super) fn latest(&mut self) -> Result<Option<CompletedFrame>, String> {
        let completed = self
            .viewport
            .take_latest()
            .transpose()
            .map_err(|error| format!("Could not render the frame: {error}"))?;
        let Some(presented) = completed else {
            return Ok(None);
        };
        let draw_ms = presented.draw_time.as_secs_f32() * 1_000.0;
        self.gpu_ms = smooth(self.gpu_ms, presented.gpu.as_secs_f32() * 1_000.0);
        self.encode_ms = smooth(self.encode_ms, presented.cpu.total.as_secs_f32() * 1_000.0);
        let (width, height) = (presented.width, presented.height);
        // Which path the frame came home on. `draw_ms` covers submit to
        // observed completion, and on the CPU fallback that span contains a
        // full-viewport copy and buffer map that the GPU timestamps (scene
        // through composite) do not see — so without this, "draw_ms far exceeds
        // gpu_total_ms" has two very different explanations and no way to pick.
        let shared_surface = matches!(presented.image, luma_render::Presented::Shared(_));
        let frame = match presented.image {
            luma_render::Presented::Shared(surface) => StageFrame::Shared(surface),
            luma_render::Presented::Pixels(bytes) => StageFrame::Pixels(Arc::new(crate::Pixels {
                width,
                height,
                hdr: self.hdr,
                bytes,
            })),
        };
        let submitted = self
            .picks
            .presented(presented.serial)
            .ok_or_else(|| format!("presentation {} lost its pick snapshot", presented.serial))?;
        Ok(Some(CompletedFrame {
            serial: presented.serial,
            size: (width, height),
            timings_serial: presented.timings_serial,
            frame,
            pick: submitted.pick,
            spans: submitted.spans,
            draw_ms,
            timings: presented.timings,
            pacing: self.viewport.pacing(),
            redrawn_shadow_maps: presented.shadows.redrawn_maps as u32,
            clusters: presented.clusters,
            queued_ms: presented.queued.as_secs_f32() * 1_000.0,
            cpu: presented.cpu,
            until_signalled_ms: presented
                .until_signalled
                .map(|gap| gap.as_secs_f32() * 1_000.0),
            until_noticed_ms: presented
                .until_noticed
                .map(|gap| gap.as_secs_f32() * 1_000.0),
            shared_surface,
            interval_ms: presented
                .since_previous
                .map(|gap| gap.as_secs_f32() * 1_000.0),
        }))
    }
}

/// **Default on.** Production, and any run that has not deliberately opted
/// out, are untouched: the pane mounting wherever a venue is on screen is
/// correct product behaviour, and this switch does not change it.
///
/// What it buys is a cheap run that looks at something else
/// (`LUMA_STAGE_GPU=off`). The stage mounts on *any* venue, so a run that only
/// reads the venue list pays a full shader compilation for a viewport it
/// never looks at. Turning the device off leaves the pane, its chrome, its
/// layout and its node tree exactly as they are (see [`body`], which
/// substitutes an inert plate carrying the same `Stage` node) and skips only
/// the wgpu device.
///
/// It is read once per stage rather than per frame, and only ever *off* by
/// request: a run that forgets to set it renders normally, which is the safe
/// direction for a switch whose wrong value is invisible in a screenshot.
pub(super) fn stage_gpu_enabled() -> bool {
    luma_core::runtime::Runtime::with(|runtime| runtime.stage_gpu)
}

#[cfg(test)]
mod tests {
    use super::keeps_up;

    #[test]
    fn frames_overlap_only_on_a_renderer_that_keeps_up() {
        let frame = 1000.0 / 144.0;
        assert!(keeps_up(Some(0.7 * frame), Some(frame)));
        assert!(!keeps_up(Some(1.5 * frame), Some(frame)));
        assert!(!keeps_up(Some(frame), Some(frame)));
        assert!(!keeps_up(None, Some(frame)));
        assert!(!keeps_up(Some(1.0), None), "before a frame was timed");
    }
}
