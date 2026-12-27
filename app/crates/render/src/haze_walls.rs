//! What the simulated haze (`haze_sim.rs`) cannot pass: the venue's
//! geometry on the air's grid, and which of the air is in the room.
//!
//! Each air cell has three faces of its own, toward −x, −y and −z, and a face
//! is open to the share of straight lines between the two cells' middles that
//! meet no surface ([`crate::glow_occupancy::Solid::openness`]). So a wall
//! thinner than a cell closes the one face it lies nearest, and a truss
//! closes none.
//!
//! The room is the space a building closes in. Air that the open air reaches
//! only by an opening narrower than [`DOORWAY_M`] is inside: doors and windows
//! do not make a room part of the street, and an open side does. Of several
//! enclosed spaces the room is the one the fixtures hang in.

use glam::{IVec3, Mat4, UVec3, Vec3};
use luma_scene::mesh::MeshData;

use crate::frame::Frame;
use crate::glow_occupancy::Solid;
use crate::haze_sim::Grid;

/// An opening this wide or narrower does not join a room to the open air.
const DOORWAY_M: f32 = 2.5;
/// A face less open than this is a wall: a gap a surface's edge leaves in a
/// cell is not a way through.
const CLOSED: f32 = 0.25;
/// The smallest space that is a room where no fixture says so, cubic metres.
const ROOM_M3: f32 = 100.0;

/// The room, whose haze the house keeps at the Haze control's.
pub(crate) const ROOM: u32 = 1 << 24;
/// The open air round a building.
pub(crate) const OUTSIDE: u32 = 1 << 25;
/// Open air at the grid's edge, where the pressure is the weather's.
const EDGE: u32 = 1 << 26;
/// A closed face is within a cell: a trace here must not pass it.
const NEAR: u32 = 1 << 27;

const STEPS: [IVec3; 3] = [IVec3::X, IVec3::Y, IVec3::Z];

#[derive(Debug, PartialEq)]
pub(crate) struct Walls {
    /// Every level of the pressure solve's grid, the finest first: how open
    /// each cell's −x, −y and −z faces are in the low three bytes, and the
    /// flags above.
    pub cells: Vec<u32>,
    /// Air cells in the room.
    pub room: u32,
    /// Whether a building closes the room in, and open air is round it.
    pub enclosed: bool,
    /// Where the house air comes in, low at the back, and goes out, in the
    /// roof: two of each.
    pub vents: [Vec3; 4],
}

struct Cells {
    dims: IVec3,
    /// How open each cell's −x, −y and −z faces are.
    faces: Vec<[f32; 3]>,
}

impl Cells {
    fn index(&self, c: IVec3) -> usize {
        ((c.z * self.dims.y + c.y) * self.dims.x + c.x) as usize
    }

    fn coord(&self, i: usize) -> IVec3 {
        let (i, d) = (i as i32, self.dims);
        IVec3::new(i % d.x, (i / d.x) % d.y, i / (d.x * d.y))
    }

    fn holds(&self, c: IVec3) -> bool {
        c.cmpge(IVec3::ZERO).all() && c.cmplt(self.dims).all()
    }

