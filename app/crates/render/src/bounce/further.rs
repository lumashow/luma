//! Every bounce after the first.
//!
//! The links bring a receiver what each surface sends out, and a surface
//! sends out what lands on it of the frame's own light. What it gets back
//! from the rest of the room it sends out again, and so on, each time less.
//! That sum does not depend on the light, only on the stage, so it is found
//! here once: for each patch, how much more it sends out for each watt a
//! square metre that every other node sends of its own. A frame then adds
//! every bounce in one pass over the patches (`take_further` in
//! `bounce_spread.wgsl`).
//!
//! With `B` what patches send, `D` what they send of direct light and `K` one
//! bounce between them, `B = D + K B`, and what is kept is `K + K² + K³ …`,
//! summed until a bounce adds nothing. It is smooth, since each bounce blurs
//! the one before, so whole groups stand for far patches as in the links.

use std::sync::atomic::AtomicBool;

use glam::Vec3;

use super::bake::{on_threads, pack_tint, unpack_tint, Disc, Group, Link, Patch, NODE_BITS};

/// The most bounces that are summed: past them the whitest room has lost all
/// but a hundredth of its light.
const MOST: usize = 48;
/// A bounce that adds less than this share of what is there is the last.
const DONE: f32 = 0.002;

/// One row a patch of a square table of colours.
struct Table {
    side: usize,
    cells: Vec<Vec3>,
}

impl Table {
    fn row(&self, p: usize) -> &[Vec3] {
        &self.cells[p * self.side..(p + 1) * self.side]
    }
}

/// Each patch's links to nodes, one per node: what its own discs' links to it
/// bring, times what they send on.
fn single(
    discs: &[Disc],
    patches: &[Patch],
    starts: &[u32],
    links: &[Link],
) -> Vec<Vec<(u32, Vec3)>> {
    let first = discs.len() as u32;
    patches
        .iter()
        .map(|patch| {
            let mut out: Vec<(u32, Vec3)> = Vec::new();
            for d in patch.start as usize..(patch.start + patch.count) as usize {
                let share = Vec3::from(discs[d].matte) * discs[d].area / patch.area.max(1e-9);
                for link in &links[starts[d] as usize..starts[d + 1] as usize] {
                    let node = link.node & ((1 << NODE_BITS) - 1);
                    // Between patches a disc sends as its patch does.
                    let node = match node.checked_sub(first) {
                        Some(node) => node,
                        None => discs[node as usize].patch,
                    };
                    out.push((node, share * link.weight * unpack_tint(link.node)));
                }
            }
            out.sort_unstable_by_key(|(node, _)| *node);
            out.dedup_by(|(node, more), (kept, sum)| {
                let same = node == kept;
                if same {
                    *sum += *more;
                }
                same
            });
            out
        })
        .collect()
}

/// `table`'s rows averaged over each group's patches.
fn grouped(table: &Table, patches: &[Patch], groups: &[Group]) -> Table {
    let cells = groups
        .iter()
        .flat_map(|group| {
            let mut mean = vec![Vec3::ZERO; table.side];
            for p in group.start as usize..(group.start + group.count) as usize {
                let share = patches[p].area / group.area.max(1e-9);
                for (sum, cell) in mean.iter_mut().zip(table.row(p)) {
                    *sum += *cell * share;
                }
            }
            mean
        })
        .collect();
    Table {
        side: table.side,
        cells,
    }
}

/// For each patch, the links to what it sends on from every bounce but the
/// first landing: `starts`, one more than the patches, and the links. `error`
/// is how much of a patch's light a group standing for its patches may get
/// wrong. `None` if stopped.
pub(crate) fn links(
    (discs, patches, groups): (&[Disc], &[Patch], &[Group]),
    (starts, links): (&[u32], &[Link]),
    error: f32,
    threads: usize,
    stop: &AtomicBool,
) -> Option<(Vec<u32>, Vec<Link>)> {
    let side = patches.len();
    let one = single(discs, patches, starts, links);
    let mut table = Table {
        side,
        cells: vec![Vec3::ZERO; side * side],
    };
    for _ in 0..MOST {
        let means = grouped(&table, patches, groups);
        // A patch's next row: what each node it sees sends of its own, and
        // of the bounces so far.
        let rows = on_threads(side, threads, stop, |run, (): &mut ()| {
            let mut out = Vec::with_capacity(run.len() * side);
            for p in run {
                let mut row = vec![Vec3::ZERO; side];
                for &(node, weight) in &one[p] {
                    let node = node as usize;
                    let sent = if node < side {
                        row[node] += weight;
                        table.row(node)
                    } else {
                        let group = &groups[node - side];
                        for q in group.start as usize..(group.start + group.count) as usize {
                            row[q] += weight * patches[q].area / group.area.max(1e-9);
                        }
                        means.row(node - side)
                    };
                    for (cell, sent) in row.iter_mut().zip(sent) {
                        *cell += weight * *sent;
                    }
                }
                out.extend(row);
            }
            out
        })?;
        let next: Vec<Vec3> = rows.concat();
        let sum = |cells: &[Vec3]| cells.iter().map(|cell| cell.element_sum()).sum::<f32>();
        let (before, after) = (sum(&table.cells), sum(&next));
        table.cells = next;
        if after - before <= DONE * after {
            break;
        }
    }
    let rows = on_threads(side, threads, stop, |run, (): &mut ()| {
        run.map(|p| gathered(table.row(p), patches, groups, discs.len(), error))
            .collect::<Vec<_>>()
    })?;
    let mut out_starts = vec![0u32];
    let mut out = Vec::new();
    for row in rows.into_iter().flatten() {
        out.extend(row);
        out_starts.push(out.len() as u32);
    }
    Some((out_starts, out))
}

