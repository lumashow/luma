//! Position is not a cell: the columns *are* the closed list of what the patch
//! page writes.
//!
//! The edited cell reverts to the stored value the instant the allocator says
//! no, and the sentence it said sits under the row until the next edit on it —
//! so "what did I type" and "what is stored" are never the same pixel telling
//! two stories.

use luma_core::{Event, Luma};
use luma_lib::models::fixtures::PatchedFixture;
use luma_scene::patch::Footprint;
use luma_ui::Borders as _;
use luma_ui::arg::number::DraftedNumber;
use luma_ui::float;
use luma_ui::icons::{IconName, icon};
use luma_ui::menu::ContextMenu;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::Event as FieldEvent;
use luma_ui::{fonts, glass, ladder, rpx};
use rune::{Cursor, DragPayload, El, ScrollSpec, Tx, col, el, row, text};

use crate::page::{self, CellInfo, Column, DraggedFixtures, Patch, plural};

/// Fixed for the numbers so a table of forty rows reads as a column of numbers
/// rather than forty independently-sized cells; flexible for the name.
const W_MODEL: f32 = 132.0;
const W_MODE: f32 = 96.0;
const W_NUMBER: f32 = 56.0;
const W_RANGE: f32 = 72.0;
const ROW_HEIGHT: f32 = 34.0;
const BLOCK_HEIGHT: f32 = 26.0;

/// Below this the patch table scrolls sideways rather than squeezing.
const PATCH_MIN_WIDTH: f32 =
    W_MODE + 2.0 * W_NUMBER + W_RANGE + NAME_MIN_WIDTH + 4.0 * COLUMN_GAP + 2.0 * ROW_INSET;
const NAME_MIN_WIDTH: f32 = 120.0;
const COLUMN_GAP: f32 = 10.0;
const ROW_INSET: f32 = 12.0;

/// The one hairline weight on this page, per the comet table spec: the rule
/// between rows and the rule under the head are the same line, and a table
/// drawn with two weights reads as two tables.
const HAIRLINE: f32 = 0.10;

fn rule() -> [f32; 4] {
    [0.0, 0.0, 1.0, 0.0]
}

/// Clean left-hand fixture inventory beside the Group Pool: no DMX columns,
/// no truncated group pills, and every row drags straight onto a group tile.
pub(crate) fn fixtures_list(page: &Patch) -> El {
    let clear_venue = page.venue_id.clone();
    let add_row = row()
        .key("rig/fixture-add-row")
        .h(rpx(ROW_HEIGHT))
        .px(rpx(ROW_INSET))
        .w_full()
        .items_center()
        .gap(rpx(8.0))
        .border_edges(rule(), glass::hairline(HAIRLINE))
        .cursor(Cursor::Pointer)
        .hover_fill(glass::glass_hover())
        .on_press_tx(|s: &mut Luma, tx| s.emit(Event::OpenStageChooser, tx))
        .child(
            el().size(rpx(18.0), rpx(18.0))
                .items_center()
                .justify_center()
                .child(icon(IconName::Plus, rpx(12.0)).opacity(0.65)),
        )
        .child(
            text("Add fixture")
                .grow(1.0)
                .font(fonts::sans(rpx(12.5), fonts::REGULAR))
                .color(ladder::foreground_alpha(0.75)),
        )
        .child(float::key_hint_text("A", ""))
        .agent_node(Role::Button, "Add fixture");

    let body = match (page.load_failed, page.data.as_ref()) {
        (true, _) => luma_ui::plate("Could not read the fixtures", ladder::muted_foreground()),
        (false, None) => float::empty_row("Loading fixtures…"),
        (false, Some(data)) if data.fixtures.is_empty() => col()
            .key("rig/venue-fixture-rows")
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .child(add_row)
            .child(float::empty_row("No fixtures yet.")),
        (false, Some(_)) => col()
            .key("rig/venue-fixture-rows")
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .scroll(ScrollSpec::default())
            .on_press_tx(move |s: &mut Luma, tx| page::clear_selection(s, &clear_venue, tx))
            .child(add_row)
            .children(
                page.rows()
                    .iter()
                    .map(|fixture| clean_fixture_row(page, fixture)),
            ),
    };

    col()
        .key("rig/venue-fixture-table")
        .w_frac(0.36)
        .min_w(rpx(260.0))
        .max_w(rpx(420.0))
        .h_full()
        .clip_rounded(0.0)
        .child(
            row()
                .h(rpx(34.0))
                .px(rpx(ROW_INSET))
                .items_center()
                .gap(rpx(COLUMN_GAP))
                .border_edges(rule(), glass::hairline(0.08))
                .child(cell_flex().child(float::label("Fixture")))
                .child(cell(W_MODEL).child(float::label("Model"))),
        )
        .child(body)
        .agent_node(Role::Card, "Fixture table")
}

