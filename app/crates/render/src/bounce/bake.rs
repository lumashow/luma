//! No GPU: it
//! runs on a thread while the frames go on without it.
//!
//! - **Discs** ([`discs`]): every big surface cut into pieces about
//!   `spacing` across, a disc to a piece. A disc is where light is taken
//!   in, and where it is sent back out.
//! - **Patches and groups** ([`cluster`]): neighbouring discs on one
//!   surface with nothing between them make a patch, and patches make a
//!   group. Far away a whole group looks like one light.
//! - **Links** ([`links`]): for each receiver, a disc or a point in the air,
//!   the share of each emitter's light that lands on it. One ray to each
//!   disc says whether it is seen. Then the coarsest emitters that say the
//!   same thing are kept: a group where its discs all weigh what their size
//!   says they should, its patches where they do not, and discs one by one
//!   where a patch is close or half hidden. A point in the air keeps one
//!   list for all six of its faces, so its emitters must also lie in one
//!   direction.
//! - **Sky** ([`sky_on_disc`], [`sky_in_air`]): how much of the sky each
//!   receiver sees past everything, and which way. The probe the sky lights
//!   the stage with is an open one; this is what makes a room dark.
//! - **Clip planes** ([`clips`]): the faces that stand beside a disc, so a
//!   point on the other side of a barrier does not take the disc's light.

use std::collections::HashMap;

use bytemuck::{Pod, Zeroable};
use glam::{IVec3, UVec3, Vec3};
use luma_scene::bvh::{Ray, TriMesh};

use super::panes::Panes;
use super::task::Task;

/// How far off a surface a ray starts and ends, in metres.
const LIFT: f32 = 0.02;
/// The most of its light a surface sends on: white paint. A model with no
/// material is pure white, and light between two of those never dies out.
const MAX_ALBEDO: f32 = 0.9;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Face {
    pub corners: [Vec3; 3],
    /// The matte colour: none for metal.
    pub matte: Vec3,
    /// What it mirrors head-on.
    pub f0: Vec3,
    pub roughness: f32,
    /// Whether it is the ground, which outdoors the sky probe already holds
    /// lit by the sun and the sky.
    pub ground: bool,
    /// What it gives of its own light, whatever lands on it: radiance, as
    /// [`luma_scene::mesh::Material::emissive`].
    pub glow: Vec3,
}

/// `BounceDisc` in `bounce_common.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct Disc {
    pub pos: [f32; 3],
    /// Of the disc direct light is taken over.
    pub radius: f32,
    pub normal: [f32; 3],
    /// The surface it stands for, in square metres.
    pub area: f32,
    pub matte: [f32; 3],
    pub patch: u32,
    pub f0: [f32; 3],
    pub roughness: f32,
    /// Up to two planes, each facing the disc: a point behind one is on the
    /// other side of something. A plane with no normal clips nothing.
    pub clip: [[f32; 4]; 2],
    /// How far round itself it speaks for the surface: nowhere, in a gap too
    /// tight to see into ([`GAP_M`]).
    pub reach: f32,
    /// 1 on the ground ([`Face::ground`]).
    pub ground: f32,
    /// [`SkyView::toward`], as [`pack_direction`] packs it.
    pub sky_toward: u32,
    /// [`SkyView::indoors`].
    pub indoors: f32,
    /// [`SkyView::share`].
    pub sky: [f32; 3],
    /// [`Face::glow`], as [`pack_glow`] packs it.
    pub glow: u32,
}

/// `BouncePatch` in `bounce_common.wgsl`: a run of discs.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct Patch {
    pub start: u32,
    pub count: u32,
    pub group: u32,
    pub area: f32,
}

/// `BounceGroup` in `bounce_common.wgsl`: a run of patches.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct Group {
    pub start: u32,
    pub count: u32,
    pub area: f32,
    pub _pad: f32,
}

/// `BounceLink` in `bounce_spread.wgsl`. The low [`NODE_BITS`] of `node`
/// count discs, then patches, then groups; the rest is what glass between
/// them takes of the light ([`pack_tint`]).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct Link {
    pub node: u32,
    /// The share of the emitter's light that lands on a disc's face. A
    /// point in the air has no one face: there it is `size`, and each face
    /// takes its share by `dir`.
    pub weight: f32,
    /// The emitter's size in the receiver's sky.
    pub size: f32,
    /// Where it is, as [`pack_direction`] packs it.
    pub dir: u32,
}

pub(crate) const NODE_BITS: u32 = 20;

/// A colour that glass leaves of light in the bits over a [`Link`]'s node,
/// four a channel: none of them for clear air. The shader's copy is
/// `link_tint` (`bounce_spread.wgsl`).
pub(super) fn pack_tint(tint: Vec3) -> u32 {
    let taken = (Vec3::ONE - tint.clamp(Vec3::ZERO, Vec3::ONE).powf(0.5)) * 15.0;
    let [r, g, b] = taken.round().to_array().map(|level| level as u32);
    (r | g << 4 | b << 8) << NODE_BITS
}

/// The colour [`pack_tint`] left in a [`Link`]'s node.
pub(super) fn unpack_tint(node: u32) -> Vec3 {
    let taken = node >> NODE_BITS;
    let left = |shift: u32| 1.0 - (taken >> shift & 15) as f32 / 15.0;
    let left = Vec3::new(left(0), left(4), left(8));
    left * left
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Settings {
    /// Metres between discs.
    pub spacing: f32,
    /// How much of a receiver's light one link may get wrong before the
    /// emitter is taken in smaller parts.
    pub error: f32,
    /// Whether there is a sky. A patch of sun by a door is thousands of times
    /// brighter than the room, and the faint links to it, left out, drew its
    /// edge across the walls: a stage in daylight keeps them.
    pub daylight: bool,
    /// Rays from each surface to each other one, and in proportion to the sky.
    /// One says whether it is seen; more say how much of it, so an edge that
    /// crosses a surface leaves no mottle on what it lights.
    pub rays: usize,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Baked {
    pub discs: Vec<Disc>,
    pub patches: Vec<Patch>,
    pub groups: Vec<Group>,
    /// Where each receiver's links start: every disc, then every air
    /// point, then every patch, whose links bring every bounce after the
    /// first ([`super::further`]). One more than the receivers.
    pub starts: Vec<u32>,
    pub links: Vec<Link>,
    /// What each air point sees of the sky.
    pub air_sky: Vec<AirSky>,
}

/// What a surface sees of the sky past everything on the stage. A ray that
/// leaves the stage downward meets the ground outside, which the sky probe's
/// lower half holds, so it counts as the sky does.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SkyView {
    /// The share of an open surface's light that reaches it.
    pub share: Vec3,
    /// The middle of what it sees.
    pub toward: Vec3,
    /// Whether it is indoors, 0 to 1 ([`indoors`]).
    pub indoors: f32,
}

/// `BounceAirSky` in `bounce_spread.wgsl`: what a point in the air sees.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct AirSky {
    /// On faces +x -x +y -y +z -z, the share of an open face's light. The
    /// first's `w` is [`SkyView::indoors`].
    pub faces: [[f32; 4]; 6],
}

/// A unit direction in 32 bits (octahedral); `unpack_direction` in
/// `bounce_common.wgsl` reads it.
pub(crate) fn pack_direction(d: Vec3) -> u32 {
    let n = d / (d.x.abs() + d.y.abs() + d.z.abs()).max(1e-9);
    let (mut x, mut y) = (n.x, n.y);
    if n.z < 0.0 {
        let sign = |v: f32| if v >= 0.0 { 1.0 } else { -1.0 };
        (x, y) = ((1.0 - n.y.abs()) * sign(n.x), (1.0 - n.x.abs()) * sign(n.y));
    }
    let q = |v: f32| ((v * 0.5 + 0.5).clamp(0.0, 1.0) * 65535.0).round() as u32;
    q(x) | (q(y) << 16)
}

