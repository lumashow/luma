use rune::{AppSpec, Cx, El, KeyEvent, Tx, col, el, row, text};

use luma_ui_base::icons::IconName;
use luma_ui_base::{Enabled, fonts, glass, ladder};
use luma_ui_float::dialog::morph::{self, MorphDialog, RouteDescriptor};
use luma_ui_float::dialog::{Host, ScrimDismiss};
use luma_ui_float::float::{self, Dismiss, Nav, RowState};
use luma_ui_float::{menu, pill, select, sheet, shortcut, slider};

const OPTIONS: [&str; 4] = ["add", "multiply", "replace", "max"];

struct Lab {
    menu: bool,
    cursor: usize,
    chosen: usize,
    above: bool,
    context: Option<(f32, f32)>,
    dialog: Option<MorphDialog<&'static str>>,
    sheet: bool,
    segment: usize,
    scrub: f64,
    fader: f32,
    ground_presses: u32,
    field_presses: u32,
}

impl Default for Lab {
    fn default() -> Self {
        Self {
            menu: false,
            cursor: 0,
            chosen: 1,
            above: false,
            context: None,
            dialog: None,
            sheet: false,
            segment: 0,
            scrub: 0.4,
            fader: 0.6,
            ground_presses: 0,
            field_presses: 0,
        }
    }
}

fn route_a() -> RouteDescriptor<&'static str> {
    RouteDescriptor::exact("a", 340.0, 220.0)
}

fn route_b() -> RouteDescriptor<&'static str> {
    RouteDescriptor::exact("b", 520.0, 320.0)
}

fn on_menu_key(s: &mut Lab, key: &KeyEvent, _: &mut Tx) -> bool {
    match Nav::of(key, true) {
        Some(Nav::Step(delta)) => {
            s.cursor = (s.cursor as isize + delta).rem_euclid(OPTIONS.len() as isize) as usize;
            true
        }
        Some(Nav::Open) => {
            s.chosen = s.cursor;
            s.menu = false;
            true
        }
        _ => false,
    }
}

