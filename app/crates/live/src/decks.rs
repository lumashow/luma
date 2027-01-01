use std::rc::Rc;

use luma_core::events::DeckKind;
use luma_core::workspace::Target;
use luma_core::{Event, Luma};
use luma_lib::controls::perform::{self as names, PartKind};
use luma_lib::host_audio::HostAudioSnapshot;
use luma_lib::models::perform::{DeckMatch, PerformClock, PerformDeck, PerformSource};
use luma_ui::Borders as _;
use luma_ui::float::{self, Dismiss, RowState};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{fonts, glass, ladder};
use rune::{Color, Cursor, Cx, El, Phase, ScrollSpec, Tx, col, el, row, text};

use crate::backend::{self, Transport};
use crate::body::Perform;
use crate::deck_strip::{self, DeckLook};
use crate::light_strip;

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

/// The followed source and what changes it: the source dialog (where it is
/// changed or disconnected), the latency the decks' lights are shifted by,
/// and the light model a deck with no score is lit by.
fn source_bar(state: &Perform, target: &Target) -> Option<El> {
    let source = state.source()?;
    let follow = state.follow.as_ref()?;
    let status = if let Some(problem) = &follow.problem {
        Some((problem.clone(), ladder::status_warn()))
    } else if !follow.connected {
        Some(("Connecting…".to_owned(), glass::ink(glass::TEXT_TERTIARY)))
    } else if follow.decks.is_empty() && *source != PerformSource::Virtual {
        Some(("No decks yet".to_owned(), glass::ink(glass::TEXT_TERTIARY)))
    } else {
        None
    };
    let name = source_name(source);
    let latency = float::quiet_scrub_in(
        "live/latency",
        f64::from(follow.latency_ms),
        -200.0..=200.,
        1.,
        64.,
        "ms",
        |s: &mut Luma, value, _| backend::set_latency(s, value),
    )
    .help("Latency")
    .agent_node(Role::Slider, "Latency");
    let said = status.as_ref().map_or("", |(said, _)| said.as_str());
    let card = format!("Decks: {name}, {said}");
    Some(
        row()
            .key("live/source")
            .w_full()
            .h(40.)
            // The names line up with the decks' titles inside their plates.
            .px(4.)
            .gap(4.)
            .items_center()
            .border_b(1., glass::hairline(0.10))
            .child(
                float::quiet_picker(name, &[name])
                    .key("live/change-source")
                    .on_press_tx(|s: &mut Luma, tx| s.emit(Event::ShowSources, tx))
                    .agent_node(Role::Button, "Change source"),
            )
            .child(
                row()
                    .grow(1.)
                    .min_w(0.)
                    .children(status.map(|(said, color)| {
                        text(said)
                            .font(fonts::sans(12., fonts::REGULAR))
                            .color(color)
                            .truncate()
                            .shrink()
                            .min_w(0.)
                    })),
            )
            .children(light_model(state, follow, target))
            .child(latency)
            .agent_node(Role::Row, card),
    )
}

