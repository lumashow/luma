//! Where people stand: parties of friends scattered over the floor, packed at
//! the front and loose at the back, clear of whatever stands on it.

use std::collections::{HashMap, HashSet};
use std::f32::consts::{PI, TAU};

use glam::{Vec2, Vec3};
use luma_scene::audience::DressCode;

use crate::chance::chance;

/// The least room between two people, metres, shoulder to shoulder in a pit.
pub(crate) const ELBOW_M: f32 = 0.5;
/// The most room strangers leave between them, metres.
const WIDEST_M: f32 = 2.4;
/// People to a square metre in a pit: they fit no closer.
const PIT: f32 = 2.4;
/// How steeply a crowd thins: at the back it is the front's by `exp(-THINS)`.
const THINS: f32 = 2.4;
/// How far apart the pockets and the gaps in a crowd are, metres.
const POCKET_M: f32 = 3.5;

/// Below this a thing standing on the floor is in the way, metres; above it
/// people walk under.
const HEADROOM_M: f32 = 2.0;
/// What people step over.
const STEP_M: f32 = 0.12;
/// Squares the floor is divided in to say what is in the way.
const SQUARE_M: f32 = 0.25;
/// People to a square metre where a crowd is comfortably full.
const FULL: f32 = 1.6;

/// The squares of the floor something stands on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Blocked(HashSet<(i32, i32)>);

impl Blocked {
    fn square(at: Vec2) -> (i32, i32) {
        let square = (at / SQUARE_M).floor();
        (square.x as i32, square.y as i32)
    }

    fn cover(&mut self, low: Vec2, high: Vec2) {
        let ((x0, y0), (x1, y1)) = (Self::square(low), Self::square(high));
        for x in x0..=x1 {
            self.0.extend((y0..=y1).map(|y| (x, y)));
        }
    }

    /// What these triangles, in the world, put in people's way.
    #[must_use]
    pub fn by(solids: impl Iterator<Item = [Vec3; 3]>) -> Self {
        let mut blocked = Self::default();
        for triangle in solids {
            // The part of it between a step and head height.
            let (mut low, mut high) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
            let mut meets = |p: Vec3| {
                low = low.min(p.truncate());
                high = high.max(p.truncate());
            };
            for i in 0..3 {
                let (a, b) = (triangle[i], triangle[(i + 1) % 3]);
                if (STEP_M..=HEADROOM_M).contains(&a.z) {
                    meets(a);
                }
                for level in [STEP_M, HEADROOM_M] {
                    if (a.z - level) * (b.z - level) < 0.0 {
                        meets(a.lerp(b, (level - a.z) / (b.z - a.z)));
                    }
                }
            }
            if low.x <= high.x {
                blocked.cover(low, high);
            }
        }
        blocked
    }
}

/// A floor for people.
#[derive(Clone, Debug, PartialEq)]
pub struct Floor {
    pub outline: Vec<Vec2>,
    /// What stands on it: trusses, a mixing desk. People keep out.
    pub blocked: Blocked,
    /// Its height, metres.
    pub height: f32,
    /// How full it is beside the others there are.
    pub density: f32,
    pub dress: DressCode,
    /// How many of its people ever take their phones out, 0 to 1.
    pub phones: f32,
    /// What they came to see.
    pub front: Vec2,
    /// The insides of the walls round it: nobody walks through one, and who
    /// leaves goes out by them.
    pub room: Option<(Vec2, Vec2)>,
}

/// Where somebody plays from: behind their gear, facing the house.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Decks {
    /// Between their feet, world space.
    pub at: Vec3,
    /// Which way they face, as [`crate::Person::heading`].
    pub heading: f32,
}

/// People who came together, and where they stand.
#[derive(Clone, Debug, PartialEq)]
pub struct Party {
    /// The floor they are on, as [`parties`] was given them.
    pub floor: usize,
    pub middle: Vec2,
    pub spots: Vec<Vec2>,
}