fn clean_fixture_row(page: &Patch, fixture: &PatchedFixture) -> El {
    let name = name_of(fixture);
    let cells = page.fixture_cells(fixture);
    let multi = cells.len() > 1;
    let expanded = multi && page.expanded.contains(&fixture.id);
    let selected = page.selected.contains(&fixture.id);
    let selected_cell_count = page
        .selected_heads
        .iter()
        .filter(|(fid, _)| fid == &fixture.id)
        .count();
    let editing = page
        .editing
        .as_ref()
        .filter(|edit| edit.fixture == fixture.id);
    let row_key = format!("rig/venue-light-{}", fixture.id);

    let drag_label = if selected && page.selected.len() > 1 {
        plural(page.selected.len(), "fixture")
    } else {
        name.clone()
    };

    let venue_pick = page.venue_id.clone();
    let venue_menu = page.venue_id.clone();
    let venue_payload = page.venue_id.clone();
    let venue_start = page.venue_id.clone();
    let venue_end = page.venue_id.clone();
    let id_pick = fixture.id.clone();
    let id_menu = fixture.id.clone();
    let id_payload = fixture.id.clone();

    let mut line = luma_ui::instant_paint(row())
        .key(row_key)
        .h(rpx(ROW_HEIGHT))
        .px(rpx(ROW_INSET))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(rpx(8.0))
        .border_edges(rule(), glass::hairline(HAIRLINE))
        .cursor(Cursor::Grab)
        .fill(if selected {
            glass::card_selected_bg()
        } else if selected_cell_count > 0 {
            glass::wash(0.05)
        } else {
            glass::wash(0.0)
        })
        .on_press_tx(move |s: &mut Luma, tx| {
            let pick = page::pick_of(tx);
            page::pick(s, &venue_pick, id_pick.clone(), pick, tx);
        })
        .on_secondary_press(move |s: &mut Luma, at, tx| {
            page::open_menu(s, &venue_menu, id_menu.clone(), (at.x, at.y), tx);
        })
        .on_drag_payload(move |s: &Luma| {
            let page = crate::rig_ref(s).pages.get(&venue_payload)?;
            let members = if page.selected.contains(&id_payload) && page.selected.len() > 1 {
                page.selected_in_order()
            } else {
                vec![id_payload.clone()]
            };
            Some(DragPayload::new(DraggedFixtures {
                venue_id: venue_payload.clone(),
                members,
            }))
        })
        .drag_preview_label(drag_label)
        .on_payload_drag_start(move |s: &mut Luma, _, _| {
            page::set_dragging_fixtures(s, &venue_start, true);
        })
        .on_payload_drag_end(move |s: &mut Luma, _, _| {
            page::set_dragging_fixtures(s, &venue_end, false);
        });
    if !selected {
        line = line.hover_fill(glass::glass_hover());
    }

    if multi {
        let exp_venue = page.venue_id.clone();
        let exp_id = fixture.id.clone();
        line = line.child(
            el().key(format!("rig/expand-{}", fixture.id))
                .size(rpx(18.0), rpx(18.0))
                .radius(rpx(4.0))
                .items_center()
                .justify_center()
                .cursor(Cursor::Pointer)
                .hover_fill(glass::glass_hover())
                .on_press(move |s: &mut Luma| page::toggle_expand(s, &exp_venue, &exp_id))
                .child(
                    text(if expanded { "▾" } else { "▸" })
                        .font(fonts::sans(rpx(11.0), fonts::REGULAR))
                        .color(ladder::foreground_alpha(0.65)),
                )
                .agent_node(Role::Button, format!("Toggle cells for {name}")),
        );
    } else {
        line = line.child(el().w(rpx(18.0)));
    }

    line = line.child(label_cell(page, fixture, &name, editing));

    if selected_cell_count > 0 && !selected {
        line =
            line.child(float::tag(&format!("{selected_cell_count}/{}", cells.len())).opacity(0.85));
    } else if multi {
        line = line.child(
            text(format!("{} cells", cells.len()))
                .font(fonts::sans(rpx(11.0), fonts::REGULAR))
                .color(ladder::foreground_alpha(0.38)),
        );
    }

    let line = line
        .child(
            cell(W_MODEL).child(
                text(format!("{} {}", fixture.manufacturer, fixture.model).trim())
                    .truncate()
                    .font(fonts::sans(rpx(11.5), fonts::REGULAR))
                    .color(ladder::foreground_alpha(0.52)),
            ),
        )
        .agent_node(Role::Row, name.clone())
        .agent_focused(selected);

    if !expanded {
        return line;
    }

    col()
        .key(format!("rig/fixture-group-wrap-{}", fixture.id))
        .w_full()
        .child(line)
        .child(fixture_cells_panel(page, fixture, &name, &cells))
}

