use super::settings::{
    set_debug_view, set_view_lens, set_view_metering, set_view_quality, set_view_tone,
    set_view_value, toggle_view_control, toggle_view_menu,
};
use super::*;
use luma_lib::settings::RENDER_SCALE_RANGE;
use luma_ui::node::NodeFlags;
use rune::Cursor;

/// The room's haze: venue truth, set on the venue page. Indoors the haze is
/// simulated, and the shapes its clouds take and their drift are the air's,
/// so only outdoors are those set by hand.
pub(super) fn haze_rows(state: &Visualizer, environment: VenueEnvironment) -> El {
    let controls = &state.render_controls;
    let outdoor = matches!(environment, VenueEnvironment::Outdoor { .. });
    let appearance = controls.haze.appearance;
    let mut rows = col()
        .gap(8.)
        .child(view_toggle("Haze", controls.haze.enabled, ViewToggle::Haze))
        .child(debug_view_row(state))
        .child(view_value(
            "Haze density",
            controls.haze.density,
            0.,
            luma_scene::environment::VenueHaze::MAX_DENSITY,
            ViewValue::HazeDensity,
        ));
    if outdoor {
        rows = rows
            .child(view_value(
                "Cloudiness",
                appearance.cloudiness,
                0.,
                1.,
                ViewValue::Cloudiness,
            ))
            .child(view_value(
                "Cloud size (m)",
                appearance.cloud_size,
                0.5,
                20.,
                ViewValue::CloudSize,
            ));
    }
    rows = rows.child(view_value(
        "Turbulence",
        appearance.turbulence,
        0.,
        1.,
        ViewValue::Turbulence,
    ));
    if outdoor {
        rows.child(view_value(
            "Wind speed (m/s)",
            appearance.wind_speed,
            0.,
            10.,
            ViewValue::WindSpeed,
        ))
        .child(view_value(
            "Wind direction (°)",
            appearance.wind_direction,
            0.,
            360.,
            ViewValue::WindDirection,
        ))
    } else {
        rows.child(view_value(
            "Hazer output (×)",
            appearance.hazer_output,
            0.,
            3.,
            ViewValue::HazerOutput,
        ))
        .child(view_value(
            "Heat lift (×)",
            appearance.heat_lift,
            0.,
            3.,
            ViewValue::HeatLift,
        ))
        .child(view_value(
            "Haze life (s)",
            appearance.haze_life,
            20.,
            600.,
            ViewValue::HazeLife,
        ))
    }
}

fn debug_view_row(state: &Visualizer) -> El {
    const VIEWS: [(scene_desc::DebugView, &str); 2] = [
        (scene_desc::DebugView::Pbr, "Scene"),
        (scene_desc::DebugView::HazeDensity, "Haze density"),
    ];
    let current = state.render_controls.debug_view;
    let label = VIEWS
        .iter()
        .find(|(view, _)| *view == current)
        .map_or("Scene", |(_, name)| *name);
    let names: Vec<&str> = VIEWS.iter().map(|(_, name)| *name).collect();
    row()
        .items_center()
        .justify_between()
        .child(row_label("View"))
        .child(luma_ui::arg::select::luma_arg_select(
            "stage-debug-view",
            label,
            &names,
            state.view_menu_open,
            |s: &mut Luma, _: &mut Tx| toggle_view_menu(s),
            |s: &mut Luma, index: usize, _: &mut Tx| {
                if let Some((view, _)) = VIEWS.get(index) {
                    set_debug_view(s, *view);
                }
            },
        ))
}

pub(super) fn view_page(state: &Visualizer) -> El {
    let controls = &state.render_controls;
    // The cost knobs sit together; the percent last because its caption
    // belongs directly under it.
    let cost = col()
        .gap(8.)
        .child(quality_row(controls.quality))
        .child(view_value(
            "Render scale (%)",
            f32::from(controls.render_scale_percent),
            f32::from(*RENDER_SCALE_RANGE.start()),
            f32::from(*RENDER_SCALE_RANGE.end()),
            ViewValue::RenderScale,
        ))
        .children(render_size_caption(state));
    let chrome = col()
        .gap(8.)
        .child(view_toggle("Grid", controls.grid_enabled, ViewToggle::Grid))
        .child(view_toggle(
            "Gizmos",
            controls.gizmos_enabled,
            ViewToggle::Gizmos,
        ));
    let crowd = col().gap(8.).child(view_value(
        "Crowd",
        controls.crowd as f32,
        0.,
        luma_scene::audience::MOST_PEOPLE as f32,
        ViewValue::Crowd,
    ));
    page([cost, crowd, chrome])
}

