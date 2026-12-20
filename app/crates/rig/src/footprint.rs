//! The grid is read like lines of text and takes the page's whole width, so a
//! single-channel fixture is still a cell that can be seen and picked up.
//!
//! Collisions are `universe_occupancy`'s, verbatim — they and out-of-range are
//! facts the allocator computed, not conditions redrawn here. A grid that
//! decided for itself what overlapped would be the second occupancy rule in
//! the codebase.
//!
//! The press remembers *which channel* of the block it landed on, so a run
//! picked up by its middle lands where the pointer is.
//! The drop calls `set_fixture_address` like any other typed address and shows
//! the same refusal, because it is the same door.

use luma_core::Luma;
use luma_lib::models::fixtures::PatchedFixture;
use luma_lib::models::patch::UniverseCell;
use luma_scene::patch::{BlockId, Footprint};
use luma_ui::float;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{fonts, ladder, rpx};
use rune::{
    Color, Cursor, Cx, Drag, El, Phase, Pick, ScrollSpec, Shape, canvas_with, col, el, row, text,
};

use crate::page::{self, Patch, StripTarget};
use crate::table::{block_name, name_of};

/// Channels in a universe.
const CELLS: i64 = 512;
const CELL_GAP: f32 = 1.0;
const GUTTER: f32 = 30.0;

fn grid_key(universe: u16) -> String {
    format!("rig/universe-grid-{universe}")
}

pub(crate) fn universes(page: &Patch, cx: &mut Cx<Luma>) -> El {
    let mut body = col()
        .key("rig/venue-universes")
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .gap(rpx(18.0))
        .px(rpx(12.0))
        .pb(rpx(12.0));
    match (page.load_failed, page.data.as_ref()) {
        (true, _) => {
            body = body.child(luma_ui::plate(
                "Could not read the patch",
                ladder::muted_foreground(),
            ));
        }
        (false, None) => body = body.child(float::empty_row("Reading the patch…")),
        (false, Some(data)) => {
            if data.universes.is_empty() {
                body = body.child(
                    float::empty_row("No universe is patched yet.")
                        .agent_node(Role::Text, "No universe is patched yet."),
                );
            }
            for universe in &data.universes {
                let cells = data.occupancy.get(universe).map_or(&[][..], Vec::as_slice);
                let size = cx.layout_size(&grid_key(*universe));
                body = body.child(section(page, *universe, cells, size));
            }
        }
    }
    body.agent_node(Role::Card, "Patch")
}

fn section(page: &Patch, universe: u16, cells: &[UniverseCell], size: Option<[f32; 2]>) -> El {
    let mut section = col()
        .gap(rpx(6.0))
        .child(
            text(format!("Universe {universe}"))
                .font(fonts::sans(rpx(12.5), fonts::REGULAR))
                .color(ladder::foreground()),
        )
        .child(grid(page, universe, cells, size))
        .children(collision_notes(universe, cells));
    if let Some((_, message)) = page
        .strip_refusal
        .as_ref()
        .filter(|(refused, _)| *refused == universe)
    {
        section = section.child(luma_ui::notice::line(message.clone()));
    }
    section
}

