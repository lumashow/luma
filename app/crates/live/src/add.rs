use luma_core::Luma;
use luma_core::workspace::Target;
use luma_lib::models::perform::{CellContent, ListValue};
use luma_ui::Borders as _;
use luma_ui::float::{self, Dismiss, RowState};
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{fonts, glass, ladder};
use rune::{El, ScrollSpec, col, el, row, text};

use crate::backend;
use crate::body::Perform;
use crate::surface::Edit;

const GROUPS_WIDTH: f32 = 180.;
const PRESETS_WIDTH: f32 = 220.;
const MENU_HEIGHT: f32 = 320.;
const EFFECT_KEY: &str = "live/add-effect";

fn list(label: &str, values: Vec<ListValue>) -> CellContent {
    CellContent::List {
        label: label.into(),
        values,
        fade: 1.,
        unit: luma_patterns::press::TimeUnit::Beats,
        targets: Vec::new(),
        step: None,
    }
}

/// Until it has targets, it sets the base color.
fn colors() -> CellContent {
    let values = ["#ffd9a8", "#ff2a1a", "#ffa000", "#2050ff"]
        .into_iter()
        .filter_map(luma_patterns::color_space::from_hex)
        .map(ListValue::Color)
        .collect();
    list("Colors", values)
}

fn numbers() -> CellContent {
    let values = [0.25, 0.5, 1.].map(ListValue::Number).to_vec();
    list("Numbers", values)
}

pub fn palette(s: &Luma, state: &Perform, target: &Target) -> El {
    let group = state.surface.adding.as_ref().map_or_else(
        || luma_lib::controls::ALL.to_owned(),
        |adding| adding.group.clone(),
    );
    let kind = |label: &'static str, content: CellContent| {
        let target = target.clone();
        float::btn(label, format!("live/add-{label}"))
            .on_press(move |s: &mut Luma| backend::add_cell(s, &target, content.clone()))
            .agent_node(Role::Button, label)
    };
    let open = state.surface.effects && state.surface.adding.is_some();
    let effects_target = target.clone();
    if open {
        float::mount(effects(s, state, target));
    }
    row()
        .key("live/palette")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .scroll_x()
        .items_center()
        .gap(4.0)
        .child(
            float::btn("Effect", EFFECT_KEY)
                .on_press_tx(move |s: &mut Luma, tx| {
                    backend::edit_surface(s, &effects_target, Edit::Effects(!open), tx)
                })
                .agent_node(Role::Button, "Effect")
                .agent_focused(open),
        )
        .child(kind(
            "Fader",
            CellContent::Fader {
                label: "Fader".into(),
                targets: Vec::new(),
            },
        ))
        .child(kind("Colors", colors()))
        .child(kind("Numbers", numbers()))
        .child(kind(
            "Group",
            CellContent::Group {
                label: String::new(),
                group,
            },
        ))
        .child(kind("Master", CellContent::Master))
        .child(kind("Tap", CellContent::Tap))
        .child(kind("Select", CellContent::Select))
        .child(kind("Clear", CellContent::Clear))
}

fn effects(_s: &Luma, state: &Perform, target: &Target) -> El {
    let chosen_group = state
        .surface
        .adding
        .as_ref()
        .map_or(luma_lib::controls::ALL, |adding| adding.group.as_str());
    let mut groups = col()
        .key("live/add-groups")
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .gap(2.0);
    for group in std::iter::once(luma_lib::controls::ALL.to_owned())
        .chain(state.groups.iter().map(|group| group.id.clone()))
    {
        let chosen = chosen_group == group;
        let label = state.group_name(&group);
        let row_target = target.clone();
        groups = groups.child(
            float::menu_row(
                RowState::of(chosen, false),
                format!("live/add-group-{label}"),
            )
            .child(float::check(chosen))
            .child(
                float::row_label(label.clone())
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
            )
            .on_press_tx(move |s: &mut Luma, tx| {
                backend::edit_surface(s, &row_target, Edit::AddingGroup(group.clone()), tx)
            })
            .agent_node(Role::Toggle, format!("Group {label}"))
            .agent_focused(chosen),
        );
    }
    let mut presets = col()
        .key("live/add-presets")
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .gap(2.0);
    for preset in &luma_patterns::presets().clips {
        let row_target = target.clone();
        presets = presets.child(
            float::menu_row(RowState::Rest, format!("live/add-preset-{}", preset.name))
                .child(
                    el().w(14.0)
                        .h(6.0)
                        .radius(2.0)
                        .fill(ladder::pattern(&preset.name)),
                )
                .child(
                    float::row_label(preset.name.clone())
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                )
                .on_press(move |s: &mut Luma| backend::add_pattern(s, &row_target, preset))
                .agent_node(Role::Button, preset.name.clone()),
        );
    }
    let browse_target = target.clone();
    let browse = float::menu_row(RowState::Rest, "live/add-browse")
        .child(
            text("Browse with previews…")
                .font(fonts::sans(13., fonts::REGULAR))
                .color(glass::ink(glass::TEXT_SECONDARY)),
        )
        .on_press_tx(move |s: &mut Luma, tx| crate::pattern_sheet::browse(s, &browse_target, tx))
        .agent_node(Role::Button, "Browse with previews");
    let heading = |label: &'static str| el().px(8.0).pt(6.0).pb(4.0).child(float::label(label));
    let card = row()
        .h(MENU_HEIGHT)
        .padding(4.0)
        .child(
            col()
                .w(GROUPS_WIDTH)
                .h_full()
                .child(heading("Lights"))
                .child(groups),
        )
        .child(el().w(1.0).h_full().mx(4.0).fill(glass::hairline(0.08)))
        .child(
            col()
                .w(PRESETS_WIDTH)
                .h_full()
                .child(heading("Effect"))
                .child(presets)
                .child(
                    el().pt(4.0)
                        .border_t(1.0, glass::hairline(0.08))
                        .child(browse),
                ),
        );
    let close_target = target.clone();
    float::anchored_below(
        "live/add-menu",
        EFFECT_KEY,
        Dismiss::on_press_out(move |s: &mut Luma, tx| {
            backend::edit_surface(s, &close_target, Edit::Effects(false), tx)
        }),
        float::popover_card().child(card),
    )
}
