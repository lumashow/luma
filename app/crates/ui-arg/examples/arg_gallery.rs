use std::rc::Rc;

use luma_patterns::Envelope;
use luma_patterns::{Signal, Unit};
use luma_ui_arg::arg_row;
use luma_ui_arg::color::{ColorArg, ColorArgEditor, ColorMode};
use luma_ui_arg::number::DraftedNumber;
use luma_ui_arg::preset_picker::{Thumb, luma_preset_picker};
use luma_ui_arg::random::{RandomPreview, Settings, Transport};
use luma_ui_arg::select::luma_arg_select;
use luma_ui_arg::signal::SignalEditor;
use luma_ui_arg::strip::{Clock, CurveStrip, StripValue, gradient_presets};
use luma_ui_base::{ladder, rpx};
use luma_ui_float::float;
use rune::{AppSpec, Cx, El, col, row};

struct State {
    plain: DraftedNumber,
    percent: DraftedNumber,
    beats: DraftedNumber,
    over: ColorArgEditor,
    mix: ColorArgEditor,
    inherit: ColorArgEditor,
    blend_open: bool,
    blend: usize,
    curve: CurveStrip,
    gradient: CurveStrip,
    vector: SignalEditor,
    wide: SignalEditor,
    random: RandomPreview,
    presets_open: bool,
    preset: Option<usize>,
    log: Vec<String>,
}

const BLENDS: [&str; 4] = ["normal", "add", "multiply", "max"];