fn controls(s: &Lab) -> El {
    let segments = ["Beats", "Bars", "Time"];
    let segmented = float::segmented()
        .w(220.0)
        .children(segments.iter().enumerate().map(|(i, label)| {
            float::segment(*label, s.segment == i, format!("lab/segment-{i}"))
                .on_press(move |s: &mut Lab| s.segment = i)
        }));
    col()
        .gap(14.0)
        .padding(24.0)
        .child(
            row()
                .gap(10.0)
                .items_center()
                .child(
                    float::picker_chip(OPTIONS[s.chosen], &OPTIONS)
                        .key("lab/trigger")
                        .on_press(|s: &mut Lab| s.menu = !s.menu),
                )
                .child(float::btn("Cancel", "lab/cancel"))
                .child(
                    float::btn_primary("Open dialog")
                        .key("lab/open-dialog")
                        .on_press(|s: &mut Lab| s.dialog = Some(MorphDialog::new(route_a()))),
                )
                .child(float::icon_btn(IconName::Gear, "lab/gear"))
                .child(float::chip().child(float::chip_label("Pick fixtures")))
                .child(float::btn("Sheet", "lab/sheet").on_press(|s: &mut Lab| s.sheet = !s.sheet)),
        )
        .child(
            row()
                .gap(10.0)
                .items_center()
                .child(segmented)
                .child(float::switch(1.0))
                .child(float::switch(0.0)),
        )
        .child(
            row()
                .gap(10.0)
                .items_center()
                .child(float::scrub_in(
                    "lab/scrub",
                    s.scrub * 100.0,
                    0.0,
                    100.0,
                    1.0,
                    120.0,
                    "%",
                    |s: &mut Lab, v, _| s.scrub = v / 100.0,
                ))
                .child(
                    float::field().w(140.0).child(
                        text("front_wash")
                            .font(fonts::mono(12.0, fonts::REGULAR))
                            .color(ladder::foreground()),
                    ),
                )
                .child(float::checkbox(true))
                .child(float::checkbox(false))
                .child(float::checkbox_partial())
                .child(float::tag("drums"))
                .child(float::tag("front_wash")),
        )
        .child(
            row()
                .gap(14.0)
                .items_center()
                .child(float::key_hint_pair(
                    IconName::ArrowUp,
                    IconName::ArrowDown,
                    "Navigate",
                ))
                .child(float::key_hint_text("esc", "Close"))
                .child(shortcut::hint_of(
                    shortcut::binding_text(&[
                        shortcut::Keystroke::parse("secondary-shift-p").unwrap()
                    ]),
                    "Palette",
                ))
                .child(float::btn_primary_chip().child(float::primary_text("Apply", 12.0))),
        )
        .child(
            row()
                .gap(14.0)
                .items_center()
                .child(
                    slider::luma_fader(
                        "lab/fader",
                        s.fader,
                        slider::Axis::Vertical,
                        |s: &mut Lab, v, _| s.fader = v,
                    )
                    .w(40.0)
                    .h(120.0),
                )
                .child(
                    slider::luma_fader(
                        "lab/hfader",
                        s.fader,
                        slider::Axis::Horizontal,
                        |s: &mut Lab, v, _| s.fader = v,
                    )
                    .w(160.0)
                    .h(30.0),
                )
                .child(
                    slider::detent_fader(s.fader, 5, ladder::accent())
                        .w(232.0)
                        .h(28.0),
                )
                .child(float::skeleton_rows(3).w(160.0)),
        )
        .child(
            col()
                .gap(12.0)
                .child(pill::primary("Continue", Enabled::Yes).el())
                .child(pill::primary("Continue", Enabled::No).el())
                .child(pill::secondary("Use another account"))
                .child(
                    row()
                        .gap(8.0)
                        .child(pill::choice("Lighting designer", true))
                        .child(pill::choice("DJ", false)),
                )
                .child(pill::link("Sign out")),
        )
}

fn select_menu(s: &Lab) -> El {
    let rows = OPTIONS.iter().enumerate().map(|(i, option)| {
        select::luma_select_item(option, RowState::of(i == s.chosen, i == s.cursor)).on_press(
            move |s: &mut Lab| {
                s.chosen = i;
                s.menu = false;
            },
        )
    });
    float::anchored_below(
        "lab/menu",
        "lab/trigger",
        Dismiss::on_press_out(|s: &mut Lab, _| s.menu = false),
        float::popover_card()
            .w(180.0)
            .children(rows)
            .key_layer(on_menu_key),
    )
}

fn above_menu() -> El {
    let rows = ["Rename", "Duplicate"].map(|label| {
        float::menu_row(RowState::Rest, format!("lab/above-{label}")).child(float::row_label(label))
    });
    float::anchored_above(
        "lab/above",
        "lab/dock",
        Dismiss::on_press_out(|s: &mut Lab, _| s.above = false),
        float::popover_card().w(200.0).children(rows),
    )
}

fn dialog(dialog: &MorphDialog<&'static str>) -> El {
    let on_b = *dialog.target_key() == "b";
    let card = morph::card(dialog, "Lab dialog", |key| {
        let (title, next) = if *key == "a" {
            ("Route A", "Next")
        } else {
            ("Route B", "Back")
        };
        col()
            .w_full()
            .h_full()
            .child(float::header_band().child(text(title).font(fonts::sans(13.0, fonts::MEDIUM)).color(ladder::foreground())))
            .child(
                col()
                    .grow(1.0)
                    .padding(16.0)
                    .gap(10.0)
                    .child(float::field_row(
                        "Name",
                        float::field()
                            .key(format!("lab/dialog-field-{key}"))
                            .w(200.0)
                            .on_press(|s: &mut Lab| s.field_presses += 1),
                    ))
                    .child(float::label("Responsive copy wraps at the route width and must not reflow while the card grows.")),
            )
            .child(
                row().justify_end().gap(8.0).padding(12.0).child(float::btn("Cancel", "lab/dialog-cancel")).child(
                    float::btn_primary(next).key("lab/dialog-next").on_press(move |s: &mut Lab| {
                        if let Some(d) = &mut s.dialog {
                            d.request(if on_b { route_a().with_transition(morph::direction(false)) } else { route_b() });
                        }
                    }),
                ),
            )
            .child(float::nav_legend("Open"))
    });
    Host {
        key: "lab/dialog".into(),
        viewport: (1000.0, 720.0),
        label: "Lab dialog".into(),
        scrim_dismiss: ScrimDismiss::enabled(|s: &mut Lab, _| s.dialog = None),
    }
    .render(card)
}

