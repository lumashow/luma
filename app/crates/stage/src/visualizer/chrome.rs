use super::navigation::ToFrame;
use super::*;
use luma_core::keymap::{Action, Shortcut};
use luma_ui::Borders as _;

pub(crate) enum Chrome {
    Embedded { venue_tools: Option<El> },
    Fullscreen { transport: Option<El> },
}

pub(crate) fn visualizer(s: &Luma, state: &Visualizer, chrome: Chrome, _cx: &mut Cx<Luma>) -> El {
    let presentation = matches!(&chrome, Chrome::Fullscreen { .. });
    let (venue_tools, transport) = match chrome {
        Chrome::Embedded { venue_tools } => (venue_tools, None),
        Chrome::Fullscreen { transport } => (None, transport),
    };
    let venue = venue_tools.is_some();
    let body = body(state);
    let floating = overlay_toolbar(state, venue_tools, transport);
    let fps = fps_overlay(state);
    let pane = state.stage.borrow().pane;
    let builder = state.build.as_ref().filter(|_| !presentation).map(|build| {
        crate::stage::build_layer(
            s,
            build,
            &state.camera,
            pane.origin,
            (pane.size.x, pane.size.y),
            // With no GPU there is no canvas and no window listener, so the
            // claim card is also the pointer's way in — the headless path.
            state.gpu_enabled,
        )
    });
    // The shift-drag sweep, drawn while it is live so the operator sees what
    // the release will select.
    let marquee = state.marquee_rect().filter(|_| !presentation).map(|rect| {
        let size = rect.size();
        el().key("stage/marquee")
            .absolute(rect.min.x, rect.min.y)
            .size(size.x, size.y)
            .border_all(1.0, ladder::primary())
            .fill(ladder::primary().alpha(0.12))
    });
    let pivot_dot = state.pivot_dot_at(Instant::now()).map(|(at, fade)| {
        let radius = PIVOT_DOT_SIZE / 2.;
        luma_ui::instant_paint(el())
            .key("stage/pivot")
            .absolute(at.x - radius, at.y - radius)
            .size(PIVOT_DOT_SIZE, PIVOT_DOT_SIZE)
            .radius(PIVOT_DOT_SIZE / 2.)
            .fill(luma_ui::glass::ink(0.9 * fade))
            .border_all(1.0, luma_ui::glass::scrim(0.5 * fade))
    });
    let mut pane_el = el()
        .key("stage/pane")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .clip_rounded(0.)
        .on_layout(|s: &mut Luma, rect: [f32; 4]| {
            if let Some(state) = crate::visualizer_mut(s) {
                state.stage.borrow_mut().pane = Rect {
                    origin: Vec2::new(rect[0], rect[1]),
                    size: Vec2::new(rect[2], rect[3]),
                };
            }
        })
        .child(body);
    for child in [
        marquee,
        pivot_dot,
        builder,
        fps,
        state.stage.borrow().exports.notice(),
        floating,
        tour::card(state),
    ]
    .into_iter()
    .flatten()
    {
        pane_el = pane_el.child(child);
    }
    let mut corner = row()
        .key("stage/corner")
        .pin(None, Some(CORNER_INSET), Some(CORNER_INSET), None)
        .gap(CORNER_GAP);
    if matches!(state.status, Status::Live) {
        // Its key is the timeline's where the stage sits beside a score.
        corner = corner.child(frame_button(s, state, venue || presentation));
        pane_el = pane_el.child(settings::trigger(state));
    }
    pane_el = pane_el.child(corner.child(fullscreen_button(presentation)));
    let root = col()
        .key(luma_core::keymap::context::VISUALIZER)
        .w_full()
        .h_full()
        .fill(ladder::background())
        .child(pane_el)
        .agent_node(
            Role::Card,
            state.lit.as_ref().map_or_else(
                || state.venue_name.clone(),
                |lit| format!("RIG SCORE #{}", lit.ordinal),
            ),
        );
    if venue {
        el().key(luma_core::keymap::context::STAGE)
            .w_full()
            .h_full()
            .child(root)
    } else {
        root
    }
}