/// Where each of `size` friends stands round `middle`.
pub(crate) fn ring(middle: Vec2, size: usize, roll: impl Fn(u32) -> f32) -> Vec<Vec2> {
    if size == 1 {
        return vec![middle];
    }
    // A big circle leaves its middle to whoever dances in it.
    let between = if size > 5 { 0.85 } else { 0.66 + 0.2 * roll(0) };
    let radius = between / (2.0 * (PI / size as f32).sin());
    let turn = roll(1) * TAU;
    (0..size)
        .map(|member| {
            let angle = turn + TAU * member as f32 / size as f32;
            middle + Vec2::from_angle(angle) * radius * (0.94 + 0.16 * roll(2 + member as u32))
        })
        .collect()
}

pub(crate) fn inside(outline: &[Vec2], p: Vec2) -> bool {
    let mut within = false;
    for (i, a) in outline.iter().enumerate() {
        let b = outline[(i + 1) % outline.len()];
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
            within = !within;
        }
    }
    within
}

fn distance_to_edge(outline: &[Vec2], p: Vec2) -> f32 {
    (0..outline.len())
        .map(|i| {
            let (a, b) = (outline[i], outline[(i + 1) % outline.len()]);
            let along = ((p - a).dot(b - a) / (b - a).length_squared().max(1e-9)).clamp(0.0, 1.0);
            p.distance(a + (b - a) * along)
        })
        .fold(f32::MAX, f32::min)
}

impl Floor {
    /// The floor before a stage, on its audience's side (+Y), with room for
    /// `count` people. `rig` is as wide as the show; `room` is its walls'
    /// insides.
    #[must_use]
    pub fn before(
        blocked: Blocked,
        rig: (Vec2, Vec2),
        room: Option<(Vec2, Vec2)>,
        dress: DressCode,
        phones: f32,
        count: usize,
    ) -> Self {
        // The stage ends where little stands further out: a desk or a tower
        // in the crowd is in the crowd.
        let mut rows: Vec<i32> = blocked.0.iter().map(|square| square.1).collect();
        rows.sort_unstable();
        let edge = rows
            .get(rows.len() * 9 / 10)
            .map_or(rig.0.y, |row| (*row as f32 + 1.0) * SQUARE_M);
        let middle = (rig.0.x + rig.1.x) * 0.5;
        let half = ((rig.1.x - rig.0.x) * 0.5).clamp(4.0, 30.0);
        let deep = (count as f32 / FULL / (half * 2.0)).clamp(5.0, 60.0);
        let mut low = Vec2::new(middle - half, edge + 1.0);
        let mut high = Vec2::new(middle + half, edge + 1.0 + deep);
        if let Some((inside, outside)) = room {
            low = low.max(inside);
            high = high.min(outside);
        }
        Self {
            outline: vec![
                low,
                Vec2::new(high.x, low.y),
                high,
                Vec2::new(low.x, high.y),
            ],
            blocked,
            height: 0.0,
            density: 1.0,
            dress,
            phones,
            front: Vec2::new(middle, edge - 3.0),
            room,
        }
    }

    /// Whether someone can stand there without a shoulder in anything.
    #[must_use]
    pub fn holds(&self, p: Vec2) -> bool {
        inside(&self.outline, p)
            && distance_to_edge(&self.outline, p) >= ELBOW_M * 0.5
            && self.is_clear(p)
    }

    /// Whether nothing stands there, or within a shoulder of it.
    pub(crate) fn is_clear(&self, p: Vec2) -> bool {
        [Vec2::ZERO, Vec2::X, Vec2::NEG_X, Vec2::Y, Vec2::NEG_Y]
            .iter()
            .all(|side| {
                let shoulder = Blocked::square(p + *side * ELBOW_M * 0.5);
                !self.blocked.0.contains(&shoulder)
            })
    }

    fn size(&self) -> f32 {
        let edges = self.outline.iter().zip(self.outline.iter().cycle().skip(1));
        edges.map(|(a, b)| a.perp_dot(*b)).sum::<f32>().abs() * 0.5
    }