impl Default for State {
    fn default() -> Self {
        let ramp = Envelope::linear(vec![[0., 0.2], [0.5, 0.9], [1., 0.4]]);
        let presets = gradient_presets();
        let gradient = presets[0].1.clone();
        Self {
            plain: DraftedNumber::new("gain", 0.5, 0., 1., 76.),
            percent: DraftedNumber::new("level", 40., 0., 100., 58.).with_unit("%"),
            beats: DraftedNumber::new("every", 1. / 3., 0., 64., 76.).with_unit("beats"),
            over: ColorArgEditor::new(
                "tint",
                ColorArg {
                    rgb: [0.9, 0.3, 0.05],
                    mode: ColorMode::Override,
                },
            ),
            mix: ColorArgEditor::new(
                "wash",
                ColorArg {
                    rgb: [0.0, 1.0, 0.0],
                    mode: ColorMode::Mix(0.4),
                },
            )
            .with_opacity(0.8),
            inherit: ColorArgEditor::new(
                "base",
                ColorArg {
                    rgb: [0.2, 0.4, 0.9],
                    mode: ColorMode::Inherit,
                },
            ),
            blend_open: false,
            blend: 0,
            curve: CurveStrip::new("Curve 1", StripValue::Number(ramp))
                .with_scale([0., 100.], Some("%")),
            gradient: CurveStrip::new("Palette", gradient).with_presets(presets),
            vector: SignalEditor::new(
                "Offset",
                Signal::vector(vec![0.25, 1.5, -2.], Unit::Proportion).unwrap(),
                76.,
            ),
            wide: SignalEditor::new(
                "Levels",
                Signal::vector((0..12).map(f64::from).collect(), Unit::Proportion).unwrap(),
                76.,
            ),
            random: {
                let mut preview = RandomPreview::new(
                    "Random 1",
                    Rc::new(|s: &Settings, seed, place, beats| {
                        luma_patterns::clip_graph::sample_random(
                            "r", seed, place, beats, s.every, s.glide, s.scale, s.contrast,
                        )
                        .ok()
                    }),
                );
                preview.set_value(Settings {
                    every: Some(1.),
                    glide: 0.3,
                    scale: Some(0.3),
                    contrast: 1.,
                    held: vec!["every at 1 beat".into()],
                });
                preview
            },
            presets_open: false,
            preset: Some(1),
            log: Vec::new(),
        }
    }
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let numbers = row()
        .gap(rpx(8.))
        .child(
            s.plain
                .view(|s: &mut State| &mut s.plain)
                .on_commit(|s: &mut State, v, _| s.log.push(format!("gain {v}")))
                .build(),
        )
        .child(s.percent.view(|s: &mut State| &mut s.percent).build())
        .child(s.beats.view(|s: &mut State| &mut s.beats).build());
    let colors = row()
        .gap(rpx(12.))
        .child(
            s.over
                .view(|s: &mut State| &mut s.over)
                .on_change(|s: &mut State, c, _| s.log.push(format!("{c:?}")))
                .build(),
        )
        .child(s.mix.view(|s: &mut State| &mut s.mix).build())
        .child(s.inherit.view(|s: &mut State| &mut s.inherit).build());
    let blend = luma_arg_select(
        "blend",
        BLENDS[s.blend],
        &BLENDS,
        s.blend_open,
        |s: &mut State, _| s.blend_open = !s.blend_open,
        |s: &mut State, i, _| {
            s.blend = i;
            s.blend_open = false;
        },
    );
    let clock = Clock {
        beats: 8.,
        phase: Some(0.3),
        playing: false,
    };
    let heads: Rc<[f64]> = (0..12).map(|i| i as f64 / 9. - 0.1).collect();
    let curve = s
        .curve
        .view(|s: &mut State| &mut s.curve)
        .over_time(Some(clock))
        .on_change(|s: &mut State, _, _| s.log.push("curve".into()))
        .build();
    let gradient = s
        .gradient
        .view(|s: &mut State| &mut s.gradient)
        .across_space(Some(heads))
        .build();
    let shapes: Vec<(String, Thumb)> = [
        ("Ramp up", vec![[0., 0.], [1., 1.]]),
        ("Ramp down", vec![[0., 1.], [1., 0.]]),
        ("Flat", vec![[0., 1.], [1., 1.]]),
        ("Peak", vec![[0., 0.], [0.5, 1.], [1., 0.]]),
        ("Dip", vec![[0., 1.], [0.5, 0.], [1., 1.]]),
        ("Steps", vec![[0., 0.], [0.33, 0.5], [0.66, 0.2], [1., 1.]]),
        ("Saw", vec![[0., 0.], [0.5, 1.], [0.51, 0.], [1., 1.]]),
    ]
    .into_iter()
    .map(|(name, points)| (name.to_string(), Thumb::Curve(Envelope::linear(points))))
    .collect();
    let shown = s.preset.map_or(
        Thumb::Curve(Envelope::linear(vec![[0., 0.3], [1., 0.6]])),
        |at| shapes[at].1.clone(),
    );
    let picker = luma_preset_picker(
        "shape",
        &shown,
        s.preset,
        &shapes,
        true,
        s.presets_open,
        |s: &mut State, _| s.presets_open = !s.presets_open,
        |s: &mut State, pick, _| {
            s.preset = pick;
            s.presets_open = false;
        },
    );
    let signals = col()
        .gap(rpx(8.))
        .child(s.vector.view(|s: &mut State| &mut s.vector).build())
        .child(s.wide.view(|s: &mut State| &mut s.wide).build());
    let random = s.random.view(Transport {
        seed: 7,
        beat: 5.5,
        playing: false,
    });
    let right = col()
        .w(rpx(260.))
        .gap(rpx(14.))
        .child(arg_row("Shape", row().w_full().child(picker)))
        .child(arg_row("Signals", signals))
        .child(arg_row("Random", random));
    let left = col()
        .gap(rpx(14.))
        .items_start()
        .child(arg_row("Numbers", numbers))
        .child(arg_row("Colors", colors))
        .child(arg_row("Blend", blend))
        .child(col().w(rpx(420.)).child(arg_row("Curve", curve)))
        .child(col().w(rpx(420.)).child(arg_row("Gradient", gradient)));
    row()
        .w_full()
        .h_full()
        .padding(rpx(16.))
        .gap(rpx(20.))
        .items_start()
        .fill(ladder::background())
        .child(left)
        .child(right)
        .children(float::take_mounted())
}

fn main() {
    rune::run(AppSpec::new(
        "Arg gallery",
        (780.0, 1100.0),
        State::default,
        view,
    ));
}