fn view(s: &Lab, cx: &mut Cx<Lab>) -> El {
    cx.reduced_motion(luma_ui_base::runtime::Runtime::with(|runtime| {
        runtime.reduced_motion
    }));
    if s.menu {
        float::mount(select_menu(s));
    }
    if s.above {
        float::mount(above_menu());
    }
    if let Some(at) = s.context {
        float::mount(
            menu::ContextMenu::new("lab/context", at)
                .item("Rename", |_: &mut Lab, _| {})
                .separator()
                .destructive("Delete score", |_: &mut Lab, _| {})
                .render(|s: &mut Lab, _| s.context = None),
        );
    }
    let ground = el()
        .key("lab/ground")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .on_press(|s: &mut Lab| s.ground_presses += 1)
        .on_secondary_press(|s: &mut Lab, at, _| s.context = Some((at.x, at.y)));
    let dock = row()
        .pin(None, None, Some(24.0), Some(24.0))
        .gap(8.0)
        .child(
            text(format!(
                "ground presses: {}, field presses: {}",
                s.ground_presses, s.field_presses
            ))
            .key("lab/presses")
            .color(ladder::muted_foreground()),
        )
        .child(float::btn("More", "lab/dock").on_press(|s: &mut Lab| s.above = !s.above));
    let mut root = el()
        .key("lab/root")
        .w_full()
        .h_full()
        .fill(glass::page_ground())
        .child(ground)
        .child(controls(s))
        .child(dock);
    if s.sheet {
        root = root.child(
            sheet::Sheet {
                label: "Clip".into(),
                width: sheet::WIDTH,
                revealed: sheet::WIDTH,
                interactive: true,
            }
            .render(
                col()
                    .padding(sheet::PAD)
                    .gap(12.0)
                    .child(float::section_heading("Clip"))
                    .child(float::inline_field_row(
                        "Fade",
                        float::scrub(
                            "lab/fade",
                            0.5,
                            0.0,
                            1.0,
                            0.01,
                            100.0,
                            |_: &mut Lab, _, _| {},
                        ),
                    )),
            ),
        );
    }
    if let Some(d) = &s.dialog {
        root = root.child(dialog(d));
    }
    root.children(float::take_mounted())
}

fn poll(s: &mut Lab, now: f64, tx: &mut Tx) -> bool {
    s.dialog.as_mut().is_some_and(|d| d.tick(now, false, tx))
}

fn main() {
    rune::run(AppSpec::<Lab> {
        fonts: luma_ui_base::fonts::FILES,
        families: luma_ui_base::fonts::FAMILIES,
        scenes: &[
            ("rest", |_| {}),
            ("menu", |s| s.menu = true),
            ("menu-cursor", |s| {
                s.menu = true;
                s.cursor = 2;
            }),
            ("above", |s| s.above = true),
            ("context", |s| s.context = Some((420.0, 380.0))),
            ("dialog-a", |s| s.dialog = Some(MorphDialog::new(route_a()))),
            ("dialog-b", |s| s.dialog = Some(MorphDialog::new(route_b()))),
            ("sheet", |s| s.sheet = true),
        ],
        poll: Some(poll),
        ..AppSpec::new("Float lab", (1000.0, 720.0), Lab::default, view)
    });
}