    pub(crate) fn bounds(&self) -> (Vec2, Vec2) {
        self.outline.iter().fold(
            (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)),
            |(low, high), p| (low.min(*p), high.max(*p)),
        )
    }

    /// Add parties of `count` people in all, fewer when the floor is full.
    fn fill(
        &self,
        floor: usize,
        count: usize,
        seed: u64,
        taken: &mut Taken,
        parties: &mut Vec<Party>,
    ) {
        if self.outline.len() < 3 {
            return;
        }
        let (low, high) = self.bounds();
        let crowding = Crowding::of(self, count, seed);
        let mut left = count;
        for attempt in 0..(count as u32).saturating_mul(60) {
            if left == 0 {
                break;
            }
            let roll = |what: u32| chance(seed, attempt, what);
            let middle = low + (high - low) * Vec2::new(roll(0), roll(1));
            let full = crowding.at(middle);
            if roll(2) > full / crowding.most || !self.holds(middle) {
                continue;
            }
            let apart = apart(full);
            let party = taken.count;
            let spots: Vec<Vec2> = ring(middle, size(roll(3)).min(left), |what| roll(4 + what))
                .into_iter()
                .filter(|at| {
                    let free = self.holds(*at) && taken.is_free(*at, apart, party);
                    if free {
                        taken.take(*at, party);
                    }
                    free
                })
                .collect();
            if !spots.is_empty() {
                taken.count += 1;
                left -= spots.len();
                parties.push(Party {
                    floor,
                    middle,
                    spots,
                });
            }
        }
    }
}

/// How many came together: some alone, most in twos, threes and fours, and
/// now and then enough for a circle.
fn size(roll: f32) -> usize {
    match roll {
        ..0.18 => 1,
        ..0.46 => 2,
        ..0.70 => 3,
        ..0.86 => 4,
        ..0.94 => 5,
        ..0.97 => 6,
        _ => 8,
    }
}

/// The room strangers leave where so many stand to a square metre.
pub(crate) fn apart(full: f32) -> f32 {
    (0.72 / full.max(1e-3).sqrt()).clamp(ELBOW_M, WIDEST_M)
}

/// How many people there are to a square metre all over a floor.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Crowding {
    front: Vec2,
    /// From the front to the nearest of the floor, and from there to its
    /// furthest, metres.
    nearest: f32,
    depth: f32,
    /// What it would be at the front with room for everyone there.
    peak: f32,
    /// The most it is anywhere.
    pub most: f32,
    seed: u64,
}

impl Crowding {
    /// `count` people on the floor, as thick at the front as it takes.
    pub fn of(floor: &Floor, count: usize, seed: u64) -> Self {
        let nearest = if inside(&floor.outline, floor.front) {
            0.0
        } else {
            distance_to_edge(&floor.outline, floor.front)
        };
        let furthest = floor
            .outline
            .iter()
            .map(|p| p.distance(floor.front))
            .fold(nearest, f32::max);
        let mut crowding = Self {
            front: floor.front,
            nearest,
            depth: (furthest - nearest).max(1.0),
            peak: 1.0,
            most: PIT,
            seed,
        };
        // Evenly over it, how thick each place is beside the front.
        let (low, high) = floor.bounds();
        let apart = ((high - low).element_product() / 3000.0).sqrt().max(0.05);
        let across = ((high - low) / apart).ceil();
        let places: Vec<f32> = (0..(across.x * across.y) as u32)
            .map(|i| {
                let (x, y) = (i % across.x as u32, i / across.x as u32);
                low + (Vec2::new(x as f32, y as f32) + 0.5) * apart
            })
            .filter(|p| floor.holds(*p))
            .map(|p| crowding.at(p))
            .collect();
        let holds =
            |peak: f32| places.iter().map(|it| (it * peak).min(PIT)).sum::<f32>() * apart * apart;
        let (mut few, mut many) = (0.0, 1e4);
        for _ in 0..40 {
            let peak = (few + many) * 0.5;
            if holds(peak) < count as f32 {
                few = peak;
            } else {
                many = peak;
            }
        }
        crowding.peak = many;
        let thickest = places.iter().copied().fold(0.0, f32::max);
        crowding.most = (thickest * many).clamp(1e-3, PIT);
        crowding
    }

