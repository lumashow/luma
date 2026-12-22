//! Where everyone is and which way they face: parties that turn to each other
//! and to the stage, move somewhere better, go out for a while and come back,
//! or go home and are followed by others.

use std::ops::Range;

use glam::Vec2;

use crate::chance::chance;
use crate::library::Library;
use crate::night::{Night, STEP_S};
use crate::place::{Decks, apart, ring};

/// How often a party moves to another spot, goes home, and somebody of it
/// goes out for a while, a second.
const MOVES_ON: f32 = 1.0 / 700.0;
const GOES_HOME: f32 = 1.0 / 1800.0;
const GOES_OUT: f32 = 1.0 / 1100.0;
/// Ways looked for in one step: each takes the best part of a millisecond.
const LOOKS: usize = 3;
/// How long after each other friends set off, seconds.
const FILE_S: f64 = 0.9;
/// How quickly somebody turns, radians a second: on the spot, and walking.
const TURNS: f32 = 1.7;
const STEERS: f32 = 4.0;
/// How far off someone faces before they shift their feet, radians.
const SLACK: f32 = 0.22;
/// How quickly somebody gets going, metres a second squared.
const STARTS: f32 = 1.6;
/// How close somebody walking comes before those who stand there give way,
/// metres.
const ROOM_M: f32 = 0.62;
/// The furthest anyone steps aside, metres.
const ASIDE_M: f32 = 0.45;
/// How many people within a metre make somebody edge past them.
const TIGHT: usize = 3;

/// Friends, and where on which floor they are.
#[derive(Clone, Debug)]
pub(crate) struct Party {
    pub floor: usize,
    /// Index into the night's ways.
    pub ways: usize,
    pub middle: Vec2,
    pub members: Range<u32>,
    /// They are who plays, not who came to hear it.
    pub decks: Option<Decks>,
    /// They dance to each other, in a circle when there are enough of them,
    /// not to the stage.
    pub inward: bool,
    /// The second of the night they make up their minds again.
    pub until: f64,
    /// They have had enough: once they are out others come instead.
    pub over: bool,
    /// How many parties were these before them.
    pub visit: u32,
}

/// Where somebody goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum To {
    /// To their own spot.
    Spot,
    /// Out, for so many seconds.
    Out(f64),
}

/// What somebody's feet do.
#[derive(Clone, Debug)]
pub(crate) enum Doing {
    /// At their spot.
    Here,
    /// About to go, at this second of the night.
    Leaving { at: f64, to: To },
    /// On their way, at a leg of it.
    Walking { way: Vec<Vec2>, leg: usize, to: To },
    /// Not in the venue until this second of the night.
    Gone { until: f64 },
}

/// Where somebody is at the end of a step.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stance {
    pub at: Vec2,
    pub heading: f32,
    /// How far they have walked tonight, metres.
    pub walked: f64,
}

#[derive(Clone, Debug)]
pub(crate) struct Feet {
    pub doing: Doing,
    pub now: Stance,
    /// A step ago: they are drawn between the two.
    pub before: Stance,
    /// Metres a second.
    speed: f32,
    /// How far they stand from their spot to let people by.
    aside: Vec2,
    /// People press round them.
    pub tight: bool,
}

impl Feet {
    pub fn at(spot: Vec2, heading: f32) -> Self {
        let now = Stance {
            at: spot,
            heading,
            walked: 0.0,
        };
        Self {
            doing: Doing::Here,
            now,
            before: now,
            speed: 0.0,
            aside: Vec2::ZERO,
            tight: false,
        }
    }

    pub fn is_walking(&self) -> bool {
        matches!(self.doing, Doing::Walking { .. })
    }

    pub fn is_gone(&self) -> bool {
        matches!(self.doing, Doing::Gone { .. })
    }
}

/// The heading of somebody who looks along `way`.
pub(crate) fn heading(way: Vec2) -> f32 {
    way.x.atan2(-way.y)
}

