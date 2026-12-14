use luma_core::Luma;
use luma_core::workspace::Target;
use luma_lib::controls::perform::{Part, PartKind};
use luma_lib::models::perform::{Cell, CellContent, LayoutPage, ListValue, PerformLayout};
use luma_patterns::clip_graph::LiveInputKind;
use luma_patterns::press::PressMode;
use luma_ui::Borders as _;
use luma_ui::color::{ColorExt as _, rgb};
use luma_ui::float::{self, RowState};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::slider::{self, Axis};
use luma_ui::{fonts, glass, ladder, radius};
use rune::{Align, Color, Cursor, Cx, El, Phase, Tx, canvas_with_live, col, el, row, text};

use crate::body::{self, Perform};
use crate::surface::{self, Edit, Rect, View};
use crate::{Named, backend, live};

pub const GAP: f32 = 6.;
/// A row of cells, when the page is given the room it asks for.
pub const CELL: f32 = 50.;
pub const TABS: f32 = 44.;
const GUTTER_SETUP: f32 = 42.;
const GUTTER_PERFORM: f32 = 14.;
const ROW: f32 = 22.;
const LIST_NAME: f32 = 56.;
const CELL_RADIUS: f32 = 6.;
const GRID_KEY: &str = "live/grid";
pub const DRAFT_KEY: &str = "live/draft";

fn cell_bg() -> Color {
    rgb(0x1C1C1C)
}
fn cell_rim() -> Color {
    rgb(0x303030)
}
fn lit_bg() -> Color {
    rgb(0xEDEDED)
}
fn lit_ink() -> Color {
    rgb(0x141414)
}
fn caption_ink() -> Color {
    rgb(0xA8A8A8)
}
fn waiting_amber() -> Color {
    rgb(0xF2A33A)
}

fn words(s: impl Into<String>, size: f32, weight: f32, color: Color) -> El {
    text(s).font(fonts::sans(size, weight)).color(color)
}

fn edit_on(target: &Target, edit: Edit) -> impl Fn(&mut Luma, &mut Tx) + 'static {
    let target = target.clone();
    move |s, tx| backend::edit_surface(s, &target, edit.clone(), tx)
}

pub fn surface(s: &Luma, state: &Perform, target: &Target, cx: &mut Cx<Luma>) -> El {
    let Some((layout, page)) = state
        .layout
        .as_ref()
        .and_then(|layout| Some((layout, state.surface.page(layout)?)))
    else {
        return crate::reading();
    };
    let setup = state.surface.view == View::Setup;
    let gutter_shown = setup || !page.one_at_a_time.is_empty();
    let mut body = row().grow(1.0).min_h(0.0);
    if gutter_shown {
        body = body.child(gutter(state, page, target));
    }
    // The cells' outer halves of the gap hang outside, so the outer cells
    // line up with the tabs and the page's edges.
    body = body.child(
        row()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .mx(-GAP / 2.)
            .my(-GAP / 2.)
            .child(grid(s, state, page, target, cx)),
    );
    col()
        .grow(1.0)
        .min_h(0.0)
        .child(
            col()
                .h(TABS)
                .justify_center()
                .child(tabs(s, state, layout, page, target)),
        )
        .child(body)
}

pub fn draft_field(s: &Luma, label: &'static str, width: Option<f32>) -> El {
    let field = live(s)
        .draft
        .as_ref()
        .map_or(&live(s).spare, |draft| &draft.field)
        .view(|s: &mut Luma| {
            let area = s.area_mut::<crate::Live>();
            match area.draft.as_mut() {
                Some(draft) => &mut draft.field,
                None => &mut area.spare,
            }
        })
        .key(DRAFT_KEY)
        .draft(true)
        .on_event(|s: &mut Luma, event, _| match event {
            luma_ui::text_input::Event::Submitted | luma_ui::text_input::Event::Blurred => {
                backend::finish_draft(s, true)
            }
            luma_ui::text_input::Event::Cancelled => backend::finish_draft(s, false),
            _ => {}
        })
        .build();
    let boxed = float::field().child(el().w_full().child(field));
    match width {
        Some(width) => boxed.w(width),
        None => boxed.w_full(),
    }
    .agent_node(Role::Input, label)
}

fn drafting<'a>(s: &'a Luma, target: &Target, of: &Named) -> bool {
    live(s)
        .draft
        .as_ref()
        .is_some_and(|draft| draft.target == *target && draft.of == *of)
}