#[derive(Clone, Copy)]
struct Piece {
    corners: [Vec3; 3],
    face: usize,
    /// The area it answers for: more than its own when it is one sliver
    /// kept to stand for several.
    stands: f32,
}

impl Piece {
    fn area(&self) -> f32 {
        let [a, b, c] = self.corners;
        (b - a).cross(c - a).length() * 0.5
    }

    /// The longest edge's ends, then the corner opposite.
    fn longest(&self) -> (Vec3, Vec3, Vec3) {
        let [a, b, c] = self.corners;
        [(a, b, c), (b, c, a), (c, a, b)]
            .into_iter()
            .max_by(|x, y| x.0.distance(x.1).total_cmp(&y.0.distance(y.1)))
            .unwrap_or((a, b, c))
    }
}

/// A fixed sequence of numbers in `0..1`, so a stage bakes the same twice.
struct Sequence(u64);

impl Sequence {
    fn next(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 40) as f32) / (1u64 << 24) as f32
    }
}

/// A piece smaller
/// still (one facet of a tube) is kept by chance, so slivers add up to their
/// area; a long thin one (a slat's edge) is all there is along its length,
/// and is kept.
pub(crate) fn discs(faces: &[Face], spacing: f32) -> Vec<Disc> {
    let unit = spacing * spacing;
    let floor = unit / 3.0;
    let mut sequence = Sequence(1);
    let mut out = Vec::new();
    for (index, face) in faces.iter().enumerate() {
        let normal = (face.corners[1] - face.corners[0])
            .cross(face.corners[2] - face.corners[0])
            .normalize_or_zero();
        if normal == Vec3::ZERO {
            continue;
        }
        let mut stack = vec![Piece {
            corners: face.corners,
            face: index,
            stands: 0.0,
        }];
        while let Some(mut piece) = stack.pop() {
            let area = piece.area();
            let (p, q, r) = piece.longest();
            let long = p.distance(q);
            if area > unit * 0.75 || long > spacing * 2.0 {
                let middle = (p + q) * 0.5;
                for corners in [[p, middle, r], [middle, q, r]] {
                    stack.push(Piece { corners, ..piece });
                }
                continue;
            }
            piece.stands = area;
            if area < floor && long < spacing {
                if sequence.next() >= area / floor {
                    continue;
                }
                piece.stands = floor;
            }
            // Light is taken across a disc no wider than the piece.
            let width = 2.0 * area / long.max(1e-6);
            let face = &faces[piece.face];
            out.push(Disc {
                pos: ((p + q + r) / 3.0).to_array(),
                radius: (piece.stands / std::f32::consts::PI)
                    .sqrt()
                    .min(width * 0.5),
                normal: normal.to_array(),
                area: piece.stands,
                matte: face.matte.min(Vec3::splat(MAX_ALBEDO)).to_array(),
                patch: 0,
                f0: face.f0.to_array(),
                roughness: face.roughness,
                clip: [[0.0; 4]; 2],
                reach: (1.6 * piece.stands.sqrt()).max(0.65 * long),
                ground: f32::from(u8::from(face.ground)),
                sky_toward: 0,
                indoors: 0.0,
                sky: [0.0; 3],
                glow: pack_glow(face.glow),
            });
        }
    }
    out
}

/// Three nine-bit mantissas over one exponent: half a percent of the
/// brightest channel, in the space of one float. The shader's copy is
/// `bounce_glow` (`bounce_relight.wgsl`).
fn pack_glow(glow: Vec3) -> u32 {
    let most = glow.max_element();
    if most <= 1e-6 {
        return 0;
    }
    // The least power of two over the brightest channel.
    let exponent = (most.min(6e4).log2().floor() as i32 + 1).max(-15);
    let scale = 2f32.powi(9 - exponent);
    let [r, g, b] = (glow * scale)
        .round()
        .clamp(Vec3::ZERO, Vec3::splat(511.0))
        .to_array()
        .map(|channel| channel as u32);
    r | g << 9 | b << 18 | ((exponent + 15) as u32) << 27
}

fn pos(disc: &Disc) -> Vec3 {
    Vec3::from(disc.pos)
}

fn normal(disc: &Disc) -> Vec3 {
    Vec3::from(disc.normal)
}

fn neighbours(discs: &[Disc]) -> Vec<Vec<u32>> {
    let cell = discs.iter().map(|d| d.reach).fold(0.1, f32::max);
    let key = |p: Vec3| (p / cell).floor().as_ivec3();
    let mut cells: HashMap<IVec3, Vec<u32>> = HashMap::new();
    for (i, disc) in discs.iter().enumerate() {
        cells.entry(key(pos(disc))).or_default().push(i as u32);
    }
    discs
        .iter()
        .enumerate()
        .map(|(i, disc)| {
            let (p, n) = (pos(disc), normal(disc));
            let home = key(p);
            let mut found = Vec::new();
            for dz in -1..=1 {
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        let Some(list) = cells.get(&(home + IVec3::new(dx, dy, dz))) else {
                            continue;
                        };
                        for &j in list {
                            let other = &discs[j as usize];
                            let gap = pos(other) - p;
                            let reach = disc.reach.max(other.reach);
                            if j as usize != i
                                && gap.length_squared() <= reach * reach
                                && normal(other).dot(n) >= 0.9
                                && gap.dot(n).abs() <= 0.1
                            {
                                found.push(j);
                            }
                        }
                    }
                }
            }
            found
        })
        .collect()
}

struct Sets(Vec<u32>);

impl Sets {
    fn root(&mut self, mut i: u32) -> u32 {
        while self.0[i as usize] != i {
            self.0[i as usize] = self.0[self.0[i as usize] as usize];
            i = self.0[i as usize];
        }
        i
    }

    fn join(&mut self, a: u32, b: u32) {
        let (a, b) = (self.root(a), self.root(b));
        self.0[a.max(b) as usize] = a.min(b);
    }
}

/// A patch is neighbours on one surface that
/// nothing stands between, so no patch has a part on each side of a wall.
/// Small things (a slat's faces) share the group of their place: a group
/// each would be a link each from every receiver that sees them.
pub(crate) fn cluster(
    discs: &mut Vec<Disc>,
    blockers: &TriMesh,
    size: f32,
) -> (Vec<Patch>, Vec<Group>) {
    let place = |disc: &Disc, size: f32| {
        let n = normal(disc);
        let a = n.abs();
        let axis = if a.x >= a.y && a.x >= a.z {
            0
        } else if a.y >= a.z {
            1
        } else {
            2
        };
        let cell = (pos(disc) / size).floor().as_ivec3();
        (
            // The sunny ground through a doorway and the floor inside it are
            // never one light.
            disc.indoors > 0.5,
            // Nor a screen and the wall it hangs on.
            disc.glow != 0,
            axis * 2 + usize::from(n[axis] < 0.0),
            cell.x,
            cell.y,
            cell.z,
        )
    };
    let count = discs.len() as u32;
    let near = neighbours(discs);
    let friends: Vec<Vec<u32>> = near
        .iter()
        .enumerate()
        .map(|(i, list)| {
            let lift = normal(&discs[i]) * 0.05;
            let from = pos(&discs[i]) + lift;
            list.iter()
                .copied()
                .filter(|&j| {
                    let to = pos(&discs[j as usize]) + lift - from;
                    let far = to.length();
                    far <= 1e-6 || !blockers.blocked(Ray::new(from, to), far)
                })
                .collect()
        })
        .collect();
    let joined = |size: f32| {
        let mut sets = Sets((0..count).collect());
        for (i, list) in friends.iter().enumerate() {
            for &j in list {
                if place(&discs[i], size) == place(&discs[j as usize], size) {
                    sets.join(i as u32, j);
                }
            }
        }
        (0..count).map(|i| sets.root(i)).collect::<Vec<u32>>()
    };
    let (small, mut big) = (joined(size), joined(size * 4.0));
    let mut area = vec![0.0f32; discs.len()];
    for (i, disc) in discs.iter().enumerate() {
        area[big[i] as usize] += disc.area;
    }
    for root in &mut big {
        if area[*root as usize] < size * size * 2.0 {
            *root = u32::MAX;
        }
    }
    let sort_key = |i: usize| {
        (
            place(&discs[i], size * 4.0),
            big[i],
            place(&discs[i], size),
            small[i],
        )
    };
    let mut order: Vec<usize> = (0..discs.len()).collect();
    order.sort_by_key(|&i| sort_key(i));
    let keys: Vec<_> = order.iter().map(|&i| sort_key(i)).collect();
    *discs = order.iter().map(|&i| discs[i]).collect();

    let mut patches: Vec<Patch> = Vec::new();
    let mut groups: Vec<Group> = Vec::new();
    for at in 0..keys.len() {
        let new_group = at == 0 || (keys[at].0, keys[at].1) != (keys[at - 1].0, keys[at - 1].1);
        if new_group {
            groups.push(Group {
                start: patches.len() as u32,
                count: 0,
                area: 0.0,
                _pad: 0.0,
            });
        }
        let group = groups.len() - 1;
        if new_group || keys[at] != keys[at - 1] {
            patches.push(Patch {
                start: at as u32,
                count: 0,
                group: group as u32,
                area: 0.0,
            });
            groups[group].count += 1;
        }
        let patch = patches.len() - 1;
        discs[at].patch = patch as u32;
        patches[patch].count += 1;
        patches[patch].area += discs[at].area;
        groups[group].area += discs[at].area;
    }
    (patches, groups)
}

