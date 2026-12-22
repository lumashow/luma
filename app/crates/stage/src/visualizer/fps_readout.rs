use super::*;

const FRAME_BUDGET_MS: f32 = 1_000.0 / 60.0;

const GRAPH_BARS: usize = 120;

const FPS_WINDOW_MS: f32 = 1_000.0;

/// Read from the hitch ring — the one place several seconds of frames already
/// live, so the readout costs no second record.
struct FpsReading {
    /// The stage's frames a second. Every frame the renderer draws is shown,
    /// so this is the rate it draws at and the rate the eye sees.
    fps: Option<f32>,
    /// The worst delivered interval in the ring's whole window. The rate alone
    /// averages away exactly the frames the eye catches; this is the dip.
    low_ms: Option<f32>,
    /// Every delivered interval in the window, oldest first, for the graph.
    intervals: Vec<f32>,
}

fn fps_reading(stage: &Stage) -> FpsReading {
    let intervals: Vec<f32> = stage
        .hitches
        .recent()
        .filter(|sample| sample.delivered && sample.interval_ms > 0.0)
        .map(|sample| sample.interval_ms)
        .collect();
    let low_ms = intervals.iter().copied().reduce(f32::max);
    let mut sum = 0.0;
    let mut frames = 0u32;
    for ms in intervals.iter().rev() {
        sum += ms;
        frames += 1;
        if sum >= FPS_WINDOW_MS {
            break;
        }
    }
    FpsReading {
        fps: (sum > 0.0).then(|| frames as f32 * 1_000.0 / sum),
        low_ms,
        intervals,
    }
}

impl Visualizer {
    pub(crate) fn show_frame_rate(&mut self, shown: bool) -> bool {
        let changed = self.render_controls.frame_rate_shown != shown;
        self.render_controls.frame_rate_shown = shown;
        changed
    }
}

fn rate(value: Option<f32>) -> String {
    value.map_or_else(|| "—".to_string(), |v| format!("{v:.0}"))
}

/// The readout's number, bound to its text element so that a new reading
/// reaches the screen without the view running again. Uncapped it changes on
/// most frames, and a commit for each cost the UI thread more than the
/// stage's own frame assembly. A bound text keeps the box it was laid out in,
/// so the view runs again only when the chip's [`Shape`] changes.
pub(super) struct Readout {
    fps: rune::LiveText,
    /// What the readout last published; `None` before it has.
    shape: Option<Shape>,
}

impl Default for Readout {
    fn default() -> Self {
        Self {
            fps: rune::LiveText::new(""),
            shape: None,
        }
    }
}

/// What a bound text cannot change in place: whether there is a number at
/// all, and how many characters, so how wide, it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    Idle,
    Rate { characters: usize },
}

impl Readout {
    /// Binds the number to `fps`; true when the chip must be laid out again.
    fn publish(&mut self, resting: bool, fps: String) -> bool {
        let shape = if resting {
            Shape::Idle
        } else {
            Shape::Rate {
                characters: fps.chars().count(),
            }
        };
        self.fps.set(fps);
        self.shape.replace(shape) != Some(shape)
    }
}

impl Visualizer {
    /// The stage's frames do not rebuild the view on their own, and the
    /// readout's number moves with them.
    pub(crate) fn readout_changed(&mut self) -> bool {
        if !matches!(self.status, Status::Live) || !self.render_controls.frame_rate_shown {
            return false;
        }
        let mut stage = self.stage.borrow_mut();
        let stage = &mut *stage;
        let reading = fps_reading(stage);
        let reshaped = stage.readout.publish(stage.resting, rate(reading.fps));
        // The graph moves every frame.
        reshaped || self.fps_panel.is_open()
    }
}

/// A rate bound to `live`, in tabular figures: a reading of as many
/// characters is as wide, so it fills the box the last layout made for one.
fn rate_value(live: &rune::LiveText) -> El {
    text(&*live.get())
        .font(luma_ui::fonts::sans(12., luma_ui::fonts::MEDIUM).features("'tnum' 1"))
        .color(ladder::foreground())
        .live_text(live)
}

fn stat_value(value: impl Into<String>, weight: f32) -> El {
    text(value)
        .font(luma_ui::fonts::sans(12., weight))
        .color(ladder::foreground())
}

