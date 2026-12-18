use std::rc::Rc;

use luma_core::events::DeckKind;
use luma_core::workspace::Target;
use luma_core::{Event, Luma};
use luma_lib::controls::perform::{self as names, PartKind};
use luma_lib::host_audio::HostAudioSnapshot;
use luma_lib::models::perform::{DeckMatch, LightSlider, LightStyle, PerformClock, PerformSource};
use luma_ui::Borders as _;
use luma_ui::color::rgb;
use luma_ui::float::{self, Dismiss, RowState};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{fonts, glass, ladder};
use rune::{Color, Cursor, Cx, El, Phase, ScrollSpec, Tx, col, el, row, text};

use crate::backend::{self, Transport};
use crate::body::Perform;
use crate::deck_strip::{self, DeckLook};
use crate::glimpse;

/// The Tap button's size: a target to hit in time.
const TAP_WIDTH: f32 = 56.;
const TAP_HEIGHT: f32 = 30.;

pub fn panel(s: &Luma, state: &Perform, target: &Target, cx: &mut Cx<Luma>) -> El {
    col()
        .w_full()
        .h_full()
        .children(source_bar(state, target))
        .child(
            col()
                .key("live/decks")
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(decks(s, state, target, cx)),
        )
        .agent_node(Role::Card, "Deck panel")
}

const LIGHT_MENU: &str = "live/light-model";
const LIGHT_AUTO: &str = "live/light-model-auto";
const STYLE_SLIDER: f32 = 120.;
const STYLE_ROW: f32 = 28.;
const LIGHT_MENU_WIDTH: f32 = 240.;

/// The followed source and what changes it: the source dialog (where it is
/// changed or disconnected), the latency the decks' lights are shifted by,
/// and the light model a deck with no score is lit by.
fn source_bar(state: &Perform, target: &Target) -> Option<El> {
    let source = state.source()?;
    let follow = state.follow.as_ref()?;
    let status = match follow.decks.len() {
        _ if !follow.connected => "Connecting…".to_owned(),
        0 => "No decks yet".to_owned(),
        1 => "1 deck".to_owned(),
        n => format!("{n} decks"),
    };
    let tertiary = glass::ink(glass::TEXT_TERTIARY);
    let latency = row()
        .items_center()
        .gap(6.)
        .child(luma_ui::caption("Latency"))
        .child(
            float::scrub_in(
                "live/latency",
                f64::from(follow.latency_ms),
                -200.,
                200.,
                1.,
                64.,
                "ms",
                |s: &mut Luma, value, _| backend::set_latency(s, value),
            )
            .agent_node(Role::Slider, "Latency"),
        );
    let change = luma_ui::button("Change", luma_ui::Enabled::Yes)
        .key("live/change-source")
        .on_press_tx(|s: &mut Luma, tx| s.emit(Event::ShowSources, tx))
        .agent_node(Role::Button, "Change source")
        .el();
    Some(
        row()
            .key("live/source")
            .w_full()
            .h(40.)
            .px(12.)
            .gap(12.)
            .items_center()
            .border_b(1., glass::hairline(0.10))
            .child(
                text(source_name(source))
                    .font(fonts::sans(13., fonts::MEDIUM))
                    .color(ladder::foreground()),
            )
            .child(
                text(status.clone())
                    .font(fonts::sans(12., fonts::REGULAR))
                    .color(if follow.problem.is_some() {
                        ladder::status_warn()
                    } else {
                        tertiary
                    })
                    .truncate()
                    .grow(1.)
                    .shrink()
                    .min_w(0.),
            )
            .child(latency)
            .child(light_model(state, follow, target))
            .child(change)
            .agent_node(
                Role::Row,
                format!("Decks: {}, {status}", source_name(source)),
            ),
    )
}