fn channel_at(size: [f32; 2], at: [f32; 2], columns: i64) -> u16 {
    let rows = CELLS / columns;
    let along = at[0] / size[0].max(1.0);
    let down = at[1] / size[1].max(1.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    let (row, column) = (
        ((down * rows as f32).floor() as i64).clamp(0, rows - 1),
        ((along * columns as f32).floor() as i64).clamp(0, columns - 1),
    );
    u16::try_from(row * columns + column + 1).unwrap_or(1)
}

fn pieces(start: i64, channels: i64, columns: i64) -> Vec<(i64, i64, i64)> {
    let last = start + channels - 1;
    (0..CELLS / columns)
        .filter_map(|row| {
            let first = row * columns + 1;
            let from = start.max(first);
            let to = last.min(first + columns - 1);
            (from <= to).then(|| (row, from - first, to - from + 1))
        })
        .collect()
}

fn fills(page: &Patch, universe: u16, cells: &[UniverseCell]) -> Vec<Color> {
    let mut fills: Vec<Color> = vec![ladder::trim(); CELLS as usize];
    let mut paint = |start: i64, channels: i64, colour: Color| {
        for address in start..start + channels {
            if let Some(cell) = usize::try_from(address - 1)
                .ok()
                .and_then(|index| fills.get_mut(index))
            {
                *cell = colour;
            }
        }
    };
    let lifted = page.drag.as_ref().map(|drag| &drag.block);
    for (index, (row, block, at)) in page.blocks_in(universe).into_iter().enumerate() {
        let colour = if lifted == Some(&block) {
            ladder::foreground_alpha(0.12)
        } else if page.selected.contains(&row.id) {
            ladder::foreground_90()
        } else if index % 2 == 0 {
            ladder::hover()
        } else {
            // Two shades down the address order, so two blocks that touch
            // are told apart without a name on every cell.
            ladder::foreground_alpha(0.26)
        };
        paint(at.address().into(), at.channels().into(), colour);
    }
    for (start, end) in collisions(cells) {
        paint(
            i64::from(start),
            i64::from(end - start + 1),
            ladder::danger(),
        );
    }
    // Where the dragged run would land, so the ghost is under the pointer
    // before anything is written.
    if let Some(drag) = &page.drag
        && let Some(held) = page.footprint(&drag.block)
    {
        let (strip, over, colour) = match drag.target {
            StripTarget::Over(Some((strip, over))) => (strip, over, ladder::accent()),
            StripTarget::Pending(strip, over) => (strip, over, ladder::foreground_90()),
            StripTarget::Over(None) => return fills,
        };
        if strip != universe {
            return fills;
        }
        let start = i64::from(over) - i64::from(drag.grabbed_channel);
        paint(start, held.channels().into(), colour);
    }
    fills
}

/// The interactive grid carries its own universe through Rune's hit test.
struct Grid(u16);

fn grid(page: &Patch, universe: u16, cells: &[UniverseCell], size: Option<[f32; 2]>) -> El {
    let fills = fills(page, universe, cells);
    let columns = page.grid_columns();
    let rows = CELLS / columns;
    // The cells are painted, not laid out: 512 squares a universe are a
    // picture, and the runs over them are what a pointer and a script meet.
    let painted = canvas_with(move |[w, h], _| {
        #[allow(clippy::cast_precision_loss)]
        let (cell_w, cell_h) = (w / columns as f32, h / rows as f32);
        let mut shape = Shape::with_capacity(fills.len());
        for (index, colour) in fills.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let (column, row) = (
                (index as i64 % columns) as f32,
                (index as i64 / columns) as f32,
            );
            shape = shape.rounded_rect(
                [
                    column * cell_w,
                    row * cell_h,
                    cell_w - CELL_GAP,
                    cell_h - CELL_GAP,
                ],
                2.0,
                *colour,
            );
        }
        shape
    })
    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));

    let venue = page.venue_id.clone();
    let blocks = page.blocks_in(universe);
    let holders: Vec<(BlockId, Footprint)> = blocks
        .iter()
        .map(|(_, block, at)| (block.clone(), *at))
        .collect();
    #[allow(clippy::cast_precision_loss)]
    let mut cells_area = el()
        .key(grid_key(universe))
        .data(Grid(universe))
        .aspect_ratio(columns as f32 / rows as f32)
        .cursor(Cursor::Grab)
        .child(painted)
        .on_drag(move |s: &mut Luma, drag: &mut Drag, tx| match drag.phase {
            Phase::Down => {
                let address = channel_at([drag.w, drag.h], [drag.x, drag.y], columns);
                let held = holders.iter().find(|(_, at)| at.covers(universe, address));
                if let Some((block, _)) = held {
                    page::grab_strip(s, &venue, block.clone(), universe, address, tx);
                }
            }
            Phase::Up if drag.cancelled() => page::drop_strip(s, venue.clone(), None),
            phase => {
                // Pick the visible cell again on release. A scrolled-out grid
                // can lie behind the table, and a cancelled drag has no drop.
                let [x, y] = drag.window_point();
                let venue = venue.clone();
                tx.element_at_with(
                    x,
                    y,
                    Pick::new().interactive(true),
                    move |s: &mut Luma, hit, tx| {
                        let target = hit.and_then(|hit| {
                            let Grid(strip) = *hit.data::<Grid>()?;
                            let [_, _, w, h] = hit.rect();
                            Some((strip, channel_at([w, h], hit.local(), columns)))
                        });
                        if phase == Phase::Up {
                            page::drop_strip(s, venue, target);
                        } else if !page::drag_strip_to(s, &venue, target) {
                            tx.live_only();
                        }
                    },
                );
            }
        })
        .agent_node(Role::Card, format!("Universe {universe} channels"));
    if let Some(size) = size {
        for (row, block, at) in blocks {
            cells_area = cells_area.children(run(page, row, block.dmx_break, at, size));
        }
    }

    let gutter = col().w(rpx(GUTTER)).children((0..rows).map(|row| {
        el().grow(1.0).items_center().child(
            text((row * columns + 1).to_string())
                .font(fonts::mono(rpx(10.0), fonts::REGULAR))
                .color(ladder::foreground_alpha(0.4)),
        )
    }));
    // The grid's width is its column's stretch, which its aspect ratio
    // turns into its height; the gutter stretches to that.
    row()
        .w_full()
        .child(gutter)
        .child(col().grow(1.0).min_w(0.0).child(cells_area))
}

