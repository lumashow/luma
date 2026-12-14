use luma_core::Luma;
use luma_core::workspace::Target;
use luma_lib::controls::perform::Part;
use luma_lib::dispatch::handlers::inputs::{Binding, ControllerState, Mode};
use luma_lib::models::perform::{
    Cell, CellContent, ControlTarget, LayoutPage, ListValue, MOST_VALUES, PerformPattern, Step,
};
use luma_patterns::Selection;
use luma_patterns::clip_graph::LiveInputKind;
use luma_patterns::press::TimeUnit;
use luma_ui::Borders as _;
use luma_ui::color::ColorExt as _;
use luma_ui::float::{self, Dismiss, RowState};
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{Enabled, fonts, glass, ladder, radius};
use rune::{Color, Cursor, El, ScrollSpec, Tx, col, el, row, text};

use crate::backend::{self, BindingChange};
use crate::body::{self, Perform};
use crate::grid::draft_field;
use crate::surface::{self, Edit};
use crate::{Named, live};

const WIDTH: f32 = 316.;
const GROUP_KEY: &str = "live/group";

fn words(s: impl Into<String>, size: f32, weight: f32, color: Color) -> El {
    text(s).font(fonts::sans(size, weight)).color(color)
}

fn edit_on(target: &Target, edit: Edit) -> impl Fn(&mut Luma, &mut Tx) + 'static {
    let target = target.clone();
    move |s, tx| backend::edit_surface(s, &target, edit.clone(), tx)
}

pub fn panel(s: &Luma, state: &Perform, target: &Target) -> El {
    let sections = match state.selected_cell() {
        Some(cell) => cell_sections(s, state, cell, target),
        None => state
            .page()
            .map(|page| page_sections(s, state, page, target))
            .unwrap_or_default(),
    };
    let mut panel = col()
        .key("live/inspector")
        .w(WIDTH)
        .h_full()
        .scroll(ScrollSpec::default())
        .padding(16.0)
        .gap(14.0)
        .border_l(1.0, glass::hairline(0.07));
    for (index, section) in sections.into_iter().enumerate() {
        let mut wrapped = col().gap(8.0).child(section);
        if index > 0 {
            wrapped = wrapped.pt(14.0).border_t(1.0, glass::hairline(0.07));
        }
        panel = panel.child(wrapped);
    }
    panel
}

fn danger_button(label: &str, enabled: Enabled) -> luma_ui::Control {
    luma_ui::button("", enabled).map(|el| {
        el.label(label)
            .child(luma_ui::chip::chip_label(label).color(ladder::danger()))
    })
}

fn note(said: impl Into<String>) -> El {
    let said = said.into();
    words(
        said.clone(),
        11.5,
        fonts::REGULAR,
        ladder::foreground_alpha(0.5),
    )
    .wrap()
    .agent_node(Role::Text, said)
}

fn column() -> El {
    col().gap(8.0)
}

fn name(s: &Luma, of: Named, said: String, target: &Target) -> El {
    if live(s)
        .draft
        .as_ref()
        .is_some_and(|draft| draft.target == *target && draft.of == of)
    {
        return draft_field(s, "Name", None);
    }
    let target = target.clone();
    luma_ui::instant_paint(el())
        .key("live/name")
        .mx(-8.0)
        .px(8.0)
        .py(4.0)
        .radius(radius::CONTROL)
        .cursor(Cursor::Text)
        .hover_fill(glass::ink(0.06))
        .child(words(said.clone(), 17., fonts::BOLD, ladder::foreground()).truncate())
        .on_press_tx(move |s: &mut Luma, tx| backend::start_draft(s, &target, of.clone(), tx))
        .agent_node(Role::Button, format!("Rename {said}"))
}