    pub fn at(&self, p: Vec2) -> f32 {
        (self.peak * (-THINS * self.back(p)).exp() * self.pockets(p)).min(PIT)
    }

    /// How far back somebody there is, 0 at the front to 1.
    pub fn back(&self, p: Vec2) -> f32 {
        ((p.distance(self.front) - self.nearest) / self.depth).max(0.0)
    }

    /// People stand in pockets with gaps between them, not evenly.
    fn pockets(&self, p: Vec2) -> f32 {
        let at = p / POCKET_M;
        let (cell, along) = (at.floor(), at - at.floor());
        let along = along * along * (3.0 - 2.0 * along);
        let corner = |x: i32, y: i32| {
            chance(
                self.seed,
                (cell.x as i32 + x) as u32,
                (cell.y as i32 + y) as u32,
            )
        };
        let near = corner(0, 0) + (corner(1, 0) - corner(0, 0)) * along.x;
        let far = corner(0, 1) + (corner(1, 1) - corner(0, 1)) * along.x;
        0.4 + 1.2 * (near + (far - near) * along.y)
    }
}

/// Parties of `count` people over every floor there is, by how big and how
/// full each is. Fewer when they are full.
#[must_use]
pub fn parties(floors: &[Floor], count: usize, seed: u64) -> Vec<Party> {
    // Shared, so that nobody stands in somebody where two floors overlap.
    let mut taken = Taken {
        people: HashMap::new(),
        count: 0,
    };
    let mut parties = Vec::new();
    for (i, share) in shares(floors, count).into_iter().enumerate() {
        floors[i].fill(i, share, seed ^ i as u64, &mut taken, &mut parties);
    }
    parties
}

/// How many of `count` people are on each floor.
pub(crate) fn shares(floors: &[Floor], count: usize) -> Vec<usize> {
    let sizes = floors.iter().map(|floor| floor.size() * floor.density);
    let all: f32 = sizes.clone().sum();
    let (mut size, mut given) = (0.0, 0);
    sizes
        .map(|it| {
            size += it;
            let through = (count as f32 * size / all.max(1e-9)).round() as usize;
            let share = through - given;
            given = through;
            share
        })
        .collect()
}

/// People by the square they stand in, each with their party.
struct Taken {
    people: HashMap<(i32, i32), Vec<(Vec2, usize)>>,
    /// How many parties there are.
    count: usize,
}

impl Taken {
    fn key(p: Vec2) -> (i32, i32) {
        let square = (p / WIDEST_M).floor();
        (square.x as i32, square.y as i32)
    }

    fn take(&mut self, p: Vec2, party: usize) {
        self.people
            .entry(Self::key(p))
            .or_default()
            .push((p, party));
    }