pub(super) fn camera_page(state: &Visualizer) -> El {
    page([
        exposure_controls(state),
        glare_controls(state),
        footage_controls(state),
    ])
}

fn page<const N: usize>(groups: [El; N]) -> El {
    let mut page = col().gap(12.);
    for (i, group) in groups.into_iter().enumerate() {
        if i > 0 {
            page = page.child(luma_ui::float::divider());
        }
        page = page.child(group);
    }
    page
}

fn exposure_controls(state: &Visualizer) -> El {
    let look = state.render_controls.look;
    let mut tone = luma_ui::float::segmented();
    for (name, curve) in [
        ("AgX", scene_desc::ToneCurve::Agx),
        ("Punchy", scene_desc::ToneCurve::AgxPunchy),
        ("ACES", scene_desc::ToneCurve::Aces),
    ] {
        tone = tone.child(
            luma_ui::float::segment(name, look.tone == curve, format!("tone-{name}"))
                .on_press(move |s: &mut Luma| set_view_tone(s, curve))
                .agent_node(Role::Toggle, name),
        );
    }
    let mut metering = luma_ui::float::segmented();
    for choice in scene_desc::Metering::ALL {
        let name = match choice {
            scene_desc::Metering::Eye => "Eye",
            scene_desc::Metering::Camera => "Camera",
            scene_desc::Metering::Manual => "Manual",
        };
        metering = metering.child(
            luma_ui::float::segment(
                name,
                look.exposure.metering == choice,
                format!("metering-{name}"),
            )
            .on_press(move |s: &mut Luma| set_view_metering(s, choice))
            .agent_node(Role::Toggle, name),
        );
    }
    col()
        .gap(8.)
        .child(choice_row(
            "Tone",
            tone.agent_node(Role::Card, "Tone curve"),
        ))
        .child(choice_row(
            "Exposure",
            metering.agent_node(Role::Card, "Exposure"),
        ))
        // Stops on what the eye or the meter settles on, or the exposure
        // value itself.
        .child(if look.exposure.metering == scene_desc::Metering::Manual {
            view_value(
                "Exposure value (EV100)",
                look.exposure.ev100,
                *scene_desc::Exposure::EV100.start(),
                *scene_desc::Exposure::EV100.end(),
                ViewValue::Ev100,
            )
        } else {
            view_value(
                "Compensation (EV)",
                look.exposure.compensation,
                *scene_desc::Exposure::COMPENSATION.start(),
                *scene_desc::Exposure::COMPENSATION.end(),
                ViewValue::Compensation,
            )
        })
}

/// The lens the stage is seen through, which sets the glare round every
/// light at its physical strength.
fn glare_controls(state: &Visualizer) -> El {
    let lens = state.render_controls.look.glare;
    let mut choices = luma_ui::float::segmented();
    for choice in scene_desc::Lens::ALL {
        let name = match choice {
            scene_desc::Lens::Eye => "Eye",
            scene_desc::Lens::Cinema => "Cinema",
            scene_desc::Lens::Phone => "Phone",
        };
        choices = choices.child(
            luma_ui::float::segment(name, lens == Some(choice), format!("lens-{name}"))
                .on_press(move |s: &mut Luma| set_view_lens(s, choice))
                .agent_node(Role::Toggle, name),
        );
    }
    col()
        .gap(8.)
        .child(choice_row("Lens", choices.agent_node(Role::Card, "Lens")))
}

fn footage_controls(state: &Visualizer) -> El {
    let footage = state.render_controls.look.footage;
    let rows = col().gap(8.).child(view_toggle(
        "Footage look",
        footage.enabled,
        ViewToggle::Footage,
    ));
    if !footage.enabled {
        return rows;
    }
    rows.child(
        col()
            .gap(8.)
            .child(view_value(
                "Sensor noise",
                footage.noise,
                0.,
                1.,
                ViewValue::Noise,
            ))
            .child(view_value(
                "Handheld shake",
                footage.handheld,
                0.,
                1.,
                ViewValue::Handheld,
            ))
            .child(view_value(
                "Bass shake",
                footage.bass,
                0.,
                1.,
                ViewValue::BassShake,
            )),
    )
}