/// This is the stats' one home: two surfaces for one reading would drift
/// apart. Each panel line publishes the label the measuring scripts have
/// always read (`Draw `, `UI `, `Present `, `CPU `).
pub(super) fn fps_overlay(state: &Visualizer) -> Option<El> {
    if !matches!(state.status, Status::Live) || !state.render_controls.frame_rate_shown {
        return None;
    }
    let stage = state.stage.borrow();
    // A resting stage is not rendering slowly, it is not rendering at all —
    // a number here, stale or zero, would read as one or the other.
    let summary: Vec<El> = if stage.resting {
        vec![stat_value("Idle", luma_ui::fonts::MEDIUM).agent_node(Role::Text, "FPS IDLE")]
    } else {
        let fps = &stage.readout.fps;
        vec![
            rate_value(fps).agent_node(Role::Text, format!("FPS {}", fps.get())),
            luma_ui::float::label("fps"),
        ]
    };
    if state.fps_panel.is_open() {
        // The readout's own toggle closes it: a stats panel is watched while
        // the camera moves, so a press on the stage must not dismiss it.
        luma_ui::float::mount(luma_ui::float::anchored_below(
            "frame-stats",
            "fps-overlay",
            luma_ui::float::Dismiss::<Luma>::Never,
            stats_panel(&stage, fps_reading(&stage)),
        ));
    }
    let trigger = luma_ui::button("", luma_ui::Enabled::Yes)
        .map(|button| {
            button
                .key("fps-overlay")
                .h(CORNER_CONTROL)
                .gap(4.)
                .children(summary)
        })
        .on_press(|s: &mut Luma| {
            if let Some(state) = crate::visualizer_mut(s) {
                state.fps_panel.toggle();
            }
        })
        .el()
        .agent_node(Role::Toggle, "Frame stats");
    Some(
        el().key("stage/fps")
            .pin(Some(CORNER_INSET), Some(CORNER_INSET), None, None)
            .child(trigger),
    )
}

fn stats_panel(stage: &Stage, reading: FpsReading) -> El {
    let work = stage.last_work;
    let ms = |value: Option<f32>, digits: usize| {
        value.map_or_else(|| "—".to_string(), |v| format!("{v:.digits$} ms"))
    };
    let line = |name: &'static str, value: El, detail: Option<String>| {
        row()
            .items_center()
            .gap(6.)
            .child(el().w(STAT_NAME_WIDTH).child(luma_ui::float::label(name)))
            .child(value)
            .children(detail.map(|detail| luma_ui::float::label(detail).wrap().shrink().min_w(0.)))
    };
    let value = |shown: String| stat_value(shown, luma_ui::fonts::REGULAR);
    let dipped = reading.low_ms.is_some_and(|ms| ms >= HITCH_MS);
    let low = reading
        .low_ms
        .map(|ms| format!("{:.0} fps", 1_000.0 / ms.max(1.0)));
    let present = stage
        .last_present
        .map(|present| format!("{:.1} / {:.1} ms", present.p50_ms, present.p95_ms));
    let timings = match (stage.last_cpu_ms, stage.last_gpu_ms, stage.last_cluster_ms) {
        (Some(cpu), Some(gpu), Some(cluster)) => {
            format!("CPU {cpu:.2} · GPU {gpu:.2} · cluster {cluster:.2} ms")
        }
        _ => "CPU/GPU timing unavailable".to_string(),
    };
    let shadows = stage.last_shadow_maps.unwrap_or(0);
    // A dip turns the number red at once.
    let low_value = luma_ui::instant_paint(value(low.clone().unwrap_or_else(|| "—".to_string())));
    let low_value = if dipped {
        low_value.color(ladder::status_bad())
    } else {
        low_value
    };
    luma_ui::float::popover_card()
        .w(240.)
        .padding(12.)
        .gap(6.)
        .child(frame_graph(reading.intervals))
        .child(luma_ui::float::divider())
        .child(line("Low", low_value, None).agent_node(
            Role::Text,
            format!("Low {}", low.unwrap_or_else(|| "—".to_string())),
        ))
        .child(
            line("Draw", value(ms(stage.last_draw_ms, 1)), None).agent_node(
                Role::Text,
                stage
                    .last_draw_ms
                    .map_or_else(|| "Draw —".to_string(), |ms| format!("Draw {ms:.1} ms")),
            ),
        )
        .child(
            line(
                "UI",
                value(ms(Some(work.total_ms()), 1)),
                Some(format!(
                    "sample {:.1} · build {:.1} · pick {:.1}",
                    work.sample_ms, work.build_ms, work.pick_ms
                )),
            )
            .agent_node(
                Role::Text,
                format!(
                    "UI {:.1} (sample {:.1} build {:.1} pick {:.1}) ms",
                    work.total_ms(),
                    work.sample_ms,
                    work.build_ms,
                    work.pick_ms
                ),
            ),
        )
        .child(
            line(
                "Present",
                value(present.clone().unwrap_or_else(|| "—".to_string())),
                present.is_some().then(|| "p50 / p95".to_string()),
            )
            .agent_node(
                Role::Text,
                stage.last_present.map_or_else(
                    || "Present —".to_string(),
                    |present| format!("Present {:.1}/{:.1} ms", present.p50_ms, present.p95_ms),
                ),
            ),
        )
        .child(
            col()
                .gap(6.)
                .child(line("CPU", value(ms(stage.last_cpu_ms, 2)), None))
                .child(line("GPU", value(ms(stage.last_gpu_ms, 2)), None))
                .child(line("Cluster", value(ms(stage.last_cluster_ms, 2)), None))
                .agent_node(Role::Text, timings),
        )
        .child(
            line(
                "Shadows",
                value(shadows.to_string()),
                Some("redrawn".to_string()),
            )
            .agent_node(Role::Text, format!("Shadows {shadows} redrawn")),
        )
}

