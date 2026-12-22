//! How people get from one place to another: round what stands on the floor,
//! by the gaps in the crowd, and where somebody has just made a way through.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use glam::Vec2;

use crate::place::{inside, Floor};

/// The side of a cell, metres: what one person walking takes up.
const CELL_M: f32 = 0.5;
/// The most cells there are along a side; a larger floor has larger cells.
const MOST_CELLS: f32 = 320.0;
/// How far from the crowd somebody is before they have left, metres.
const OUT_M: f32 = 16.0;
/// How far into a wall somebody who leaves by it goes, metres.
const THROUGH_M: f32 = 0.9;
/// How much further a cell is for each person who stands in it.
const SQUEEZE: f32 = 1.6;
/// How much of that a way everybody takes saves.
const WORN: f32 = 0.85;
/// Which way someone who leaves goes, radians from straight away from the
/// front.
const LEAVES: [f32; 5] = [0.0, 0.7, -0.7, 1.4, -1.4];

/// The ground people of one height walk on.
pub(crate) struct Ways {
    low: Vec2,
    cell: f32,
    across: usize,
    down: usize,
    /// Where there is room to walk.
    open: Vec<bool>,
    /// How many people stand in each cell.
    people: Vec<u8>,
    /// How lately and how often each was walked through.
    worn: Vec<f32>,
    /// The ways out, each from the last of the floor to where nobody sees
    /// them. None where the only way off is a jump.
    pub exits: Vec<[Vec2; 2]>,
    search: Search,
}

/// What finding a way needs, kept from one to the next.
#[derive(Default)]
struct Search {
    /// The cost to each cell, for those `seen` says were reached this time.
    cost: Vec<f32>,
    from: Vec<u32>,
    seen: Vec<u32>,
    round: u32,
}