fn fixture_cells_panel(
    page: &Patch,
    fixture: &PatchedFixture,
    fixture_name: &str,
    cells: &[CellInfo],
) -> El {
    // Collect distinct cell kinds (e.g. `RGB`, `White`) in order of appearance.
    let mut kinds: Vec<(String, Vec<i64>)> = Vec::new();
    for cell in cells {
        if let Some((_, indices)) = kinds.iter_mut().find(|(k, _)| k == &cell.kind) {
            indices.push(cell.index);
        } else {
            kinds.push((cell.kind.clone(), vec![cell.index]));
        }
    }

    let mut panel = col()
        .w_full()
        .pl(rpx(28.0))
        .pr(rpx(ROW_INSET))
        .py(rpx(4.0))
        .gap(rpx(2.0))
        .fill(glass::wash(0.018))
        .border_edges(rule(), glass::hairline(HAIRLINE));

    if kinds.len() > 1 {
        let mut chips = row()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap(rpx(6.0))
            .pb(rpx(4.0));
        for (kind, indices) in &kinds {
            let active = indices
                .iter()
                .all(|&h| page.selected_heads.contains(&(fixture.id.clone(), h)));
            let label = format!("All {kind} ({})", indices.len());
            let venue_pick = page.venue_id.clone();
            let venue_payload = page.venue_id.clone();
            let venue_start = page.venue_id.clone();
            let venue_end = page.venue_id.clone();
            let fid_pick = fixture.id.clone();
            let fid_payload = fixture.id.clone();
            let pick_indices = indices.clone();
            let payload_indices = indices.clone();
            let preview = format!("{fixture_name} · {kind} ({})", indices.len());
            chips = chips.child(
                row()
                    .key(format!("rig/cell-kind-{}-{kind}", fixture.id))
                    .h(rpx(22.0))
                    .px(rpx(8.0))
                    .items_center()
                    .radius(rpx(luma_ui::radius::CHIP))
                    .fill(if active {
                        glass::card_selected_bg()
                    } else {
                        glass::wash(0.05)
                    })
                    .border_all(
                        1.0,
                        if active {
                            ladder::foreground_alpha(0.28)
                        } else {
                            glass::hairline(0.14)
                        },
                    )
                    .cursor(Cursor::Grab)
                    .hover_fill(glass::glass_hover())
                    .on_press_tx(move |s: &mut Luma, tx| {
                        let mods = tx.mods();
                        let extend = mods.primary() || mods.shift;
                        page::pick_heads_batch(
                            s,
                            &venue_pick,
                            fid_pick.clone(),
                            pick_indices.clone(),
                            extend,
                            tx,
                        );
                    })
                    .on_drag_payload(move |_: &Luma| {
                        let members = payload_indices
                            .iter()
                            .map(|h| format!("{fid_payload}:{h}"))
                            .collect();
                        Some(DragPayload::new(DraggedFixtures {
                            venue_id: venue_payload.clone(),
                            members,
                        }))
                    })
                    .drag_preview_label(preview)
                    .on_payload_drag_start(move |s: &mut Luma, _, _| {
                        page::set_dragging_fixtures(s, &venue_start, true);
                    })
                    .on_payload_drag_end(move |s: &mut Luma, _, _| {
                        page::set_dragging_fixtures(s, &venue_end, false);
                    })
                    .child(
                        text(label.clone())
                            .font(fonts::sans(rpx(11.0), fonts::REGULAR))
                            .color(ladder::foreground_alpha(0.85)),
                    )
                    .agent_node(Role::Button, label),
            );
        }
        panel = panel.child(chips);
    }

    for cell in cells {
        let head_index = cell.index;
        let selected = page.selected.contains(&fixture.id)
            || page
                .selected_heads
                .contains(&(fixture.id.clone(), head_index));
        let venue_pick = page.venue_id.clone();
        let venue_payload = page.venue_id.clone();
        let venue_start = page.venue_id.clone();
        let venue_end = page.venue_id.clone();
        let fid_pick = fixture.id.clone();
        let fid_payload = fixture.id.clone();

        let drag_label = if selected && page.selected_heads.len() > 1 {
            plural(page.selected_heads.len(), "cell")
        } else {
            format!("{fixture_name} · {}", cell.label)
        };

        let mut cell_row = luma_ui::instant_paint(row())
            .key(format!("rig/cell-{}-{head_index}", fixture.id))
            .h(rpx(26.0))
            .px(rpx(8.0))
            .w_full()
            .items_center()
            .gap(rpx(8.0))
            .radius(rpx(5.0))
            .cursor(Cursor::Grab)
            .fill(if selected {
                glass::card_selected_bg()
            } else {
                glass::wash(0.0)
            })
            .on_press_tx(move |s: &mut Luma, tx| {
                let pick = page::pick_of(tx);
                page::pick_head(s, &venue_pick, fid_pick.clone(), head_index, pick, tx);
            })
            .on_drag_payload(move |s: &Luma| {
                let page = crate::rig_ref(s).pages.get(&venue_payload)?;
                let key = (fid_payload.clone(), head_index);
                let members = if page.selected_heads.contains(&key) && page.selected_heads.len() > 1
                {
                    page.selected_member_specs()
                } else {
                    vec![format!("{fid_payload}:{head_index}")]
                };
                Some(DragPayload::new(DraggedFixtures {
                    venue_id: venue_payload.clone(),
                    members,
                }))
            })
            .drag_preview_label(drag_label)
            .on_payload_drag_start(move |s: &mut Luma, _, _| {
                page::set_dragging_fixtures(s, &venue_start, true);
            })
            .on_payload_drag_end(move |s: &mut Luma, _, _| {
                page::set_dragging_fixtures(s, &venue_end, false);
            });
        if !selected {
            cell_row = cell_row.hover_fill(glass::glass_hover());
        }
        panel = panel.child(
            cell_row
                .child(
                    text(cell.label.clone())
                        .grow(1.0)
                        .font(fonts::sans(rpx(12.0), fonts::REGULAR))
                        .color(ladder::foreground_alpha(0.85)),
                )
                .child(
                    text(format!("#{}", head_index + 1))
                        .font(fonts::mono(rpx(10.5), fonts::REGULAR))
                        .color(ladder::foreground_alpha(0.35)),
                )
                .agent_node(Role::Row, format!("{fixture_name} {}", cell.label))
                .agent_focused(selected),
        );
    }

    panel
}