/// The light model's chip and, while open, its choices: one of its
/// checkpoints, and whether light waits for the whole track to be judged.
fn light_model(
    state: &Perform,
    follow: &luma_lib::models::perform::PerformState,
    target: &Target,
) -> Option<El> {
    let models = &follow.light_models;
    if models.models.is_empty() {
        return None;
    }
    let chosen = models.chosen.as_deref().unwrap_or("Off");
    if state.light_menu {
        let judged = models.judged;
        let mut rows = col().gap(2.);
        for name in &models.models {
            let picked = models.chosen.as_deref() == Some(name.as_str());
            let label = format!("Light model {name}");
            let (name, choose) = (name.clone(), target.clone());
            rows = rows.child(
                float::menu_row(RowState::of(picked, false), format!("{LIGHT_MENU}-{name}"))
                    .child(float::check(picked))
                    .child(float::row_label(name.clone()))
                    .on_press(move |s: &mut Luma| backend::choose_light_model(s, &choose, &name))
                    .agent_node(Role::Button, label),
            );
        }
        rows = rows
            .child(el().h(1.).w_full().fill(glass::hairline(0.08)))
            .child(
                float::menu_row(RowState::of(judged, false), format!("{LIGHT_MENU}-judged"))
                    .child(float::check(judged))
                    .child(float::row_label("Best of 8, after the whole track"))
                    .on_press(move |s: &mut Luma| backend::judge_light(s, !judged))
                    .agent_node(Role::Toggle, "Judge the light")
                    .agent_focused(judged),
            );
        let close = target.clone();
        float::mount(float::anchored_below(
            format!("{LIGHT_MENU}-menu"),
            LIGHT_MENU,
            Dismiss::on_press_out(move |s: &mut Luma, _| backend::toggle_light_menu(s, &close)),
            rows,
        ));
    }
    // Sized to the longest choice, so picking one does not move the bar.
    let choices: Vec<&str> = models.models.iter().map(String::as_str).collect();
    let open = target.clone();
    Some(
        float::quiet_picker(chosen, &choices)
            .key(LIGHT_MENU)
            .on_press(move |s: &mut Luma| backend::toggle_light_menu(s, &open))
            .help("What lights a deck with no score")
            .agent_node(Role::Button, format!("Light model: {chosen}")),
    )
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
        Some(PerformClock::Tap(tempo)) if runs_on_taps(decks) => Some(*tempo),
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
        if deck_strip::empty(one) {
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
            light_strip::lit(one).then(|| {
                let key = light_strip::key(one.id);
                let width = cx.layout_size(&key).map(|[width, _]| width);
                state
                    .lights
                    .borrow_mut()
                    .entry(one.id)
                    .or_default()
                    .element(
                        key,
                        one,
                        &look(state, target),
                        if virtual_deck {
                            deck_strip::VIRTUAL_LIGHT_HEIGHT
                        } else {
                            deck_strip::LIGHT_HEIGHT
                        },
                        width,
                        cx.env().scale,
                    )
            }),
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
                    text("No track loaded")
                        .font(fonts::sans(12., fonts::REGULAR))
                        .color(ladder::foreground_alpha(0.45)),
                )
                .child(
                    luma_ui::float::btn("Choose track", "live/virtual-pick")
                        .on_press_tx(|s: &mut Luma, tx| s.emit(Event::ChooseTrackToPlay, tx))
                        .agent_node(Role::Button, "Choose track"),
                ),
        );
    }
    let known = state.follow.is_some() || state.choosing.is_some();
    if known && state.source().is_none() {
        panel = panel.child(connect_decks());
    }
    panel
}

/// Whether the decks leave the beat to be tapped: a track is on one, and the
/// library knows none of them. With nothing loaded there is no beat to set.
fn runs_on_taps(decks: &[PerformDeck]) -> bool {
    decks.iter().any(|deck| !deck_strip::empty(deck))
        && !decks
            .iter()
            .any(|deck| matches!(deck.track, DeckMatch::Matching | DeckMatch::Matched { .. }))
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
            deck_key(format!("live/connect-{label}"))
                .child(
                    text(label)
                        .font(fonts::sans(13., fonts::MEDIUM))
                        .color(ladder::foreground()),
                )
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
fn deck_key(key: String) -> El {
    luma_ui::instant_paint(row())
        .key(key)
        .h(44.0)
        .px(18.0)
        .radius(luma_ui::radius::ROW)
        .items_center()
        .justify_center()
        .cursor(Cursor::Pointer)
        .fill(glass::wash(glass::WASH_SUBTLE))
        .hover_fill(glass::wash(glass::WASH_REST))
}

/// From the top, play or pause, and another track.
fn deck_transport(player: &HostAudioSnapshot) -> El {
    let session = player.session;
    let at = player.current_time;
    let playing = player.is_playing;
    let (icon, word) = if playing {
        (IconName::Pause, "Pause")
    } else {
        (IconName::Play, "Play")
    };
    row()
        .items_center()
        // The plates' own padding stands in for most of the gap to the words.
        .mr(-7.0)
        .child(
            float::icon_btn(IconName::Previous, "live/virtual-top")
                .on_press(move |s: &mut Luma| {
                    let transport = if playing {
                        Transport::PlayFrom(0.)
                    } else {
                        Transport::SeekTo(0.)
                    };
                    backend::virtual_transport(s, session, transport);
                })
                .help("From the top")
                .agent_node(Role::Button, "From the top"),
        )
        .child(
            float::icon_btn(icon, "live/virtual-play")
                .on_press(move |s: &mut Luma| {
                    let transport = if playing {
                        Transport::Pause
                    } else {
                        Transport::PlayFrom(at)
                    };
                    backend::virtual_transport(s, session, transport);
                })
                .help(word)
                .agent_node(Role::Button, word),
        )
        .child(
            float::icon_btn(IconName::Folder, "live/virtual-load")
                .on_press_tx(|s: &mut Luma, tx| s.emit(Event::ChooseTrackToPlay, tx))
                .help("Load track")
                .agent_node(Role::Button, "Load track"),
        )
}