fn tabs(
    s: &Luma,
    state: &Perform,
    layout: &PerformLayout,
    page: &LayoutPage,
    target: &Target,
) -> El {
    let setup = state.surface.view == View::Setup;
    let mut line = row().items_center().gap(4.0);
    for (index, one) in layout.pages.iter().enumerate() {
        if drafting(s, target, &Named::Page(one.id.clone())) {
            line = line.child(draft_field(s, "Page name", Some(140.)));
            continue;
        }
        let chosen = one.id == page.id;
        let key = format!("live/page-{}", one.id);
        let (page_target, id) = (target.clone(), one.id.clone());
        let mut tab = float::nav_row(RowState::of(chosen, false), key)
            .px(14.0)
            .child(words(
                one.name.clone(),
                13.,
                fonts::MEDIUM,
                ladder::foreground_alpha(if chosen { 1. } else { 0.55 }),
            ))
            .on_press_tx(edit_on(target, Edit::Page(index)));
        if setup {
            tab = tab.on_double_press_tx(move |s: &mut Luma, tx| {
                backend::start_draft(s, &page_target, Named::Page(id.clone()), tx)
            });
        }
        line = line.child(
            tab.agent_node(Role::Toggle, format!("Page {}", one.name))
                .agent_focused(chosen),
        );
    }
    let problem = state
        .follow
        .as_ref()
        .and_then(|follow| follow.problem.clone());
    let note = if let Some(problem) = &problem {
        problem.clone()
    } else if setup {
        String::new()
    } else {
        let on = page
            .cells
            .iter()
            .filter_map(Cell::pattern_id)
            .filter_map(|id| state.pad(id))
            .filter(|pad| state.look(pad).is_some_and(|look| look.on))
            .count();
        format!("{} · {on} on", page.name)
    };
    if setup {
        let busk = target.clone();
        line = line
            .child(
                float::icon_btn(IconName::Plus, "live/page-add")
                    .on_press_tx(edit_on(target, Edit::AddPage))
                    .agent_node(Role::Button, "Add page"),
            )
            .child(
                float::btn("Busk page", "live/page-busk")
                    .on_press(move |s: &mut Luma| backend::add_busk_page(s, &busk))
                    .agent_node(Role::Button, "Add busk page"),
            )
            .child(el().w(1.0).h(18.0).mx(6.0).fill(glass::hairline(0.12)))
            .child(crate::add::palette(s, state, target));
    } else {
        line = line.child(el().grow(1.0).min_w(12.0));
    }
    // A problem with what Perform follows is the deck's own state: the
    // notice mark ahead of it, the words in the line's usual ink.
    if problem.is_some() {
        line = line.child(luma_ui::notice::mark());
    }
    if !note.is_empty() {
        line = line.child(
            words(
                note.clone(),
                11.5,
                fonts::REGULAR,
                ladder::foreground_alpha(0.45),
            )
            .shrink()
            .min_w(0.0)
            .truncate()
            .agent_node(Role::Text, note),
        );
    }
    if setup {
        let name = page.name.clone();
        line = line.child(
            float::btn("Ask the agent to lay it out", "live/ask-layout")
                .on_press_tx(move |s: &mut Luma, tx| {
                    let prompt = format!("Lay out the {name} page of my Live controls");
                    backend::ask_agent(s, &prompt, tx);
                })
                .agent_node(Role::Button, "Ask the agent to lay it out"),
        );
    } else {
        let release = target.clone();
        line = line.child(
            el().pl(8.0).child(
                luma_ui::button("Release all", luma_ui::Enabled::Yes)
                    .key("live/release-all")
                    .on_press(move |s: &mut Luma| backend::release_all(s, &release))
                    .agent_node(Role::Button, "Release all")
                    .el(),
            ),
        );
    }
    let (label, next) = if setup {
        ("Done", View::Perform)
    } else {
        ("Edit layout", View::Setup)
    };
    line.child(
        el().pl(4.0).child(
            luma_ui::button(label, luma_ui::Enabled::Yes)
                .key("live/edit-layout")
                .on_press_tx(edit_on(target, Edit::View(next)))
                .agent_node(Role::Button, label)
                .el(),
        ),
    )
}

fn gutter(state: &Perform, page: &LayoutPage, target: &Target) -> El {
    let setup = state.surface.view == View::Setup;
    let tip = "One at a time: a pattern of this row turns the row's others off";
    let mut marks = col()
        .h_full()
        .w(if setup { GUTTER_SETUP } else { GUTTER_PERFORM });
    for row_index in 0..page.rows {
        let on = page.one_at_a_time.contains(&row_index);
        let slot = col().grow(1.0).py(GAP / 2.);
        let slot = if setup {
            slot.child(
                row()
                    .key(format!("live/one-at-a-time-{row_index}"))
                    .pt(10.0)
                    .justify_center()
                    .cursor(Cursor::Pointer)
                    .child(float::switch(if on { 1. } else { 0. }))
                    .help(tip)
                    .on_press_tx(edit_on(target, Edit::OneAtATime(row_index)))
                    .agent_node(
                        Role::Toggle,
                        format!("One at a time, row {}", row_index + 1),
                    )
                    .agent_focused(on),
            )
        } else if on {
            slot.child(
                row()
                    .key(format!("live/bracket-{row_index}"))
                    .w_full()
                    .h_full()
                    .py(8.0)
                    .justify_end()
                    .child(
                        el().w(6.0)
                            .h_full()
                            .border_edges([2.0, 0.0, 2.0, 2.0], ladder::accent().opacity(0.5))
                            .corners([4.0, 0.0, 0.0, 4.0]),
                    )
                    .help(tip)
                    .agent_node(
                        Role::Text,
                        format!("Row {} plays one at a time", row_index + 1),
                    ),
            )
        } else {
            slot
        };
        marks = marks.child(slot);
    }
    marks
}

fn place(rect: Rect, page: &LayoutPage, [w, h]: [f32; 2]) -> El {
    let (column_w, row_h) = (w / f32::from(page.columns), h / f32::from(page.rows));
    el().absolute(
        f32::from(rect.column) * column_w,
        f32::from(rect.row) * row_h,
    )
    .size(
        f32::from(rect.width) * column_w,
        f32::from(rect.height) * row_h,
    )
    .padding(GAP / 2.)
}