/// DMX address & mode table shown under the visual channel map on the Patch tab.
pub(crate) fn patch_table(page: &Patch) -> El {
    let body = match (page.load_failed, page.data.as_ref()) {
        (true, _) => luma_ui::plate("Could not read the fixtures", ladder::muted_foreground()),
        (false, None) => float::empty_row("Loading fixtures…"),
        (false, Some(data)) if data.fixtures.is_empty() => float::empty_row("No fixtures yet."),
        (false, Some(_)) => patch_rows(page),
    };
    row()
        .key("rig/venue-patch-table")
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .scroll_x()
        .child(
            col()
                .grow(1.0)
                .min_w(rpx(PATCH_MIN_WIDTH))
                .h_full()
                .child(patch_head())
                .child(body),
        )
        .agent_node(Role::Card, "Patch table")
}

/// Frameless: one hairline under the row and nothing around the cells, per the
/// comet table spec — no header fill, no outer box, no radius.
fn patch_head() -> El {
    row()
        .h(rpx(30.0))
        .px(rpx(ROW_INSET))
        .min_w(rpx(PATCH_MIN_WIDTH))
        .items_center()
        .gap(rpx(COLUMN_GAP))
        .border_edges(rule(), glass::hairline(HAIRLINE))
        .child(cell_flex().child(float::label("Fixture")))
        .child(cell(W_MODE).child(float::label("Mode")))
        .child(cell(W_NUMBER).child(float::label("Universe")))
        .child(cell(W_NUMBER).child(float::label("Address")))
        .child(cell(W_RANGE).child(float::label("Channels")))
}