/// A persistent exit stays available even when the scene is loading or failed.
fn fullscreen_button(fullscreen: bool) -> El {
    let label = if fullscreen {
        "Exit fullscreen"
    } else {
        "Fullscreen visualizer"
    };
    let icon = if fullscreen {
        luma_ui::icons::IconName::Minimize
    } else {
        luma_ui::icons::IconName::Expand
    };
    corner_button(
        "visualizer-fullscreen",
        icon,
        label,
        label.to_owned(),
        |s, tx| {
            crate::fullscreen::toggle(s, tx);
        },
    )
}

/// Always there, because a view that has lost the rig has nothing else in it
/// to find the way back by.
fn frame_button(s: &Luma, state: &Visualizer, key_is_live: bool) -> El {
    let label = match state.framed_view().0 {
        ToFrame::Selection => "Frame the selection",
        ToFrame::Rig => "Frame the whole rig",
    };
    let key = Shortcut::of(Action::FocusStageSelection)
        .filter(|_| key_is_live)
        .and_then(|row| row.keys(s.shell.shortcuts.value()).into_iter().next())
        .and_then(luma_ui::shortcut::Keystroke::parse)
        .map(|stroke| luma_ui::shortcut::binding_text(&[stroke]));
    let help = key.map_or_else(|| label.to_owned(), |key| format!("{label} · {key}"));
    corner_button(
        "visualizer-frame",
        luma_ui::icons::IconName::Focus,
        label,
        help,
        |s, _| {
            if let Some(state) = crate::visualizer_mut(s) {
                state.frame_view();
            }
        },
    )
}

fn corner_button(
    key: &'static str,
    icon: luma_ui::icons::IconName,
    label: &'static str,
    help: String,
    press: fn(&mut Luma, &mut Tx),
) -> El {
    luma_ui::button("", luma_ui::Enabled::Yes)
        .map(|button| {
            button
                .key(key)
                .size(CORNER_CONTROL, CORNER_CONTROL)
                .padding(0.0)
                .child(luma_ui::icons::icon(icon, 18.0).color(luma_ui::glass::ink(0.95)))
                .help(help)
        })
        .on_press_tx(press)
        .el()
        .agent_node(Role::Button, label)
}

fn overlay_toolbar(
    state: &Visualizer,
    venue_tools: Option<El>,
    transport: Option<El>,
) -> Option<El> {
    let gizmo = state.bottom_bar_visible;
    // The builder's dialogs float over the picture whether or not there is a
    // bar under them; the bar is only a transport or a gizmo's two modes.
    let venue_tools = venue_tools.filter(|_| matches!(state.status, Status::Live));
    if transport.is_none() && !gizmo {
        return venue_tools;
    }
    let current = state.gizmo_mode;
    let mode = |label: &'static str, mode: GizmoMode| {
        luma_ui::float::segment(label, current == mode, format!("stage/gizmo/{label}"))
            .on_press(move |s: &mut Luma| {
                if let Some(state) = crate::visualizer_mut(s) {
                    state.set_gizmo_mode(mode);
                }
            })
            .agent_node(Role::Toggle, label)
    };
    let mut card = row()
        .key("stage/toolbar/card")
        .items_center()
        .gap(4.0)
        .padding(4.0);
    if let Some(transport) = transport {
        card = card.child(transport);
    }
    // The two gizmo modes are one choice, so they share one track. Zoom is
    // the wheel's (and `=`/`-`), not a button's — a camera verb with a
    // pointer gesture needs no chrome.
    if gizmo {
        card = card.child(
            luma_ui::float::segmented()
                .child(mode("Translate", GizmoMode::Translate))
                .child(mode("Rotate", GizmoMode::Rotate)),
        );
    }
    let mut bar = row()
        .key("stage/toolbar")
        .pin(Some(0.0), None, Some(0.0), Some(TOOLBAR_OVERLAY_BOTTOM))
        .justify_center()
        .child(luma_ui::float::frosted_card(card));
    if let Some(tools) = venue_tools {
        bar = bar.child(tools);
    }
    Some(bar.agent_node(Role::Card, "Visualizer toolbar"))
}