/// From one heading to another, the short way round.
fn turn(from: f32, to: f32) -> f32 {
    let pi = std::f32::consts::PI;
    (to - from + pi).rem_euclid(2.0 * pi) - pi
}

impl Stance {
    /// Between this and a later one.
    pub fn toward(&self, later: &Self, along: f32) -> Self {
        Self {
            at: self.at.lerp(later.at, along),
            heading: self.heading + turn(self.heading, later.heading) * along,
            walked: self.walked + (later.walked - self.walked) * f64::from(along),
        }
    }
}

impl Night {
    /// Everybody's feet, one step on.
    pub(crate) fn mill(&mut self) {
        for i in 0..self.parties.len() {
            self.decide(i);
        }
        self.renew();
        self.set_off();
        for (index, ways) in self.ways.iter_mut().enumerate() {
            let standing = self.feet.iter().zip(&self.people).filter(|(feet, person)| {
                !feet.is_gone() && self.parties[person.party as usize].ways == index
            });
            ways.stand(standing.map(|(feet, _)| feet.now.at));
        }
        for i in 0..self.feet.len() {
            self.feet[i].before = self.feet[i].now;
            if self.feet[i].is_walking() {
                self.walk(i);
            }
        }
        for i in 0..self.feet.len() {
            self.stand(i);
        }
        let there = self.feet.iter().enumerate();
        let there = there.filter(|(_, feet)| !feet.is_gone());
        self.near
            .stand(there.map(|(i, feet)| (feet.now.at, i as u32)));
    }

    /// What a party does next, if it is all there.
    fn decide(&mut self, i: usize) {
        let party = &self.parties[i];
        let members = party.members.clone();
        let here = |who: u32| matches!(self.feet[who as usize].doing, Doing::Here);
        if party.over || party.decks.is_some() || !members.clone().all(here) {
            return;
        }
        let size = members.len();
        let moment = self.moment(self.steps);
        let roll = |what: u32| chance(moment, i as u32, 48 + what);
        let dt = STEP_S as f32;
        // Nobody walks off in the middle of a drop.
        let restless = if self.playing {
            1.5 - 1.2 * self.heard.energy
        } else {
            1.0
        };
        let (at, now) = (roll(0) / (dt * restless), self.now);
        let home = GOES_HOME;
        let moves = home + MOVES_ON;
        let out = moves + GOES_OUT * size as f32;
        let leaves = !self.ways[party.ways].exits.is_empty();
        let file = |feet: &mut [Feet], who: Range<u32>, to: To| {
            for (behind, who) in who.enumerate() {
                feet[who as usize].doing = Doing::Leaving {
                    at: now + FILE_S * behind as f64,
                    to,
                };
            }
        };
        if at < home && leaves {
            self.parties[i].over = true;
            let away = 5.0 + 40.0 * f64::from(roll(1));
            file(&mut self.feet, members, To::Out(away));
        } else if (home..moves).contains(&at) {
            if let Some((middle, spots)) = self.free(i, self.steps as u32) {
                self.parties[i].middle = middle;
                for (who, spot) in members.clone().zip(spots) {
                    self.people[who as usize].spot = spot;
                }
                file(&mut self.feet, members, To::Spot);
            }
        } else if (moves..out).contains(&at) && leaves {
            // Alone, or with one of the others.
            let first = members.start + (roll(1) * size as f32) as u32;
            let last = (first + if roll(2) < 0.35 { 2 } else { 1 }).min(members.end);
            let away = 25.0 + 120.0 * f64::from(roll(3));
            file(&mut self.feet, first..last, To::Out(away));
        } else if now >= party.until {
            let inward = roll(4) < self.sociable(i);
            let party = &mut self.parties[i];
            party.inward = inward;
            party.until = now + 15.0 + 50.0 * f64::from(roll(5));
        }
    }