fn page_sections(
    s: &Luma,
    state: &Perform,
    page: &luma_lib::models::perform::LayoutPage,
    target: &Target,
) -> Vec<El> {
    let size = |label: &'static str, value: u16, resize: fn(u16, &LayoutPage) -> Edit| {
        let (target, page) = (target.clone(), page.clone());
        float::inline_field_row(
            label,
            float::scrub(
                label,
                f64::from(value),
                1.,
                f64::from(surface::MOST),
                1.,
                120.,
                move |s: &mut Luma, value, tx| {
                    backend::edit_surface(s, &target, resize(value as u16, &page), tx)
                },
            ),
        )
    };
    let rename = {
        let (target, id) = (target.clone(), page.id.clone());
        float::btn("Rename", "live/page-rename")
            .on_press_tx(move |s: &mut Luma, tx| {
                backend::start_draft(s, &target, Named::Page(id.clone()), tx)
            })
            .agent_node(Role::Button, "Rename page")
    };
    let holds_patterns = page.cells.iter().any(|cell| cell.pattern_id().is_some());
    let only = state
        .layout
        .as_ref()
        .is_none_or(|layout| layout.pages.len() < 2);
    let removable = !holds_patterns && !only;
    let remove = danger_button(
        "Remove page",
        if removable { Enabled::Yes } else { Enabled::No },
    )
    .key("live/page-remove")
    .on_press_tx(edit_on(target, Edit::RemovePage))
    .agent_node(Role::Button, "Remove page")
    .el();
    let mut removal = column().child(row().child(remove));
    if !removable {
        removal = removal.child(note(if only {
            "A set keeps at least one page."
        } else {
            "Move or delete this page's patterns to remove it."
        }));
    }
    vec![
        column()
            .child(float::label("Page"))
            .child(
                row()
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .child(
                        words(page.name.clone(), 17., fonts::BOLD, ladder::foreground())
                            .shrink()
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(rename),
            )
            .child(size("Columns", page.columns, |columns, page| {
                Edit::ResizePage {
                    columns,
                    rows: page.rows,
                }
            }))
            .child(size("Rows", page.rows, |rows, page| Edit::ResizePage {
                columns: page.columns,
                rows,
            })),
        column().child(note(
            "Press an empty place, then a kind above to fill it. Turn on the \
             switch at a row's left and its patterns play one at a time.",
        )),
        removal,
        controllers(s, state, target),
    ]
}

fn controllers(s: &Luma, state: &Perform, target: &Target) -> El {
    let inputs = state.inputs.as_ref();
    let controller = inputs.and_then(|inputs| inputs.controllers.first());
    let ask = {
        let prompt = setup_prompt(controller, inputs.map_or(&[][..], |i| &i.midi_ports));
        luma_ui::button("Set up with the agent", Enabled::Yes)
            .key("live/controller-agent")
            .on_press_tx(move |s: &mut Luma, tx| backend::ask_agent(s, &prompt, tx))
            .agent_node(Role::Button, "Set up with the agent")
            .el()
    };
    let Some(controller) = controller else {
        return column()
            .child(float::label("Controller"))
            .child(note(
                "None yet. Select a cell and press Learn, then touch your controller.",
            ))
            .child(row().child(ask));
    };
    let status = match (controller.connected, controller.port.is_empty()) {
        (true, _) => "Connected".to_owned(),
        (false, true) => "Not heard yet".to_owned(),
        (false, false) => format!("Not connected: {}", controller.port),
    };
    let profiled = controller.controls > 0;
    let map = {
        let (target, id) = (target.clone(), controller.id.clone());
        luma_ui::button(
            "Map this page",
            if profiled { Enabled::Yes } else { Enabled::No },
        )
        .key("live/map-page")
        .on_press(move |s: &mut Luma| backend::map_page(s, &target, &id))
        .agent_node(Role::Button, "Map this page")
        .el()
    };
    let of = Named::Controller(controller.id.clone());
    let drafting = live(s)
        .draft
        .as_ref()
        .is_some_and(|draft| draft.target == *target && draft.of == of);
    let title = if drafting {
        draft_field(s, "Controller name", None)
    } else {
        let target = target.clone();
        luma_ui::instant_paint(el())
            .key("live/controller-name")
            .shrink()
            .min_w(0.0)
            .radius(radius::CONTROL)
            .cursor(Cursor::Text)
            .hover_fill(glass::ink(0.06))
            .child(
                words(
                    controller.name.clone(),
                    13.,
                    fonts::SEMIBOLD,
                    ladder::foreground(),
                )
                .truncate(),
            )
            .on_press_tx(move |s: &mut Luma, tx| backend::start_draft(s, &target, of.clone(), tx))
            .agent_node(Role::Button, format!("Rename {}", controller.name))
    };
    column()
        .child(float::label("Controller"))
        .child(
            row()
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(title)
                .child(words(
                    status.clone(),
                    11.5,
                    fonts::REGULAR,
                    if controller.connected {
                        ladder::accent()
                    } else {
                        ladder::foreground_alpha(0.5)
                    },
                ))
                .agent_node(
                    Role::Text,
                    format!("Controller {}: {status}", controller.name),
                ),
        )
        .child(row().gap(6.0).child(map).child(ask))
        .child(note(if profiled {
            "Map puts this page's cells on the controller's pads and faders, \
             each where it sits on the grid."
        } else {
            "It has no profile yet, so nothing says where its pads are. The \
             agent can write one with you; Learn still binds one control at a time."
        }))
}