/// A point past such a face is on the other side of something, and
/// the disc says nothing about it.
pub(crate) fn clips(discs: &mut [Disc], blockers: &TriMesh) {
    let near = neighbours(discs);
    for (i, list) in near.iter().enumerate() {
        let lift = normal(&discs[i]) * 0.05;
        let from = pos(&discs[i]) + lift;
        let mut planes = [[0.0f32; 4]; 2];
        let mut nearest = [f32::INFINITY; 2];
        for &j in list {
            let to = pos(&discs[j as usize]) + lift - from;
            let far = to.length();
            if far <= 1e-6 {
                continue;
            }
            let ray = Ray::new(from, to);
            let Some(hit) = blockers.raycast(ray).filter(|hit| hit.t < far) else {
                continue;
            };
            let n = if hit.normal.dot(ray.dir) > 0.0 {
                -hit.normal
            } else {
                hit.normal
            };
            let d = n.dot(hit.point);
            let same = |plane: &[f32; 4]| {
                Vec3::new(plane[0], plane[1], plane[2]).dot(n) > 0.9 && (plane[3] - d).abs() < 0.05
            };
            if (nearest[0].is_finite() && same(&planes[0]))
                || (nearest[1].is_finite() && same(&planes[1]))
            {
                continue;
            }
            let plane = [n.x, n.y, n.z, d];
            if hit.t < nearest[0] {
                planes[1] = planes[0];
                nearest[1] = nearest[0];
                planes[0] = plane;
                nearest[0] = hit.t;
            } else if hit.t < nearest[1] {
                planes[1] = plane;
                nearest[1] = hit.t;
            }
        }
        discs[i].clip = planes;
    }
}

/// A place light is taken in: a point, and the face it is taken on, or
/// none for a point in the air, which takes it from every side.
struct Receiver<'a> {
    /// Its points ([`Emitters::points`]): one in the air.
    at: &'a [Vec3],
    face: Option<Vec3>,
    /// The disc it is, which sends itself nothing.
    own: Option<usize>,
    /// In a room under a sky: what it does not see out of doors may lie in
    /// the sun, and be thousands of times brighter than what it does.
    shaded: bool,
}

#[derive(Default)]
struct Seen {
    /// Each disc's size in the receiver's sky, nothing where it is hidden
    /// or faces away.
    size: Vec<f32>,
    dir: Vec<Vec3>,
    /// What glass leaves of its light on the way.
    tint: Vec<Vec3>,
    /// Each disc's weight for the receiver in hand: its share of the
    /// disc's light on a face, its size for a point in the air.
    weight: Vec<f32>,
}

struct Emitters<'a> {
    discs: &'a [Disc],
    patches: &'a [Patch],
    groups: &'a [Group],
    blockers: &'a Blockers,
    error: f32,
    /// [`Settings::daylight`].
    daylight: bool,
    /// [`Settings::rays`].
    rays: usize,
    /// Where on each disc its rays leave and land, `rays` to a disc.
    points: &'a [Vec3],
}

/// `rays` points spread over each disc, off its surface. One that something
/// parts from the disc's middle is another surface's: the middle stands in.
fn spread(discs: &[Disc], blockers: &TriMesh, rays: usize, task: &Task) -> Option<Vec<Vec3>> {
    let points = task.run(discs.len(), 0, |run, (): &mut ()| {
        run.flat_map(|index| {
            let disc = &discs[index];
            let n = normal(disc);
            let (t, b) = n.any_orthonormal_pair();
            let middle = pos(disc) + n * LIFT;
            (0..rays).map(move |i| {
                if rays == 1 {
                    return middle;
                }
                let (u, v) = even(i as u32, rays as u32, turn(index));
                let (sin, cos) = (v * std::f32::consts::TAU).sin_cos();
                let out = (t * cos + b * sin) * disc.radius * u.sqrt();
                if blockers.blocked(Ray::new(middle, out), out.length()) {
                    middle
                } else {
                    middle + out
                }
            })
        })
        .collect::<Vec<_>>()
    })?;
    Some(points.concat())
}