fn cell(width: f32) -> El {
    row().w(rpx(width)).items_center().clip_rounded(0.0)
}

fn cell_flex() -> El {
    row()
        .grow(1.0)
        .min_w(rpx(NAME_MIN_WIDTH))
        .items_center()
        .clip_rounded(0.0)
}

fn patch_rows(page: &Patch) -> El {
    let dmx: Vec<&PatchedFixture> = page.dmx().collect();
    if dmx.is_empty() {
        return float::empty_row("No DMX fixtures in this venue.");
    }
    col()
        .key("rig/venue-patch-rows")
        .grow(1.0)
        .min_h(0.0)
        .min_w(rpx(PATCH_MIN_WIDTH))
        .scroll(ScrollSpec::default())
        .children(dmx.into_iter().map(|row| patch_row(page, row)))
}

pub(crate) fn name_of(row: &PatchedFixture) -> String {
    row.label.clone().unwrap_or_else(|| row.model.clone())
}

/// A light whose whole mode is at one address goes by its own name. A break
/// has its stored number, from zero, as refusals and the agent give it.
pub(crate) fn block_name(row: &PatchedFixture, dmx_break: u32) -> String {
    if row.footprint().is_some() {
        name_of(row)
    } else {
        format!("{} break {dmx_break}", name_of(row))
    }
}

fn patch_line(height: f32) -> El {
    row()
        .h(rpx(height))
        .px(rpx(ROW_INSET))
        .min_w(rpx(PATCH_MIN_WIDTH))
        .items_center()
        .gap(rpx(COLUMN_GAP))
}

/// A line's last three cells: where one block of the fixture is.
fn address_cells(
    page: &Patch,
    fixture: &PatchedFixture,
    (dmx_break, at): (u32, Footprint),
    editing: Option<&page::Editing>,
) -> [El; 3] {
    let name = block_name(fixture, dmx_break);
    let number = |column, value| number_cell(page, fixture, &name, column, value, editing);
    let range = format!("{}–{}", at.address(), at.last());
    [
        number(Column::Universe(dmx_break), at.universe()),
        number(Column::Address(dmx_break), at.address()),
        reading(W_RANGE, range.clone()).agent_node(Role::Text, format!("{name} range = {range}")),
    ]
}