    /// How likely a party is to turn to each other: the further back and the
    /// less goes on, the more.
    pub(crate) fn sociable(&self, i: usize) -> f32 {
        let party = &self.parties[i];
        let back = self.crowding[party.floor].back(party.middle);
        let quiet = if self.playing {
            0.25 * (0.6 - self.heard.energy)
        } else {
            0.25
        };
        match party.members.len() {
            1 => 0.0,
            6.. => 1.0,
            size => 0.16 + 0.04 * size as f32 + 0.4 * back.min(1.0) + quiet,
        }
    }

    /// Room for party `i` somewhere else on its floor, by how full each place
    /// ought to be.
    fn free(&self, i: usize, seed: u32) -> Option<(Vec2, Vec<Vec2>)> {
        let party = &self.parties[i];
        let (floor, crowding) = (&self.floors[party.floor], &self.crowding[party.floor]);
        let (low, high) = floor.bounds();
        (0..24).find_map(|attempt| {
            let roll =
                |what: u32| chance(self.seed ^ u64::from(seed), attempt << 20 | i as u32, what);
            let middle = low + (high - low) * Vec2::new(roll(0), roll(1));
            let full = crowding.at(middle);
            if roll(2) > full / crowding.most || !floor.holds(middle) {
                return None;
            }
            let spots = ring(middle, party.members.len(), |what| roll(4 + what));
            let apart = apart(full) * 0.85;
            let taken = |spot: &Vec2| {
                self.people.iter().enumerate().any(|(who, person)| {
                    person.spot.distance_squared(*spot) < apart * apart
                        && !party.members.contains(&(who as u32))
                        && !self.parties[person.party as usize].over
                })
            };
            let fits = spots.iter().all(|spot| floor.holds(*spot) && !taken(spot));
            fits.then_some((middle, spots))
        })
    }

    /// Others come instead of one of the parties that went home.
    fn renew(&mut self) {
        let gone = |party: &Party| {
            let mut members = party.members.clone();
            party.over && members.all(|who| self.feet[who as usize].is_gone())
        };
        let Some(i) = self.parties.iter().position(gone) else {
            return;
        };
        let Some((middle, spots)) = self.free(i, !(self.steps as u32)) else {
            return;
        };
        let party = &mut self.parties[i];
        party.over = false;
        party.middle = middle;
        party.visit += 1;
        let (members, visit) = (party.members.clone(), party.visit);
        for (who, spot) in members.zip(spots) {
            self.people[who as usize] = self.persona(who, i as u32, visit, spot);
        }
    }

    /// Who is about to go finds a way, a few at a time.
    fn set_off(&mut self) {
        let now = self.now;
        let mut looks = 0;
        // From somebody else each step, so that all get their turn.
        let (count, first) = (self.feet.len(), self.steps as usize * 97);
        for who in (0..count).map(|i| (i + first) % count) {
            if looks == LOOKS {
                return;
            }
            let party = &self.parties[self.people[who].party as usize];
            let ways = &mut self.ways[party.ways];
            let roll = |what: u32| chance(self.seed ^ self.steps as u64, who as u32, 60 + what);
            let exit = |roll: f32| {
                let exits = &ways.exits;
                exits[(roll * exits.len() as f32) as usize]
            };
            let feet = &mut self.feet[who];
            match feet.doing {
                Doing::Gone { until } if until <= now && !party.over => {
                    looks += 1;
                    let [inside, out] = exit(roll(0));
                    let Some(way) = ways.find(inside, self.people[who].spot) else {
                        feet.doing = Doing::Gone { until: now + 30.0 };
                        continue;
                    };
                    feet.now.at = out;
                    feet.now.heading = way.first().map_or(0.0, |first| heading(*first - out));
                    feet.speed = 0.0;
                    feet.doing = Doing::Walking {
                        way,
                        leg: 0,
                        to: To::Spot,
                    };
                }
                Doing::Leaving { at, to } if at <= now => {
                    looks += 1;
                    let way = match to {
                        To::Spot => ways.find(feet.now.at, self.people[who].spot),
                        To::Out(_) => {
                            let [inside, out] = exit(roll(0));
                            ways.find(feet.now.at, inside).map(|mut way| {
                                way.push(out);
                                way
                            })
                        }
                    };
                    feet.speed = 0.0;
                    feet.doing = match (way, to) {
                        (Some(way), _) => Doing::Walking { way, leg: 0, to },
                        // Shut in: they stay, and are forgotten if they were
                        // to be replaced.
                        (None, To::Spot) => {
                            self.people[who].spot = feet.now.at;
                            Doing::Here
                        }
                        (None, To::Out(_)) => {
                            self.parties[self.people[who].party as usize].over = false;
                            Doing::Here
                        }
                    };
                }
                _ => {}
            }
        }
    }