impl Emitters<'_> {
    fn points_of(&self, disc: usize) -> &[Vec3] {
        &self.points[disc * self.rays..(disc + 1) * self.rays]
    }

    fn look(&self, receiver: &Receiver<'_>, seen: &mut Seen) {
        seen.size.clear();
        seen.dir.clear();
        seen.tint.clear();
        for (index, disc) in self.discs.iter().enumerate() {
            let mut size = 0.0;
            let mut dir = Vec3::ZERO;
            let mut tint = Vec3::ZERO;
            if receiver.own != Some(index) {
                let n = normal(disc);
                let part = disc.area / self.rays as f32;
                for (k, &to) in self.points_of(index).iter().enumerate() {
                    // Each point of the one with another of the other's.
                    let from = receiver.at[(k * 5 + index) % receiver.at.len()];
                    let to = to - from;
                    let r2 = to.length_squared();
                    let far = r2.sqrt();
                    let way = to / far.max(1e-9);
                    let facing = -n.dot(way);
                    if facing <= 0.0
                        || receiver.face.is_some_and(|face| face.dot(way) <= 0.0)
                        || self.blockers.solid.blocked(
                            Ray {
                                origin: from,
                                dir: way,
                            },
                            far - 0.01,
                        )
                    {
                        continue;
                    }
                    // A disc's form factor, which stays finite close up.
                    let share = facing * part / (std::f32::consts::PI * r2 + part);
                    size += share;
                    dir += way * share;
                    tint += share
                        * self
                            .blockers
                            .panes
                            .as_ref()
                            .map_or(Vec3::ONE, |panes| panes.through(Ray::new(from, way), far));
                }
                dir /= f32::max(size, 1e-20);
                tint /= f32::max(size, 1e-20);
            }
            seen.size.push(size);
            seen.dir.push(dir);
            seen.tint.push(tint);
        }
    }

    /// A receiver's links, appended to `out`: those of a disc's `face`, or
    /// with none those of a point in the air, which weighs each emitter by
    /// its size and leaves the facing to each of its six faces.
    fn links(&self, receiver: &Receiver<'_>, seen: &mut Seen, out: &mut Vec<Link>) {
        let face = receiver.face;
        seen.weight.clear();
        seen.weight.extend(
            seen.size
                .iter()
                .zip(&seen.dir)
                .map(|(size, dir)| size * face.map_or(1.0, |face| face.dot(*dir).max(0.0))),
        );
        let mut total: f32 = seen.weight.iter().sum();
        if total <= 0.0 {
            return;
        }
        // A face takes no more than all it sees. Surfaces lying on one
        // another are each counted and add up to more.
        if face.is_some() && total > 1.0 {
            seen.weight.iter_mut().for_each(|weight| *weight /= total);
            total = 1.0;
        }
        // Deep in a room next to nothing of what is out of doors is seen, and
        // a little too much of it is a lot. Beside a doorway, or under a deck
        // in the open, a little is little.
        let open: f32 = (0..self.discs.len())
            .filter(|&d| self.discs[d].indoors <= 0.5)
            .map(|d| seen.weight[d])
            .sum();
        let deep = receiver.shaded && open < 0.1 * total;
        // The air's light is spread over a truss or a lamp's body, which
        // shows less of it than a wall does.
        let allowed = self.error * total * if face.is_some() { 1.0 } else { AIR_ERROR };
        let floor = allowed * if self.daylight { 0.002 } else { 0.05 };
        let (disc_count, patch_count) = (self.discs.len(), self.patches.len());
        let mut link = |node: usize, range: std::ops::Range<usize>| {
            let weight: f32 = seen.weight[range.clone()].iter().sum();
            if weight < floor {
                return;
            }
            let mut size = 0.0;
            let mut dir = Vec3::ZERO;
            let mut tint = Vec3::ZERO;
            for d in range {
                if seen.weight[d] > 0.0 {
                    size += seen.size[d];
                    dir += seen.dir[d] * seen.size[d];
                    tint += seen.tint[d] * seen.size[d];
                }
            }
            out.push(Link {
                node: node as u32 | pack_tint(tint / size.max(1e-20)),
                weight,
                size,
                dir: pack_direction(dir.normalize_or_zero()),
            });
        };
        // How far the discs' weights are from what one link to all of them
        // says: each disc's share of the whole by its area. For the air,
        // discs that lie in different directions stray by that too: one
        // link has one direction.
        let strays = |range: std::ops::Range<usize>, area: f32| {
            let weight: f32 = seen.weight[range.clone()].iter().sum();
            let mut stray: f32 = range
                .clone()
                .map(|d| (seen.weight[d] - weight * self.discs[d].area / area).abs())
                .sum();
            if face.is_none() {
                let toward: Vec3 = range.clone().map(|d| seen.dir[d] * seen.weight[d]).sum();
                stray += weight - toward.length();
            }
            // A cluster is indoors or out as a whole ([`cluster`]).
            if deep && self.discs[range.start].indoors <= 0.5 && seen.weight[range].contains(&0.0) {
                stray = f32::INFINITY;
            }
            (weight, stray)
        };
        let run = |patch: &Patch| patch.start as usize..(patch.start + patch.count) as usize;
        for (g, group) in self.groups.iter().enumerate() {
            let patches = &self.patches[group.start as usize..(group.start + group.count) as usize];
            let (Some(first), Some(last)) = (patches.first(), patches.last()) else {
                continue;
            };
            let all = first.start as usize..(last.start + last.count) as usize;
            let (weight, stray) = strays(all.clone(), group.area);
            if weight <= 0.0 {
                continue;
            }
            if stray <= allowed {
                link(disc_count + patch_count + g, all);
                continue;
            }
            for (p, patch) in patches.iter().enumerate() {
                let (weight, stray) = strays(run(patch), patch.area);
                if weight <= 0.0 {
                    continue;
                }
                if stray <= allowed * 0.25 {
                    link(disc_count + group.start as usize + p, run(patch));
                } else {
                    for d in run(patch) {
                        link(d, d..d + 1);
                    }
                }
            }
        }
    }
}

/// How much more of its light a link to a point in the air may get wrong
/// than a link to a disc.
const AIR_ERROR: f32 = 2.0;

fn links(
    emitters: &Emitters<'_>,
    (air, air_sky): (&[Vec3], &[AirSky]),
    task: &Task,
) -> Option<(Vec<u32>, Vec<Link>)> {
    let disc_count = emitters.discs.len();
    let runs = task.run(
        disc_count + air.len(),
        disc_count * emitters.rays,
        |run, seen: &mut Seen| {
            let mut counts = Vec::new();
            let mut out = Vec::new();
            for index in run {
                let before = out.len();
                let receiver = if index < disc_count {
                    let disc = &emitters.discs[index];
                    let face = normal(disc);
                    Receiver {
                        at: emitters.points_of(index),
                        face: Some(face),
                        own: Some(index),
                        shaded: emitters.daylight && disc.indoors > 0.0,
                    }
                } else {
                    Receiver {
                        at: std::slice::from_ref(&air[index - disc_count]),
                        face: None,
                        own: None,
                        shaded: emitters.daylight && air_sky[index - disc_count].faces[0][3] > 0.0,
                    }
                };
                emitters.look(&receiver, seen);
                emitters.links(&receiver, seen, &mut out);
                counts.push((out.len() - before) as u32);
            }
            (counts, out)
        },
    )?;
    let mut starts = vec![0u32];
    let mut all = Vec::new();
    for (counts, links) in runs {
        for count in counts {
            starts.push(starts[starts.len() - 1] + count);
        }
        all.extend(links);
    }
    Some((starts, all))
}

/// Rays a receiver looks for the sky with, in the open and indoors. A
/// door ten metres off is a two hundredth of what a floor sees, and all the
/// light it has.
const SKY_RAYS: u32 = 256;
const INDOOR_SKY_RAYS: u32 = 2048;
/// Rays that ask whether a place is indoors.
const ROOF_RAYS: u32 = 64;
/// How far from straight up the rays that look for a roof lean.
const ROOF_COS: f32 = 0.8;

/// Point `i` of `count` spread evenly over the unit square, turned by `turn`
/// so neighbouring receivers do not all miss the same window.
pub(super) fn even(i: u32, count: u32, turn: f32) -> (f32, f32) {
    let u = (i as f32 + 0.5) / count as f32;
    let v = (i as f32 * 0.618_034 + turn).fract();
    (u, v)
}

/// The unit direction at height `z` and the turn `v` round `axis`.
fn round(axis: Vec3, z: f32, v: f32) -> Vec3 {
    let (across, up) = axis.any_orthonormal_pair();
    let (sin, cos) = (v * std::f32::consts::TAU).sin_cos();
    let r = (1.0 - z * z).max(0.0).sqrt();
    axis * z + (across * cos + up * sin) * r
}