fn patch_row(page: &Patch, fixture: &PatchedFixture) -> El {
    let name = name_of(fixture);
    let selected = page.selected.contains(&fixture.id);
    let editing = page
        .editing
        .as_ref()
        .filter(|edit| edit.fixture == fixture.id);

    let venue_pick = page.venue_id.clone();
    let venue_menu = page.venue_id.clone();
    let id_pick = fixture.id.clone();
    let id_menu = fixture.id.clone();

    let line = patch_line(ROW_HEIGHT)
        .child(label_cell(page, fixture, &name, editing))
        .child(mode_cell(page, fixture, &name));
    let blocks = fixture.patch.blocks();
    let content = if let Some(at) = fixture.footprint() {
        line.children(address_cells(page, fixture, (0, at), editing))
    } else if blocks.is_empty() {
        line.child(reading(W_NUMBER, "–".into()))
            .child(reading(W_NUMBER, "–".into()))
            .child(
                reading(W_RANGE, "–".into())
                    .agent_node(Role::Text, format!("{name} has no DMX address")),
            )
    } else {
        // One row to select and pin, with a line for each of its addresses.
        col()
            .pb(rpx(4.0))
            .child(
                line.child(
                    cell(2.0 * W_NUMBER + W_RANGE + 2.0 * COLUMN_GAP)
                        .child(quiet(plural(blocks.len(), "break"))),
                ),
            )
            .children(blocks.iter().map(|block| {
                let number = quiet(format!("Break {}", block.0));
                patch_line(BLOCK_HEIGHT)
                    .child(cell_flex().pl(rpx(ROW_INSET)).child(number))
                    .child(cell(W_MODE))
                    .children(address_cells(page, fixture, *block, editing))
            }))
    };
    let mut line = luma_ui::instant_paint(content)
        .key(format!("rig/patch-light-{}", fixture.id))
        .min_w(rpx(PATCH_MIN_WIDTH))
        .border_edges(rule(), glass::hairline(HAIRLINE))
        .fill(if selected {
            glass::card_selected_bg()
        } else {
            glass::wash(0.0)
        })
        .on_press_tx(move |s: &mut Luma, tx| {
            let pick = page::pick_of(tx);
            page::pick(s, &venue_pick, id_pick.clone(), pick, tx);
        })
        .on_secondary_press(move |s: &mut Luma, at, tx| {
            page::open_menu(s, &venue_menu, id_menu.clone(), (at.x, at.y), tx);
        });
    if !selected {
        line = line.hover_fill(glass::glass_hover());
    }
    let line = line
        .agent_node(Role::Row, name.clone())
        .agent_focused(selected);

    match page.refusal.as_ref().filter(|r| r.fixture == fixture.id) {
        None => line,
        Some(refusal) => col().child(line).child(
            el().px(rpx(ROW_INSET))
                .py(rpx(6.0))
                .child(luma_ui::notice::line(refusal.message.clone())),
        ),
    }
}

/// Mono, because a column of addresses is a column of numbers
/// and they have to line up; everything else on this page is sans.
fn reading(width: f32, words: String) -> El {
    cell(width).child(
        text(words)
            .font(fonts::mono(rpx(12.0), fonts::REGULAR))
            .color(ladder::foreground_alpha(0.85)),
    )
}

fn quiet(words: String) -> El {
    text(words)
        .font(fonts::sans(rpx(11.5), fonts::REGULAR))
        .color(ladder::foreground_alpha(0.52))
}