fn setup_prompt(controller: Option<&ControllerState>, ports: &[String]) -> String {
    match controller {
        Some(controller) if controller.port.is_empty() => format!(
            "Set up my controller \"{}\". Luma has not heard it yet.",
            controller.name
        ),
        Some(controller) => format!(
            "Set up my controller \"{}\" on MIDI port \"{}\".",
            controller.name, controller.port
        ),
        None if ports.is_empty() => "Set up my controller. Luma sees no MIDI port yet.".into(),
        None => {
            let ports: Vec<String> = ports.iter().map(|port| format!("\"{port}\"")).collect();
            format!(
                "Set up my controller. Luma sees these MIDI ports: {}.",
                ports.join(", ")
            )
        }
    }
}

fn kind(cell: &Cell) -> &'static str {
    match cell.content {
        CellContent::Pattern { .. } => "Pattern",
        CellContent::Master => "Master",
        CellContent::Tap => "Tap",
        CellContent::Select => "Select",
        CellContent::Clear => "Clear",
        CellContent::Fader { .. } => "Fader",
        CellContent::List { .. } => "List",
        CellContent::Group { .. } => "Group",
    }
}

fn cell_sections(s: &Luma, state: &Perform, cell: &Cell, target: &Target) -> Vec<El> {
    let head = || {
        row()
            .items_center()
            .justify_between()
            .child(float::label(format!(
                "{} · {} × {}",
                kind(cell),
                cell.width,
                cell.height
            )))
            .child(el().size(10.0, 10.0).radius(5.0).fill(state.tint(cell)))
    };
    let mut sections = Vec::new();
    let pattern = cell.pattern_id().and_then(|id| state.pattern(id));
    match (&cell.content, pattern) {
        (CellContent::Pattern { .. }, Some(pattern)) => {
            sections.push(
                column()
                    .child(head())
                    .child(name(
                        s,
                        Named::Pattern(pattern.id.clone()),
                        pattern.name.clone(),
                        target,
                    ))
                    .child(float::inline_field_row(
                        "Group",
                        group_picker(state, cell, &pattern.selection, target),
                    ))
                    .child(edit_pattern(pattern, target))
                    .child(note(match pattern.graph.pad() {
                        Some(pad) => format!(
                            "Its pad is the \u{201c}{}\u{201d} button in its graph: edit \
                             the pattern to change its fades and toggle or flash.",
                            pad.name
                        ),
                        None => "It has no pad: no button in its graph feeds its alpha, so \
                                 it plays whenever the set is open."
                            .to_owned(),
                    })),
            );
            if state
                .page()
                .is_some_and(|page| page.one_at_a_time.contains(&cell.row))
            {
                sections.push(note(format!(
                    "Row {} plays one at a time: where this pattern comes on, the \
                     row's others go off.",
                    cell.row + 1
                )));
            }
        }
        (CellContent::Pattern { .. }, None) => sections.push(
            column()
                .child(head())
                .child(note("This cell's pattern was deleted.")),
        ),
        (CellContent::Fader { targets, .. }, _) => {
            sections.push(column().child(head()).child(name(
                s,
                Named::Label(cell.id.clone()),
                state.title(cell),
                target,
            )));
            sections.push(moves(state, cell, targets, target));
        }
        (
            CellContent::List {
                values,
                fade,
                unit,
                targets,
                step,
                ..
            },
            _,
        ) => {
            let colors = cell.content.colors();
            let what = match (colors, targets.is_empty()) {
                (true, true) => {
                    "Tapping a color sets the base color of the groups chosen, or of \
                     every light. After Select it sets the chosen effects' own color, \
                     and Below puts them back on the color under them."
                }
                (true, false) => "Tapping a color fades every live color it sets to it.",
                (false, _) => "Tapping a number sets everything it moves to it.",
            };
            sections.push(
                column()
                    .child(head())
                    .child(name(
                        s,
                        Named::Label(cell.id.clone()),
                        state.title(cell),
                        target,
                    ))
                    .child(note(what)),
            );
            sections.push(value_list(state, cell, values, targets.is_empty(), target));
            if colors {
                sections.push(fading(cell, *fade, *unit, target));
            }
            sections.push(stepping(cell, *step, target));
            sections.push(moves(state, cell, targets, target));
        }
        (CellContent::Group { group, .. }, _) => sections.push(
            column()
                .child(head())
                .child(name(
                    s,
                    Named::Label(cell.id.clone()),
                    state.title(cell),
                    target,
                ))
                .child(float::inline_field_row(
                    "Group",
                    group_picker(
                        state,
                        cell,
                        &luma_lib::controls::selection(std::slice::from_ref(group)),
                        target,
                    ),
                ))
                .child(note(
                    "Tap it to choose its group: what you do next acts there. Hold it \
                     and press something to act on this group alone.",
                )),
        ),
        (CellContent::Select, _) => sections.push(column().child(head()).child(note(
            "Hold it, or tap it, then press effects: they are chosen instead of \
             played. The next color tapped on a list with no targets is theirs.",
        ))),
        (CellContent::Clear, _) => sections.push(column().child(head()).child(note(
            "Tap it to choose nothing. Hold it to turn every effect off.",
        ))),
        (CellContent::Master, _) => sections.push(
            column()
                .child(head())
                .child(note("Scales every pattern of the set at once.")),
        ),
        (CellContent::Tap, _) => sections.push(column().child(head()).child(note(
            "Tap it on the beat to set the tempo, when no DJ is followed.",
        ))),
    }
    sections.push(mapping(state, cell, target));
    sections.push(footer(cell, pattern, target));
    sections
}