/// The percent alone can mislead: [`RENDER_BUDGET_PIXELS`] clamps a large window
/// below it, so 100% on a fullscreen retina display is not native and a control
/// that only said "100" would be claiming otherwise. Quiet, because it is a
/// readout, not a control, and absent until a frame has been laid out, because
/// until then there is no honest number to print.
fn render_size_caption(state: &Visualizer) -> Option<El> {
    let (width, height) = state.stage.borrow().render_size?;
    Some(
        luma_ui::float::label(format!("Rendering {width} × {height}"))
            .agent_node(Role::Text, format!("Rendering {width} × {height}")),
    )
}

pub(super) fn view_toggle(label: &'static str, checked: bool, control: ViewToggle) -> El {
    // Under the shell's instant root the switch would jump: it slides on, on
    // the quick spring, and off on the snap.
    let spring = if checked {
        luma_ui::motion::QUICK
    } else {
        luma_ui::motion::SNAP
    };
    row()
        .key(label)
        .items_center()
        .gap(8.)
        .justify_between()
        .h(28.)
        .cursor(Cursor::Pointer)
        .child(row_label(label))
        .child(
            luma_ui::float::switch(if checked { 1. } else { 0. })
                .animated_changes()
                .instant_entrances()
                .motion(spring),
        )
        .on_press(move |s: &mut Luma| toggle_view_control(s, control))
        .agent_node_with(Role::Toggle, label, NodeFlags::focused(checked))
}

fn view_value(label: &'static str, value: f32, min: f32, max: f32, control: ViewValue) -> El {
    let (step, power) = match control {
        ViewValue::HazeDensity => (0.001, 2.0),
        // A whole percent, linearly: the quantity is already a percentage, so a
        // power curve would only make the number under the hand lie about where
        // the hand is.
        ViewValue::RenderScale => (1.0, 1.0),
        // Tens of people matter in a club and not at a festival.
        ViewValue::Crowd => (10.0, 2.0),
        // A tenth of a stop: finer than anyone can see, coarse enough that a
        // drag does not stop on 0.37.
        ViewValue::Compensation | ViewValue::Ev100 => (0.1, 1.0),
        _ => (0.01, 1.0),
    };
    scrub_row(
        label,
        value,
        min..=max,
        step,
        power,
        move |s: &mut Luma, value: f32, _: &mut Tx| set_view_value(s, control, value),
    )
}

fn quality_row(quality: scene_desc::Quality) -> El {
    let mut track = luma_ui::float::segmented();
    for (name, level) in [
        ("High", scene_desc::Quality::High),
        ("Medium", scene_desc::Quality::Medium),
        ("Low", scene_desc::Quality::Low),
    ] {
        track = track.child(
            luma_ui::float::segment(name, quality == level, format!("quality-{name}"))
                .on_press(move |s: &mut Luma| set_view_quality(s, level))
                .agent_node(Role::Toggle, name),
        );
    }
    choice_row("Quality", track.agent_node(Role::Card, "Quality"))
}

fn choice_row(label: &'static str, track: El) -> El {
    row()
        .items_center()
        .justify_between()
        .gap(12.)
        .child(row_label(label))
        .child(track)
}

fn row_label(label: &'static str) -> El {
    text(label)
        .font(luma_ui::fonts::sans(12., luma_ui::fonts::REGULAR))
        .color(ladder::foreground())
}

pub(super) fn scrub_row(
    label: &'static str,
    value: f32,
    range: std::ops::RangeInclusive<f32>,
    step: f64,
    power: f64,
    on_change: impl Fn(&mut Luma, f32, &mut Tx) + 'static,
) -> El {
    row()
        .key(label)
        .items_center()
        .justify_between()
        .gap(12.)
        .child(row_label(label))
        .child(
            luma_ui::float::scrub_with_power(
                label,
                value.into(),
                f64::from(*range.start())..=f64::from(*range.end()),
                step,
                76.0,
                power,
                move |s: &mut Luma, value: f64, tx: &mut Tx| on_change(s, value as f32, tx),
            )
            .agent_node(Role::Slider, label),
        )
}