/// The light model's chip and, while open, its choices: which model, and the
/// style it makes light in. Where no light worker is installed it opens a
/// glimpse instead ([`glimpse`]).
fn light_model(
    state: &Perform,
    follow: &luma_lib::models::perform::PerformState,
    target: &Target,
) -> El {
    let Some(models) = &follow.light_models else {
        return glimpse::chip(state.light_menu, LIGHT_MENU, target);
    };
    let chosen = models.chosen.as_deref();
    if state.light_menu {
        let mut rows = float::popover_card().min_w(LIGHT_MENU_WIDTH);
        for name in &models.models {
            let picked = chosen == Some(name.as_str());
            let label = format!("Light model {name}");
            let (name, choose) = (name.clone(), target.clone());
            rows = rows.child(
                float::menu_row(RowState::of(picked, false), format!("{LIGHT_MENU}-{name}"))
                    .justify_between()
                    .child(float::row_label(name.clone()))
                    .child(float::check(picked))
                    .on_press(move |s: &mut Luma| backend::choose_light_model(s, &choose, &name))
                    .agent_node(Role::Button, label),
            );
        }
        if !models.sliders.is_empty() {
            if !models.models.is_empty() {
                rows = rows.child(float::divider().my(luma_ui::rpx(2.)));
            }
            rows = rows.children(light_style(state, &models.sliders, target));
        }
        if models.models.is_empty() && models.sliders.is_empty() {
            // The worker has not said what it offers yet.
            rows = rows.child(
                el().px(luma_ui::rpx(float::ROW_INSET))
                    .py(luma_ui::rpx(6.))
                    .child(luma_ui::caption("Starting…")),
            );
        }
        let close = target.clone();
        float::mount(float::anchored_below(
            format!("{LIGHT_MENU}-menu"),
            LIGHT_MENU,
            Dismiss::on_press_out(move |s: &mut Luma, _| backend::toggle_light_menu(s, &close)),
            rows,
        ));
    }
    let label = chosen.map_or_else(|| "Light".to_owned(), |m| format!("Light: {m}"));
    // Sized to the longest choice, so picking one does not move the bar.
    let choices: Vec<String> = models
        .models
        .iter()
        .map(|m| format!("Light: {m}"))
        .chain([label.clone()])
        .collect();
    let choices: Vec<&str> = choices.iter().map(String::as_str).collect();
    let open = target.clone();
    float::picker_chip(&label, &choices)
        .key(LIGHT_MENU)
        .on_press(move |s: &mut Luma| backend::toggle_light_menu(s, &open))
        .agent_node(Role::Button, label)
}

/// Automatic, or a slider for each thing the model can be asked for, and how
/// far to go from what it would do. Moving any of them takes over from the
/// model, and a playing deck follows from its next bar.
fn light_style(state: &Perform, sliders: &[LightSlider], target: &Target) -> Vec<El> {
    let style = state.light_style();
    let values: Vec<f32> = match style.and_then(|style| style.sliders.clone()) {
        Some(values) if values.len() == sliders.len() => values,
        _ => sliders.iter().map(LightSlider::middle).collect(),
    };
    let amount = style.map_or(0., |style| style.radius);
    let styled = LightStyle {
        sliders: Some(values.clone()),
        // A slider moved from where it changes nothing goes all the way.
        radius: if amount > 0. { amount } else { 1. },
        ..style.cloned().unwrap_or_default()
    };
    let automatic = style.is_none();
    // Off hands the light to the sliders as they stand.
    let (toggled, auto) = (automatic.then(|| styled.clone()), target.clone());
    let mut rows = vec![
        float::menu_row(RowState::Rest, LIGHT_AUTO)
            .justify_between()
            .child(float::row_label("Automatic style"))
            .child(float::switch(if automatic { 1. } else { 0. }))
            .on_press(move |s: &mut Luma| backend::style_light(s, &auto, toggled.clone()))
            .agent_node(Role::Toggle, "Automatic style")
            .agent_focused(automatic),
    ];
    let row = |name: &str, slider: El| {
        float::inline_field_row(name, slider)
            .h(luma_ui::rpx(STYLE_ROW))
            .px(luma_ui::rpx(float::ROW_INSET))
            .key(format!("{LIGHT_MENU}-{name}-row"))
    };
    for (at, (slider, value)) in sliders.iter().zip(values).enumerate() {
        let (low, high) = (f64::from(slider.low), f64::from(slider.high));
        // The far end reads 100, whatever the model counts in.
        let hundredth = low.abs().max(high.abs()) / 100.;
        let name = luma_ui::select::sentence_case(&slider.name);
        let (styled, target) = (styled.clone(), target.clone());
        let scrub = float::scrub(
            format!("{LIGHT_MENU}-{}", slider.name),
            f64::from(value) / hundredth,
            low / hundredth,
            high / hundredth,
            5.,
            STYLE_SLIDER,
            move |s: &mut Luma, shown, _| {
                let mut style = styled.clone();
                if let Some(values) = &mut style.sliders {
                    values[at] = (shown * hundredth) as f32;
                }
                backend::style_light(s, &target, Some(style));
            },
        );
        rows.push(row(&name, scrub.agent_node(Role::Slider, name.clone())));
    }
    let target = target.clone();
    let scrub = float::scrub_in(
        format!("{LIGHT_MENU}-amount"),
        f64::from(amount) * 100.,
        0.,
        100.,
        5.,
        STYLE_SLIDER,
        "%",
        move |s: &mut Luma, shown, _| {
            let style = LightStyle {
                radius: (shown / 100.) as f32,
                ..styled.clone()
            };
            backend::style_light(s, &target, Some(style));
        },
    );
    rows.push(row("Amount", scrub.agent_node(Role::Slider, "Amount")));
    rows
}