    fn walk(&mut self, who: usize) {
        let dt = STEP_S as f32;
        let clip = &Library::shipped().clips[self.moods[who].dance.clip];
        let person = &self.people[who];
        let ways = &mut self.ways[self.parties[person.party as usize].ways];
        let feet = &mut self.feet[who];
        let Doing::Walking { way, leg, to } = &mut feet.doing else {
            return;
        };
        let at = feet.now.at;
        while *leg + 1 < way.len() && at.distance(way[*leg]) < 0.8 {
            *leg += 1;
        }
        let last = *leg + 1 == way.len();
        let ahead = way[*leg] - at;
        let left = ahead.length();
        let along = ahead.normalize_or_zero();
        // Round whoever is in the way, to the side they are not on.
        let mut round = Vec2::ZERO;
        let mut beside = 0;
        for (far, other, them) in self.near.within(at, 1.0) {
            if them as usize == who {
                continue;
            }
            beside += 1;
            let away = (at - other) / far.max(0.05);
            if along.dot(-away) > -0.2 {
                round += (away - along * away.dot(along)) * (1.0 - far);
            }
        }
        feet.tight = beside >= if feet.tight { TIGHT - 1 } else { TIGHT };
        // The clip says how fast its feet go; they start walking in the one
        // they were in, which goes nowhere.
        let pace = clip.travels.unwrap_or(0.3) * clip.bpm / 60.0 * person.scale * person.brisk;
        let ending = if last {
            (left / 0.6).clamp(0.35, 1.0)
        } else {
            1.0
        };
        feet.speed += (pace * ending - feet.speed).clamp(-3.0 * STARTS * dt, STARTS * dt);
        let steered = (along + round.clamp_length_max(0.9)).normalize_or(along);
        let mut next = at + steered * feet.speed * dt;
        if !ways.is_open(next) {
            next = at + along * feet.speed * dt;
        }
        ways.wear(next);
        let faces = turn(feet.now.heading, heading(steered)).clamp(-STEERS * dt, STEERS * dt);
        feet.now = Stance {
            at: next,
            heading: feet.now.heading + faces,
            walked: feet.now.walked + f64::from(next.distance(at)),
        };
        if last && left < 0.3 + feet.speed * dt {
            feet.doing = match *to {
                To::Spot => {
                    // The last of the way is a step aside taken back.
                    feet.aside = next - person.spot;
                    Doing::Here
                }
                To::Out(away) => Doing::Gone {
                    until: self.now + away,
                },
            };
        }
        // Those who stand there let them by.
        for (far, other, them) in self.near.within(next, ROOM_M) {
            let them = &mut self.feet[them as usize];
            if far > 0.01 && matches!(them.doing, Doing::Here | Doing::Leaving { .. }) {
                let away = (other - next) / far;
                them.aside = (them.aside + away * (ROOM_M - far) * 0.7).clamp_length_max(ASIDE_M);
            }
        }
    }