fn field(page: &Patch, fixture: &PatchedFixture, column: Column) -> El {
    let venue = page.venue_id.clone();
    let id = fixture.id.clone();
    let lens_venue = page.venue_id.clone();
    page.field
        .view(move |s: &mut Luma| field_of(s, &lens_venue))
        .key(page::cell_key(&fixture.id, column))
        .on_event(move |s: &mut Luma, event, _: &mut Tx| match event {
            FieldEvent::Submitted | FieldEvent::Blurred => page::commit_cell(s, &venue, &id),
            _ => {}
        })
        .build()
}

/// A field's lens outlives its page only between a close and the next
/// frame; the spare takes what it says then.
fn number_of<'a>(s: &'a mut Luma, venue: &str) -> &'a mut DraftedNumber {
    let rig = crate::rig(s);
    match rig
        .pages
        .get_mut(venue)
        .and_then(|page| page.number.as_mut())
    {
        Some(number) => number,
        None => rig
            .spare_number
            .get_or_insert_with(|| DraftedNumber::new("", 0.0, 0.0, 0.0, 0.0)),
    }
}

pub(crate) fn field_of<'a>(s: &'a mut Luma, venue: &str) -> &'a mut luma_ui::text_input::TextInput {
    let rig = crate::rig(s);
    if rig.pages.contains_key(venue) {
        &mut rig.pages.get_mut(venue).expect("checked above").field
    } else {
        &mut rig.spare
    }
}

fn label_cell(
    page: &Patch,
    fixture: &PatchedFixture,
    name: &str,
    editing: Option<&page::Editing>,
) -> El {
    if editing.is_some_and(|edit| edit.column == Column::Label) {
        return cell_flex()
            .child(
                luma_ui::field()
                    .w_full()
                    .child(field(page, fixture, Column::Label)),
            )
            .agent_node(Role::Input, format!("{name} label = {name}"));
    }
    let sole = page.selected.len() == 1 && page.selected.contains(&fixture.id);
    let mut label = cell_flex()
        .key(format!("rig/patch-label-{}", fixture.id))
        .child(
            text(name.to_string())
                .truncate()
                .font(fonts::sans(rpx(13.0), fonts::REGULAR))
                .color(if fixture.address_pinned {
                    ladder::accent()
                } else {
                    ladder::foreground()
                }),
        );
    // A name that opened under every click would make a row impossible to
    // pick up by its widest cell.
    if sole {
        let venue = page.venue_id.clone();
        let id = fixture.id.clone();
        label = label.on_press_tx(move |s: &mut Luma, tx| {
            let mods = tx.mods();
            if mods.shift || mods.primary() {
                let pick = page::pick_of(tx);
                return page::pick(s, &venue, id.clone(), pick, tx);
            }
            page::edit_cell(s, &venue, &id, Column::Label, tx);
        });
    }
    label.agent_node(Role::Text, format!("{name} label = {name}"))
}

fn number_cell(
    page: &Patch,
    fixture: &PatchedFixture,
    name: &str,
    column: Column,
    value: u16,
    editing: Option<&page::Editing>,
) -> El {
    let word = match column {
        Column::Universe(_) => "universe",
        _ => "address",
    };
    if let Some(number) = page
        .number
        .as_ref()
        .filter(|_| editing.is_some_and(|edit| edit.column == column))
    {
        let (venue, id) = (page.venue_id.clone(), fixture.id.clone());
        let lens_venue = page.venue_id.clone();
        return cell(W_NUMBER + 8.0).child(
            number
                .view(move |s: &mut Luma| number_of(s, &lens_venue))
                .on_commit(move |s: &mut Luma, value, _| {
                    page::commit_number(s, &venue, &id, column, value);
                })
                .build(),
        );
    }
    let venue = page.venue_id.clone();
    let id = fixture.id.clone();
    let pinned = fixture.address_pinned && matches!(column, Column::Address(_));
    cell(W_NUMBER)
        .key(page::cell_key(&fixture.id, column))
        .child(
            text(value.to_string())
                .font(fonts::mono(rpx(12.0), fonts::REGULAR))
                .color(if pinned {
                    ladder::accent()
                } else {
                    ladder::foreground_alpha(0.85)
                }),
        )
        .on_press_tx(move |s: &mut Luma, tx| page::edit_cell(s, &venue, &id, column, tx))
        .agent_node(Role::Text, format!("{name} {word} = {value}"))
}