/// One patch's row as links: a group where its patches all send by their
/// size, and patches one by one where they do not. A group with a patch that
/// sends nothing here is never taken whole, however faint: that patch may lie
/// in the sun on the far side of a wall.
fn gathered(
    row: &[Vec3],
    patches: &[Patch],
    groups: &[Group],
    discs: usize,
    error: f32,
) -> Vec<Link> {
    let total: f32 = row.iter().map(|cell| cell.element_sum()).sum();
    let allowed = error * total;
    let mut out = Vec::new();
    let mut link = |node: usize, light: Vec3| {
        if light.max_element() > 0.0 {
            out.push(coloured(node as u32, light));
        }
    };
    for (g, group) in groups.iter().enumerate() {
        let run = group.start as usize..(group.start + group.count) as usize;
        let whole: Vec3 = row[run.clone()].iter().sum();
        let stray: f32 = run
            .clone()
            .map(|p| {
                let even = whole * patches[p].area / group.area.max(1e-9);
                (row[p] - even).abs().element_sum()
            })
            .sum();
        let all_send = row[run.clone()].iter().all(|cell| *cell != Vec3::ZERO);
        if all_send && stray <= allowed {
            link(discs + patches.len() + g, whole);
        } else {
            run.for_each(|p| link(discs + p, row[p]));
        }
    }
    out
}

/// A link that brings `light` of what `node` sends: its colour is packed
/// coarsely, and its weight makes up the difference.
fn coloured(node: u32, light: Vec3) -> Link {
    let most = light.max_element();
    let tint = pack_tint(light / most);
    let kept = unpack_tint(tint).element_sum().max(1e-6);
    Link {
        node: node | tint,
        weight: light.element_sum() / kept,
        size: 0.0,
        dir: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bounce::bake::tests::{baked, room};

    /// In a closed room of one colour, light that starts even stays even and
    /// comes to `1 / (1 − ρ)` of itself: every patch sends on `ρ / (1 − ρ)`.
    #[test]
    fn a_closed_room_holds_every_bounce() {
        for matte in [0.3, 0.5, 0.8] {
            let mut faces = room(Vec3::ZERO, Vec3::new(8.0, 6.0, 4.0));
            faces
                .iter_mut()
                .for_each(|face| face.matte = Vec3::splat(matte));
            let baked = baked(&faces, &[Vec3::new(4.0, 3.0, 2.0)], 0.5);
            let first = baked.discs.len() + 1;
            let sent: Vec<f32> = baked.starts[first..]
                .windows(2)
                .map(|run| {
                    baked.links[run[0] as usize..run[1] as usize]
                        .iter()
                        .map(|link| link.weight * unpack_tint(link.node).x)
                        .sum()
                })
                .collect();
            assert_eq!(sent.len(), baked.patches.len());
            let mean = sent.iter().sum::<f32>() / sent.len() as f32;
            let whole = matte / (1.0 - matte);
            assert!(
                (mean / whole - 1.0).abs() < 0.12,
                "a room of {matte} sends on {mean}, not {whole}"
            );
        }
    }

    /// Light takes the colour of what it bounced off, more each time.
    #[test]
    fn each_bounce_deepens_the_colour() {
        let mut faces = room(Vec3::ZERO, Vec3::new(8.0, 6.0, 4.0));
        let red = Vec3::new(0.8, 0.2, 0.2);
        faces.iter_mut().for_each(|face| face.matte = red);
        let baked = baked(&faces, &[Vec3::new(4.0, 3.0, 2.0)], 0.5);
        let first = baked.starts[baked.discs.len() + 1] as usize;
        let sent: Vec3 = baked.links[first..]
            .iter()
            .map(|link| link.weight * unpack_tint(link.node))
            .sum();
        assert!(sent.x / sent.y > red.x / red.y, "{sent}");
    }

    /// A wall parts every bounce: nothing on one side sends on what the
    /// other side sends, though a group may lie on both.
    #[test]
    fn no_bounce_passes_a_wall() {
        let mut faces = room(Vec3::ZERO, Vec3::new(8.0, 4.0, 3.0));
        faces.extend(room(Vec3::new(8.0, 0.0, 0.0), Vec3::new(16.0, 4.0, 3.0)));
        let baked = baked(&faces, &[Vec3::new(4.0, 2.0, 1.0)], 0.5);
        let (discs, patches) = (baked.discs.len(), baked.patches.len());
        let near = |p: usize| {
            let disc = &baked.discs[baked.patches[p].start as usize];
            disc.pos[0] + disc.normal[0] * 0.1 < 8.0
        };
        for p in 0..patches {
            let run = &baked.starts[discs + 1 + p..];
            for link in &baked.links[run[0] as usize..run[1] as usize] {
                let node = (link.node & ((1 << NODE_BITS) - 1)) as usize - discs;
                let from = match node.checked_sub(patches) {
                    None => node..node + 1,
                    Some(g) => {
                        let group = &baked.groups[g];
                        group.start as usize..(group.start + group.count) as usize
                    }
                };
                for q in from {
                    assert_eq!(near(p), near(q), "light through the wall");
                }
            }
        }
    }
}