impl Ways {
    /// The ground of `floors`, all of one height.
    pub fn over(floors: &[&Floor]) -> Self {
        let bounds = |far: f32| {
            let (low, high) = floors.iter().fold(
                (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)),
                |(low, high), floor| {
                    let (l, h) = floor.bounds();
                    (low.min(l), high.max(h))
                },
            );
            (low - far, high + far)
        };
        let ground = floors.first().is_none_or(|floor| floor.height.abs() < 0.3);
        let (low, high) = bounds(if ground { OUT_M + 1.0 } else { 0.0 });
        let cell = CELL_M.max((high - low).max_element() / MOST_CELLS);
        let size = ((high - low) / cell).ceil().max(Vec2::ONE);
        let (across, down) = (size.x as usize, size.y as usize);
        // Off its floors people walk where the stage is not.
        let nearest = |floor: &Floor| {
            let from = |p: &Vec2| p.distance(floor.front);
            let within = inside(&floor.outline, floor.front);
            let near = floor.outline.iter().map(from).fold(f32::MAX, f32::min);
            if within {
                0.0
            } else {
                near
            }
        };
        let clear: Vec<f32> = floors.iter().map(|floor| nearest(floor)).collect();
        let open = (0..across * down)
            .map(|i| {
                let p = low + (Vec2::new((i % across) as f32, (i / across) as f32) + 0.5) * cell;
                let on = floors.iter().any(|floor| inside(&floor.outline, p));
                let off = ground
                    && floors.iter().zip(&clear).all(|(floor, near)| {
                        let indoors = floor
                            .room
                            .is_none_or(|(low, high)| p.cmpgt(low).all() && p.cmplt(high).all());
                        indoors && p.distance(floor.front) > *near
                    });
                (on || off) && floors.iter().all(|floor| floor.is_clear(p))
            })
            .collect();
        let mut ways = Self {
            low,
            cell,
            across,
            down,
            open,
            people: vec![0; across * down],
            worn: vec![0.0; across * down],
            exits: Vec::new(),
            search: Search::default(),
        };
        if ground {
            ways.exits = ways.ways_out(floors);
        }
        ways
    }

    fn ways_out(&self, floors: &[&Floor]) -> Vec<[Vec2; 2]> {
        let mut exits = Vec::new();
        for floor in floors {
            let (low, high) = floor.bounds();
            let middle = (low + high) * 0.5;
            let away = (middle - floor.front).normalize_or(Vec2::Y);
            let round = |p: Vec2| floors.iter().any(|floor| inside(&floor.outline, p));
            for turn in LEAVES {
                let way = Vec2::from_angle(turn).rotate(away);
                let step = |i: u32| middle + way * (i as f32 * self.cell);
                let edge = (0..2000).take_while(|i| round(step(*i))).count() as u32;
                let far = edge + (OUT_M / self.cell) as u32;
                let last = (edge..=far).take_while(|i| self.is_open(step(*i))).last();
                let Some(last) = last.map(step) else {
                    continue;
                };
                let walled = floor.room.is_some_and(|(low, high)| {
                    let next = last + way * (self.cell * 1.5);
                    !(next.cmpgt(low).all() && next.cmplt(high).all())
                });
                if walled {
                    exits.push([last, last + way * (THROUGH_M + self.cell)]);
                } else if last.distance(step(far)) < self.cell {
                    exits.push([last, last]);
                }
            }
        }
        exits
    }

    fn cell(&self, p: Vec2) -> Option<usize> {
        let at = ((p - self.low) / self.cell).floor();
        let within = at.cmpge(Vec2::ZERO).all()
            && (at.x as usize) < self.across
            && (at.y as usize) < self.down;
        within.then(|| at.y as usize * self.across + at.x as usize)
    }

    fn middle(&self, cell: usize) -> Vec2 {
        let at = Vec2::new((cell % self.across) as f32, (cell / self.across) as f32);
        self.low + (at + 0.5) * self.cell
    }

    pub fn is_open(&self, p: Vec2) -> bool {
        self.cell(p).is_some_and(|cell| self.open[cell])
    }

    /// Say where everyone stands now, and let old ways close.
    pub fn stand(&mut self, people: impl Iterator<Item = Vec2>) {
        self.people.fill(0);
        for p in people {
            if let Some(cell) = self.cell(p) {
                self.people[cell] = self.people[cell].saturating_add(1);
            }
        }
        for worn in &mut self.worn {
            *worn *= 0.99;
        }
    }

    /// Somebody walks here.
    pub fn wear(&mut self, p: Vec2) {
        if let Some(cell) = self.cell(p) {
            self.worn[cell] = (self.worn[cell] + 0.2).min(1.0);
        }
    }

    /// The open cell nearest to `p`, within a few.
    fn open_near(&self, p: Vec2) -> Option<usize> {
        if let Some(cell) = self.cell(p).filter(|cell| self.open[*cell]) {
            return Some(cell);
        }
        (-4..=4)
            .flat_map(|y| (-4..=4).map(move |x| Vec2::new(x as f32, y as f32)))
            .filter_map(|by| self.cell(p + by * self.cell))
            .filter(|cell| self.open[*cell])
            .min_by(|a, b| {
                let far = |cell: usize| self.middle(cell).distance_squared(p);
                far(*a).total_cmp(&far(*b))
            })
    }

    /// The corners of a way from one place to another; none when there is no
    /// way.
    pub fn find(&mut self, from: Vec2, to: Vec2) -> Option<Vec<Vec2>> {
        let (start, end) = (self.open_near(from)?, self.open_near(to)?);
        let mut search = std::mem::take(&mut self.search);
        let found = self.search(&mut search, start, end);
        let path = found.then(|| {
            let mut path = vec![to];
            let mut at = end;
            while at != start {
                path.push(self.middle(at));
                at = search.from[at] as usize;
            }
            path.reverse();
            path
        });
        self.search = search;
        path
    }

    fn search(&self, search: &mut Search, start: usize, end: usize) -> bool {
        search.cost.resize(self.open.len(), 0.0);
        search.from.resize(self.open.len(), 0);
        search.seen.resize(self.open.len(), 0);
        search.round += 1;
        let place = |cell: usize| ((cell % self.across) as i32, (cell / self.across) as i32);
        let goal = place(end);
        let ahead = |cell: usize| {
            let (x, y) = place(cell);
            (((x - goal.0).pow(2) + (y - goal.1).pow(2)) as f32).sqrt()
        };
        // Ordered by whole thousandths, which are numbers that compare.
        let order = |cost: f32| Reverse((cost * 1000.0) as u32);
        let mut next = BinaryHeap::from([(order(ahead(start)), start as u32)]);
        (search.cost[start], search.seen[start]) = (0.0, search.round);
        while let Some((Reverse(rank), cell)) = next.pop() {
            let cell = cell as usize;
            if cell == end {
                return true;
            }
            let so_far = search.cost[cell];
            if rank > ((so_far + ahead(cell)) * 1000.0) as u32 + 1 {
                continue;
            }
            let (x, y) = place(cell);
            for (dx, dy) in [
                (1, 0),
                (-1, 0),
                (0, 1),
                (0, -1),
                (1, 1),
                (1, -1),
                (-1, 1),
                (-1, -1),
            ] {
                let there = |x: i32, y: i32| {
                    let within =
                        (0..self.across as i32).contains(&x) && (0..self.down as i32).contains(&y);
                    let cell = || y as usize * self.across + x as usize;
                    within.then(cell).filter(|cell| self.open[*cell])
                };
                let Some(to) = there(x + dx, y + dy) else {
                    continue;
                };
                // Not across the corner of something.
                if there(x + dx, y).is_none() || there(x, y + dy).is_none() {
                    continue;
                }
                let crowd = SQUEEZE * f32::from(self.people[to].min(4));
                let length = if dx != 0 && dy != 0 { 1.414 } else { 1.0 };
                let cost = so_far + length * (1.0 + crowd * (1.0 - WORN * self.worn[to]));
                if search.seen[to] != search.round || cost < search.cost[to] {
                    search.seen[to] = search.round;
                    search.cost[to] = cost;
                    search.from[to] = cell as u32;
                    next.push((order(cost + ahead(to)), to as u32));
                }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::place::Blocked;
    use glam::Vec3;
    use luma_scene::audience::DressCode;

    fn floor(blocked: Blocked, room: Option<(Vec2, Vec2)>) -> Floor {
        Floor {
            outline: vec![
                Vec2::new(-10.0, 2.0),
                Vec2::new(10.0, 2.0),
                Vec2::new(10.0, 22.0),
                Vec2::new(-10.0, 22.0),
            ],
            blocked,
            height: 0.0,
            density: 1.0,
            dress: DressCode::Club,
            front: Vec2::new(0.0, -2.0),
            room,
        }
    }

    #[test]
    fn a_way_goes_round_what_is_in_it() {
        let wall = [
            Vec3::new(-6.0, 10.0, 0.0),
            Vec3::new(6.0, 10.2, 0.0),
            Vec3::new(0.0, 10.1, 2.0),
        ];
        let floor = floor(Blocked::by([wall].into_iter()), None);
        let mut ways = Ways::over(&[&floor]);
        let (from, to) = (Vec2::new(0.0, 6.0), Vec2::new(0.0, 14.0));
        let path = ways.find(from, to).expect("a way round");
        assert!(path.iter().all(|p| floor.is_clear(*p)));
        assert!(path.windows(2).all(|leg| leg[0].distance(leg[1]) < 1.0));
        assert!(path.iter().any(|p| p.x.abs() > 5.5), "through the wall");
        assert_eq!(path.last(), Some(&to));
    }

    #[test]
    fn a_way_goes_round_a_crowd_unless_it_is_worn() {
        let mut ways = Ways::over(&[&floor(Blocked::default(), None)]);
        let crowd: Vec<Vec2> = (0..600)
            .map(|i| Vec2::new((i % 24) as f32 * 0.5 - 6.0, 7.5 + (i / 24) as f32 * 0.3))
            .collect();
        ways.stand(crowd.iter().copied());
        let (from, to) = (Vec2::new(0.0, 5.0), Vec2::new(0.0, 17.0));
        let widest = |path: Vec<Vec2>| path.iter().map(|p| p.x.abs()).fold(0.0, f32::max);
        assert!(widest(ways.find(from, to).expect("a way")) > 5.5);
        for i in 0..400 {
            ways.wear(Vec2::new(0.0, 5.0 + (i % 40) as f32 * 0.3));
        }
        assert!(widest(ways.find(from, to).expect("a way")) < 2.0);
    }

    #[test]
    fn people_leave_away_from_the_stage_and_by_the_walls() {
        let field = floor(Blocked::default(), None);
        let ways = Ways::over(&[&field]);
        assert!(!ways.exits.is_empty());
        for [_, out] in &ways.exits {
            assert!(out.y > 0.0 && !inside(&field.outline, *out));
        }
        let room = (Vec2::new(-12.0, -6.0), Vec2::new(12.0, 24.0));
        let hall = floor(Blocked::default(), Some(room));
        let ways = Ways::over(&[&hall]);
        assert!(!ways.exits.is_empty());
        for [last, out] in &ways.exits {
            let within = |p: &Vec2| p.cmpgt(room.0).all() && p.cmplt(room.1).all();
            assert!(within(last) && !within(out));
        }
    }

    #[test]
    fn nobody_leaves_a_balcony() {
        let mut balcony = floor(Blocked::default(), None);
        balcony.height = 3.0;
        let ways = Ways::over(&[&balcony]);
        assert!(ways.exits.is_empty());
        assert!(!ways.is_open(Vec2::new(0.0, 23.0)));
    }
}