fn source_name(source: &PerformSource) -> &'static str {
    match source {
        PerformSource::RkbxLink { .. } => "rekordbox",
        PerformSource::ProDjLink { .. } => "Pro DJ Link",
        PerformSource::StageLinq => "StageLinQ",
        PerformSource::Virtual => "Virtual deck",
    }
}

fn look(state: &Perform, target: &Target) -> DeckLook {
    let zoom_target = target.clone();
    DeckLook {
        span: state.deck_span,
        zoom: Rc::new(move |s: &mut Luma, factor, _: &mut Tx| {
            backend::zoom_decks(s, &zoom_target, factor)
        }),
        clock: state.ticks.clock.clone(),
        rev: state.ticks.rev.clone(),
    }
}

fn decks(s: &Luma, state: &Perform, target: &Target, cx: &mut Cx<Luma>) -> El {
    let virtual_deck = matches!(state.source(), Some(PerformSource::Virtual));
    let transport = virtual_deck
        .then_some(state.player.as_ref())
        .flatten()
        .filter(|player| player.is_loaded);
    let decks = state
        .follow
        .as_ref()
        .map(|follow| follow.decks.as_slice())
        .unwrap_or_default();
    let tempo = match state
        .follow
        .as_ref()
        .and_then(|follow| follow.clock.as_ref())
    {
        Some(PerformClock::Tap(tempo)) => Some(*tempo),
        _ => None,
    };
    let mut panel = col().grow(1.0);
    if let Some(tempo) = tempo {
        let tap_target = target.clone();
        let nudge = |label: &'static str, key: &'static str, bpm: f64| {
            let target = target.clone();
            luma_ui::button(label, luma_ui::Enabled::Yes)
                .key(format!("live/{key}"))
                .map(|el| el.fill(Color::TRANSPARENT))
                .on_press(move |s: &mut Luma| backend::set_tap_bpm(s, &target, bpm))
                .agent_node(Role::Button, format!("BPM {label}"))
                .el()
        };
        let tap = luma_ui::float::btn_primary("Tap")
            .key("live/tap")
            .w(TAP_WIDTH)
            .h(TAP_HEIGHT)
            .on_drag(move |s: &mut Luma, drag, _| match drag.phase {
                Phase::Down => backend::press_part(s, &tap_target, names::TAP, PartKind::Tap, true),
                Phase::Up => backend::press_part(s, &tap_target, names::TAP, PartKind::Tap, false),
                Phase::Move => {}
            })
            .agent_node(Role::Button, "Tap");
        let meta = state.ticks.text(
            "tempo-meta",
            &deck_strip::tempo_meta(
                state
                    .tempo()
                    .and_then(|(_, beat)| beat)
                    .unwrap_or(tempo.beat),
            ),
        );
        panel = panel.child(deck_strip::tempo_strip(
            tempo,
            look(state, target),
            meta,
            tap,
            vec![
                nudge("−1", "bpm-down", (tempo.bpm - 1.).round()),
                nudge("+1", "bpm-up", (tempo.bpm + 1.).round()),
                nudge("½×", "bpm-half", tempo.bpm / 2.),
                nudge("2×", "bpm-double", tempo.bpm * 2.),
            ],
        ));
    }
    for one in decks {
        if one.title.is_empty() && matches!(one.track, DeckMatch::Unknown) {
            panel = panel.child(deck_strip::empty_strip(one.id));
            continue;
        }
        let view = state.track_view(one, s.stage.waveform.as_ref().map(|link| link.strip));
        let controls = transport.map(deck_transport);
        let share = deck_strip::mix_share(one, decks);
        let remaining = state.ticks.text(
            &format!("remaining-{}", one.id),
            &view
                .wave
                .as_ref()
                .map(|wave| deck_strip::remaining(wave.duration, one.position))
                .unwrap_or_default(),
        );
        panel = panel.child(deck_strip::strip(
            one,
            share,
            view,
            look(state, target),
            remaining,
            controls,
            cx.layout_size(&format!("live/lanes-{}", one.id))
                .map(|[width, _]| width),
        ));
    }
    if virtual_deck && decks.is_empty() {
        panel = panel.child(
            col()
                .grow(1.0)
                .items_center()
                .justify_center()
                .gap(10.0)
                .child(
                    text("No song loaded")
                        .font(fonts::sans(12., fonts::REGULAR))
                        .color(ladder::foreground_alpha(0.45)),
                )
                .child(
                    luma_ui::float::btn("Choose song", "live/virtual-pick")
                        .on_press_tx(|s: &mut Luma, tx| s.emit(Event::ChooseSongToPlay, tx))
                        .agent_node(Role::Button, "Choose song"),
                ),
        );
    }
    let known = state.follow.is_some() || state.choosing.is_some();
    if known && state.source().is_none() {
        panel = panel.child(connect_decks());
    }
    panel
}

