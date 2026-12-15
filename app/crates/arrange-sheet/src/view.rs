use luma_core::Luma;
use luma_patterns::clip_graph::Kind;
use luma_ui::Borders as _;
use luma_ui::float::{self, MenuVisibility, RowState};
use luma_ui::icons::IconName;
use luma_ui::ladder;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::Event as FieldEvent;
use luma_ui::{Enabled, fonts};
use rune::{Color, Cx, El, Tx, col, el, row, text};

use crate::{
    Built, HostRef, Menu, State, blend_modes, browser, graph_view, name_of, rename_subject,
    sheet_of, stale, sync, with_sheet,
};

const NAME_W: f32 = 140.;
const SELECTION_MIN_W: f32 = 200.;
const SELECTION_MAX_W: f32 = 345.;

pub(crate) fn words(content: impl Into<String>, size: f32, weight: f32, color: Color) -> El {
    text(content).font(fonts::sans(size, weight)).color(color)
}

pub fn panel(host: &HostRef, s: &Luma, cx: &mut Cx<Luma>, lead: Option<El>) -> El {
    if stale(host, s) {
        let host = host.clone();
        s.handle().update_if(move |s, tx| {
            sync(&host, s, tx);
            true
        });
    }
    let Some(sheet) = host.sheet(s) else {
        return el();
    };
    let (label, body) = match (&sheet.built, host.subject(s)) {
        (Some(built), Some(_)) => ("Pattern graph", body(host, s, cx, sheet, built, lead)),
        (_, Some(_)) => ("Pattern graph", col().w_full().h_full()),
        _ => (
            "Presets",
            col()
                .w_full()
                .h_full()
                .min_h(0.)
                .child_opt(lead.map(|lead| strip().child(lead)))
                .child(
                    col()
                        .grow(1.)
                        .min_h(0.)
                        .w_full()
                        .child(browser_body(host, s, sheet)),
                ),
        ),
    };
    col()
        .key("arrange-sheet/clip-inspector")
        .w_full()
        .h_full()
        .min_h(0.)
        .clip_soft(0.)
        .child(body)
        .agent_node(Role::Card, label)
}

trait ChildOpt {
    fn child_opt(self, child: Option<El>) -> Self;
}

impl ChildOpt for El {
    fn child_opt(self, child: Option<El>) -> Self {
        match child {
            Some(child) => self.child(child),
            None => self,
        }
    }
}

pub fn back(
    key: &'static str,
    label: &'static str,
    agent: &'static str,
    close: impl Fn(&mut Luma, &mut Tx) + 'static,
) -> El {
    luma_ui::button("", Enabled::Yes)
        .map(|el| {
            el.key(key)
                .pl(6.)
                .pr(10.)
                .gap(4.)
                .child(IconName::ChevronLeft.el(14.).color(ladder::foreground()))
                .child(words(label, 12., fonts::MEDIUM, ladder::foreground()))
        })
        .on_press_tx(move |s: &mut Luma, tx: &mut Tx| close(s, tx))
        .el()
        .agent_node(Role::Button, agent)
}

fn strip() -> El {
    row()
        .w_full()
        .flex_wrap()
        .items_center()
        .gaps(6., 10.)
        .px(12.)
        .py(8.)
        .border_b(1., ladder::trim())
}

fn body(
    host: &HostRef,
    s: &Luma,
    cx: &mut Cx<Luma>,
    sheet: &State,
    built: &Built,
    lead: Option<El>,
) -> El {
    let mut header = strip().key("arrange-sheet/header").child_opt(lead);
    if built.count > 1 {
        let count = format!("{} patterns", built.count);
        header = header.child(
            words(
                count.clone(),
                12.,
                fonts::REGULAR,
                ladder::muted_foreground(),
            )
            .agent_node(Role::Text, count),
        );
    }
    header = header.child(name_field(host, built));
    if built.shape.is_some() {
        header = header
            .child(
                labelled("Selection", selection_select(host, s, sheet))
                    .grow(1.)
                    .min_w(SELECTION_MIN_W)
                    .max_w(SELECTION_MAX_W),
            )
            .child(labelled("Blend", blend_select(host, sheet, built)));
    }
    let error = sheet
        .error
        .as_ref()
        .filter(|_| built.shape.is_some())
        .map(|error| {
            row()
                .key("arrange-sheet/error")
                .px(12.)
                .py(6.)
                .child(luma_ui::notice::line(error.clone()))
        });
    let graph = match (&built.shape, &built.controls, &built.graph) {
        (Some(_), Some(controls), Some(shown)) => {
            Some(graph_view::editor(host, s, cx, sheet, controls, shown))
        }
        _ => None,
    };
    col()
        .w_full()
        .h_full()
        .min_h(0.)
        .child(header)
        .child_opt(error)
        .child_opt(graph.map(|graph| {
            col()
                .key("arrange-sheet/graph")
                .grow(1.)
                .min_h(0.)
                .w_full()
                .child(graph)
        }))
}

fn name_field(host: &HostRef, built: &Built) -> El {
    let lens = host.clone();
    let events = host.clone();
    let field = built
        .name
        .view(move |s: &mut Luma| name_of(&lens, s))
        .key("arrange-sheet/name")
        .draft(true)
        .on_event(
            move |s: &mut Luma, event: FieldEvent, tx: &mut Tx| match event {
                FieldEvent::Submitted | FieldEvent::Blurred => rename_subject(&events, s, tx),
                // Escape keeps the field focused, and a sync leaves a focused
                // field's text alone, so the draft is dropped here.
                FieldEvent::Cancelled => {
                    let stored = events.subject(s).map(|subject| subject.name.to_owned());
                    with_sheet(&events, s, |sheet| {
                        if let (Some(built), Some(stored)) = (sheet.built.as_mut(), stored) {
                            built.name.set_text(stored);
                        }
                    });
                }
                _ => {}
            },
        )
        .build();
    el().w(NAME_W).child(field).agent_node(Role::Input, "Name")
}