fn group_picker(state: &Perform, cell: &Cell, current: &Selection, target: &Target) -> El {
    let current = current.clone();
    let mut options: Vec<Selection> = std::iter::once(Selection::All)
        .chain(
            state
                .groups
                .iter()
                .map(|group| Selection::groups([group.id.as_str()])),
        )
        .collect();
    // Several groups chosen in the editor are one of the choices too.
    if !options.contains(&current) {
        options.push(current.clone());
    }
    let labels: Vec<String> = options
        .iter()
        .map(|option| state.selection_name(option))
        .collect();
    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let shown = state.selection_name(&current);
    if state.group_menu {
        let mut rows = float::popover_card().min_w(180.0);
        for (option, label) in options.iter().zip(&labels) {
            let (row_target, id, option) = (target.clone(), cell.id.clone(), option.clone());
            rows = rows.child(
                luma_ui::select::luma_select_item(label, RowState::of(option == current, false))
                    .key(format!("live/group-{label}"))
                    .on_press(move |s: &mut Luma| {
                        backend::set_group(s, &row_target, &id, option.clone());
                        backend::toggle_group_menu(s, &row_target);
                    })
                    .agent_node(Role::Button, label.clone()),
            );
        }
        let close = target.clone();
        float::mount(float::anchored_below(
            "live/group-menu",
            GROUP_KEY,
            Dismiss::on_press_out(move |s: &mut Luma, _| backend::toggle_group_menu(s, &close)),
            rows,
        ));
    }
    let open = target.clone();
    float::picker_chip(&shown, &refs)
        .key(GROUP_KEY)
        .on_press(move |s: &mut Luma| backend::toggle_group_menu(s, &open))
        .agent_node(Role::Button, format!("Group: {shown}"))
}

fn edit_pattern(pattern: &PerformPattern, target: &Target) -> El {
    let (target, id) = (target.clone(), pattern.id.clone());
    float::btn_primary("Edit pattern…")
        .key("live/edit-pattern")
        .justify_center()
        .on_press_tx(move |s: &mut Luma, tx| crate::pattern_sheet::edit(s, &target, &id, tx))
        .agent_node(Role::Button, "Edit pattern")
}

fn target_options(state: &Perform, colors: bool) -> Vec<(ControlTarget, String)> {
    let mut options = Vec::new();
    for pattern in state.patterns.iter().flatten() {
        if !colors {
            options.push((
                ControlTarget::Level {
                    pattern_id: pattern.id.clone(),
                },
                format!("{} · Level", pattern.name),
            ));
        }
        let wanted = if colors {
            LiveInputKind::Color
        } else {
            LiveInputKind::Fader
        };
        for input in pattern.graph.live_inputs() {
            if input.kind == wanted {
                options.push((
                    ControlTarget::Node {
                        pattern_id: pattern.id.clone(),
                        node: input.node,
                    },
                    format!("{} · {}", pattern.name, input.name),
                ));
            }
        }
    }
    if colors {
        return options;
    }
    for control in &state.controls {
        if !luma_lib::controls::perform::owns(&control.name) {
            options.push((
                ControlTarget::Named {
                    name: control.name.clone(),
                },
                body::group_label(&control.name),
            ));
        }
    }
    options
}