fn connect_decks() -> El {
    let kinds = [
        ("Pro DJ Link", DeckKind::ProDjLink),
        ("StageLinQ", DeckKind::StageLinq),
        ("rekordbox", DeckKind::Rekordbox),
        ("Virtual deck", DeckKind::Virtual),
    ];
    let mut keys = row().flex_wrap().justify_center().gap(8.0);
    for (label, kind) in kinds {
        keys = keys.child(
            deck_key(format!("live/connect-{label}"), false)
                .px(18.0)
                .child(key_text(label, false))
                .on_press_tx(move |s: &mut Luma, tx| s.emit(Event::ConnectDecks(kind), tx))
                .agent_node(Role::Button, format!("Connect {label}")),
        );
    }
    col()
        .grow(1.0)
        .items_center()
        .justify_center()
        .gap(14.0)
        .py(48.0)
        .px(14.0)
        .child(
            text("Connect decks")
                .font(fonts::sans(15., fonts::SEMIBOLD))
                .color(ladder::foreground()),
        )
        .child(keys)
        .agent_node(Role::Card, "Connect decks")
}

/// A key of the deck panel is 44 high to hit in the dark.
fn deck_key(key: String, primary: bool) -> El {
    let plate = luma_ui::instant_paint(row())
        .key(key)
        .h(44.0)
        .radius(6.0)
        .items_center()
        .justify_center()
        .cursor(Cursor::Pointer);
    if primary {
        plate.fill(rgb(0xEDEDED)).hover_fill(rgb(0xFFFFFF))
    } else {
        plate
            .border_all(1.0, rgb(0x383838))
            .fill(rgb(0x1C1C1C))
            .hover_fill(rgb(0x262626))
    }
}

fn key_text(label: &str, primary: bool) -> El {
    text(label)
        .font(fonts::sans(13., fonts::MEDIUM))
        .color(if primary {
            rgb(0x141414)
        } else {
            ladder::foreground()
        })
}

fn deck_transport(player: &HostAudioSnapshot) -> El {
    let session = player.session;
    let at = player.current_time;
    let playing = player.is_playing;
    let word = if playing { "Pause" } else { "Play" };
    row()
        .w_full()
        .gap(8.0)
        .child(
            deck_key("live/virtual-play".into(), true)
                .w(44.0)
                .child(
                    if playing {
                        IconName::Pause
                    } else {
                        IconName::Play
                    }
                    .el(18.)
                    .color(rgb(0x141414)),
                )
                .on_press(move |s: &mut Luma| {
                    let transport = if playing {
                        Transport::Pause
                    } else {
                        Transport::PlayFrom(at)
                    };
                    backend::virtual_transport(s, session, transport);
                })
                .agent_node(Role::Button, word),
        )
        .child(
            deck_key("live/virtual-top".into(), false)
                .w(44.0)
                .child(IconName::Previous.el(18.).color(ladder::foreground()))
                .on_press(move |s: &mut Luma| {
                    let transport = if playing {
                        Transport::PlayFrom(0.)
                    } else {
                        Transport::SeekTo(0.)
                    };
                    backend::virtual_transport(s, session, transport);
                })
                .agent_node(Role::Button, "From the top"),
        )
        .child(
            deck_key("live/virtual-load".into(), false)
                .grow(1.0)
                .min_w(0.0)
                .child(key_text("Load track", false))
                .on_press_tx(|s: &mut Luma, tx| s.emit(Event::ChooseSongToPlay, tx))
                .agent_node(Role::Button, "Load track"),
        )
}
