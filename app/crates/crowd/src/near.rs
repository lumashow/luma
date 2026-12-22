//! Who stands near a place.

use glam::Vec2;

/// The side of a square, metres.
const SQUARE_M: f32 = 1.0;
const MOST_SQUARES: f32 = 400.0;

/// Everyone by the square they stand in.
#[derive(Default)]
pub(crate) struct Near {
    low: Vec2,
    square: f32,
    across: usize,
    down: usize,
    /// Where each square's people begin in `people`; one more than there are.
    starts: Vec<u32>,
    people: Vec<(Vec2, u32)>,
}

impl Near {
    /// Forget everyone, and remember these.
    pub fn stand(&mut self, people: impl Iterator<Item = (Vec2, u32)> + Clone) {
        let (low, high) = people.clone().fold(
            (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)),
            |(low, high), (p, _)| (low.min(p), high.max(p)),
        );
        self.people.clear();
        self.starts.clear();
        if low.x > high.x {
            (self.across, self.down) = (0, 0);
            return;
        }
        self.low = low;
        self.square = SQUARE_M.max((high - low).max_element() / MOST_SQUARES);
        let size = ((high - low) / self.square).floor();
        (self.across, self.down) = (size.x as usize + 1, size.y as usize + 1);
        // Counted, then dealt out from the back of each square's run.
        self.starts.resize(self.across * self.down + 1, 0);
        for (p, _) in people.clone() {
            let square = self.square_of(p);
            self.starts[square] += 1;
        }
        let mut end = 0;
        for start in &mut self.starts {
            end += *start;
            *start = end;
        }
        self.people.resize(end as usize, (Vec2::ZERO, 0));
        for one in people {
            let square = self.square_of(one.0);
            self.starts[square] -= 1;
            self.people[self.starts[square] as usize] = one;
        }
    }

    fn square_of(&self, p: Vec2) -> usize {
        let at = (p - self.low) / self.square;
        at.y as usize * self.across + at.x as usize
    }

    /// Everyone within `reach` of `p`, with how far they are.
    pub fn within(&self, p: Vec2, reach: f32) -> impl Iterator<Item = (f32, Vec2, u32)> + '_ {
        let squares = |low: f32, high: f32, most: usize| {
            let first = ((low / self.square).floor().max(0.0) as usize).min(most);
            // One past the last, and none at all for a place outside.
            let last = ((high / self.square).floor() + 1.0).max(0.0) as usize;
            first..last.min(most)
        };
        let at = p - self.low;
        let columns = squares(at.x - reach, at.x + reach, self.across);
        squares(at.y - reach, at.y + reach, self.down)
            .filter(move |_| !columns.is_empty())
            .flat_map({
                let columns = squares(at.x - reach, at.x + reach, self.across);
                move |y| {
                    let row = y * self.across;
                    let run = self.starts[row + columns.start]..self.starts[row + columns.end];
                    &self.people[run.start as usize..run.end as usize]
                }
            })
            .filter_map(move |&(other, who)| {
                let far = other.distance(p);
                (far < reach).then_some((far, other, who))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chance::chance;

    #[test]
    fn everyone_near_is_found_and_nobody_else() {
        let people: Vec<(Vec2, u32)> = (0..500)
            .map(|i| (Vec2::new(chance(1, i, 0), chance(1, i, 1)) * 20.0 - 7.0, i))
            .collect();
        let mut near = Near::default();
        assert_eq!(near.within(Vec2::ZERO, 5.0).count(), 0);
        near.stand(people.iter().copied());
        for at in [Vec2::ZERO, Vec2::new(-7.0, 13.0), Vec2::new(40.0, -3.0)] {
            for reach in [0.4, 1.9, 6.0] {
                let mut found: Vec<u32> = near.within(at, reach).map(|(_, _, who)| who).collect();
                found.sort_unstable();
                let there = people.iter().filter(|(p, _)| p.distance(at) < reach);
                assert_eq!(found, there.map(|(_, who)| *who).collect::<Vec<_>>());
            }
        }
    }
}