fn mode_text(page: &Patch, fixture: &PatchedFixture) -> String {
    if page.supported(fixture) {
        fixture.mode_name.clone()
    } else {
        format!("{} · unsupported", fixture.mode_name)
    }
}

fn mode_cell(page: &Patch, fixture: &PatchedFixture, name: &str) -> El {
    let venue = page.venue_id.clone();
    let id = fixture.id.clone();
    let mode = mode_text(page, fixture);
    cell(W_MODE)
        .key(format!("rig/patch-mode-{}", fixture.id))
        .child(
            text(mode.clone())
                .truncate()
                .font(fonts::sans(rpx(12.0), fonts::REGULAR))
                .color(if page.supported(fixture) {
                    ladder::foreground_alpha(0.85)
                } else {
                    ladder::danger()
                }),
        )
        .on_press_tx(move |s: &mut Luma, tx| {
            let at = tx
                .press_point()
                .map_or((0.0, 0.0), |p| (p.window_x, p.window_y));
            page::open_mode_menu(s, &venue, id.clone(), at, tx);
        })
        .agent_node(Role::Select, format!("{name} mode = {mode}"))
}

/// The menu acts on the *selection*, which the right-click already made
/// contain this row.
pub(crate) fn row_menu(page: &Patch, fixture: &str, at: (f32, f32)) -> El {
    let count = page.selected.len().max(1);
    let pinned = page.row(fixture).is_some_and(|row| row.address_pinned);
    // A pin is on an address, so a light with none has nothing to pin.
    let pin_ids: Vec<String> = page
        .selected_in_order()
        .into_iter()
        .filter(|id| {
            let row = page.row(id);
            row.is_some_and(|row| !row.patch.blocks().is_empty())
        })
        .collect();
    let (pin_venue, cut_venue, closed_venue) = (
        page.venue_id.clone(),
        page.venue_id.clone(),
        page.venue_id.clone(),
    );
    let mut menu = ContextMenu::<Luma>::new("rig/patch-row-menu", at);
    if !pin_ids.is_empty() {
        menu = menu
            .item(
                if pinned {
                    "Unpin address"
                } else {
                    "Pin address"
                },
                move |s: &mut Luma, _| {
                    for id in &pin_ids {
                        page::set_pin(s, pin_venue.clone(), id.clone(), !pinned);
                    }
                },
            )
            .separator();
    }
    menu.destructive(
        if count == 1 {
            "Remove fixture".to_string()
        } else {
            format!("Remove {count} fixtures")
        },
        move |s: &mut Luma, _| page::remove_selection(s, cut_venue.clone()),
    )
    .render(move |s: &mut Luma, _| page::close_menus(s, &closed_venue))
}

pub(crate) fn mode_menu(page: &Patch, fixture: &str, at: (f32, f32)) -> El {
    let Some(row) = page.row(fixture) else {
        return el();
    };
    let mut menu = ContextMenu::<Luma>::new("rig/patch-mode-menu", at);
    for (mode, channels, supported) in page.modes(row) {
        let venue = page.venue_id.clone();
        let id = row.id.clone();
        let label = if supported {
            format!("{mode} · {channels} ch")
        } else {
            format!("{mode} · {channels} ch · unsupported")
        };
        // Asked without permission to move: a mode whose width no longer
        // fits comes back refused, and the refusal is the question put to
        // the operator.
        menu = menu.item(label, move |s: &mut Luma, _| {
            page::set_mode(s, venue.clone(), id.clone(), mode.clone(), false);
        });
    }
    let closed_venue = page.venue_id.clone();
    menu.render(move |s: &mut Luma, _| page::close_menus(s, &closed_venue))
}