    /// The cells next to `i` and how open the face to each is.
    fn beside(&self, i: usize) -> impl Iterator<Item = (usize, f32)> + '_ {
        let c = self.coord(i);
        (0..3).flat_map(move |axis| {
            let (low, high) = (c - STEPS[axis], c + STEPS[axis]);
            let low = self
                .holds(low)
                .then(|| (self.index(low), self.faces[i][axis]));
            let high = self.holds(high).then(|| {
                let j = self.index(high);
                (j, self.faces[j][axis])
            });
            low.into_iter().chain(high)
        })
    }

    fn on_edge(&self, i: usize) -> bool {
        let c = self.coord(i);
        c.x == 0 || c.y == 0 || c.cmpeq(self.dims - 1).any()
    }

    /// `from` and every cell it reaches within `steps` through open faces
    /// into cells `into` allows.
    fn reach(&self, from: Vec<usize>, steps: usize, into: impl Fn(usize) -> bool) -> Vec<bool> {
        let mut reached = vec![false; self.faces.len()];
        for &i in &from {
            reached[i] = true;
        }
        let mut front = from;
        for _ in 0..steps {
            let mut next = Vec::new();
            for i in front {
                for (j, open) in self.beside(i) {
                    if open > 0.0 && !reached[j] && into(j) {
                        reached[j] = true;
                        next.push(j);
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            front = next;
        }
        reached
    }

    /// The open air: what is reached from the grid's edge by ways wider than
    /// a doorway.
    fn outside(&self, cell_m: f32) -> Vec<bool> {
        let n = self.faces.len();
        // Within half a doorway of a wall no way wider than one leads.
        let half = (0.5 * DOORWAY_M / cell_m).round().max(1.0) as usize;
        let mut tight = vec![false; n];
        let mut front: Vec<usize> = (0..n)
            .filter(|&i| self.beside(i).any(|(_, open)| open <= 0.0))
            .collect();
        for step in 0..half {
            for &i in &front {
                tight[i] = true;
            }
            if step + 1 < half {
                let next: Vec<usize> = front
                    .iter()
                    .flat_map(|&i| self.beside(i).map(|(j, _)| j))
                    .filter(|&j| !std::mem::replace(&mut tight[j], true))
                    .collect();
                front = next;
            }
        }
        let edge = (0..n).filter(|&i| self.on_edge(i) && !tight[i]).collect();
        let wide = self.reach(edge, usize::MAX, |i| !tight[i]);
        // And back into the corners a wide way does not fit.
        let from = (0..n).filter(|&i| wide[i]).collect();
        self.reach(from, half, |_| true)
    }
}

/// What the walls are found from, taken off a frame.
pub(crate) struct Input {
    grid: Grid,
    solids: Vec<(MeshData, Mat4)>,
    /// Where the fixtures are.
    hung: Vec<Vec3>,
    boxed: bool,
}

impl Input {
    pub(crate) fn of(frame: &Frame, grid: Grid) -> Self {
        Self {
            grid,
            solids: obstacles(frame)
                .map(|draw| (frame.meshes[draw.mesh].clone(), draw.model))
                .collect(),
            hung: frame
                .draws
                .iter()
                .filter(|draw| crate::frame::is_luminaire(frame, draw))
                .map(|draw| draw.model.transform_point3(Vec3::ZERO))
                .collect(),
            boxed: frame.walls.is_some(),
        }
    }
}

impl Walls {
    /// A tenth of a second for a big venue at High.
    pub(crate) fn find(input: &Input) -> Self {
        let grid = &input.grid;
        let size = grid.air.to_array();
        let mut solid = Solid::over((grid.lo, grid.hi()), size);
        for (mesh, model) in &input.solids {
            solid.mark_mesh(mesh, model);
        }
        let mut faces = solid.openness(size);
        for face in faces.iter_mut().flatten() {
            if *face < CLOSED {
                *face = 0.0;
            }
        }
        Self::build(grid, faces, &input.hung, input.boxed)
    }

    /// Nothing in the way: the whole grid is one room.
    pub(crate) fn none(grid: &Grid) -> Self {
        let faces = Solid::clear(grid.air.to_array());
        Self::build(grid, faces, &[], true)
    }

    /// `boxed`: the grid's own edges are the room's walls.
    fn build(grid: &Grid, faces: Vec<[f32; 3]>, hung: &[Vec3], boxed: bool) -> Self {
        let cells = Cells {
            dims: grid.air.as_ivec3(),
            faces,
        };
        let n = cells.faces.len();
        let volume = |count: usize| count as f32 * grid.cell.powi(3);
        let outside = if boxed {
            vec![false; n]
        } else {
            cells.outside(grid.cell)
        };
        let shut = |i: usize| cells.beside(i).all(|(_, open)| open <= 0.0);
        let mut room: Option<(usize, Vec<usize>)> = None;
        if !boxed {
            let mut seen = outside.clone();
            for i in 0..n {
                if seen[i] || shut(i) {
                    continue;
                }
                seen[i] = true;
                let mut space = vec![i];
                let mut at = 0;
                while at < space.len() {
                    for (j, open) in cells.beside(space[at]) {
                        if open > 0.0 && !std::mem::replace(&mut seen[j], true) {
                            space.push(j);
                        }
                    }
                    at += 1;
                }
                let mut in_it = vec![false; if hung.is_empty() { 0 } else { n }];
                if !hung.is_empty() {
                    for &j in &space {
                        in_it[j] = true;
                    }
                }
                let hangs = |at: &&Vec3| {
                    let c = ((**at - grid.lo) / grid.cell).floor().as_ivec3();
                    // A fixture's middle may lie in the ceiling it hangs from.
                    (-1..=1).any(|z| {
                        (-1..=1).any(|y| {
                            (-1..=1).any(|x| {
                                let c = c + IVec3::new(x, y, z);
                                cells.holds(c) && in_it[cells.index(c)]
                            })
                        })
                    })
                };
                let fixtures = hung.iter().filter(hangs).count();
                let is_room = if hung.is_empty() {
                    volume(space.len()) >= ROOM_M3
                } else {
                    fixtures * 2 >= hung.len()
                };
                let better = room
                    .as_ref()
                    .is_none_or(|(most, best)| (fixtures, space.len()) > (*most, best.len()));
                if is_room && better {
                    room = Some((fixtures, space));
                }
            }
        }
        let enclosed = room.is_some();
        let room = room.map_or_else(
            || (0..n).filter(|&i| !shut(i)).collect(),
            |(_, space)| space,
        );

        let mut flags = vec![0u32; n];
        for &i in &room {
            flags[i] = ROOM;
        }
        if enclosed {
            for i in (0..n).filter(|&i| outside[i]) {
                flags[i] = OUTSIDE | if cells.on_edge(i) { EDGE } else { 0 };
            }
        }
        for i in 0..n {
            if cells.beside(i).any(|(_, open)| open <= 0.0) {
                let c = cells.coord(i);
                for (z, y, x) in (0..27).map(|k| (k / 9 - 1, k / 3 % 3 - 1, k % 3 - 1)) {
                    let c = c + IVec3::new(x, y, z);
                    if cells.holds(c) {
                        flags[cells.index(c)] |= NEAR;
                    }
                }
            }
        }
        let vents = vents(grid, &cells, &room);
        Self {
            cells: levels(grid.air, &cells.faces, &flags),
            room: room.len() as u32,
            enclosed,
            vents,
        }
    }
}

/// Every surface that stops air: everything but the fixtures, glass
/// included, and not the ground, which is the grid's floor, nor a drawn
/// room's panels, which are its sides.
pub(crate) fn obstacles(frame: &Frame) -> impl Iterator<Item = &crate::frame::Draw> {
    frame.draws[..crate::glass::draws(frame).start]
        .iter()
        .chain(crate::glass::steady(frame))
        .filter(|draw| {
            let key = &frame.meshes[draw.mesh].key;
            !crate::frame::is_luminaire(frame, draw)
                && !crate::frame::is_ground(key)
                && !key.starts_with(crate::frame::ROOM_PANEL)
        })
}

/// The supply low in the back corners and the extract in the roof a little
/// behind the middle, each moved to the nearest of the room's own air. The
/// audience is at +y.
fn vents(grid: &Grid, cells: &Cells, room: &[usize]) -> [Vec3; 4] {
    let middle = |i: usize| grid.lo + (cells.coord(i).as_vec3() + 0.5) * grid.cell;
    let half = Vec3::splat(0.5 * grid.cell);
    let (lo, hi) = room
        .iter()
        .map(|&i| middle(i))
        .fold((grid.hi(), grid.lo), |(lo, hi), at| {
            (lo.min(at - half), hi.max(at + half))
        });
    let mid = 0.5 * (lo + hi);
    let spread = (0.5 * (hi.x - lo.x) - 2.0).max(0.0);
    let back = (hi.y - 1.0).max(mid.y);
    let along = mid.y + 0.1 * (hi.y - lo.y);
    let roof = (hi.z - 0.6).max(mid.z);
    [
        Vec3::new(mid.x - spread, back, lo.z + 0.6),
        Vec3::new(mid.x + spread, back, lo.z + 0.6),
        Vec3::new(mid.x - spread.min(5.0), along, roof),
        Vec3::new(mid.x + spread.min(5.0), along, roof),
    ]
    .map(|wanted| {
        let c = ((wanted - grid.lo) / grid.cell).floor().as_ivec3();
        let at = |i: &&usize| middle(**i).distance_squared(wanted);
        let nearest = room.iter().min_by(|a, b| at(a).total_cmp(&at(b)));
        match nearest {
            Some(&i) if cells.coord(i) != c => middle(i),
            _ => wanted,
        }
    })
}

/// The solve's four grids, each twice as coarse as the one before. A coarse
/// face is as open as the four faces it is made of, and a coarse cell is
/// where the pressure is held if any of its cells is.
fn levels(air: UVec3, faces: &[[f32; 3]], flags: &[u32]) -> Vec<u32> {
    let pack = |open: &[f32; 3], flags: u32| {
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
        byte(open[0]) | byte(open[1]) << 8 | byte(open[2]) << 16 | flags
    };
    let mut out: Vec<u32> = faces.iter().zip(flags).map(|(o, f)| pack(o, *f)).collect();
    let (mut dims, mut open, mut edge) = (
        air,
        faces.to_vec(),
        flags.iter().map(|f| f & EDGE).collect::<Vec<_>>(),
    );
    for _ in 1..4 {
        let coarse = dims / 2;
        let count = coarse.element_product() as usize;
        let (mut next, mut held) = (Vec::with_capacity(count), Vec::with_capacity(count));
        for i in 0..count as u32 {
            let c = UVec3::new(
                i % coarse.x,
                (i / coarse.x) % coarse.y,
                i / (coarse.x * coarse.y),
            );
            let child = |k: u32| {
                let q = c * 2 + UVec3::new(k & 1, (k >> 1) & 1, k >> 2);
                ((q.z * dims.y + q.y) * dims.x + q.x) as usize
            };
            next.push([0, 1, 2].map(|axis| {
                (0..8u32)
                    .filter(|k| (k >> axis) & 1 == 0)
                    .map(|k| open[child(k)][axis])
                    .sum::<f32>()
                    / 4.0
            }));
            held.push((0..8).fold(0, |all, k| all | edge[child(k)]));
        }
        out.extend(next.iter().zip(&held).map(|(o, f)| pack(o, *f)));
        (dims, open, edge) = (coarse, next, held);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> Grid {
        // Half-metre cells, 24 by 24 by 16 of them.
        Grid::over(Vec3::ZERO, Vec3::new(12.0, 12.0, 8.0), 9216.0).unwrap()
    }

    /// A building 8 m by 8 m and 4 m high of sheets with no thickness, the
    /// front with an opening `gap` metres wide, floor to ceiling.
    fn building(gap: f32) -> Solid {
        let grid = grid();
        let mut solid = Solid::over((grid.lo, grid.hi()), grid.air.to_array());
        let (lo, hi, top) = (2.1, 10.1, 4.1);
        let mut sheet = |a: Vec3, u: Vec3, v: Vec3| {
            solid.mark([a, a + u, a + u + v]);
            solid.mark([a, a + u + v, a + v]);
        };
        let (x, y, z) = (Vec3::X * 8.0, Vec3::Y * 8.0, Vec3::Z * top);
        let corner = Vec3::new(lo, lo, 0.0);
        sheet(corner, y, z);
        sheet(corner.with_x(hi), y, z);
        sheet(corner.with_y(hi), x, z);
        sheet(corner + z, x, y);
        let side = Vec3::X * 0.5 * (8.0 - gap);
        sheet(corner, side, z);
        sheet(corner.with_x(hi) - side, side, z);
        solid
    }

    fn walls(gap: f32, hung: &[Vec3]) -> Walls {
        let grid = grid();
        let faces = building(gap).openness(grid.air.to_array());
        Walls::build(&grid, faces, hung, false)
    }

    fn flags(walls: &Walls, at: Vec3) -> u32 {
        let (grid, c) = (grid(), (at / 0.5).floor().as_uvec3());
        walls.cells[((c.z * grid.air.y + c.y) * grid.air.x + c.x) as usize]
    }

    const IN: Vec3 = Vec3::new(6.0, 6.0, 2.0);
    const OUT: Vec3 = Vec3::new(1.0, 1.0, 1.0);

    #[test]
    fn a_doorway_does_not_open_a_room_and_a_missing_side_does() {
        for gap in [0.0, 1.0, 2.0] {
            let walls = walls(gap, &[]);
            assert!(walls.enclosed, "{gap} m");
            assert!(flags(&walls, IN) & ROOM != 0 && flags(&walls, IN) & OUTSIDE == 0);
            assert!(flags(&walls, OUT) & OUTSIDE != 0 && flags(&walls, OUT) & ROOM == 0);
            let volume = walls.room as f32 / 8.0;
            assert!((volume - 256.0).abs() < 60.0, "{gap} m: {volume} m³");
            for vent in walls.vents {
                assert!(flags(&walls, vent) & ROOM != 0, "{gap} m: a vent at {vent}");
            }
        }
        let open = walls(7.0, &[]);
        assert!(!open.enclosed);
        assert!(flags(&open, IN) & ROOM != 0 && flags(&open, OUT) & ROOM != 0);
    }

    /// A sealed box beside the stage is not the room the rig is in.
    #[test]
    fn the_room_is_where_the_fixtures_hang() {
        assert!(walls(0.0, &[IN]).enclosed);
        assert!(!walls(0.0, &[OUT]).enclosed);
        // Hung in the ceiling itself.
        assert!(walls(0.0, &[IN.with_z(4.1)]).enclosed);
    }

    #[test]
    fn a_sheet_closes_the_one_face_it_lies_nearest() {
        let grid = grid();
        let faces = building(0.0).openness(grid.air.to_array());
        let row = |x: u32| faces[((4 * grid.air.y + 12) * grid.air.x + x) as usize][0];
        let closed: Vec<u32> = (1..grid.air.x).filter(|&x| row(x) < 1.0).collect();
        // The sheets at 2.1 m and 10.1 m; the faces are at whole half metres.
        assert_eq!(closed, [4, 20]);
        assert_eq!((row(4), row(20)), (0.0, 0.0));
    }
}