fn moves(state: &Perform, cell: &Cell, targets: &[ControlTarget], target: &Target) -> El {
    let colors = cell.content.colors();
    let options = target_options(state, colors);
    let empty = options.is_empty();
    let mut rows = col().gap(2.0);
    for (index, (option, said)) in options.into_iter().enumerate() {
        let checked = targets.contains(&option);
        let mut content = cell.content.clone();
        if let Some(next) = content.targets_mut() {
            if checked {
                next.retain(|one| *one != option);
            } else {
                next.push(option);
            }
        }
        rows = rows.child(
            luma_ui::instant_paint(row())
                .key(format!("live/moves-{index}"))
                .items_center()
                .gap(8.0)
                .px(6.0)
                .py(4.0)
                .radius(radius::ROW)
                .cursor(Cursor::Pointer)
                .hover_fill(glass::glass_hover())
                .child(float::checkbox(checked))
                .child(
                    words(said.clone(), 12.5, fonts::REGULAR, ladder::foreground())
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                )
                .on_press_tx(edit_on(target, Edit::SetContent(cell.id.clone(), content)))
                .agent_node(Role::Checkbox, said)
                .agent_focused(checked),
        );
    }
    let (label, nothing) = if colors {
        (
            "Sets",
            "Nothing to set yet: give a pattern a live color in its editor.",
        )
    } else {
        ("Moves", "Nothing to move yet: add a pattern first.")
    };
    let mut section = column().child(float::label(label));
    if empty {
        section = section.child(note(nothing));
    }
    section.child(rows)
}

struct Listed<'a> {
    values: &'a mut Vec<ListValue>,
    fade: &'a mut f64,
    unit: &'a mut TimeUnit,
    step: &'a mut Option<Step>,
}