/// The cells under it are what is drawn; this is what is read and found.
fn run(
    page: &Patch,
    fixture: &PatchedFixture,
    dmx_break: u32,
    at: Footprint,
    [w, h]: [f32; 2],
) -> Vec<El> {
    let name = block_name(fixture, dmx_break);
    let selected = page.selected.contains(&fixture.id);
    let (universe, address, last) = (at.universe(), at.address(), at.last());
    let columns = page.grid_columns();
    let rows = CELLS / columns;
    #[allow(clippy::cast_precision_loss)]
    let (cell_w, cell_h) = (w / columns as f32, h / rows as f32);

    pieces(address.into(), at.channels().into(), columns)
        .into_iter()
        .enumerate()
        .map(|(index, (line, column, width))| {
            #[allow(clippy::cast_precision_loss)]
            let part = row()
                .key(format!("rig/grid-run-{}-{dmx_break}-{line}", fixture.id))
                .absolute(column as f32 * cell_w, line as f32 * cell_h)
                .size(width as f32 * cell_w, cell_h)
                .clip_rounded(0.0)
                .pl(rpx(4.0))
                .pr(CELL_GAP)
                .pb(CELL_GAP)
                .items_center()
                .gap(rpx(3.0));
            if index > 0 {
                return part;
            }
            // A hand-set address carries a dot before its name, so it reads on
            // the grid as it does in the table: Auto patch would move it.
            let mut part = part;
            if fixture.address_pinned {
                part = part.child(
                    el().size(rpx(5.0), rpx(5.0))
                        .radius(rpx(2.5))
                        .fill(ladder::accent()),
                );
            }
            let words = |words: String| {
                text(words)
                    .font(fonts::sans(rpx(10.5), fonts::REGULAR))
                    .color(if selected {
                        ladder::background()
                    } else {
                        ladder::foreground()
                    })
            };
            let part = part.child(words(name_of(fixture)).shrink().min_w(0.0).truncate());
            // A narrow block shortens the name, never its number.
            let part = match fixture.footprint() {
                Some(_) => part,
                None => part.child(words(format!("· {dmx_break}"))),
            };
            part.agent_node(
                Role::Button,
                format!("{name} at {universe}:{address}–{last}"),
            )
            .agent_focused(selected)
        })
        .collect()
}

fn collisions(cells: &[UniverseCell]) -> Vec<(u16, u16)> {
    let mut runs: Vec<(u16, u16)> = Vec::new();
    let mut colliding: Vec<u16> = cells
        .iter()
        .filter(|cell| cell.collision)
        .map(|cell| cell.address)
        .collect();
    colliding.sort_unstable();
    for address in colliding {
        match runs.last_mut() {
            Some((_, end)) if *end + 1 >= address => *end = address,
            _ => runs.push((address, address)),
        }
    }
    runs
}