fn grid(s: &Luma, state: &Perform, page: &LayoutPage, target: &Target, cx: &mut Cx<Luma>) -> El {
    let setup = state.surface.view == View::Setup;
    let size = cx.layout_size(GRID_KEY).unwrap_or([0., 0.]);
    let mut grid = el()
        .key(GRID_KEY)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .agent_node(Role::Card, format!("Page {}", page.name));
    if size[0] <= 0. || size[1] <= 0. {
        return grid;
    }
    if setup {
        for row_index in 0..page.rows {
            for column in 0..page.columns {
                if !surface::covered(page, column, row_index) {
                    grid = grid.child(slot(state, page, size, column, row_index, target));
                }
            }
        }
    }
    for cell in &page.cells {
        let preview = state
            .surface
            .preview
            .as_ref()
            .filter(|(id, _)| *id == cell.id)
            .map(|(_, rect)| *rect);
        let rect = preview.unwrap_or_else(|| Rect::of(cell));
        let body = if setup {
            let fits = preview.is_none_or(|rect| {
                page.misfit(&Cell {
                    column: rect.column,
                    row: rect.row,
                    width: rect.width,
                    height: rect.height,
                    ..cell.clone()
                })
                .is_none()
            });
            setup_cell(s, state, page, size, cell, rect, fits, target)
        } else {
            face(state, cell, rect, Some(target))
        };
        grid = grid.child(
            place(rect, page, size)
                .key(format!("live/place-{}", cell.id))
                .child(body),
        );
    }
    grid
}

fn slot(
    state: &Perform,
    page: &LayoutPage,
    size: [f32; 2],
    column: u16,
    row_index: u16,
    target: &Target,
) -> El {
    let open = state
        .surface
        .adding
        .as_ref()
        .is_some_and(|adding| (adding.column, adding.row) == (column, row_index));
    let accent = ladder::accent();
    let mut plus = luma_ui::instant_paint(el())
        .key(format!("live/slot-{column}-{row_index}"))
        .w_full()
        .h_full()
        .radius(radius::CHIP)
        .border_all(1.0, if open { accent } else { glass::hairline(0.12) })
        .border_dash(2.0, 1.0)
        .hover_border(accent)
        .hover_group()
        .items_center()
        .justify_center()
        .cursor(Cursor::Pointer)
        .child(
            IconName::Plus
                .el(16.)
                .color(if open {
                    accent
                } else {
                    ladder::foreground_alpha(0.3)
                })
                .group_color(accent),
        )
        .on_press_tx(edit_on(
            target,
            Edit::Adding((!open).then_some((column, row_index))),
        ))
        .agent_node(
            Role::Button,
            format!("New cell, row {}, column {}", row_index + 1, column + 1),
        )
        .agent_focused(open);
    if open {
        plus = plus.fill(accent.opacity(0.08));
    }
    place(Rect::at(column, row_index), page, size).child(plus)
}

#[allow(clippy::too_many_arguments)]
fn setup_cell(
    _s: &Luma,
    state: &Perform,
    page: &LayoutPage,
    size: [f32; 2],
    cell: &Cell,
    rect: Rect,
    fits: bool,
    target: &Target,
) -> El {
    let selected = state.surface.selected.as_deref() == Some(cell.id.as_str());
    let title = state.title(cell);
    let accent = ladder::accent();
    let outline = el()
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(radius::CHIP)
        .border_all(
            if fits && !selected { 1.0 } else { 2.0 },
            match (fits, selected) {
                (false, _) => ladder::danger(),
                (true, true) => accent,
                (true, false) => glass::hairline(0.08),
            },
        );
    let badge = state
        .parts(cell)
        .iter()
        .find_map(|part| state.bindings(&part.control).next())
        .map(|binding| {
            el().pin(None, None, Some(14.0), Some(6.0))
                .px(5.0)
                .py(1.0)
                .radius(radius::CHIP)
                .fill(accent)
                .child(words(
                    body::address_badge(&binding.address),
                    9.5,
                    fonts::BOLD,
                    Color::WHITE,
                ))
        });
    let (column_w, row_h) = (
        size[0] / f32::from(page.columns),
        size[1] / f32::from(page.rows),
    );
    let (columns, rows) = (page.columns, page.rows);
    // The face, its outline and the badge clip to the cell's corners; the
    // grip and the resize corner sit over the edge, outside the clip.
    let mut inner = el()
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(radius::CHIP)
        .clip_rounded(radius::CHIP)
        .child(face(state, cell, rect, None))
        .child(outline);
    if let Some(badge) = badge {
        inner = inner.child(badge);
    }
    let id = cell.id.clone();
    let from = Rect::of(cell);
    let moved_target = target.clone();
    let mut boxed = el()
        .key(format!("live/cell-{}", cell.id))
        .w_full()
        .h_full()
        .cursor(Cursor::Grab)
        .child(inner)
        .on_press_tx(edit_on(target, Edit::Select(Some(cell.id.clone()))))
        .on_drag(move |s: &mut Luma, drag, tx| {
            let x = f32::from(from.column) * column_w + drag.start_x + drag.dx;
            let y = f32::from(from.row) * row_h + drag.start_y + drag.dy;
            let grab_column = (drag.start_x / column_w).floor().max(0.) as u16;
            let grab_row = (drag.start_y / row_h).floor().max(0.) as u16;
            let column = place_at(x, column_w, columns);
            let row_at = place_at(y, row_h, rows);
            let rect = Rect {
                column: column
                    .saturating_sub(grab_column.min(from.width - 1))
                    .min(columns.saturating_sub(from.width)),
                row: row_at
                    .saturating_sub(grab_row.min(from.height - 1))
                    .min(rows.saturating_sub(from.height)),
                ..from
            };
            drag_to(s, &moved_target, &id, rect, drag, tx);
        });
    if selected {
        let id = cell.id.clone();
        let resized_target = target.clone();
        boxed = boxed
            .child(
                el().pin(None, Some(4.0), None, None)
                    .w_full()
                    .justify_center()
                    .child(
                        el().w(20.0)
                            .h(3.0)
                            .radius(1.5)
                            .fill(ladder::foreground_alpha(0.4)),
                    ),
            )
            .child(
                el().key(format!("live/resize-{}", cell.id))
                    .pin(None, None, Some(-5.0), Some(-5.0))
                    .size(12.0, 12.0)
                    .radius(3.0)
                    .fill(Color::WHITE)
                    .border_all(2.0, accent)
                    .cursor(Cursor::ResizeNwse)
                    .on_drag(move |s: &mut Luma, drag, tx| {
                        let x = f32::from(from.column + from.width) * column_w - 5.0
                            + drag.start_x
                            + drag.dx;
                        let y = f32::from(from.row + from.height) * row_h - 5.0
                            + drag.start_y
                            + drag.dy;
                        let column = place_at(x, column_w, columns);
                        let row_at = place_at(y, row_h, rows);
                        let rect = Rect {
                            width: (column + 1).saturating_sub(from.column).max(1),
                            height: (row_at + 1).saturating_sub(from.row).max(1),
                            ..from
                        };
                        drag_to(s, &resized_target, &id, rect, drag, tx);
                    })
                    .agent_node(Role::Button, format!("Resize {title}")),
            );
    }
    boxed
        .agent_node(Role::Button, format!("Select {title}"))
        .agent_focused(selected)
}