    /// Somebody at their spot, and which way they turn there.
    fn stand(&mut self, who: usize) {
        let dt = STEP_S as f32;
        let person = &self.people[who];
        let party = &self.parties[person.party as usize];
        if !matches!(self.feet[who].doing, Doing::Here | Doing::Leaving { .. }) {
            return;
        }
        let at = self.feet[who].now.at;
        let to_stage = (self.floors[party.floor].front - at).normalize_or(Vec2::NEG_Y);
        let to_friends = (party.middle - at).normalize_or_zero();
        // Somebody nearby goes off: those who would follow turn and watch.
        let show = person
            .near()
            .iter()
            .copied()
            .find(|&other| person.follows > 0.6 && self.moods[other as usize].hype > 0.8);
        let looks = match show {
            Some(other) => self.feet[other as usize].now.at - at,
            None if party.inward && to_friends != Vec2::ZERO => to_friends + to_stage * 0.15,
            None => to_stage + to_friends * person.sociable,
        };
        let faces = match party.decks {
            Some(decks) => decks.heading,
            None => heading(looks) + person.askew,
        };
        let feet = &mut self.feet[who];
        if matches!(feet.doing, Doing::Here) {
            let spot = person.spot + feet.aside;
            let clear = party.decks.is_none() && self.ways[party.ways].is_open(spot);
            feet.now.at = if clear { spot } else { person.spot };
            feet.aside *= (-dt / 1.1).exp();
        }
        let off = turn(feet.now.heading, faces);
        if off.abs() > SLACK {
            // Slower as they come to it.
            feet.now.heading += (off * 0.5).clamp(-TURNS * dt, TURNS * dt);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Style;
    use crate::night::Music;
    use crate::place::{Blocked, Floor};
    use luma_scene::audience::DressCode;

    fn night(count: usize) -> Night {
        let desk = |x: f32, y: f32| {
            [
                glam::Vec3::new(x, y, 0.0),
                glam::Vec3::new(x + 3.0, y, 1.2),
                glam::Vec3::new(x, y + 2.0, 1.2),
            ]
        };
        let floor = Floor {
            outline: vec![
                Vec2::new(-12.0, 2.0),
                Vec2::new(12.0, 2.0),
                Vec2::new(12.0, 28.0),
                Vec2::new(-12.0, 28.0),
            ],
            blocked: Blocked::by([desk(-1.5, 14.0)].into_iter()),
            height: 0.0,
            density: 1.0,
            dress: DressCode::Club,
            phones: 0.2,
            front: Vec2::new(0.0, -2.0),
            room: None,
        };
        Night::new(&[floor], &[], count, 5)
    }

    /// Run the night on, and say who was there after every moment of it.
    fn run(night: &mut Night, seconds: f64, playing: bool, mut each: impl FnMut(&Night)) {
        let start = night.now;
        for i in 0..=(seconds * 10.0) as u32 {
            let at = start + f64::from(i) / 10.0;
            let music = playing.then(|| Music {
                beat: at * 2.0,
                bpm: 120.0,
                energy: 0.5,
                style: Style::House,
                drop: None,
            });
            night.advance(at, music);
            each(night);
        }
    }

    #[test]
    fn people_come_and_go_and_the_floor_stays_full() {
        let mut night = night(600);
        let (mut left, mut came, mut fewest) = (0, 0, 600);
        let mut was = vec![false; 600];
        run(&mut night, 400.0, true, |night| {
            for (was, feet) in was.iter_mut().zip(&night.feet) {
                left += u32::from(!*was && feet.is_gone());
                came += u32::from(*was && !feet.is_gone());
                *was = feet.is_gone();
            }
            fewest = fewest.min(night.people().count());
        });
        assert!(left > 20 && came > 20, "{left} left and {came} came");
        assert!(fewest > 480, "only {fewest} of 600 left there");
        assert!(night.parties.iter().any(|party| party.visit > 0));
    }

    #[test]
    fn nobody_jumps_or_walks_through_anything() {
        let mut night = night(400);
        let mut before: Vec<Option<Vec2>> = vec![None; 400];
        run(&mut night, 200.0, true, |night| {
            for (before, feet) in before.iter_mut().zip(&night.feet) {
                let at = (!feet.is_gone()).then_some(feet.now.at);
                if let (Some(was), Some(at)) = (*before, at) {
                    assert!(was.distance(at) < 0.65, "from {was} to {at}");
                }
                *before = at;
                if let Some(at) = at.filter(|_| !feet.is_walking()) {
                    assert!(night.ways[0].is_open(at), "stands in something at {at}");
                }
            }
        });
    }

    #[test]
    fn a_foot_stays_put_while_somebody_walks() {
        let clips = &Library::shipped().clips;
        let mut night = night(300);
        let mut before: Vec<Option<(usize, f64, Vec2)>> = vec![None; 300];
        let mut strides = 0;
        let mut last = -1;
        run(&mut night, 120.0, false, |night| {
            if night.steps == last {
                return;
            }
            last = night.steps;
            for (i, before) in before.iter_mut().enumerate() {
                let (feet, clip) = (&night.feet[i], night.moods[i].dance.clip);
                let walking = feet.is_walking() && clips[clip].travels.is_some();
                let now = walking.then_some((clip, feet.now.walked, feet.now.at));
                if let (Some((_, walked, was)), Some((_, on, at))) = (*before, now) {
                    // The clip goes by the ground covered.
                    assert!((on - walked - f64::from(at.distance(was))).abs() < 1e-3);
                    strides += 1;
                }
                *before = now;
            }
        });
        assert!(strides > 200, "nobody walks: {strides}");
    }

    #[test]
    fn friends_turn_to_each_other_and_back_to_the_stage() {
        let mut night = night(500);
        run(&mut night, 60.0, true, |_| {});
        let faces = |night: &Night, inward: bool| {
            let mut off = Vec::new();
            for party in night.parties.iter().filter(|it| it.members.len() > 2) {
                if party.inward != inward {
                    continue;
                }
                for who in party.members.clone() {
                    let feet = &night.feet[who as usize];
                    if matches!(feet.doing, Doing::Here) {
                        let toward = if inward {
                            party.middle
                        } else {
                            night.floors[0].front
                        };
                        off.push(turn(feet.now.heading, heading(toward - feet.now.at)).abs());
                    }
                }
            }
            off.sort_unstable_by(f32::total_cmp);
            (off.len(), off[off.len() / 2])
        };
        let (inward, off) = faces(&night, true);
        assert!(inward > 40 && off < 0.5, "{inward} face in, {off} off");
        let (outward, off) = faces(&night, false);
        assert!(outward > 40 && off < 0.6, "{outward} face out, {off} off");
        let was: Vec<bool> = night.parties.iter().map(|party| party.inward).collect();
        run(&mut night, 90.0, true, |_| {});
        let turned = night
            .parties
            .iter()
            .zip(was)
            .filter(|(it, was)| it.inward != *was);
        assert!(turned.count() > 10);
    }

    #[test]
    fn a_crowd_stays_thicker_at_the_front_all_night() {
        let mut night = night(500);
        let there = |night: &Night, near: f32, far: f32| {
            let stand = |feet: &&Feet| {
                matches!(feet.doing, Doing::Here) && (near..far).contains(&feet.now.at.y)
            };
            night.feet.iter().filter(stand).count() as f32
        };
        let steep = |night: &Night| there(night, 2.0, 8.0) / there(night, 22.0, 28.0);
        let first = steep(&night);
        run(&mut night, 1200.0, true, |_| {});
        let last = steep(&night);
        assert!(
            first > 2.0 && last > 0.7 * first,
            "{first} times as many in front, and later {last}"
        );
    }

    #[test]
    fn people_let_somebody_by_and_take_their_spot_again() {
        let mut night = night(200);
        let standing = |night: &Night| -> Vec<bool> {
            let here = |feet: &Feet| matches!(feet.doing, Doing::Here);
            night.feet.iter().map(here).collect()
        };
        run(&mut night, 30.0, false, |_| {});
        for i in (0..200).filter(|i| standing(&night)[*i]) {
            let off = night.feet[i].now.at.distance(night.people[i].spot);
            assert!(off <= ASIDE_M + 0.31, "{off}");
        }
    }
}