/// Per run rather than per cell: 512 automation nodes would drown the tree, and
/// "addresses 9 to 16 are claimed twice" is the sentence an operator needs —
/// eight identical ones are not.
///
/// `universe:address`, because `1.5` reads as a number and `1:5` reads as an
/// address — and `1.5–12` reads as neither.
fn collision_notes(universe: u16, cells: &[UniverseCell]) -> Vec<El> {
    collisions(cells)
        .into_iter()
        .map(|(start, end)| {
            let text = if start == end {
                format!("Collision at {universe}:{start}")
            } else {
                format!("Collision at {universe}:{start}–{end}")
            };
            luma_ui::notice::line(text)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_core::library::{Hue, Lasers, Patch as PatchData};
    use luma_lib::models::fixtures::Patch as At;
    use luma_scene::patch::Blocks;

    fn light(id: &str, blocks: &[(u32, [u16; 3])]) -> PatchedFixture {
        let blocks = blocks
            .iter()
            .map(|&(n, [universe, first, channels])| {
                (n, Footprint::new(universe, first, channels).unwrap())
            })
            .collect();
        PatchedFixture {
            id: id.into(),
            uid: None,
            venue_id: "room".into(),
            fixture_number: None,
            multipatch_of: None,
            patch: At::At(Blocks::new(blocks).unwrap()),
            num_channels: 16,
            manufacturer: "Synthetic".into(),
            model: "Probe".into(),
            mode_name: "Wide".into(),
            fixture_path: String::new(),
            label: None,
            address_pinned: false,
            invert_pan: false,
            invert_tilt: false,
        }
    }

    fn page(fixtures: Vec<PatchedFixture>) -> Patch {
        let mut page = Patch::loading("room".into());
        page.data = Some(PatchData {
            fixtures,
            definitions: Default::default(),
            groups: Vec::new(),
            usage: None,
            universes: Vec::new(),
            occupancy: Default::default(),
            routes: Vec::new(),
            lasers: Lasers {
                rig: Default::default(),
                routes: Vec::new(),
                devices: Vec::new(),
                output: None,
            },
            hue: Hue {
                routes: Vec::new(),
                bridges: Vec::new(),
                output: None,
            },
        });
        page
    }

    #[test]
    fn blocks_that_touch_are_told_apart_whichever_light_they_are_of() {
        let page = page(vec![
            light("split", &[(0, [1, 1, 4]), (2, [1, 9, 4]), (3, [2, 1, 4])]),
            light("whole", &[(0, [1, 5, 4])]),
        ]);
        let order: Vec<_> = page
            .blocks_in(1)
            .into_iter()
            .map(|(_, block, _)| block)
            .collect();
        let expected = [("split", 0), ("whole", 0), ("split", 2)];
        assert_eq!(order, expected.map(|(id, n)| BlockId::new(id, n)));
        let fills = fills(&page, 1, &[]);
        assert_ne!(fills[3], fills[4]);
        assert_ne!(fills[7], fills[8]);
    }

    #[test]
    fn a_drag_lifts_one_block_and_offers_its_own_channels() {
        let mut page = page(vec![light("split", &[(0, [1, 1, 10]), (2, [1, 21, 6])])]);
        page.selected.insert("split".into());
        let before = fills(&page, 1, &[]);
        page.drag = Some(page::StripDrag {
            block: BlockId::new("split", 2),
            grabbed_channel: 2,
            target: StripTarget::Over(Some((1, 103))),
        });
        let during = fills(&page, 1, &[]);
        let changed: Vec<usize> = (0..512)
            .filter(|&cell| before[cell] != during[cell])
            .map(|cell| cell + 1)
            .collect();
        let expected: Vec<usize> = (21..=26).chain(101..=106).collect();
        assert_eq!(changed, expected);

        // Leaving the visible grid removes the preview, then returning to
        // the other universe shows only this block at its grabbed offset.
        page.drag.as_mut().unwrap().target = StripTarget::Over(None);
        assert_eq!(fills(&page, 1, &[])[100..106], before[100..106]);
        let empty = fills(&page, 2, &[]);
        page.drag.as_mut().unwrap().target = StripTarget::Over(Some((2, 103)));
        let moved = fills(&page, 2, &[]);
        let changed: Vec<_> = moved
            .iter()
            .zip(&empty)
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(i, _)| i + 1)
            .collect();
        assert_eq!(changed, (101..=106).collect::<Vec<_>>());
    }
}