const STAT_NAME_WIDTH: f32 = 60.0;

const GRAPH_HEIGHT: f32 = 36.0;

/// The y scale is pinned to the hitch threshold rather than the data's own
/// maximum, so a dip reads at the same height in every capture and a graph
/// with no dips does not stretch its jitter to fill the box. A frame over one
/// missed vsync warns, over the hitch threshold it is the failure colour —
/// hue for meaning, as the ladder allows.
fn frame_graph(intervals: Vec<f32>) -> El {
    let budget_y = GRAPH_HEIGHT * (1.0 - FRAME_BUDGET_MS / HITCH_MS);
    let newest: Vec<f32> = intervals.iter().rev().take(GRAPH_BARS).copied().collect();
    let mut bars = row().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    for slot in (0..GRAPH_BARS).rev() {
        let mut cell = col().grow(1.0).min_w(0.0).h_full().pr(1.0).justify_end();
        if let Some(&ms) = newest.get(slot) {
            let fraction = (ms / HITCH_MS).clamp(0.04, 1.0);
            let color = if ms >= HITCH_MS {
                ladder::status_bad()
            } else if ms > FRAME_BUDGET_MS * 1.5 {
                ladder::status_warn()
            } else {
                ladder::foreground_alpha(0.35)
            };
            cell = cell.child(
                el().w_full()
                    .min_w(1.0)
                    .h(GRAPH_HEIGHT * fraction)
                    .fill(color),
            );
        }
        bars = bars.child(cell);
    }
    // The bars change colour and height on every frame, so their fills land
    // at once rather than easing behind the reading.
    luma_ui::instant_paint(el())
        .w_full()
        .h(GRAPH_HEIGHT)
        .radius(luma_ui::radius::CONTROL)
        .fill(luma_ui::glass::wash(luma_ui::glass::WASH_REST))
        .child(
            el().absolute(0.0, budget_y)
                .w_full()
                .h(1.0)
                .fill(ladder::foreground_alpha(0.15)),
        )
        .child(bars)
}

#[cfg(test)]
mod readout_tests {
    use super::Readout;

    /// A reading that only changes digits reaches the chip through its bound
    /// texts; one that changes the chip's shape lays it out again.
    #[test]
    fn only_a_new_shape_lays_the_readout_out_again() {
        let mut readout = Readout::default();
        assert!(readout.publish(false, "61".into()), "first");
        assert!(!readout.publish(false, "59".into()));
        assert_eq!(&*readout.fps.get(), "59");
        assert!(readout.publish(false, "101".into()), "a digit");
        assert!(readout.publish(true, "101".into()), "idle");
        assert!(!readout.publish(true, "99".into()));
        assert!(readout.publish(false, "99".into()), "awake");
        assert!(readout.publish(false, "—".into()), "no rate");
    }
}