fn place_at(offset: f32, step: f32, count: u16) -> u16 {
    ((offset / step).floor().max(0.) as u16).min(count.saturating_sub(1))
}

fn drag_to(s: &mut Luma, target: &Target, id: &str, rect: Rect, drag: &rune::Drag, tx: &mut Tx) {
    match drag.phase {
        Phase::Down => {}
        Phase::Move => {
            let same = crate::body(s, target)
                .and_then(|state| state.surface.preview.as_ref())
                .is_some_and(|(at, shown)| at == id && *shown == rect);
            if !same {
                backend::edit_surface(s, target, Edit::Preview(id.to_owned(), rect), tx);
            }
        }
        Phase::Up if drag.cancelled() => {
            if let Some(state) = crate::body_mut(s, target) {
                state.surface.preview = None;
            }
        }
        Phase::Up => backend::edit_surface(s, target, Edit::Drop, tx),
    }
}

type Played<'a> = Option<&'a Target>;

fn face(state: &Perform, cell: &Cell, rect: Rect, live: Played) -> El {
    match &cell.content {
        CellContent::Pattern { pattern_id } => pattern_face(state, cell, pattern_id, rect, live),
        CellContent::Master | CellContent::Fader { .. } => fader_face(state, cell, rect, live),
        CellContent::Tap => tap_face(state, cell, live),
        CellContent::Select | CellContent::Clear => utility_face(state, cell, live),
        CellContent::List { values, .. } => list_face(state, cell, values, rect, live),
        CellContent::Group { group, .. } => group_face(state, cell, group, live),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrangement {
    Pad,
    Stood(usize),
    Laid(usize),
}

pub fn arrange(width: u16, height: u16, count: usize) -> Arrangement {
    if count == 0 || (width, height) == (1, 1) {
        Arrangement::Pad
    } else if height >= width {
        Arrangement::Stood(count.min(2 * usize::from(width)))
    } else {
        Arrangement::Laid(count.min(3 * usize::from(height) - 2))
    }
}

fn plate() -> El {
    dressed(col())
}

fn dressed(base: El) -> El {
    luma_ui::instant_paint(base)
        .w_full()
        .h_full()
        .radius(CELL_RADIUS)
        .clip_rounded(CELL_RADIUS)
        .border_all(1.0, cell_rim())
        .fill(cell_bg())
}

fn glow(state: &Perform, control: Option<&str>, level: f32) -> El {
    let Some(control) = control.map(str::to_owned) else {
        return el()
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(lit_bg().opacity(level));
    };
    let clock = state.ticks.clock.clone();
    canvas_with_live(&state.ticks.rev, move |[w, h], _, shape| {
        let level = clock
            .borrow()
            .level(&control)
            .unwrap_or(level)
            .clamp(0., 1.);
        shape.rect([0., 0., w, h], lit_bg().opacity(level))
    })
    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
}

fn key_face(
    glow: El,
    title: String,
    caption: Option<String>,
    lamp: Option<Lamp>,
    level: f32,
) -> El {
    let dark = level.clamp(0., 1.) > 0.5;
    let mut head = row().items_center().justify_between().gap(6.0).child(
        words(
            title,
            13.,
            fonts::SEMIBOLD,
            if dark {
                lit_ink()
            } else {
                ladder::foreground()
            },
        )
        .shrink()
        .min_w(0.0)
        .truncate(),
    );
    if let Some(lamp) = lamp {
        head = head.child(lamp.render(dark));
    }
    let mut body = col()
        .w_full()
        .h_full()
        .px(9.0)
        .py(6.0)
        .justify_between()
        .child(head);
    if let Some(caption) = caption {
        body = body.child(
            words(
                caption,
                10.5,
                fonts::REGULAR,
                if dark { rgb(0x3A3A3A) } else { caption_ink() },
            )
            .truncate(),
        );
    }
    el().w_full()
        .h_full()
        .radius(CELL_RADIUS)
        .clip_rounded(CELL_RADIUS)
        .child(glow)
        .child(body)
}

#[derive(Clone, Copy)]
enum Lamp {
    Off,
    On,
    Waiting,
    Color(Color),
}

impl Lamp {
    fn render(self, on_light: bool) -> El {
        let lamp = el().w(14.0).h(6.0).radius(2.0);
        let ink = if on_light { lit_ink() } else { rgb(0x8C8C8C) };
        match self {
            Lamp::Off => lamp.border_all(1.0, ink),
            Lamp::On => lamp.fill(if on_light {
                lit_ink()
            } else {
                ladder::foreground()
            }),
            Lamp::Waiting => lamp.border_all(1.0, waiting_amber()),
            Lamp::Color(color) => lamp.fill(color),
        }
    }
}

fn pattern_face(state: &Perform, cell: &Cell, pattern_id: &str, rect: Rect, live: Played) -> El {
    let pattern = state.pattern(pattern_id);
    let title = state.title(cell);
    let parts = state.parts(cell);
    let (pad, controls) = match parts.split_first() {
        Some((pad, controls)) if pad.kind == PartKind::Pad => (Some(pad), controls),
        _ => (None, &parts[..]),
    };
    let level = pad.map_or(0., |pad| state.value(&pad.control, 0.) as f32);
    let look = pad.and_then(|pad| state.look(&pad.control));
    let on = look.is_some_and(|look| look.on);
    let waiting = look.is_some_and(|look| look.waiting);
    let chosen = look.is_some_and(|look| look.selected);
    let effect = state.effect(pattern_id);
    let places = effect
        .filter(|effect| !effect.groups.is_empty())
        .map(|effect| {
            effect
                .groups
                .iter()
                .map(|group| state.group_name(group))
                .collect::<Vec<_>>()
                .join(" + ")
        });
    let below = effect.is_some_and(|effect| effect.below);
    let subtitle = pattern.map(|pattern| {
        let place = places
            .clone()
            .unwrap_or_else(|| state.selection_name(&pattern.selection));
        let how = match pattern.graph.pad().map(|pad| pad.kind) {
            Some(LiveInputKind::Button(press)) if press.mode == PressMode::Flash => " · flash",
            Some(_) => "",
            None => " · always on",
        };
        format!("{place}{how}{}", if below { " · below" } else { "" })
    });
    let arrangement = arrange(rect.width, rect.height, controls.len());
    let latches = pattern.and_then(|pattern| pattern.graph.pad()).is_some_and(
        |pad| !matches!(pad.kind, LiveInputKind::Button(press) if press.mode == PressMode::Flash),
    );
    let lamp = latches.then_some(if waiting {
        Lamp::Waiting
    } else if on || chosen {
        Lamp::On
    } else {
        Lamp::Off
    });
    let glow = glow(state, pad.map(|pad| pad.control.as_str()), level);
    let face = key_face(glow, title.clone(), subtitle, lamp, level);
    let pad_view = match (live, pad) {
        (Some(target), Some(pad)) => {
            let mut view = el()
                .key(format!("live/pad-{}", cell.id))
                .w_full()
                .h_full()
                .child(face);
            if chosen {
                view = view.radius(CELL_RADIUS).border_all(2.0, ladder::accent());
            }
            press(view, &pad.control, PartKind::Pad, target).agent_node(
                Role::Button,
                described(
                    format!("Pad: {title}"),
                    [
                        on.then(|| match &places {
                            Some(places) => format!("on: {places}"),
                            None => "on".into(),
                        }),
                        below.then(|| "below".into()),
                        chosen.then(|| "chosen".into()),
                        waiting.then(|| "waiting".into()),
                    ],
                ),
            )
        }
        _ => el().w_full().h_full().child(face),
    };
    let card = plate();
    match arrangement {
        Arrangement::Pad => card.child(row().grow(1.0).min_h(0.0).child(pad_view)),
        Arrangement::Stood(shown) => {
            let mut stand = row()
                .grow(1.0)
                .min_h(0.0)
                .gap(6.0)
                .padding(8.0)
                .border_t(1.0, cell_rim());
            for part in &controls[..shown] {
                stand = stand.child(stood(state, cell, &title, part, live));
            }
            card.child(row().h_frac(1. / f32::from(rect.height)).child(pad_view))
                .child(stand)
        }
        Arrangement::Laid(shown) => {
            let mut lay = col().gap(4.0).px(10.0).pt(6.0).pb(8.0);
            for part in &controls[..shown] {
                lay = lay.child(laid(state, cell, &title, part, live));
            }
            card.child(row().grow(1.0).min_h(0.0).child(pad_view))
                .child(lay)
        }
    }
}

fn described<const N: usize>(name: String, state: [Option<String>; N]) -> String {
    let state: Vec<String> = state.into_iter().flatten().collect();
    if state.is_empty() {
        name
    } else {
        format!("{name} ({})", state.join(", "))
    }
}

/// The pointer's release, wherever it lands, lets go of the button it pressed.
fn press(element: El, control: &str, kind: PartKind, target: &Target) -> El {
    let (target, control) = (target.clone(), control.to_owned());
    element
        .cursor(Cursor::Pointer)
        .on_drag(move |s: &mut Luma, drag, _| match drag.phase {
            Phase::Down => backend::press_part(s, &target, &control, kind, true),
            Phase::Up => backend::press_part(s, &target, &control, kind, false),
            Phase::Move => {}
        })
}

fn track(state: &Perform, cell: &Cell, name: String, part: &Part, axis: Axis, live: Played) -> El {
    let PartKind::Fader { rest } = part.kind else {
        return el();
    };
    let value = state.value(&part.control, rest) as f32;
    match live {
        Some(target) => {
            let (target, control) = (target.clone(), part.control.clone());
            // The control's name first, so a script can find the fader.
            slider::luma_fader(
                format!("perform-fader-{}-{}", part.control, cell.id),
                value,
                axis,
                move |s: &mut Luma, value, _| backend::set_value(s, &target, &control, value),
            )
            .w_full()
            .h_full()
            .agent_node(Role::Slider, name)
        }
        None => slider::fader_track(value, axis).w_full().h_full(),
    }
}

fn button(state: &Perform, cell: &Cell, name: String, part: &Part, live: Played) -> El {
    let look = state.look(&part.control);
    let on = look.is_some_and(|look| look.on);
    let waiting = look.is_some_and(|look| look.waiting);
    let plate = el()
        .key(format!("live/button-{}-{}", part.control, cell.id))
        .w_full()
        .h_full()
        .items_center()
        .justify_center()
        .radius(radius::CONTROL)
        .border_all(
            1.0,
            if waiting {
                waiting_amber()
            } else if on {
                lit_bg()
            } else {
                cell_rim()
            },
        )
        .fill(if on { lit_bg() } else { cell_bg() })
        .child(
            words(
                part.label.clone(),
                11.,
                fonts::MEDIUM,
                if on {
                    lit_ink()
                } else {
                    ladder::foreground_alpha(0.9)
                },
            )
            .px(4.0)
            .truncate(),
        );
    match live {
        Some(target) => press(plate, &part.control, PartKind::Button, target).agent_node(
            Role::Button,
            described(
                name,
                [
                    on.then(|| "on".to_owned()),
                    waiting.then(|| "waiting".into()),
                ],
            ),
        ),
        None => plate,
    }
}

/// A list sets it, so here it only shows.
fn live_color(state: &Perform, name: String, part: &Part) -> El {
    let rgb = state.color(&part.control);
    let control = part.control.clone();
    let clock = state.ticks.clock.clone();
    canvas_with_live(&state.ticks.rev, move |[w, h], _, shape| {
        shape.rounded_rect(
            [0., 0., w, h],
            radius::CONTROL,
            body::paint(clock.borrow().color(&control)),
        )
    })
    .w_full()
    .h_full()
    .radius(radius::CONTROL)
    .border_all(1.0, glass::hairline(0.12))
    .fill(body::paint(rgb))
    .agent_node(Role::Text, format!("{name} {}", body::hex(rgb)))
}

fn percent(state: &Perform, part: &Part) -> String {
    match part.kind {
        PartKind::Fader { rest } => format!("{:.0}%", state.value(&part.control, rest) * 100.),
        _ => String::new(),
    }
}

fn stood(state: &Perform, cell: &Cell, title: &str, part: &Part, live: Played) -> El {
    let name = format!("{title} {}", part.label);
    let control = match part.kind {
        PartKind::Fader { .. } => track(state, cell, name, part, Axis::Vertical, live),
        PartKind::Color => live_color(state, name, part),
        _ => button(state, cell, name, part, live),
    };
    col()
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .gap(4.0)
        .child(row().grow(1.0).min_h(0.0).child(control))
        .child(
            row()
                .justify_between()
                .gap(4.0)
                .child(
                    words(
                        part.label.clone(),
                        10.5,
                        fonts::REGULAR,
                        ladder::foreground_alpha(0.8),
                    )
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
                )
                .child(
                    text(percent(state, part))
                        .font(fonts::mono(10.5, fonts::REGULAR))
                        .color(ladder::foreground_alpha(0.5)),
                ),
        )
}

fn laid(state: &Perform, cell: &Cell, title: &str, part: &Part, live: Played) -> El {
    let name = format!("{title} {}", part.label);
    let control = match part.kind {
        PartKind::Fader { .. } => track(state, cell, name, part, Axis::Horizontal, live),
        PartKind::Color => live_color(state, name, part),
        _ => button(state, cell, name, part, live),
    };
    row()
        .h(ROW)
        .items_center()
        .gap(8.0)
        .child(
            words(
                part.label.clone(),
                10.5,
                fonts::REGULAR,
                ladder::foreground_alpha(0.8),
            )
            .w(56.0)
            .truncate(),
        )
        .child(row().grow(1.0).h_full().child(control))
        .child(
            text(percent(state, part))
                .font(fonts::mono(10.5, fonts::REGULAR))
                .color(ladder::foreground_alpha(0.5))
                .w(34.0)
                .align(Align::End),
        )
}

fn fader_face(state: &Perform, cell: &Cell, rect: Rect, live: Played) -> El {
    let title = state.title(cell);
    let parts = state.parts(cell);
    let Some(part) = parts.first() else {
        return plate();
    };
    let reading = words(
        percent(state, part),
        12.,
        fonts::MEDIUM,
        ladder::foreground(),
    );
    let title_laid = title.clone();
    let label = words(title.clone(), 11.5, fonts::MEDIUM, ladder::foreground()).truncate();
    // A cell one row high has no room to stand a fader in.
    if rect.height > 1 && rect.height >= rect.width {
        let control = track(state, cell, title, part, Axis::Vertical, live);
        plate()
            .px(4.0)
            .py(6.0)
            .items_center()
            .child(label.w_full().align(Align::Center))
            .child(row().grow(1.0).min_h(0.0).w_full().my(6.0).child(control))
            .child(reading)
    } else {
        let control = track(state, cell, title, part, Axis::Horizontal, live);
        dressed(row())
            .items_center()
            .gap(8.0)
            .px(8.0)
            .child(words(title_laid, 11.5, fonts::MEDIUM, ladder::foreground()))
            .child(row().grow(1.0).shrink().min_w(0.0).h(22.0).child(control))
            .child(reading.w(34.0).align(Align::End))
    }
}

/// How many columns `count` values fill a cell `width` × `height` places
/// in: as many as keep each value near square.
pub fn swatch_columns(width: u16, height: u16, count: usize) -> usize {
    let count = count.max(1);
    let wide = f64::from(width) / f64::from(height.max(1));
    ((count as f64 * wide).sqrt().round() as usize).clamp(1, count)
}

fn value_plate(value: ListValue, chosen: bool) -> (El, String) {
    let plate = row().items_center().justify_center().radius(CELL_RADIUS);
    let ring = |plate: El, rest: Color| match chosen {
        true => plate.border_all(2.0, ladder::foreground()),
        false => plate.border_all(1.0, rest),
    };
    let ink = ladder::foreground_alpha(0.9);
    match value {
        ListValue::Color(rgb) => {
            let color = body::paint(rgb);
            (ring(plate.fill(color), color), body::hex(rgb))
        }
        ListValue::Number(number) => {
            let said = format!("{:.0}%", number * 100.);
            (
                ring(plate.fill(cell_bg()), cell_rim()).child(words(
                    said.clone(),
                    11.,
                    fonts::MEDIUM,
                    ink,
                )),
                said,
            )
        }
        ListValue::Below => (
            ring(plate.fill(cell_bg()), cell_rim()).child(words("Below", 11., fonts::MEDIUM, ink)),
            "below".to_owned(),
        ),
    }
}

fn list_face(state: &Perform, cell: &Cell, values: &[ListValue], rect: Rect, live: Played) -> El {
    let title = state.title(cell);
    let on = state.value_on(cell);
    let parts = state.parts(cell);
    if (rect.width, rect.height) == (1, 1) {
        let Some(next) = parts.last() else {
            return plate();
        };
        let shown = on.or((!values.is_empty()).then_some(0));
        let (value, said) = match shown.and_then(|index| values.get(index)) {
            Some(value) => value_plate(*value, false),
            None => (row(), String::new()),
        };
        let body = col()
            .key(format!("live/next-{}", cell.id))
            .w_full()
            .h_full()
            .padding(10.0)
            .gap(6.0)
            .child(words(title.clone(), 12.5, fonts::SEMIBOLD, ladder::foreground()).truncate())
            .child(value.grow(1.0).min_h(0.0).w_full().child(words(
                "Next",
                11.,
                fonts::MEDIUM,
                ladder::foreground_alpha(0.9),
            )));
        let label = format!("{title} Next, {said}");
        return match live {
            Some(target) => plate().child(
                press(body, &next.control, next.kind, target).agent_node(Role::Button, label),
            ),
            None => plate().child(body.agent_node(Role::Text, label)),
        };
    }
    let along = rect.height == 1;
    let columns = if along {
        values.len().max(1)
    } else {
        swatch_columns(rect.width, rect.height, values.len())
    };
    // A part per value, in order; the list's Next is last.
    let shown = &parts[..values.len().min(parts.len())];
    let value = |index: usize, part: &Part| {
        let chosen = on == Some(index);
        let (plate, said) = value_plate(values[index], chosen);
        let plate = plate
            .key(format!("live/value-{}-{index}", cell.id))
            .grow(1.0)
            .min_w(0.0)
            .h_full();
        let label = format!(
            "{title} {}, {said}{}",
            part.label,
            if chosen { " (on)" } else { "" }
        );
        match live {
            Some(target) => press(plate, &part.control, part.kind, target)
                .agent_node(Role::Button, label)
                .agent_focused(chosen),
            None => plate.agent_node(Role::Text, label),
        }
    };
    let mut grid = col().grow(1.0).min_h(0.0).w_full().gap(GAP);
    for (row_index, chunk) in shown.chunks(columns).enumerate() {
        let mut line = row().grow(1.0).min_h(0.0).gap(GAP);
        for (column, part) in chunk.iter().enumerate() {
            line = line.child(value(row_index * columns + column, part));
        }
        // The last row's empty places keep its values as wide.
        for _ in chunk.len()..columns {
            line = line.child(el().grow(1.0));
        }
        grid = grid.child(line);
    }
    let name = words(title, 11.5, fonts::MEDIUM, caption_ink());
    if along {
        row()
            .w_full()
            .h_full()
            .items_center()
            .gap(10.0)
            .child(name.w(LIST_NAME).max_lines(2))
            .child(grid.h_full())
    } else {
        col()
            .w_full()
            .h_full()
            .gap(4.0)
            .child(name.truncate())
            .child(grid)
    }
}

fn group_face(state: &Perform, cell: &Cell, group: &str, live: Played) -> El {
    let title = state.title(cell);
    let control = luma_lib::controls::perform::cell(&cell.id);
    let look = state.look(&control);
    let (chosen, held) = (
        look.is_some_and(|look| look.on),
        look.is_some_and(|look| look.held),
    );
    let base = state.base(group);
    let lit = if chosen || held { 1. } else { 0. };
    let body = key_face(
        glow(state, None, lit),
        title.clone(),
        Some(
            match (held, chosen) {
                (true, _) => "Held",
                (false, true) => "Chosen",
                (false, false) => "Group",
            }
            .into(),
        ),
        base.map(|rgb| Lamp::Color(body::paint(rgb))),
        lit,
    )
    .key(format!("live/group-{}", cell.id));
    let label = described(
        format!("Group: {title}"),
        [
            chosen.then(|| "chosen".into()),
            held.then(|| "held".into()),
            base.map(body::hex),
        ],
    );
    let body = match live {
        Some(target) => {
            press(body, &control, PartKind::Group, target).agent_node(Role::Button, label)
        }
        None => body,
    };
    plate().child(body)
}

fn utility_face(state: &Perform, cell: &Cell, live: Played) -> El {
    let title = state.title(cell);
    let Some(part) = state.parts(cell).pop() else {
        return plate();
    };
    let lit = state
        .look(&part.control)
        .is_some_and(|look| look.on || look.held);
    let hint = match part.kind {
        PartKind::Select => "Hold, then an effect",
        _ => "Hold for all off",
    };
    let level = if lit { 1. } else { 0. };
    let body = key_face(
        glow(state, None, level),
        title.clone(),
        Some(hint.into()),
        None,
        level,
    )
    .key(format!("live/utility-{}", cell.id));
    let body = match live {
        Some(target) => press(body, &part.control, part.kind, target)
            .agent_node(Role::Button, described(title, [lit.then(|| "on".into())])),
        None => body,
    };
    plate().child(body)
}

fn tap_face(state: &Perform, cell: &Cell, live: Played) -> El {
    let tempo = state.tempo();
    let held = state.pressed.as_deref() == Some(luma_lib::controls::perform::TAP);
    let bar = luma_lib::controls::TAPPED_BEATS_PER_BAR;
    // The bar's first beat, the one a run of taps starts on, is the larger.
    let beats = {
        let clock = state.ticks.clock.clone();
        let count = bar as usize;
        canvas_with_live(&state.ticks.rev, move |[_, h], _, mut shape| {
            let lit = clock.borrow().tap_beat;
            let mut x = 0.;
            for index in 0..count {
                let size = if index == 0 { 7. } else { 5. };
                let ink = if lit == Some(index) {
                    ladder::foreground_alpha(0.95)
                } else {
                    ladder::foreground_alpha(0.22)
                };
                shape = shape.rounded_rect([x, (h - size) / 2., size, size], size / 2., ink);
                x += size + 4.;
            }
            shape
        })
        .w(7. + (bar as f32 - 1.) * 9.)
        .h(7.)
    };
    let readout = match tempo {
        Some((bpm, _)) => format!("{bpm:.1} BPM"),
        None => "No tempo yet".into(),
    };
    let mut body = col()
        .key(format!("live/tap-{}", cell.id))
        .w_full()
        .h_full()
        .px(9.0)
        .py(6.0)
        .justify_between()
        .radius(CELL_RADIUS)
        .child(
            row()
                .items_center()
                .justify_between()
                .child(words("Tap", 13., fonts::SEMIBOLD, ladder::foreground()))
                .child(beats),
        )
        .child(words(readout.clone(), 10.5, fonts::REGULAR, caption_ink()));
    if held {
        body = body.fill(lit_bg().opacity(0.18));
    }
    let body = match live {
        Some(target) => press(
            body,
            luma_lib::controls::perform::TAP,
            PartKind::Tap,
            target,
        )
        .agent_node(Role::Button, format!("Tap pad, {readout}")),
        None => body,
    };
    plate().child(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swatches_fill_a_cell_by_its_shape() {
        for (width, height) in [(1, 1), (2, 1), (1, 3), (4, 2)] {
            for count in 1..=16 {
                let columns = swatch_columns(width, height, count);
                assert!((1..=count).contains(&columns), "{count} in {columns}");
            }
        }
        assert!(
            swatch_columns(4, 1, 8) > swatch_columns(1, 4, 8),
            "a wide cell lays its swatches along"
        );
        assert_eq!(swatch_columns(2, 2, 4), 2, "a square holds a square");
    }

    #[test]
    fn a_cell_shows_as_many_controls_as_its_shape_holds() {
        assert_eq!(
            arrange(1, 1, 3),
            Arrangement::Pad,
            "a single place is its pad"
        );
        assert_eq!(arrange(2, 2, 0), Arrangement::Pad, "nothing to show");
        assert_eq!(arrange(1, 2, 1), Arrangement::Stood(1));
        assert_eq!(
            arrange(1, 3, 5),
            Arrangement::Stood(2),
            "a column holds two"
        );
        assert_eq!(
            arrange(2, 1, 4),
            Arrangement::Laid(1),
            "one row under the pad"
        );
        assert_eq!(arrange(3, 2, 9), Arrangement::Laid(4));
        let shown = |arrangement| match arrangement {
            Arrangement::Pad => 0,
            Arrangement::Stood(n) | Arrangement::Laid(n) => n,
        };
        for height in 1..5u16 {
            for width in 1..5u16 {
                let here = shown(arrange(width, height, 99));
                assert!(shown(arrange(width + 1, height, 99)) >= here);
                assert!(shown(arrange(width, height + 1, 99)) >= here);
            }
        }
    }
}