fn labelled(label: &'static str, control: El) -> El {
    row()
        .items_center()
        .gap(8.)
        .child(luma_ui::caption(label))
        .child(control)
        .agent_node(Role::Row, label)
}

/// A selection is the union of the groups ticked in the fixture picker, so
/// the control reads it and opens the picker: nothing is typed here.
pub(crate) fn selection_select(host: &HostRef, s: &Luma, sheet: &State) -> El {
    let shown = host
        .subject(s)
        .map_or_else(String::new, |subject| sheet.groups.shown(subject.selection));
    let pick = host.clone();
    float::value_chip(shown.clone())
        .key("arrange-sheet/selection")
        .grow(1.)
        .min_w(0.)
        .on_press_tx(move |s: &mut Luma, tx: &mut Tx| crate::pick_fixtures(&pick, s, tx))
        .agent_node(Role::Select, format!("Selection = {shown}"))
}

pub(crate) fn toggle_menu(host: &HostRef, s: &mut Luma, menu: Menu) {
    with_sheet(host, s, |sheet| {
        sheet.open = if sheet.open == Some(menu) {
            None
        } else {
            Some(menu)
        };
    });
}

pub(crate) fn blend_select(host: &HostRef, sheet: &State, built: &Built) -> El {
    let modes = blend_modes(built.output.map_or("color", Kind::name));
    let names: Vec<&str> = modes.iter().map(|mode| mode.label()).collect();
    let open = MenuVisibility::from(sheet.open == Some(Menu::Blend));
    let (toggle, pick) = (host.clone(), host.clone());
    luma_ui::arg::select::luma_arg_select(
        "arrange-sheet/blend",
        built.blend.label(),
        &names,
        open,
        move |s: &mut Luma, _tx: &mut Tx| toggle_menu(&toggle, s, Menu::Blend),
        move |s: &mut Luma, index: usize, tx: &mut Tx| {
            with_sheet(&pick, s, |sheet| sheet.open = None);
            pick.blend(s, modes[index], tx);
            sync(&pick, s, tx);
        },
    )
}

const ROW_H: f32 = 40.;
const STRIP: [f32; 2] = [112., 24.];

fn browser_body(host: &HostRef, s: &Luma, sheet: &State) -> El {
    let browser = &sheet.browser;
    let groups = browser::grouped(browser.query());
    let lens = host.clone();
    let search = browser
        .search
        .view(move |s: &mut Luma| &mut sheet_of(&lens, s).browser.search)
        .key("arrange-sheet/preset-search")
        .build();
    let mut list = float::list().key("arrange-sheet/preset-browser");
    if groups.is_empty() {
        list = list.child(float::empty_row("No matching presets"));
    }
    for (form, presets) in groups {
        let mut group = col().gap(2.).pb(8.).child(
            row()
                .h(luma_ui::CONTROL_HEIGHT)
                .px(float::ROW_INSET)
                .items_center()
                .child(luma_ui::caption(form)),
        );
        for preset in presets {
            group = group.child(preset_row(host, s, sheet, preset));
        }
        list = list.child(group);
    }
    list = list.child(el().h(luma_ui::sheet::PAD));
    col()
        .w_full()
        .h_full()
        .min_h(0.)
        .child(
            el().padding(10.)
                .child(luma_ui::field().w_full().child(search))
                .agent_node(Role::Input, "Search presets…"),
        )
        .child(float::divider())
        .child(
            float::viewport()
                .grow(1.)
                .min_h(0.)
                .child(list.scroll(Default::default())),
        )
}

fn preset_row(
    host: &HostRef,
    s: &Luma,
    sheet: &State,
    preset: &'static luma_patterns::ClipPreset,
) -> El {
    let name = preset.name.clone();
    let key = format!("arrange-sheet/preset-row/{}", browser::key(preset));
    let (hover, place) = (host.clone(), host.clone());
    let thumbnail = host.thumbnail(s, preset, STRIP).or_else(|| {
        let inner = [STRIP[0] - 2., STRIP[1] - 2.];
        browser::stand_in(&sheet.browser, preset)
            .filter(|preview| preview.shows(inner))
            // Opaque, as a selected clip's body.
            .map(|preview| preview.element(inner, true))
    });
    let mut tile = float::menu_row(RowState::Rest, key.clone())
        .h(ROW_H)
        .w_full()
        .child(
            el().grow(1.)
                .min_w(0.)
                .child(float::row_label(name.clone()).truncate()),
        )
        .child(thumbnail_frame(&name, thumbnail))
        .on_hover_change(move |s: &mut Luma, over: bool, tx: &mut Tx| {
            browser::hover(&hover, s, preset, over, tx);
        })
        .on_press_tx(move |s: &mut Luma, tx: &mut Tx| place.place_preset(s, preset, tx));
    if host.drags_presets() {
        tile = host.preset_drag(tile, preset);
    }
    tile.agent_node(Role::Row, name)
}

fn thumbnail_frame(name: &str, strip: Option<El>) -> El {
    let frame = el()
        .w(STRIP[0])
        .h(STRIP[1])
        .radius(3.)
        .clip_rounded(3.)
        .border_all(1., luma_ui::glass::hairline(0.12))
        .fill(luma_ui::glass::ink(0.06));
    match strip {
        Some(strip) => frame.child(strip.agent_node(Role::Card, format!("{name} thumbnail"))),
        None => frame,
    }
}

pub(crate) fn menu_visibility(sheet: &State, menu: Menu) -> MenuVisibility {
    MenuVisibility::from(sheet.open == Some(menu))
}