fn relisted(cell: &Cell, change: impl FnOnce(Listed<'_>)) -> Edit {
    let mut content = cell.content.clone();
    if let CellContent::List {
        values,
        fade,
        unit,
        step,
        ..
    } = &mut content
    {
        change(Listed {
            values,
            fade,
            unit,
            step,
        });
    }
    Edit::SetContent(cell.id.clone(), content)
}

fn value_list(
    state: &Perform,
    cell: &Cell,
    values: &[ListValue],
    unlinked: bool,
    target: &Target,
) -> El {
    let open = state
        .value
        .as_ref()
        .filter(|editor| editor.cell == cell.id && editor.index < values.len());
    let mut chips = row().flex_wrap().items_center().gap(6.0);
    for (index, value) in values.iter().enumerate() {
        let chosen = open.is_some_and(|editor| editor.index == index);
        let chip = row()
            .key(format!("live/value-edit-{index}"))
            .h(28.0)
            .min_w(28.0)
            .px(4.0)
            .items_center()
            .justify_center()
            .radius(radius::CONTROL)
            .border_all(
                2.0,
                if chosen {
                    ladder::foreground()
                } else {
                    glass::hairline(0.12)
                },
            )
            .cursor(Cursor::Pointer);
        let ink = ladder::foreground_alpha(0.85);
        let chip = match value {
            ListValue::Color(rgb) => chip.fill(body::paint(*rgb)),
            ListValue::Number(number) => chip.fill(glass::ink(0.06)).child(words(
                format!("{:.0}%", number * 100.),
                10.5,
                fonts::REGULAR,
                ink,
            )),
            ListValue::Below => {
                chip.fill(glass::ink(0.06))
                    .child(words("Below", 10.5, fonts::REGULAR, ink))
            }
        };
        let (chip_target, id) = (target.clone(), cell.id.clone());
        let pick = (!chosen).then_some(index);
        chips = chips.child(
            chip.on_press(move |s: &mut Luma| backend::open_value(s, &chip_target, &id, pick))
                .agent_node(Role::Toggle, format!("Edit value {}", index + 1))
                .agent_focused(chosen),
        );
    }
    let full = values.len() >= MOST_VALUES;
    let add = |label: &'static str, key: &'static str, value: ListValue| {
        let (add_target, cell) = (target.clone(), cell.clone());
        let at = values.len();
        luma_ui::button(label, if full { Enabled::No } else { Enabled::Yes })
            .key(format!("live/{key}"))
            .on_press_tx(move |s: &mut Luma, tx| {
                let edit = relisted(&cell, |list| list.values.push(value));
                backend::edit_surface(s, &add_target, edit, tx);
                backend::open_value(s, &add_target, &cell.id, Some(at));
            })
            .agent_node(Role::Button, label)
            .el()
    };
    let colors = values.first().is_none_or(|value| value.is_color());
    let copy = values
        .iter()
        .rev()
        .find(|value| **value != ListValue::Below)
        .copied()
        .unwrap_or(ListValue::Color([1.; 3]));
    chips = chips.child(add("Add", "value-add", copy));
    if colors && unlinked && !values.contains(&ListValue::Below) {
        chips = chips.child(add("Add below", "value-add-below", ListValue::Below));
    }
    let mut section = column().child(float::label("Values")).child(chips);
    if let Some(editor) = open {
        let index = editor.index;
        let last = values.len() - 1;
        let shift = |label: &'static str, to: Option<usize>| {
            let (shift_target, cell) = (target.clone(), cell.clone());
            let key = format!("live/value-{}", label.to_lowercase().replace(' ', "-"));
            let mut button = luma_ui::button(
                label,
                if to.is_some() {
                    Enabled::Yes
                } else {
                    Enabled::No
                },
            )
            .key(key);
            if let Some(to) = to {
                button = button.on_press_tx(move |s: &mut Luma, tx| {
                    let edit = relisted(&cell, |list| list.values.swap(index, to));
                    backend::edit_surface(s, &shift_target, edit, tx);
                    backend::open_value(s, &shift_target, &cell.id, Some(to));
                });
            }
            button
                .agent_node(Role::Button, format!("{label} value {}", index + 1))
                .el()
        };
        let remove = {
            let (remove_target, cell) = (target.clone(), cell.clone());
            danger_button("Remove", if last > 0 { Enabled::Yes } else { Enabled::No })
                .key("live/value-remove")
                .on_press_tx(move |s: &mut Luma, tx| {
                    let edit = relisted(&cell, |list| {
                        list.values.remove(index);
                    });
                    backend::open_value(s, &remove_target, &cell.id, None);
                    backend::edit_surface(s, &remove_target, edit, tx);
                })
                .agent_node(Role::Button, format!("Remove value {}", index + 1))
                .el()
        };
        let mut editing = column();
        if let Some(picker) = &editor.picker {
            let (picker_target, cell_id) = (target.clone(), cell.id.clone());
            editing = editing.child(
                picker
                    .view(|s: &mut Luma| value_picker(s))
                    .on_change(move |s: &mut Luma, arg, _| {
                        let rgb = arg.encode().0.map(f64::from);
                        backend::set_value_color(s, &picker_target, &cell_id, index, rgb);
                    })
                    .build(),
            );
        }
        if let ListValue::Number(number) = values[index] {
            let (number_target, cell) = (target.clone(), cell.clone());
            editing = editing.child(float::inline_field_row(
                "Number",
                float::scrub(
                    "Value",
                    number,
                    0.,
                    1.,
                    0.01,
                    120.,
                    move |s: &mut Luma, value, tx| {
                        let edit =
                            relisted(&cell, |list| list.values[index] = ListValue::Number(value));
                        backend::edit_surface(s, &number_target, edit, tx);
                    },
                )
                .agent_node(Role::Slider, "Value"),
            ));
        }
        editing = editing.child(
            row()
                .gap(6.0)
                .child(shift("Earlier", index.checked_sub(1)))
                .child(shift("Later", (index < last).then_some(index + 1)))
                .child(remove),
        );
        section = section.child(editing);
    }
    section
}

/// Only built while one is open; the lens reaches it through the front Live
/// body.
fn value_picker(s: &mut Luma) -> &mut luma_ui::arg::color::ColorArgEditor {
    let area = s.area_mut::<crate::Live>();
    area.bodies
        .values_mut()
        .find_map(|state| state.value.as_mut().and_then(|value| value.picker.as_mut()))
        .expect("a value picker is open while its view is built")
}