    /// Whether strangers there have `apart` metres, and friends their elbows.
    fn is_free(&self, p: Vec2, apart: f32, party: usize) -> bool {
        let (x, y) = Self::key(p);
        (x - 1..=x + 1)
            .flat_map(|x| (y - 1..=y + 1).map(move |y| (x, y)))
            .filter_map(|key| self.people.get(&key))
            .flatten()
            .all(|(other, of)| other.distance(p) >= if *of == party { ELBOW_M } else { apart })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hall() -> Floor {
        let square = |x: f32, y: f32, w: f32, h: f32| {
            vec![
                Vec2::new(x, y),
                Vec2::new(x + w, y),
                Vec2::new(x + w, y + h),
                Vec2::new(x, y + h),
            ]
        };
        let mut blocked = Blocked::default();
        blocked.cover(Vec2::new(-2.0, 12.0), Vec2::new(2.0, 15.0));
        Floor {
            outline: square(-10.0, 2.0, 20.0, 20.0),
            blocked,
            height: 0.0,
            density: 1.0,
            dress: DressCode::Club,
            phones: 0.2,
            front: Vec2::ZERO,
            room: None,
        }
    }

    fn spots(floors: &[Floor], count: usize, seed: u64) -> Vec<Vec2> {
        let parties = parties(floors, count, seed);
        parties.into_iter().flat_map(|party| party.spots).collect()
    }

    #[test]
    fn people_keep_apart_and_out_of_what_stands_on_the_floor() {
        let floor = hall();
        let spots = spots(std::slice::from_ref(&floor), 500, 1);
        assert_eq!(spots.len(), 500);
        for (i, a) in spots.iter().enumerate() {
            assert!(floor.holds(*a));
            for b in &spots[..i] {
                assert!(a.distance(*b) >= ELBOW_M);
            }
        }
    }

    #[test]
    fn a_truss_overhead_blocks_only_where_its_legs_stand() {
        let wall = |x: f32, low: f32, high: f32| {
            [
                Vec3::new(x, 5.0, low),
                Vec3::new(x + 0.3, 5.0, high),
                Vec3::new(x, 5.3, high),
            ]
        };
        let beam = [
            Vec3::new(-5.0, 5.0, 4.0),
            Vec3::new(5.0, 5.0, 4.0),
            Vec3::new(5.0, 5.3, 4.3),
        ];
        let mut floor = hall();
        floor.blocked = Blocked::by([wall(-5.0, 0.0, 4.0), wall(4.7, 0.0, 4.0), beam].into_iter());
        assert!(floor.holds(Vec2::new(0.0, 5.1)));
        assert!(!floor.holds(Vec2::new(-4.9, 5.1)));
    }

    #[test]
    fn a_crowd_thins_toward_the_back_however_big_it_is() {
        for count in [80, 300, 550] {
            let spots = spots(&[hall()], count, 2);
            assert!(spots.len() * 10 > count * 9, "{} of {count}", spots.len());
            let within = |near: f32, far: f32| {
                let there = |at: &&Vec2| (near..far).contains(&at.y);
                spots.iter().filter(there).count()
            };
            // Bands as deep as each other.
            let (front, middle, back) = (within(2.0, 7.0), within(7.0, 12.0), within(17.0, 22.0));
            assert!(
                front > middle && middle > back && front > 2 * back,
                "{count}: {front}, {middle}, {back}"
            );
        }
    }

    #[test]
    fn a_full_floor_takes_no_more() {
        let spots = spots(&[hall()], 20_000, 3);
        assert!(spots.len() < 20_000 && spots.len() > 700);
    }

    #[test]
    fn each_floor_gets_people_by_its_size_and_density() {
        let area = |x: f32, density: f32, height: f32| Floor {
            outline: vec![
                Vec2::new(x, 0.0),
                Vec2::new(x + 10.0, 0.0),
                Vec2::new(x + 10.0, 10.0),
                Vec2::new(x, 10.0),
            ],
            blocked: Blocked::default(),
            height,
            density,
            dress: DressCode::Club,
            phones: 0.2,
            front: Vec2::new(0.0, -5.0),
            room: None,
        };
        // The second and third overlap.
        let floors = [
            area(-20.0, 1.0, 0.0),
            area(0.0, 0.5, 1.0),
            area(8.0, 0.0, 0.0),
        ];
        let mut on = [0; 3];
        for party in parties(&floors, 90, 4) {
            on[party.floor] += party.spots.len();
            let inside = |at: &Vec2| inside(&floors[party.floor].outline, *at);
            assert!(party.spots.iter().all(inside));
        }
        assert_eq!(on, [60, 30, 0]);

        let packed = [area(0.0, 1.0, 0.0), area(5.0, 1.0, 0.0)];
        let spots = spots(&packed, 200, 5);
        for (i, a) in spots.iter().enumerate() {
            assert!(spots[..i].iter().all(|b| a.distance(*b) >= ELBOW_M));
        }
    }
}