fn smoothstep(low: f32, high: f32, x: f32) -> f32 {
    let t = ((x - low) / (high - low)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Whether `at` is indoors, 0 to 1: under a roof that hides most of the sky.
/// A truss hides next to none of it, and a stage's roof, open all round,
/// too little.
fn indoors(blockers: &TriMesh, at: Vec3, turn: f32) -> f32 {
    let hidden = |least: f32| {
        let hit = (0..ROOF_RAYS)
            .filter(|&i| {
                let (u, v) = even(i, ROOF_RAYS, turn);
                let dir = round(Vec3::Z, 1.0 - u * (1.0 - least), v);
                blockers.blocked(Ray { origin: at, dir }, f32::INFINITY)
            })
            .count();
        hit as f32 / ROOF_RAYS as f32
    };
    let roof = smoothstep(0.3, 0.7, hidden(ROOF_COS));
    if roof > 0.0 {
        roof * smoothstep(0.35, 0.7, hidden(0.0))
    } else {
        0.0
    }
}

/// Whether an air point is inside something solid (a wall, a case): what it
/// sees is the back of surfaces close by. A hall modelled inside out is not:
/// its walls are far.
fn buried(blockers: &TriMesh, at: Vec3) -> bool {
    const RAYS: u32 = 32;
    const CLOSE_M: f32 = 2.0;
    let (mut backs, mut reach) = (0, 0.0);
    for i in 0..RAYS {
        let (u, v) = even(i, RAYS, 0.0);
        let dir = round(Vec3::Z, 1.0 - 2.0 * u, v);
        let Some(hit) = blockers.raycast(Ray { origin: at, dir }) else {
            return false;
        };
        backs += u32::from(hit.normal.dot(dir) > 0.0);
        reach += hit.t / RAYS as f32;
    }
    backs * 2 > RAYS && reach < CLOSE_M
}

/// Moves each buried air point to the nearest place beside it that is not:
/// where it was it would lend black to the surfaces round it.
fn unbury(solid: &TriMesh, air: &[Vec3], dims: UVec3, task: &Task) -> Option<Vec<Vec3>> {
    let buried = task
        .run(air.len(), 0, |run, (): &mut ()| {
            run.map(|i| buried(solid, air[i])).collect::<Vec<_>>()
        })?
        .concat();
    let index = |at: UVec3| (at.x + dims.x * (at.y + dims.y * at.z)) as usize;
    let beside = |i: usize| {
        let at = UVec3::new(
            i as u32 % dims.x,
            i as u32 / dims.x % dims.y,
            i as u32 / (dims.x * dims.y),
        );
        let (low, high) = (at.saturating_sub(UVec3::ONE), (at + 1).min(dims - 1));
        (low.z..=high.z)
            .flat_map(|z| {
                (low.y..=high.y)
                    .flat_map(move |y| (low.x..=high.x).map(move |x| UVec3::new(x, y, z)))
            })
            .map(index)
            .filter(|&near| !buried[near])
            .min_by(|&a, &b| {
                let far = |near: usize| air[near].distance_squared(air[i]);
                far(a).total_cmp(&far(b))
            })
    };
    Some(
        (0..air.len())
            .map(|i| match buried[i].then(|| beside(i)).flatten() {
                Some(near) => air[near],
                None => air[i],
            })
            .collect(),
    )
}

/// What each of the points in the air, `dims` of them along each axis, sees of
/// the sky, and where each looks from ([`unbury`]).
pub(crate) fn sky_at(
    (points, dims): (&[Vec3], UVec3),
    blockers: &Blockers,
    rays: usize,
    task: &Task,
) -> Option<(Vec<Vec3>, Vec<AirSky>)> {
    let points = unbury(&blockers.solid, points, dims, task)?;
    let sky = task.run(
        points.len(),
        INDOOR_SKY_RAYS as usize * rays,
        |run, (): &mut ()| {
            run.map(|i| sky_in_air(blockers, points[i], turn(i), rays))
                .collect::<Vec<_>>()
        },
    )?;
    Some((points, sky.concat()))
}

/// Turns each receiver's rays its own way, so neighbours do not miss alike.
fn turn(i: usize) -> f32 {
    (i as f32 * 0.754_877_7).fract()
}

/// About how many rays [`sky_at`] casts.
pub(crate) fn air_cost(dims: UVec3) -> usize {
    dims.element_product() as usize * INDOOR_SKY_RAYS as usize
}

/// About how many rays a disc sends to the sky.
fn sky_cost(daylight: bool) -> usize {
    (if daylight { INDOOR_SKY_RAYS } else { SKY_RAYS }) as usize
}

fn sky_rays(indoors: f32) -> u32 {
    if indoors > 0.0 {
        INDOOR_SKY_RAYS
    } else {
        SKY_RAYS
    }
}

/// Everything that stands in light's way.
pub(crate) struct Blockers {
    pub solid: TriMesh,
    /// Glass colours the light that comes through it.
    pub panes: Option<Panes>,
}

/// What a ray from `at` brings of the sky's light: nothing past a surface,
/// and what glass leaves of it.
fn sky_along(blockers: &Blockers, at: Vec3, dir: Vec3) -> Vec3 {
    let ray = Ray { origin: at, dir };
    if blockers.solid.blocked(ray, f32::INFINITY) {
        return Vec3::ZERO;
    }
    blockers
        .panes
        .as_ref()
        .map_or(Vec3::ONE, |panes| panes.through(ray, f32::INFINITY))
}

fn sky_on_disc(blockers: &Blockers, disc: &Disc, turn: f32, rays: usize) -> SkyView {
    let n = normal(disc);
    let at = pos(disc) + n * LIFT;
    // Asked in the air in front of it: right under any surface, however
    // small, there is nothing but that surface overhead.
    let clear = blockers
        .solid
        .raycast(Ray { origin: at, dir: n })
        .map_or(f32::INFINITY, |hit| hit.t);
    let indoors = indoors(&blockers.solid, at + n * (clear * 0.5).min(1.0), turn);
    let rays = sky_rays(indoors) * rays as u32;
    let (mut share, mut toward) = (Vec3::ZERO, Vec3::ZERO);
    for i in 0..rays {
        let (u, v) = even(i, rays, turn);
        // As many rays as a direction counts for on a matte surface.
        let dir = round(n, (1.0 - u).sqrt(), v);
        let light = sky_along(blockers, at, dir);
        share += light;
        toward += dir * light.element_sum();
    }
    SkyView {
        share: share / rays as f32,
        toward: toward.normalize_or(n),
        indoors,
    }
}

fn sky_in_air(blockers: &Blockers, at: Vec3, turn: f32, rays: usize) -> AirSky {
    let indoors = indoors(&blockers.solid, at, turn);
    let rays = sky_rays(indoors) * rays as u32;
    let mut sum = [Vec3::ZERO; 6];
    let mut open = [0.0f32; 6];
    for i in 0..rays {
        let (u, v) = even(i, rays, turn);
        let dir = round(Vec3::Z, 1.0 - 2.0 * u, v);
        let light = sky_along(blockers, at, dir);
        for axis in 0..3 {
            let face = axis * 2 + usize::from(dir[axis] < 0.0);
            sum[face] += light * dir[axis].abs();
            open[face] += dir[axis].abs();
        }
    }
    let mut faces = [[0.0; 4]; 6];
    for (face, (sum, open)) in faces.iter_mut().zip(sum.iter().zip(open)) {
        *face = (*sum / open.max(1e-6)).extend(0.0).to_array();
    }
    faces[0][3] = indoors;
    AirSky { faces }
}

/// The share of the sun, `to_sun` away, that reaches each disc past
/// everything on the stage: at `side` by `side` points across it, so an edge
/// that crosses one lights part of it. A point that something parts
/// from the disc's middle is another's: ground under a wall's foot takes none
/// of the sun beside it. One past a pane of glass sends the disc's middle
/// what the glass leaves.
pub(crate) fn sun_on_discs(
    discs: &[Disc],
    blockers: &Blockers,
    to_sun: Vec3,
    side: u32,
) -> Vec<[f32; 4]> {
    Task::quick()
        .run(discs.len(), 0, |run, (): &mut ()| {
            run.map(|i| {
                let n = normal(&discs[i]);
                if n.dot(to_sun) <= 0.0 {
                    return [0.0; 4];
                }
                let (t, b) = n.any_orthonormal_pair();
                let reach = discs[i].radius * 0.5;
                let middle = pos(&discs[i]) + n * LIFT;
                let across = |i: u32| (i as f32 + 0.5) * 4.0 / side as f32 - 2.0;
                let light: Vec3 = (0..side * side)
                    .map(|i| {
                        let (x, y) = (across(i % side), across(i / side));
                        let out = (t * x + b * y) * reach;
                        if blockers.solid.blocked(Ray::new(middle, out), out.length()) {
                            return Vec3::ZERO;
                        }
                        let beside = blockers.panes.as_ref().map_or(Vec3::ONE, |panes| {
                            panes.through(Ray::new(middle, out), out.length())
                        });
                        beside * sky_along(blockers, middle + out, to_sun)
                    })
                    .sum();
                (light / (side * side) as f32).extend(0.0).to_array()
            })
            .collect::<Vec<_>>()
        })
        .unwrap_or_default()
        .concat()
}

pub(crate) fn bake(
    faces: &[Face],
    blockers: &Blockers,
    (air, dims): (&[Vec3], UVec3),
    settings: Settings,
    task: &Task,
) -> Option<Baked> {
    let mut discs = discs(faces, settings.spacing);
    // Without a sky what is seen of it lights nothing.
    let sky_rays = if settings.daylight { settings.rays } else { 1 };
    task.expect((discs.len() + air.len()) * discs.len() * settings.rays);
    task.expect(discs.len() * sky_cost(settings.daylight) * sky_rays);
    task.expect(air_cost(dims) * sky_rays);
    task.expect(discs.len() * GAP_RAYS as usize);
    let views = task.run(
        discs.len(),
        sky_cost(settings.daylight) * sky_rays,
        |run, (): &mut ()| {
            run.map(|i| sky_on_disc(blockers, &discs[i], turn(i), sky_rays))
                .collect::<Vec<_>>()
        },
    )?;
    for (disc, view) in discs.iter_mut().zip(views.concat()) {
        disc.sky = view.share.to_array();
        disc.sky_toward = pack_direction(view.toward);
        disc.indoors = view.indoors;
    }
    // What parts a surface in two is another surface standing on it: a
    // tripod's leg in front of a wall hides some of it and parts nothing.
    // Glass does: the ground before a window and behind it are lit apart.
    let glass = blockers.panes.iter().flat_map(Panes::triangles);
    let corners: Vec<Vec3> = faces
        .iter()
        .map(|face| face.corners)
        .chain(glass)
        .flatten()
        .collect();
    let triangles = (0..corners.len() as u32 / 3)
        .map(|i| [i * 3, i * 3 + 1, i * 3 + 2])
        .collect();
    let surfaces = TriMesh::new(corners, triangles);
    let (patches, groups) = cluster(&mut discs, &surfaces, settings.spacing * 3.0);
    clips(&mut discs, &surfaces);
    let points = spread(&discs, &surfaces, settings.rays, task)?;
    let emitters = Emitters {
        discs: &discs,
        patches: &patches,
        groups: &groups,
        blockers,
        error: settings.error,
        daylight: settings.daylight,
        rays: settings.rays,
        points: &points,
    };
    let (air, air_sky) = sky_at((air, dims), blockers, sky_rays, task)?;
    let (mut starts, mut links) = links(&emitters, (&air, &air_sky), task)?;
    let (further, more) = super::further::links(
        (&discs, &patches, &groups),
        (&starts, &links),
        settings.error,
        task,
    )?;
    let tight = task.run(discs.len(), GAP_RAYS as usize, |run, (): &mut ()| {
        run.map(|i| clearance(&blockers.solid, &discs[i], turn(i)) < GAP_M)
            .collect::<Vec<_>>()
    })?;
    for (disc, tight) in discs.iter_mut().zip(tight.concat()) {
        if tight {
            disc.reach = 0.0;
        }
    }
    let before = links.len() as u32;
    starts.extend(further[1..].iter().map(|start| before + start));
    links.extend(more);
    Some(Baked {
        discs,
        patches,
        groups,
        starts,
        links,
        air_sky,
    })
}

/// How far off the surfaces round a disc are when it is in a gap too tight to
/// see into: the wall behind a seat's back, a hand's width away. Such a disc
/// would speak in the gap's dark for the open wall just over the seat; the
/// discs beside it speak there instead.
const GAP_M: f32 = 0.15;
const GAP_RAYS: u32 = 48;

/// How far off the surfaces a disc faces are: their harmonic mean, so the
/// near ones count.
fn clearance(blockers: &TriMesh, disc: &Disc, turn: f32) -> f32 {
    let n = normal(disc);
    let origin = pos(disc) + n * LIFT;
    let near: f32 = (0..GAP_RAYS)
        .filter_map(|i| {
            let (u, v) = even(i, GAP_RAYS, turn);
            let dir = round(n, (1.0 - u).sqrt(), v);
            blockers.raycast(Ray { origin, dir })
        })
        .map(|hit| 1.0 / hit.t.max(LIFT))
        .sum();
    GAP_RAYS as f32 / near
}

/// The share of a surface's surroundings, seen, under which it is buried.
const BURIED: f32 = 0.05;

/// A disc that takes light from next to nowhere is buried (the floor under a
/// flight case, the ground a hand's width under a floor) and is left out: it
/// would speak for the surface beside it, in black.
pub(crate) fn grid(baked: &Baked, lo: Vec3, dims: UVec3, cell: f32) -> Vec<u32> {
    let discs = &baked.discs;
    let silent = |i: usize| {
        let links = &baked.links[baked.starts[i] as usize..baked.starts[i + 1] as usize];
        let light: f32 = links.iter().map(|link| link.weight).sum();
        let sky = discs[i].sky.iter().sum::<f32>() / 3.0;
        discs[i].reach <= 0.0 || links.is_empty() || light + sky < BURIED
    };
    let cells = (dims.x * dims.y * dims.z) as usize;
    let touched = |disc: &Disc| {
        let p = pos(disc);
        let reach = disc.reach;
        let a = ((p - reach - lo) / cell)
            .floor()
            .max(Vec3::ZERO)
            .as_uvec3()
            .min(dims - 1);
        let b = ((p + reach - lo) / cell)
            .floor()
            .max(Vec3::ZERO)
            .as_uvec3()
            .min(dims - 1);
        (a.z..=b.z)
            .flat_map(move |z| (a.y..=b.y).flat_map(move |y| (a.x..=b.x).map(move |x| (x, y, z))))
            .filter_map(move |(x, y, z)| {
                let low = lo + UVec3::new(x, y, z).as_vec3() * cell;
                let nearest = p.clamp(low, low + cell);
                (nearest.distance(p) <= reach).then_some((x + dims.x * (y + dims.y * z)) as usize)
            })
    };
    let mut start = vec![0u32; cells + 1];
    for (i, disc) in discs.iter().enumerate() {
        if silent(i) {
            continue;
        }
        for c in touched(disc) {
            start[c + 1] += 1;
        }
    }
    for i in 0..cells {
        start[i + 1] += start[i];
    }
    let mut cursor = start.clone();
    let mut items = vec![0u32; start[cells] as usize];
    for (i, disc) in discs.iter().enumerate() {
        if silent(i) {
            continue;
        }
        for c in touched(disc) {
            items[cursor[c] as usize] = i as u32;
            cursor[c] += 1;
        }
    }
    start.extend(items);
    start
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    const WHITE: Vec3 = Vec3::splat(0.5);

    /// A quad as two faces, wound so its normal is `(b - a) x (d - a)`.
    fn quad(a: Vec3, b: Vec3, c: Vec3, d: Vec3) -> [Face; 2] {
        [[a, b, c], [a, c, d]].map(|corners| Face {
            corners,
            matte: WHITE,
            f0: Vec3::splat(0.04),
            roughness: 0.9,
            ground: false,
            glow: Vec3::ZERO,
        })
    }

    pub(crate) fn room(lo: Vec3, hi: Vec3) -> Vec<Face> {
        let p = |x: bool, y: bool, z: bool| {
            Vec3::new(
                if x { hi.x } else { lo.x },
                if y { hi.y } else { lo.y },
                if z { hi.z } else { lo.z },
            )
        };
        let centre = (lo + hi) * 0.5;
        let mut faces = Vec::new();
        for [a, b, c, d] in [
            [
                p(false, false, false),
                p(false, true, false),
                p(false, true, true),
                p(false, false, true),
            ],
            [
                p(true, false, false),
                p(true, true, false),
                p(true, true, true),
                p(true, false, true),
            ],
            [
                p(false, false, false),
                p(true, false, false),
                p(true, false, true),
                p(false, false, true),
            ],
            [
                p(false, true, false),
                p(true, true, false),
                p(true, true, true),
                p(false, true, true),
            ],
            [
                p(false, false, false),
                p(true, false, false),
                p(true, true, false),
                p(false, true, false),
            ],
            [
                p(false, false, true),
                p(true, false, true),
                p(true, true, true),
                p(false, true, true),
            ],
        ] {
            let inward = (b - a).cross(d - a).dot(centre - a) > 0.0;
            faces.extend(if inward {
                quad(a, b, c, d)
            } else {
                quad(a, d, c, b)
            });
        }
        faces
    }

    fn mesh(faces: &[Face]) -> Blockers {
        let positions: Vec<Vec3> = faces.iter().flat_map(|face| face.corners).collect();
        let triangles = (0..faces.len() as u32)
            .map(|i| [i * 3, i * 3 + 1, i * 3 + 2])
            .collect();
        Blockers {
            solid: TriMesh::new(positions, triangles),
            panes: None,
        }
    }

    pub(crate) fn baked(faces: &[Face], air: &[Vec3], spacing: f32) -> Baked {
        bake(
            faces,
            &mesh(faces),
            (air, UVec3::new(air.len() as u32, 1, 1)),
            Settings {
                spacing,
                error: 0.01,
                daylight: false,
                rays: 1,
            },
            &Task::quick(),
        )
        .expect("not stopped")
    }

    fn totals(baked: &Baked) -> Vec<f32> {
        baked
            .starts
            .windows(2)
            .map(|w| {
                baked.links[w[0] as usize..w[1] as usize]
                    .iter()
                    .map(|l| l.weight)
                    .sum()
            })
            .collect()
    }

    fn members(baked: &Baked, node: u32) -> std::ops::Range<usize> {
        let (discs, patches) = (baked.discs.len(), baked.patches.len());
        let node = node as usize;
        let patch = |p: &Patch| p.start as usize..(p.start + p.count) as usize;
        if node < discs {
            node..node + 1
        } else if node < discs + patches {
            patch(&baked.patches[node - discs])
        } else {
            let group = &baked.groups[node - discs - patches];
            let first = patch(&baked.patches[group.start as usize]);
            let last = patch(&baked.patches[(group.start + group.count - 1) as usize]);
            first.start..last.end
        }
    }

    /// In a closed room everything a surface sees is another surface, so
    /// the shares of light landing on a disc add up to all of it: none is
    /// lost to the sorting into patches and groups, and none is made.
    #[test]
    fn a_closed_room_loses_no_light() {
        let faces = room(Vec3::ZERO, Vec3::new(8.0, 6.0, 4.0));
        let baked = baked(&faces, &[Vec3::new(4.0, 3.0, 2.0)], 0.5);
        let area: f32 = baked.discs.iter().map(|d| d.area).sum();
        assert!(
            (area - 208.0).abs() < 1.0,
            "the discs stand for the room's {area} m2"
        );
        let totals = totals(&baked);
        let mean = totals[..baked.discs.len()].iter().sum::<f32>() / baked.discs.len() as f32;
        assert!(
            (mean - 1.0).abs() < 0.05,
            "a disc takes {mean} of the room's light"
        );
        // A point in the air has the whole room round it, and counts it by
        // size, not at a slant: four times what a face takes.
        for point in &totals[baked.discs.len()..=baked.discs.len()] {
            assert!((point - 4.0).abs() < 0.2, "an air point takes {point}");
        }
    }

    /// A bounce makes no light: a disc sends on less than it gets, though a
    /// venue model may be pure white and hold the same surface twice, and
    /// each copy is seen.
    #[test]
    fn bounced_light_dies_out() {
        let mut faces = room(Vec3::ZERO, Vec3::new(4.0, 4.0, 3.0));
        faces.extend_from_within(..);
        for face in &mut faces {
            face.matte = Vec3::ONE;
        }
        let baked = baked(&faces, &[], 0.5);
        for (disc, total) in baked.discs.iter().zip(totals(&baked)) {
            let sent = Vec3::from(disc.matte).max_element() * total;
            assert!(sent < 1.0, "a disc sends on {sent} of what it gets");
        }
    }

    /// Far surfaces are taken a group at a time: a disc has far fewer links
    /// than there are discs.
    #[test]
    fn far_surfaces_are_taken_together() {
        let faces = room(Vec3::ZERO, Vec3::new(20.0, 14.0, 7.0));
        let baked = baked(&faces, &[], 0.5);
        let per = baked.links.len() as f32 / baked.discs.len() as f32;
        assert!(
            per < baked.discs.len() as f32 / 20.0,
            "{per} links a disc of {}",
            baked.discs.len()
        );
        assert!(baked.groups.len() < baked.patches.len());
        assert!(baked.patches.len() < baked.discs.len());
    }

    /// A wall across a room: nothing on one side takes light from the
    /// other, and no patch has discs on both sides.
    #[test]
    fn a_wall_parts_the_light() {
        let mut faces = room(Vec3::ZERO, Vec3::new(8.0, 4.0, 3.0));
        let (a, b, c, d) = (
            Vec3::new(4.0, 0.0, 0.0),
            Vec3::new(4.0, 4.0, 0.0),
            Vec3::new(4.0, 4.0, 3.0),
            Vec3::new(4.0, 0.0, 3.0),
        );
        faces.extend(quad(a, b, c, d));
        faces.extend(quad(a, d, c, b));
        let baked = baked(&faces, &[], 0.5);
        // Which side a disc is on; a disc of the partition is on the side
        // it faces.
        let side = |disc: &Disc| disc.pos[0] + disc.normal[0] * 0.1 < 4.0;
        for patch in &baked.patches {
            let run = &baked.discs[patch.start as usize..(patch.start + patch.count) as usize];
            assert!(
                run.iter().all(|d| side(d) == side(&run[0])),
                "a patch straddles the wall"
            );
        }
        for (index, disc) in baked.discs.iter().enumerate() {
            for link in &baked.links[baked.starts[index] as usize..baked.starts[index + 1] as usize]
            {
                // A group may hold both sides; its weight is then from the
                // near side alone, which the total below checks.
                if (link.node as usize) < baked.discs.len() + baked.patches.len() {
                    let from = &baked.discs[members(&baked, link.node).start];
                    assert_eq!(side(from), side(disc), "light through the wall");
                }
            }
        }
        // Each half is a closed room of its own.
        let totals = totals(&baked);
        let discs = baked.discs.len();
        let mean = totals[..discs].iter().sum::<f32>() / discs as f32;
        assert!((mean - 1.0).abs() < 0.06, "a disc takes {mean}");
    }

    fn block(at: Vec3, size: Vec3) -> Vec<Face> {
        room(at, at + size)
            .into_iter()
            .map(|face| Face {
                corners: [face.corners[0], face.corners[2], face.corners[1]],
                ..face
            })
            .collect()
    }

    /// A thin thing in front of a wall (a tripod's leg) hides some of the
    /// room from it and parts nothing: no disc of the room gets a clip
    /// plane from it, which showed as the leg's outline on the wall.
    #[test]
    fn a_thin_thing_parts_no_surface() {
        let faces = room(Vec3::ZERO, Vec3::new(6.0, 6.0, 3.0));
        let leg = block(Vec3::new(2.0, 2.0, 0.0), Vec3::new(2.0, 0.04, 0.04));
        let mut all = faces.clone();
        all.extend(leg);
        let baked = bake(
            &faces,
            &mesh(&all),
            (&[], UVec3::ZERO),
            Settings {
                spacing: 0.5,
                error: 0.01,
                daylight: false,
                rays: 1,
            },
            &Task::quick(),
        )
        .expect("not stopped");
        assert!(
            baked.discs.iter().all(|disc| disc.clip == [[0.0; 4]; 2]),
            "the leg cut the floor in two"
        );
    }

    /// The floor under a case takes light from nowhere. Its discs are left
    /// out of the grid that finds discs: they would speak, in black, for
    /// the floor round the case.
    #[test]
    fn buried_discs_speak_for_nothing() {
        let mut faces = room(Vec3::ZERO, Vec3::new(8.0, 6.0, 4.0));
        faces.extend(block(Vec3::new(2.0, 2.0, 0.0), Vec3::new(3.0, 2.0, 1.0)));
        let baked = baked(&faces, &[], 0.5);
        let buried: Vec<usize> = (0..baked.discs.len())
            .filter(|&i| baked.starts[i] == baked.starts[i + 1])
            .collect();
        assert!(!buried.is_empty(), "the floor under the case is buried");
        let dims = UVec3::new(8, 6, 4);
        let cells = grid(&baked, Vec3::ZERO, dims, 1.0);
        let listed = &cells[(dims.x * dims.y * dims.z) as usize + 1..];
        assert!(!listed.is_empty());
        for i in buried {
            assert!(!listed.contains(&(i as u32)), "a buried disc is listed");
        }
    }

    /// A screen on a wall is far brighter than the wall, so nothing takes the
    /// two together: a far surface took the screen's light thinned over the
    /// wall, and a near one did not.
    #[test]
    fn a_glowing_panel_is_no_part_of_its_wall() {
        let mut faces = room(Vec3::ZERO, Vec3::new(8.0, 6.0, 4.0));
        for face in &mut faces[..1] {
            face.glow = Vec3::ONE;
        }
        let baked = baked(&faces, &[], 0.5);
        for group in &baked.groups {
            let run = &baked.patches[group.start as usize..(group.start + group.count) as usize];
            let discs = run
                .iter()
                .flat_map(|p| &baked.discs[p.start as usize..(p.start + p.count) as usize]);
            let glowing = discs.filter(|disc| disc.glow != 0).count() as u32;
            let whole: u32 = run.iter().map(|patch| patch.count).sum();
            assert!(glowing == 0 || glowing == whole, "{glowing} of {whole}");
        }
    }

    /// The wall behind a seat's back is dark, and says nothing for the wall
    /// over it, which its own discs still cover.
    #[test]
    fn the_wall_behind_a_seat_leaves_the_wall_over_it_alone() {
        let mut faces = room(Vec3::ZERO, Vec3::new(8.0, 6.0, 4.0));
        let back = |y: f32, flip: bool| {
            let corners = [(2.0, 0.4), (6.0, 0.4), (6.0, 1.0), (2.0, 1.0)];
            let [a, b, c, d] = corners.map(|(x, z)| Vec3::new(x, y, z));
            if flip {
                quad(d, c, b, a)
            } else {
                quad(a, b, c, d)
            }
        };
        faces.extend(back(0.05, false));
        faces.extend(back(0.08, true));
        let baked = baked(&faces, &[], 0.2);
        let dims = UVec3::new(8, 6, 4);
        let cells = grid(&baked, Vec3::ZERO, dims, 1.0);
        let on_wall = |low: f32, high: f32| {
            cells[(dims.x * dims.y * dims.z) as usize + 1..]
                .iter()
                .map(|&i| &baked.discs[i as usize])
                .filter(|disc| disc.normal[1] > 0.9 && disc.pos[1] < 0.01)
                .filter(|disc| (disc.pos[0] - 4.0).abs() < 1.8)
                .filter(|disc| (low..high).contains(&disc.pos[2]))
                .count()
        };
        assert_eq!(on_wall(0.5, 0.9), 0, "the gap speaks");
        assert!(on_wall(1.05, 1.5) > 0, "the wall over the seat does not");
    }

    /// Neither does the ground close under a floor, though a ray or two find
    /// their way in at its edge.
    #[test]
    fn a_floor_laid_on_the_ground_hides_it() {
        let mut faces = room(Vec3::ZERO, Vec3::new(8.0, 6.0, 4.0));
        let floor = |z: f32, inset: f32| {
            quad(
                Vec3::new(inset, inset, z),
                Vec3::new(8.0 - inset, inset, z),
                Vec3::new(8.0 - inset, 6.0 - inset, z),
                Vec3::new(inset, 6.0 - inset, z),
            )
        };
        faces.extend(floor(0.03, 0.05));
        let baked = bake(
            &faces,
            &mesh(&faces),
            (&[], UVec3::ZERO),
            Settings {
                spacing: 0.5,
                error: 0.01,
                daylight: false,
                rays: 32,
            },
            &Task::quick(),
        )
        .expect("not stopped");
        let dims = UVec3::new(8, 6, 4);
        let cells = grid(&baked, Vec3::ZERO, dims, 1.0);
        for &i in &cells[(dims.x * dims.y * dims.z) as usize + 1..] {
            let disc = &baked.discs[i as usize];
            let covered = (disc.pos[0] - 4.0).abs() < 3.0 && (disc.pos[1] - 3.0).abs() < 2.0;
            assert!(
                disc.normal[2] < 0.9 || disc.pos[2] > 0.01 || !covered,
                "the ground speaks through the floor"
            );
        }
    }

    #[test]
    fn a_bake_can_be_stopped() {
        let faces = room(Vec3::ZERO, Vec3::splat(4.0));
        let task = Task::quick();
        task.stop();
        let stopped = bake(
            &faces,
            &mesh(&faces),
            (&[], UVec3::ZERO),
            Settings {
                spacing: 0.5,
                error: 0.01,
                daylight: false,
                rays: 1,
            },
            &task,
        );
        assert!(stopped.is_none());
    }

    /// The share of the sky's light in the air there, from every side.
    fn share(sky: &AirSky) -> f32 {
        let faces = sky.faces.iter().flat_map(|face| &face[..3]);
        faces.sum::<f32>() / 18.0
    }

    #[test]
    fn the_sky_reaches_a_room_by_its_opening_alone() {
        let middle = Vec3::new(4.0, 3.0, 2.0);
        let closed = room(Vec3::ZERO, Vec3::new(8.0, 6.0, 4.0));
        // A wall is two faces: without its last, the room has an opening.
        let open: Vec<Face> = closed.iter().copied().skip(1).collect();
        let (dark, lit) = (baked(&closed, &[middle], 1.0), baked(&open, &[middle], 1.0));
        assert!(dark.air_sky[0].faces[0][3] > 0.99 && lit.air_sky[0].faces[0][3] > 0.9);
        assert_eq!(share(&dark.air_sky[0]), 0.0);
        assert!(dark.discs.iter().all(|disc| disc.sky == [0.0; 3]));
        assert!(share(&lit.air_sky[0]) > 0.0);
        // It sees the opening where it is.
        let floor = lit
            .discs
            .iter()
            .filter(|disc| disc.normal[2] > 0.9)
            .max_by(|a, b| a.sky[0].total_cmp(&b.sky[0]))
            .unwrap();
        assert!(floor.sky[0] > 0.0 && floor.pos[0] < 4.0);
    }

    /// Outdoors the height field answers for the sky: a beam overhead, and
    /// the inside of a case, are not rooms.
    #[test]
    fn a_beam_and_a_case_make_nothing_indoors() {
        let mut faces = quad(
            Vec3::ZERO,
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::new(10.0, 10.0, 0.0),
            Vec3::new(0.0, 10.0, 0.0),
        )
        .to_vec();
        faces.extend(block(Vec3::new(0.0, 4.8, 5.0), Vec3::new(10.0, 0.4, 0.4)));
        faces.extend(block(Vec3::new(1.0, 1.0, 0.0), Vec3::splat(1.0)));
        let air = [
            Vec3::new(5.0, 5.0, 1.0),
            Vec3::new(1.5, 1.5, 0.5),
            Vec3::new(2.5, 1.5, 0.5),
        ];
        for (at, sky) in air.iter().zip(&baked(&faces, &air, 1.0).air_sky) {
            let indoors = sky.faces[0][3];
            assert!(indoors < 0.05, "{at} is indoors: {indoors}");
        }
    }
}