fn fading(cell: &Cell, fade: f64, unit: TimeUnit, target: &Target) -> El {
    let length = {
        let (length_target, cell) = (target.clone(), cell.clone());
        float::scrub(
            "Fade",
            fade,
            0.,
            16.,
            0.25,
            120.,
            move |s: &mut Luma, value, tx| {
                let edit = relisted(&cell, |list| *list.fade = value);
                backend::edit_surface(s, &length_target, edit, tx);
            },
        )
        .agent_node(Role::Slider, "Fade")
    };
    let mut units = float::segmented();
    for (choice, label) in [(TimeUnit::Beats, "Beats"), (TimeUnit::Seconds, "Seconds")] {
        let chosen = unit == choice;
        units = units.child(
            float::segment(label, chosen, format!("live/fade-{label}"))
                .on_press_tx(edit_on(target, relisted(cell, |list| *list.unit = choice)))
                .agent_node(Role::Toggle, label)
                .agent_focused(chosen),
        );
    }
    column()
        .child(float::label("Fade"))
        .child(float::inline_field_row("Length", length))
        .child(float::inline_field_row("In", units))
}

fn stepping(cell: &Cell, step: Option<Step>, target: &Target) -> El {
    let choices = [
        ("Off", None),
        (
            "Every few bars",
            Some(step.unwrap_or(Step {
                bars: 4,
                loops: true,
            })),
        ),
    ];
    let mut switch = float::segmented();
    for (label, choice) in choices {
        let chosen = step.is_some() == choice.is_some();
        switch = switch.child(
            float::segment(label, chosen, format!("live/step-{label}"))
                .on_press_tx(edit_on(target, relisted(cell, |list| *list.step = choice)))
                .agent_node(Role::Toggle, format!("Step: {label}"))
                .agent_focused(chosen),
        );
    }
    let mut section = column().child(float::label("Steps")).child(switch);
    if let Some(step) = step {
        let bars = {
            let (bars_target, cell) = (target.clone(), cell.clone());
            float::scrub(
                "Bars",
                f64::from(step.bars),
                1.,
                32.,
                1.,
                120.,
                move |s: &mut Luma, value, tx| {
                    let next = Step {
                        bars: value as u16,
                        ..step
                    };
                    let edit = relisted(&cell, |list| *list.step = Some(next));
                    backend::edit_surface(s, &bars_target, edit, tx);
                },
            )
            .agent_node(Role::Slider, "Bars")
        };
        let looping = luma_ui::instant_paint(row())
            .key("live/step-loop")
            .items_center()
            .gap(8.0)
            .px(6.0)
            .py(4.0)
            .radius(radius::ROW)
            .cursor(Cursor::Pointer)
            .hover_fill(glass::glass_hover())
            .child(float::checkbox(step.loops))
            .child(words(
                "Back to the first after the last",
                12.5,
                fonts::REGULAR,
                ladder::foreground(),
            ))
            .on_press_tx(edit_on(
                target,
                relisted(cell, |list| {
                    *list.step = Some(Step {
                        loops: !step.loops,
                        ..step
                    })
                }),
            ))
            .agent_node(Role::Checkbox, "Loop")
            .agent_focused(step.loops);
        section = section.child(
            column()
                .child(float::inline_field_row("Every", bars))
                .child(looping),
        );
    }
    section.child(note(
        "It moves on to its next value on the set's bars: the deck's, or \
         4 beats of the tapped tempo.",
    ))
}

fn binding_chip(binding: &Binding, target: &Target) -> El {
    let label = body::address_label(&binding.address);
    let on = |change: BindingChange| {
        let (target, binding) = (target.clone(), binding.clone());
        move |s: &mut Luma| backend::change_binding(s, &target, &binding, change)
    };
    let id = &binding.id;
    let word = body::mode_word(binding.mode);
    let mut invert = float::chip()
        .key(format!("live/binding-invert-{id}"))
        .child(
            luma_ui::chip::chip_label("Invert").color(if binding.invert {
                ladder::foreground()
            } else {
                ladder::foreground_alpha(0.45)
            }),
        )
        .on_press(on(BindingChange::Invert))
        .agent_node(Role::Toggle, format!("{label} invert"))
        .agent_focused(binding.invert);
    if binding.invert {
        invert = invert.fill(glass::card_selected_bg());
        for shadow in glass::card_selected_shadows() {
            invert = invert.box_shadow(shadow);
        }
    }
    row()
        .w_full()
        .items_center()
        .gap(6.0)
        .pl(10.0)
        .pr(4.0)
        .py(4.0)
        .radius(radius::ROW)
        .fill(glass::scrim(0.18))
        .child(
            text(label.clone())
                .font(fonts::mono(11., fonts::REGULAR))
                .color(ladder::foreground_alpha(0.85))
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(
            float::chip()
                .key(format!("live/binding-mode-{id}"))
                .child(luma_ui::chip::chip_label(word))
                .on_press(on(BindingChange::NextMode))
                .agent_node(Role::Button, format!("{label} mode {word}")),
        )
        .child(invert)
        .child(
            float::chip()
                .key(format!("live/binding-remove-{id}"))
                .child(luma_ui::chip::chip_label("Remove").color(ladder::danger()))
                .on_press(on(BindingChange::Remove))
                .agent_node(Role::Button, format!("Remove {label}")),
        )
}

fn mapping(state: &Perform, cell: &Cell, target: &Target) -> El {
    // A live color is set by a list, not by a controller.
    let parts: Vec<(Part, Mode)> = state
        .parts(cell)
        .into_iter()
        .filter_map(|part| {
            let mode = part.kind.mode()?;
            Some((part, mode))
        })
        .collect();
    let listening = parts
        .iter()
        .any(|(part, _)| state.learning.as_deref() == Some(part.control.as_str()));
    let mapped = parts
        .iter()
        .any(|(part, _)| state.bindings(&part.control).next().is_some());
    let accent = ladder::accent();
    let mut section = column().child(float::label("Mapping"));
    if listening {
        let said = "Press a pad or move a fader on your controller…";
        section = section.child(
            row()
                .items_center()
                .gap(10.0)
                .px(12.0)
                .py(10.0)
                .radius(radius::PANEL)
                .fill(accent.opacity(0.12))
                .child(el().size(9.0, 9.0).radius(4.5).fill(accent))
                .child(words(said, 12., fonts::REGULAR, accent).shrink().wrap())
                .agent_node(Role::Text, said),
        );
    }
    for (part, mode) in &parts {
        let waiting = state.learning.as_deref() == Some(part.control.as_str());
        let key = format!("live/learn-{}", part.control);
        let (learn_target, control, mode) = (target.clone(), part.control.clone(), *mode);
        let learn = if waiting {
            float::btn_primary("Cancel").key(key)
        } else {
            float::btn("Learn", key)
        }
        .on_press(move |s: &mut Luma| backend::learn(s, &learn_target, &control, mode))
        .agent_node(
            Role::Button,
            if waiting {
                "Cancel learning".to_owned()
            } else {
                format!("Learn {}", part.label)
            },
        );
        let mut entry = col().gap(4.0).child(
            row()
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(
                    words(
                        part.label.clone(),
                        12.5,
                        fonts::REGULAR,
                        ladder::foreground_alpha(0.85),
                    )
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
                )
                .child(learn),
        );
        for binding in state.bindings(&part.control) {
            entry = entry.child(binding_chip(binding, target));
        }
        section = section.child(entry);
    }
    if !mapped && !listening {
        section = section.child(note("Not mapped. Press Learn, then touch your controller."));
    }
    section
}

fn footer(cell: &Cell, pattern: Option<&PerformPattern>, target: &Target) -> El {
    let line = row().gap(8.0);
    match pattern {
        Some(pattern) => {
            let duplicate = {
                let (target, id) = (target.clone(), cell.id.clone());
                luma_ui::button("Duplicate", Enabled::Yes)
                    .key("live/duplicate")
                    .map(|el| el.grow(1.0))
                    .on_press(move |s: &mut Luma| backend::duplicate_cell(s, &target, &id))
                    .agent_node(Role::Button, "Duplicate")
                    .el()
            };
            let delete = {
                let (target, id) = (target.clone(), pattern.id.clone());
                danger_button("Delete", Enabled::Yes)
                    .key("live/delete")
                    .map(|el| el.grow(1.0))
                    .on_press(move |s: &mut Luma| backend::ask_delete_pattern(s, &target, &id))
                    .agent_node(Role::Button, "Delete pattern")
                    .el()
            };
            line.child(duplicate).child(delete)
        }
        None => line.child(
            luma_ui::button("Remove from page", Enabled::Yes)
                .key("live/remove-cell")
                .map(|el| el.grow(1.0))
                .on_press_tx(edit_on(target, Edit::Remove(cell.id.clone())))
                .agent_node(Role::Button, "Remove from page")
                .el(),
        ),
    }
}
