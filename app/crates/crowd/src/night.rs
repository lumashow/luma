//! What a crowd does to the music, and to itself.
//!
//! With nothing playing people wait: they stand about, look round and talk to
//! who they came with. When music starts the keen ones move first and the
//! people round them follow, so a floor wakes up in patches: a sway, then a
//! step, then whatever the music and its energy ask for. Now and then
//! somebody goes off; the people near them catch it, their friends first, and
//! it spreads until they tire. When the music stops they drift back to
//! waiting. All the while some of them are on their way somewhere
//! ([`crate::milling`]).
//!
//! The night runs on a clock of its own, in steps of [`STEP_S`], and hears
//! the music as it plays. A jump in the song is a new beat to find, not a new
//! crowd: nobody's body jumps with it.

use glam::Vec2;

use crate::chance::{chance, pick};
use crate::library::{Build, Clip, Hand, Library, Moment, Style, Waits};
use crate::milling::{Feet, Party, heading};
use crate::near::Near;
use crate::place::{Crowding, Decks, Floor, parties, shares};
use crate::ways::Ways;
use crate::{COLORS, Cloth, Limbs, Motion, Person, Prop, wardrobe};

pub(crate) const STEP_S: f64 = 0.25;
/// The longest anyone is simulated for at once, seconds: a crowd nobody drew
/// for a while goes on from where it was.
const LONGEST_S: f64 = 2.0;
/// How far someone's energy reaches, metres.
const REACH_M: f32 = 1.9;
/// How fast hype jumps from one person to the next, a second. Much more and
/// the whole floor goes off at once; much less and nobody follows anyone.
const CATCHING: f32 = 0.22;
/// How far into the music somebody is before they stop waiting and move.
const MOVES: f32 = 0.35;
/// A song this many beats from where it was expected has jumped.
const JUMP_BEATS: f64 = 0.2;
/// The beat of a crowd that has heard none yet.
const RESTING_BPM: f32 = 120.0;
/// The most people anyone takes notice of.
const NOTICED: usize = 8;
/// How many steps it takes until everybody has looked round for who is near.
const LOOKS_ROUND: usize = 8;

/// What the music does at one moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Music {
    /// Beats since the song's first downbeat.
    pub beat: f64,
    pub bpm: f32,
    /// How hard it goes, 0 to 1.
    pub energy: f32,
    pub style: Style,
    /// The beat of the next drop, or of the last when none is near.
    pub drop: Option<f64>,
}

/// How long before a drop people wait for it, and how long after they give it
/// all they have, beats.
const BUILD_BEATS: f64 = 16.0;
const DROP_BEATS: f64 = 32.0;
/// They are up in the air when it comes, so they start this much before.
const AHEAD_BEATS: f64 = 1.0;

impl Music {
    fn moment(&self) -> Option<Moment> {
        let past = self.beat + AHEAD_BEATS - self.drop?;
        if (-BUILD_BEATS..0.0).contains(&past) {
            Some(Moment::Build)
        } else if (0.0..DROP_BEATS).contains(&past) {
            Some(Moment::Drop)
        } else {
            None
        }
    }

    /// How far a build has come, 0 to 1.
    fn built(&self) -> f32 {
        match (self.moment(), self.drop) {
            (Some(Moment::Build), Some(drop)) => {
                (1.0 - (drop - self.beat) / (BUILD_BEATS + AHEAD_BEATS)) as f32
            }
            _ => 0.0,
        }
    }
}

/// How much likelier a clip is for the part of the song it is.
fn fits(clip: &Clip, now: Option<Moment>) -> f32 {
    match (clip.on, now) {
        (Some(on), Some(now)) if on == now => 6.0,
        (Some(Moment::Build), _) => 0.0,
        (Some(Moment::Drop), _) => 0.3,
        (None, Some(Moment::Build)) => 0.3,
        (None, _) => 1.0,
    }
}

/// What a venue's own crowd is made from: every picture of it has the same
/// people in it.
pub const VENUE_SEED: u64 = 1;

/// Someone, for as long as they are here.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Persona {
    pub party: u32,
    /// Where they stand when they are not on their way.
    pub spot: Vec2,
    neighbours: [u32; NOTICED],
    noticed: u8,
    body: usize,
    clothes: [Cloth; COLORS],
    pub scale: f32,
    /// How far they stand turned to their friends when they face the stage.
    pub sociable: f32,
    /// Nobody faces anything exactly: how far off they are, radians.
    pub askew: f32,
    /// How fast they walk, beside others.
    pub brisk: f32,
    /// How readily they dance, 0 to 1.
    dances: f32,
    /// How readily they catch it from others, 0 to 1.
    pub follows: f32,
    /// How late on the beat they land, beats.
    lag: f32,
    /// How fast they go about waiting: nobody shifts their weight in time
    /// with anybody else.
    unhurried: f32,
    /// In their hand all night.
    brought: Option<Prop>,
    /// How many of a crowd, 0 to 1, take their phones out before they do.
    private: f32,
}

impl Persona {
    /// Who they take notice of, the nearest first.
    pub fn near(&self) -> &[u32] {
        &self.neighbours[..usize::from(self.noticed)]
    }
}

/// A clip as one person dances it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Dance {
    pub clip: usize,
    mirrored: bool,
    /// Beats into the clip they are when the song begins, or for a walk
    /// before their first step.
    offset: f32,
}

/// What one arm does for a while on top of the dance.
#[derive(Clone, Copy, Debug)]
struct Gesture {
    dance: Dance,
    /// The beats it begins and ends on.
    from: f64,
    until: f64,
}

/// How someone is now.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Mood {
    /// How far into the music they are, 0 waiting to 1.
    into: f32,
    energy: f32,
    /// What is left of going off, or of catching it.
    pub hype: f32,
    /// How tired going hard has made them.
    tired: f32,
    pub dance: Dance,
    /// What they did before, and the change from it.
    before: Option<Change>,
    /// The beat they grow bored of it.
    bored: f64,
    gesture: Option<Gesture>,
}

/// Going from one clip to another.
#[derive(Clone, Copy, Debug)]
struct Change {
    from: Dance,
    /// The beat it begins on, and how many it takes.
    beat: f64,
    beats: f64,
}

pub struct Night {
    pub(crate) seed: u64,
    pub(crate) floors: Vec<Floor>,
    /// How full each floor is, all over it.
    pub(crate) crowding: Vec<Crowding>,
    /// The ways over the floors of each height.
    pub(crate) ways: Vec<Ways>,
    pub(crate) parties: Vec<Party>,
    pub(crate) people: Vec<Persona>,
    pub(crate) feet: Vec<Feet>,
    pub(crate) moods: Vec<Mood>,
    pub(crate) near: Near,
    /// Seconds the night has run, and how many steps of it are done.
    pub(crate) now: f64,
    pub(crate) steps: i64,
    /// The beat they move to. It is the song's while one plays, and goes on
    /// at that tempo when it stops.
    beat: f64,
    /// What they hear or heard last, for its tempo and its style.
    pub(crate) heard: Music,
    pub(crate) playing: bool,
    /// The clock of whoever last called [`Self::advance`].
    clock: Option<f64>,
}

/// How fast an arm that holds something up goes, beside how it was captured:
/// whoever films keeps still.
const STEADY: f32 = 0.35;
/// Beats a change from one dance to another takes.
const CHANGE_BEATS: f64 = 1.5;
/// Beats it takes to settle into another way of standing about.
const SETTLE_BEATS: f64 = 3.0;

/// How often somebody starts what an arm can do, a second, when nobody near
/// them does it.
fn begins(clip: &Clip, brought: Option<Prop>, films: bool, music: &Music) -> f32 {
    let energy = music.energy;
    match (clip.holds, brought) {
        // A drink is held like one whenever its owner is not busy dancing.
        (Some(Prop::Cup), Some(Prop::Cup)) => 0.5,
        (Some(Prop::GlowStick), Some(Prop::GlowStick)) => 0.1 * (0.2 + energy),
        // What everybody came for is what they want to keep.
        (Some(Prop::Phone), None) if films => match music.moment() {
            Some(_) => 0.12,
            None => 0.01 * (0.1 + energy),
        },
        (None, None | Some(Prop::GlowStick)) => 0.03 * energy,
        _ => 0.0,
    }
}

/// How many times likelier when everyone near them does: phones come up
/// together.
const COPIES: f32 = 30.0;

/// How many of a clip's beats go by in one of the song's: people dance to the
/// half or the double of a tempo that does not suit the move.
fn pace(clip: &Clip, bpm: f32) -> f32 {
    [0.5, 1.0, 2.0]
        .into_iter()
        .min_by(|a, b| {
            let strain = |pace: f32| (bpm * pace / clip.bpm).ln().abs();
            strain(*a).total_cmp(&strain(*b))
        })
        .expect("three paces")
}

/// How much someone would like to stand about like this.
fn patience(clip: &Clip, build: Build, sociable: bool, films: bool) -> f32 {
    let holds = match (clip.holds, films) {
        (None, _) => 1.0,
        (Some(_), true) => 3.0,
        (Some(_), false) => return 0.0,
    };
    let theirs = match clip.build {
        None => 1.0,
        Some(it) if it == build => 1.6,
        Some(_) => 0.12,
    };
    match clip.waits {
        None => 0.0,
        Some(Waits::Alone) => holds * theirs,
        Some(Waits::Together) => holds * theirs * if sociable { 1.5 } else { 0.0 },
    }
}

/// How much someone would like to dance this now.
fn liking(clip: &Clip, build: Build, energy: f32, music: &Music) -> f32 {
    if !clip.is_danced() || clip.performs {
        return 0.0;
    }
    let strain = (music.bpm * pace(clip, music.bpm) / clip.bpm).ln() / 0.16;
    // For the moment it is made for a move suits nearly anyone.
    let now = music.moment();
    let choosy = if clip.on.is_some() && clip.on == now {
        0.5
    } else {
        0.13
    };
    let suits = (clip.energy - energy) / choosy;
    let theirs = match clip.build {
        None => 1.0,
        Some(it) if it == build => 1.6,
        Some(_) => 0.12,
    };
    let of_the_night = if clip.styles.is_empty() || clip.styles.contains(&music.style) {
        1.0
    } else {
        0.04
    };
    let whole = if clip.holds.is_none() { 1.0 } else { 0.0 };
    (-0.5 * (strain * strain + suits * suits)).exp()
        * theirs
        * of_the_night
        * whole
        * fits(clip, now)
}

/// How much whoever plays would like to do this now: work the decks, and put
/// their hands up when it goes off.
fn showing(clip: &Clip, energy: f32, music: &Music) -> f32 {
    let off = (clip.energy - energy) / 0.2;
    if clip.performs {
        match clip.on {
            // The drop is theirs to give, whatever they were at.
            Some(_) => fits(clip, music.moment()) / 6.0,
            None => (-0.5 * off * off).exp().max(0.02),
        }
    } else {
        0.0
    }
}

impl Night {
    /// `count` people over `floors`, and somebody at each of `decks`.
    #[must_use]
    pub fn new(floors: &[Floor], decks: &[Decks], count: usize, seed: u64) -> Self {
        let mut heights: Vec<f32> = floors.iter().map(|floor| floor.height).collect();
        heights.sort_unstable_by(f32::total_cmp);
        heights.dedup();
        let level = |height: f32| heights.iter().position(|it| *it == height);
        let of_height = |height: &f32| {
            let level: Vec<&Floor> = floors.iter().filter(|it| it.height == *height).collect();
            Ways::over(&level)
        };
        let mut first = 0;
        let (parties, spots): (Vec<Party>, Vec<Vec<Vec2>>) = parties(floors, count, seed)
            .into_iter()
            .map(|party| {
                let members = first..first + party.spots.len() as u32;
                first = members.end;
                let party_ = Party {
                    floor: party.floor,
                    ways: level(floors[party.floor].height).expect("its own height"),
                    middle: party.middle,
                    members,
                    decks: None,
                    inward: false,
                    until: 0.0,
                    over: false,
                    visit: 0,
                };
                (party_, party.spots)
            })
            .unzip();
        let shares = shares(floors, count);
        let mut night = Self {
            seed,
            floors: floors.to_vec(),
            crowding: floors
                .iter()
                .zip(shares)
                .enumerate()
                .map(|(i, (floor, share))| Crowding::of(floor, share, seed ^ i as u64))
                .collect(),
            ways: heights.iter().map(of_height).collect(),
            parties,
            people: Vec::new(),
            feet: Vec::new(),
            moods: Vec::new(),
            near: Near::default(),
            now: 0.0,
            steps: 0,
            beat: 0.0,
            heard: Music {
                beat: 0.0,
                bpm: RESTING_BPM,
                energy: 0.0,
                style: Style::House,
                drop: None,
            },
            playing: false,
            clock: None,
        };
        for (i, spots) in spots.into_iter().enumerate() {
            let roll = |what: u32| chance(seed, i as u32, 120 + what);
            let inward = roll(0) < night.sociable(i);
            night.parties[i].inward = inward;
            night.parties[i].until = 50.0 * f64::from(roll(1));
            for spot in spots {
                let who = night.people.len() as u32;
                let person = night.persona(who, i as u32, 0, spot);
                night.people.push(person);
                let party = &night.parties[i];
                let looks = if inward {
                    party.middle - spot
                } else {
                    night.floors[party.floor].front - spot
                };
                night
                    .feet
                    .push(Feet::at(spot, heading(looks) + person.askew));
            }
        }
        for decks in decks {
            let who = night.people.len() as u32;
            night.parties.push(Party {
                floor: 0,
                ways: 0,
                middle: decks.at.truncate(),
                members: who..who + 1,
                decks: Some(*decks),
                inward: false,
                until: f64::MAX,
                over: false,
                visit: 0,
            });
            let spot = decks.at.truncate();
            let library = Library::shipped();
            let (body, clothes) = wardrobe::player(seed, who, &library.bodies);
            let person = Persona {
                body,
                clothes,
                brought: None,
                ..night.persona(who, night.parties.len() as u32 - 1, 0, spot)
            };
            night.people.push(person);
            night.feet.push(Feet::at(spot, decks.heading));
        }
        night.moods = (0..night.people.len())
            .map(|i| {
                let roll = |what: u32| chance(seed, i as u32, what);
                Mood {
                    into: 0.0,
                    energy: 0.0,
                    hype: 0.0,
                    tired: 0.0,
                    dance: night.wait(i, None),
                    before: None,
                    bored: f64::from(roll(110)) * 32.0,
                    gesture: None,
                }
            })
            .collect();
        let there = night.feet.iter().enumerate();
        night
            .near
            .stand(there.map(|(i, feet)| (feet.now.at, i as u32)));
        (0..night.people.len()).for_each(|i| night.look_round(i));
        night
    }

    /// Somebody new, in the party that is there for the `visit`th time.
    pub(crate) fn persona(&self, who: u32, party: u32, visit: u32, spot: Vec2) -> Persona {
        let library = Library::shipped();
        let seed = self.seed ^ u64::from(visit).wrapping_mul(0xa076_1d64_78bd_642f);
        let roll = |what: u32| chance(seed, who, what);
        let dress = self.floors[self.parties[party as usize].floor].dress;
        let body = wardrobe::outfit(dress, &library.bodies, roll(100));
        Persona {
            party,
            spot,
            neighbours: [0; NOTICED],
            noticed: 0,
            body,
            clothes: wardrobe::clothes(seed, who, &library.bodies[body], dress),
            scale: match library.bodies[body].build {
                Build::Woman => 0.90 + 0.09 * roll(102),
                Build::Man => 0.97 + 0.10 * roll(102),
            },
            sociable: roll(101) * 0.7,
            askew: (roll(103) - 0.5) * 0.45,
            brisk: 0.9 + 0.35 * roll(109),
            dances: roll(104),
            follows: 0.35 + 0.65 * roll(105),
            lag: 0.09 * (roll(106) - 0.25),
            unhurried: 0.8 + 0.4 * roll(108),
            brought: match roll(107) {
                ..0.12 => Some(Prop::Cup),
                ..0.16 => Some(Prop::GlowStick),
                _ => None,
            },
            private: roll(111),
        }
    }

    /// Stand on `floors` from now on, before `decks`, when all that is new is
    /// how many phones there are: everybody stays who and where they are.
    /// False, and nothing changes, when it is more than that.
    #[must_use]
    pub fn refit(&mut self, floors: &[Floor], decks: &[Decks]) -> bool {
        let same = |(new, old): (&Floor, &Floor)| {
            *new == Floor {
                phones: new.phones,
                ..old.clone()
            }
        };
        let kept = floors.len() == self.floors.len()
            && floors.iter().zip(&self.floors).all(same)
            && self
                .parties
                .iter()
                .filter_map(|party| party.decks)
                .eq(decks.iter().copied());
        if kept {
            self.floors = floors.to_vec();
        }
        kept
    }

    /// Whether somebody ever takes their phone out. Whoever holds something
    /// else has no hand for it.
    fn films(&self, i: usize) -> bool {
        let person = &self.people[i];
        let floor = &self.floors[self.parties[person.party as usize].floor];
        person.brought.is_none() && person.private < floor.phones
    }

    /// Somebody takes notice of the nearest few within [`REACH_M`].
    fn look_round(&mut self, i: usize) {
        let mut near = [(f32::MAX, 0); NOTICED];
        let mut noticed = 0;
        for (far, _, other) in self.near.within(self.feet[i].now.at, REACH_M) {
            if other as usize == i || (noticed == NOTICED && far >= near[NOTICED - 1].0) {
                continue;
            }
            // In its place among them, the furthest dropped.
            let place = near[..noticed].partition_point(|it| it.0 <= far);
            near[place..].rotate_right(1);
            near[place] = (far, other);
            noticed = (noticed + 1).min(NOTICED);
        }
        let person = &mut self.people[i];
        person.neighbours = near.map(|(_, other)| other);
        person.noticed = noticed as u8;
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.people.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.people.is_empty()
    }

    /// Bring everyone to `clock`, seconds that only ever run on. `music` is
    /// what plays then, if anything does.
    pub fn advance(&mut self, clock: f64, music: Option<Music>) {
        let last = self.clock.replace(clock).unwrap_or(clock);
        let passed = (clock - last).clamp(0.0, LONGEST_S);
        self.now += passed;
        self.beat += passed * f64::from(self.heard.bpm) / 60.0;
        self.playing = music.is_some();
        if let Some(music) = music {
            let jump = music.beat - self.beat;
            if jump.abs() > JUMP_BEATS {
                self.jump(jump);
            }
            self.beat = music.beat;
            self.heard = music;
        }
        while (self.steps + 1) as f64 * STEP_S <= self.now {
            self.steps += 1;
            self.step();
        }
    }

    /// The song is `beats` on from where it was: everyone goes from what they
    /// were doing into the same thing on the new beat.
    fn jump(&mut self, beats: f64) {
        let library = Library::shipped();
        for mood in &mut self.moods {
            mood.bored += beats;
            if let Some(gesture) = &mut mood.gesture {
                gesture.from += beats;
                gesture.until += beats;
            }
            let clip = &library.clips[mood.dance.clip];
            mood.before = if !clip.is_danced() {
                // They wait and walk in their own time, whatever the song does.
                mood.before.map(|change| Change {
                    beat: change.beat + beats,
                    ..change
                })
            } else {
                // Half way through a change, on from the clip they are most in.
                let shown = match mood.before {
                    Some(change) if self.beat < change.beat + 0.5 * change.beats => change.from,
                    _ => mood.dance,
                };
                let shown_clip = &library.clips[shown.clip];
                let behind = if shown_clip.is_danced() {
                    beats * f64::from(pace(shown_clip, self.heard.bpm))
                } else {
                    0.0
                };
                let offset = f64::from(shown.offset) - behind;
                Some(Change {
                    from: Dance {
                        offset: if shown_clip.is_danced() {
                            offset.rem_euclid(f64::from(shown_clip.beats)) as f32
                        } else {
                            shown.offset
                        },
                        ..shown
                    },
                    beat: self.beat + beats,
                    beats: CHANGE_BEATS,
                })
            };
        }
    }

    /// What chance is drawn from at one step.
    pub(crate) fn moment(&self, step: i64) -> u64 {
        self.seed ^ (step as u64).wrapping_mul(0xd134_2543_de82_ef95)
    }

    /// Of the floor under somebody, metres.
    fn height(&self, person: &Persona) -> f32 {
        let party = &self.parties[person.party as usize];
        let floor = self.floors[party.floor].height;
        party.decks.map_or(floor, |decks| decks.at.z)
    }

    /// The energy someone has when nobody near them does anything.
    fn rest(&self, person: &Persona, heard: f32) -> f32 {
        if self.parties[person.party as usize].decks.is_some() {
            // Busy with the next record, most of the time.
            return 0.12 + 0.5 * heard;
        }
        let front = self.floors[self.parties[person.party as usize].floor].front;
        let far = person.spot.distance(front);
        let keen = 0.10 * (-far / 12.0).exp();
        0.10 + 0.14 * person.dances + heard * (0.14 + 0.18 * person.dances) + keen
    }

    fn step(&mut self) {
        let dt = STEP_S as f32;
        let step = self.steps;
        let music = Music {
            beat: self.beat,
            // Silence has no energy.
            energy: if self.playing { self.heard.energy } else { 0.0 },
            ..self.heard
        };
        let moment = music.moment();
        let built = music.built();
        // On this step a drop comes that nobody has moved to yet.
        let beats = STEP_S * f64::from(music.bpm) / 60.0;
        let drops = self.playing
            && music
                .drop
                .is_some_and(|drop| (0.0..beats).contains(&(music.beat + AHEAD_BEATS - drop)));
        // Waiting for it is half of it.
        let heard = music.energy.max(0.75 * built);
        self.mill();
        for i in (step as usize % LOOKS_ROUND..self.people.len()).step_by(LOOKS_ROUND) {
            self.look_round(i);
        }
        let library = Library::shipped();
        let before = self.moods.clone();
        for i in 0..self.people.len() {
            if self.feet[i].is_gone() {
                self.moods[i].hype = 0.0;
                continue;
            }
            let person = self.people[i];
            let roll = |what: u32| chance(self.moment(step), i as u32, what);
            let mut mood = before[i];
            let near = person.near();
            let plays = self.parties[person.party as usize].decks.is_some();
            let (mut pull, mut moving, mut whole) = (0.0, 0.0, 0.0);
            for &other in near {
                let bond = if self.people[other as usize].party == person.party {
                    2.5
                } else {
                    1.0
                };
                pull += bond * before[other as usize].hype;
                moving += bond * before[other as usize].into;
                whole += bond;
            }

            // Somebody has to be first, and it is easier to follow.
            if self.playing {
                let first = 0.005 + 0.15 * person.dances.powi(3);
                let along = 0.5 * person.follows.powi(3) * moving / f32::max(whole, 4.0);
                // Whoever plays is there from the first beat.
                let first = if plays { 4.0 } else { first };
                mood.into += dt * (first + along) * (0.4 + music.energy) * (1.0 - mood.into);
            } else {
                mood.into -= dt * mood.into / (1.5 + 3.0 * person.dances);
            }

            // Going off by themselves: the keen ones, when the music does.
            let spark = 0.016 * person.dances.powi(3) * music.energy.powi(2) * (1.0 - mood.tired);
            if roll(0) < spark * dt && !plays {
                mood.hype = 1.0;
            }
            // It is what they came for.
            if drops && !plays && roll(3) < mood.into * (0.35 + 0.6 * person.dances) {
                mood.hype = 1.0;
                mood.energy = mood.energy.max(0.55 + 0.4 * person.dances);
            }
            // Or because of the people round them, friends most of all.
            let caught = if plays {
                0.0
            } else {
                pull / f32::max(whole, 4.0)
            };
            let taken = person.follows * (0.3 + 0.7 * music.energy) * (1.0 - mood.tired);
            mood.hype += dt * (CATCHING * caught * taken * (1.0 - mood.hype) - mood.hype / 9.0);
            mood.hype = if self.playing {
                mood.hype.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let hard = (mood.energy - 0.6).max(0.0);
            mood.tired += dt * (hard * 0.16 * (1.0 - mood.tired) - 0.03 * mood.tired);

            let wants = (self.rest(&person, heard) + 0.62 * mood.hype) * mood.into;
            let settles = if wants > mood.energy { 1.6 } else { 3.5 };
            mood.energy += (wants - mood.energy) * dt / settles;

            // A dance that no longer suits them ends with the bar.
            let danced = &library.clips[mood.dance.clip];
            let waited = danced.waits.is_some();
            let films = self.films(i);
            let raised =
                |gesture: &Gesture| library.clips[gesture.dance.clip].holds == Some(Prop::Phone);
            let filming = mood.gesture.as_ref().is_some_and(raised);
            let pockets = danced.holds == Some(Prop::Phone) && !films;
            let waits = mood.into < if waited { MOVES } else { 0.6 * MOVES };
            let off = !waits && (danced.energy - mood.energy).abs() > 0.24;
            let since = mood
                .before
                .map_or(f64::MAX, |change| music.beat - change.beat);
            let turns = waits != waited;
            // Hands go up a few at a time, the followers' once others' are.
            let waiting_for_it = moment == Some(Moment::Build) && danced.on == moment;
            let joins = moment == Some(Moment::Build)
                && danced.is_danced()
                && !waiting_for_it
                && !filming
                && roll(4) < dt * built * (0.08 + 0.5 * person.follows);
            // Whoever films keeps to what they were at, but no hands stay up.
            let struck = drops && danced.is_danced() && (!filming || danced.on.is_some());
            if let Some(walk) = self.gait(i, &mood) {
                // Nobody waits for the bar to get out of the way.
                let settled = if danced.travels.is_some() { 6.0 } else { 1.0 };
                if walk.clip != mood.dance.clip && since > settled {
                    mood.before = Some(Change {
                        from: mood.dance,
                        beat: music.beat,
                        beats: CHANGE_BEATS,
                    });
                    mood.dance = walk;
                }
                mood.bored = music.beat;
            } else if turns && since > SETTLE_BEATS
                || danced.travels.is_some()
                || joins && since > CHANGE_BEATS
                || struck
                || pockets && since > SETTLE_BEATS
                || (music.beat >= mood.bored || off) && since > 6.0 && !waiting_for_it
            {
                let next = if waits {
                    self.wait(i, Some(mood.dance))
                } else {
                    self.choose(i, mood.energy, &music, Some(mood.dance), &before)
                };
                if next.clip != mood.dance.clip {
                    mood.before = Some(Change {
                        from: mood.dance,
                        beat: if waits || struck || !danced.is_danced() {
                            music.beat
                        } else {
                            music.beat.ceil()
                        },
                        beats: if waits || waited {
                            SETTLE_BEATS
                        } else {
                            CHANGE_BEATS
                        },
                    });
                    mood.dance = next;
                }
                // The first groove found is only the way in.
                let keeps = if waited && !waits { 8.0 } else { 16.0 };
                mood.bored = music.beat + keeps * (1.0 + 3.0 * f64::from(roll(2)));
            }
            if let Some(gesture) = mood.gesture.as_mut().filter(|_| filming && !films) {
                gesture.until = gesture.until.min(music.beat + CHANGE_BEATS);
            }
            if mood
                .gesture
                .is_some_and(|gesture| music.beat >= gesture.until)
            {
                mood.gesture = None;
            }
            // Somebody going off has no arm to spare, but whoever has not let
            // go yet may film it.
            let calm = library.clips[mood.dance.clip].on.is_none();
            let spare = match moment {
                Some(_) => films && calm || person.brought.is_some() && mood.energy < 0.6,
                None => mood.energy < 0.6,
            };
            if mood.gesture.is_none() && spare && !plays {
                mood.gesture = self.gesture(i, near, &before, &music);
            }
            self.moods[i] = mood;
        }
    }

    /// How somebody on their way walks: at a stroll, or edging past people.
    fn gait(&self, i: usize, mood: &Mood) -> Option<Dance> {
        let feet = &self.feet[i];
        if !feet.is_walking() {
            return None;
        }
        let library = Library::shipped();
        let pace = |clip: &Clip| clip.travels.map(|travels| travels * clip.bpm);
        let build = library.bodies[self.people[i].body].build;
        let walks = library.clips.iter().enumerate();
        let walks = walks.filter(|(_, clip)| clip.build.is_none_or(|it| it == build));
        let walks = walks.filter_map(|(i, clip)| Some((i, pace(clip)?)));
        let slower = |a: &(usize, f32), b: &(usize, f32)| a.1.total_cmp(&b.1);
        let (clip, _) = if feet.tight {
            walks.min_by(slower)?
        } else {
            walks.max_by(slower)?
        };
        // From one walk to the other in step.
        let was = &library.clips[mood.dance.clip];
        let stride = |clip: &Clip| {
            let step = f64::from(clip.travels.unwrap_or(1.0) * self.people[i].scale);
            feet.now.walked / step
        };
        let along = match was.travels {
            Some(_) => {
                let beats = f64::from(mood.dance.offset) + stride(was);
                beats.rem_euclid(f64::from(was.beats)) / f64::from(was.beats)
            }
            None => 0.0,
        };
        let clip_ = &library.clips[clip];
        Some(Dance {
            clip,
            mirrored: was.travels.is_some() && mood.dance.mirrored,
            offset: (along * f64::from(clip_.beats) - stride(clip_)) as f32,
        })
    }

    /// What someone's arm starts on this step, if anything.
    fn gesture(&self, i: usize, near: &[u32], before: &[Mood], music: &Music) -> Option<Gesture> {
        let library = Library::shipped();
        let roll = |what: u32| chance(self.moment(self.steps), i as u32, 16 + what);
        let build = library.bodies[self.people[i].body].build;
        let walking = self.feet[i].is_walking();
        let films = self.films(i);
        let rate = |clip: &Clip| {
            let hand = clip.hand.filter(|_| clip.waits.is_none())?;
            // On their way they only mind their drink.
            if walking && clip.holds != Some(Prop::Cup) {
                return None;
            }
            let doing = |other: &&u32| {
                before[**other as usize].gesture.is_some_and(|gesture| {
                    let theirs = &library.clips[gesture.dance.clip];
                    theirs.hand.is_some() && theirs.holds == clip.holds
                })
            };
            let share = near.iter().filter(doing).count() as f32 / near.len().max(4) as f32;
            let rate = begins(clip, self.people[i].brought, films, music) * (1.0 + COPIES * share);
            (rate > 0.0 && clip.build.is_none_or(|it| it == build)).then_some((hand, rate))
        };
        let mut at = roll(0);
        for (clip, it) in library.clips.iter().enumerate() {
            let Some((hand, rate)) = rate(it) else {
                continue;
            };
            at -= rate * STEP_S as f32;
            if at < 0.0 {
                // What is held is held in nobody's time but their own.
                let (from, offset) = match it.holds {
                    Some(Prop::Phone | Prop::Cup) => {
                        (music.beat + f64::from(roll(2)), roll(3) * it.beats as f32)
                    }
                    _ => (music.beat.ceil(), 0.0),
                };
                return Some(Gesture {
                    dance: Dance {
                        clip,
                        // Done with the right hand, whichever it was captured of.
                        mirrored: hand == Hand::Left,
                        offset,
                    },
                    from,
                    until: from
                        + match it.holds {
                            Some(Prop::Phone | Prop::Cup) => 8.0 + 40.0 * f64::from(roll(1)),
                            _ => 8.0 * f64::from(1.0 + (roll(1) * 5.0).floor()),
                        },
                });
            }
        }
        None
    }

    /// How someone stands about next.
    fn wait(&self, i: usize, now: Option<Dance>) -> Dance {
        let library = Library::shipped();
        let person = &self.people[i];
        let build = library.bodies[person.body].build;
        let party = &self.parties[person.party as usize];
        let sociable = party.inward && party.members.len() > 1;
        let films = self.films(i);
        let roll = |what: u32| chance(self.moment(self.steps), i as u32, 32 + what);
        let weights = library.clips.iter().enumerate().map(|(clip, it)| {
            let same = now.is_some_and(|now| now.clip == clip);
            patience(it, build, sociable, films) * if same { 0.0 } else { 1.0 }
        });
        let clip = pick(weights, roll(0)).unwrap_or(0);
        Dance {
            clip,
            // A thing is held in the right hand.
            mirrored: library.clips[clip]
                .hand
                .map_or(roll(1) < 0.5, |hand| hand == Hand::Left),
            offset: roll(2) * library.clips[clip].beats as f32,
        }
    }

    /// `before` is how everyone was a step ago.
    fn choose(
        &self,
        i: usize,
        energy: f32,
        music: &Music,
        now: Option<Dance>,
        before: &[Mood],
    ) -> Dance {
        let library = Library::shipped();
        let person = &self.people[i];
        let build = library.bodies[person.body].build;
        let near = person.near();
        let plays = self.parties[person.party as usize].decks.is_some();
        let roll = |what: u32| chance(self.moment(self.steps), i as u32, 8 + what);
        let weights = library.clips.iter().enumerate().map(|(clip, it)| {
            let same = now.is_some_and(|now| now.clip == clip);
            // What the people going off near them do looks like fun.
            let shown: f32 = near
                .iter()
                .filter_map(|&other| before.get(other as usize))
                .filter(|other| other.dance.clip == clip)
                .map(|other| other.hype)
                .sum();
            let likes = if plays {
                showing(it, energy, music)
            } else {
                liking(it, build, energy, music)
            };
            likes * if same { 0.15 } else { 1.0 } * (1.0 + 4.0 * person.follows * shown)
        });
        let clip = pick(weights, roll(0)).unwrap_or(0);
        Dance {
            clip,
            mirrored: roll(1) < 0.5,
            offset: (roll(2) * library.clips[clip].beats as f32 / 2.0).floor() * 2.0,
        }
    }

    /// Everyone in the venue as of the last [`Self::advance`].
    pub fn people(&self) -> impl Iterator<Item = Person> + '_ {
        let library = Library::shipped();
        let along = (self.now / STEP_S - self.steps as f64).clamp(0.0, 1.0) as f32;
        self.people
            .iter()
            .zip(&self.moods)
            .zip(&self.feet)
            .enumerate()
            .filter(|(_, (_, feet))| !feet.is_gone())
            .map(move |(i, ((person, mood), feet))| {
                let stance = feet.before.toward(&feet.now, along);
                let beat = self.beat - f64::from(person.lag);
                let motion = |dance: &Dance| {
                    let clip = &library.clips[dance.clip];
                    let beats = f64::from(dance.offset)
                        + if let Some(travels) = clip.travels {
                            stance.walked / f64::from(travels * person.scale)
                        } else if clip.waits.is_some() {
                            self.now * f64::from(clip.bpm / 60.0 * person.unhurried)
                        } else if matches!(clip.holds, Some(Prop::Phone | Prop::Cup)) {
                            self.now * f64::from(clip.bpm / 60.0 * person.unhurried * STEADY)
                        } else {
                            beat * f64::from(pace(clip, self.heard.bpm))
                        };
                    Motion {
                        clip: dance.clip,
                        // Reduced in double precision: a set is hours long.
                        beat: beats.rem_euclid(f64::from(clip.beats)) as f32,
                        mirrored: dance.mirrored,
                    }
                };
                let changing = mood.before.as_ref().and_then(|change| {
                    let along = ((beat - change.beat) / change.beats).clamp(0.0, 1.0) as f32;
                    (along < 1.0).then_some((&change.from, along * along * (3.0 - 2.0 * along)))
                });
                let (dance, next) = match changing {
                    Some((before, along)) => (motion(before), Some((motion(&mood.dance), along))),
                    None => (motion(&mood.dance), None),
                };
                let raised = mood.gesture.as_ref().map(|gesture| {
                    let up = (beat - gesture.from).min(gesture.until - beat) / CHANGE_BEATS;
                    let up = up.clamp(0.0, 1.0) as f32;
                    (gesture, up * up * (3.0 - 2.0 * up))
                });
                let waits_with = |dance: &Dance| {
                    let clip = &library.clips[dance.clip];
                    clip.holds.filter(|_| clip.waits.is_some())
                };
                let holds = person.brought.or(waits_with(&mood.dance)).or_else(|| {
                    let (gesture, up) = raised?;
                    // Out of the pocket once the hand is up.
                    library.clips[gesture.dance.clip].holds.filter(|_| up > 0.4)
                });
                let mut clothes = person.clothes;
                if let Some(prop) = holds {
                    clothes[wardrobe::HELD_SLOT] = wardrobe::held(self.seed, i as u32, prop);
                }
                Person {
                    position: stance.at.extend(self.height(person)),
                    heading: stance.heading,
                    scale: person.scale,
                    body: person.body,
                    clothes,
                    dance,
                    next,
                    limbs: raised
                        .map(|(gesture, up)| (Limbs::RightArm, motion(&gesture.dance), up)),
                    holds,
                    // Standing about is as big as it is, and a stride too.
                    size: if feet.is_walking() {
                        1.0
                    } else {
                        1.0 - 0.18 * mood.into + 0.3 * mood.energy
                    },
                    bpm: self.heard.bpm,
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::place::Blocked;
    use luma_scene::audience::DressCode;

    fn night(count: usize) -> Night {
        night_with(count, &[])
    }

    fn night_with(count: usize, decks: &[Decks]) -> Night {
        let floor = Floor {
            outline: vec![
                Vec2::new(-12.0, 2.0),
                Vec2::new(12.0, 2.0),
                Vec2::new(12.0, 24.0),
                Vec2::new(-12.0, 24.0),
            ],
            blocked: Blocked::default(),
            height: 0.0,
            density: 1.0,
            dress: DressCode::Club,
            phones: 0.2,
            front: Vec2::ZERO,
            room: None,
        };
        Night::new(&[floor], decks, count, 7)
    }

    fn song(energy: f32) -> impl Fn(f64) -> Music {
        move |seconds| Music {
            beat: seconds * 126.0 / 60.0,
            bpm: 126.0,
            energy,
            style: Style::House,
            drop: None,
        }
    }

    /// Run on from where the night is, a frame at a time.
    fn play(night: &mut Night, seconds: f64, music: impl Fn(f64) -> Option<Music>) {
        let start = night.now;
        for i in 0..=(seconds * 20.0) as u32 {
            let at = start + f64::from(i) / 20.0;
            night.advance(at, music(at));
        }
    }

    fn silence(_: f64) -> Option<Music> {
        None
    }

    fn mean(night: &Night, of: impl Fn(&Mood) -> f32) -> f32 {
        night.moods.iter().map(of).sum::<f32>() / night.moods.len() as f32
    }

    fn waiting(night: &Night) -> usize {
        let clips = &Library::shipped().clips;
        // Who is on their way neither waits nor dances.
        let waits = |mood: &&Mood| !clips[mood.dance.clip].is_danced();
        night.moods.iter().filter(waits).count()
    }

    #[test]
    fn a_floor_wakes_up_with_the_music_and_settles_without_it() {
        let mut night = night(400);
        play(&mut night, 10.0, silence);
        assert_eq!(waiting(&night), 400, "somebody dances to nothing");
        let song = song(0.7);
        play(&mut night, 3.0, |at| Some(song(at)));
        let early = waiting(&night);
        play(&mut night, 40.0, |at| Some(song(at)));
        let late = waiting(&night);
        assert!(early > 200, "only {early} of 400 still wait after 3 s");
        assert!(late < 40, "{late} of 400 still wait after 43 s");
        play(&mut night, 25.0, silence);
        assert_eq!(waiting(&night), 400, "somebody dances on to nothing");
    }

    #[test]
    fn people_move_while_nothing_plays() {
        let mut night = night(50);
        play(&mut night, 5.0, silence);
        let before: Vec<_> = night.people().map(|person| person.dance.beat).collect();
        play(&mut night, 0.5, silence);
        assert!(
            night
                .people()
                .zip(before)
                .all(|(person, before)| person.dance.beat != before)
        );
    }

    #[test]
    fn a_jump_in_the_song_moves_nobody() {
        let clips = &Library::shipped().clips;
        let song = song(0.8);
        let mut night = night(300);
        play(&mut night, 40.0, |at| Some(song(at)));
        let before: Vec<_> = night.people().collect();
        night.advance(night.now, Some(song(200.3)));
        for (person, before) in night.people().zip(before) {
            // Between two dances already, they are in neither.
            if before.next.is_some() {
                continue;
            }
            let before = before.dance;
            let still = [Some(person.dance), person.next.map(|(next, _)| next)]
                .into_iter()
                .flatten()
                .any(|now| {
                    let apart = (now.beat - before.beat).abs();
                    now.clip == before.clip
                        && apart.min(clips[now.clip].beats as f32 - apart) < 0.02
                });
            assert!(still, "{before:?} jumped to {person:?}");
            assert!(person.next.is_none_or(|(_, along)| along < 0.05));
        }
    }

    #[test]
    fn energy_spreads_to_the_people_nearby() {
        let quiet = song(0.5);
        let settled = || {
            let mut night = night(400);
            play(&mut night, 60.0, |at| Some(quiet(at)));
            night
        };
        let (mut alone, mut lit) = (settled(), settled());
        let middle = lit.people[0].spot;
        let near = |i: usize| alone.people[i].spot.distance(middle);
        let within = |low: f32, high: f32| -> Vec<usize> {
            (1..400)
                .filter(|&i| (low..high).contains(&near(i)))
                .collect()
        };
        let starters = within(0.0, 1.6);
        let (round, crowd) = (within(1.6, 1.6 + REACH_M), within(3.0 * REACH_M, 1e3));
        for &i in &starters {
            lit.moods[i].hype = 1.0;
        }
        play(&mut alone, 6.0, |at| Some(quiet(at)));
        play(&mut lit, 6.0, |at| Some(quiet(at)));
        let gain = |who: &[usize]| {
            let caught: Vec<f32> = who
                .iter()
                .map(|&i| lit.moods[i].energy - alone.moods[i].energy)
                .collect();
            caught.iter().sum::<f32>() / caught.len() as f32
        };
        let (round, crowd) = (gain(&round), gain(&crowd));
        assert!(round > 10.0 * crowd.max(1e-4), "{round} near, {crowd} far");
    }

    #[test]
    fn most_people_only_bob_along_even_when_it_goes_off() {
        let song = song(0.9);
        let mut night = night(800);
        for minute in 1..=4 {
            play(&mut night, 60.0, |at| Some(song(at)));
            let wild = night.moods.iter().filter(|mood| mood.energy > 0.7).count();
            let calm = night.moods.iter().filter(|mood| mood.energy < 0.6).count();
            assert!(calm * 3 > 800 * 2, "{calm} of 800 calm at {minute} min");
            assert!(wild > 0, "nobody going off at {minute} min");
        }
    }

    #[test]
    fn whoever_plays_stays_at_the_decks_and_goes_off_with_the_music() {
        let clips = &Library::shipped().clips;
        let decks = Decks {
            at: glam::Vec3::new(0.5, -1.0, 1.2),
            heading: std::f32::consts::PI,
        };
        let mut night = night_with(200, &[decks]);
        // How hard what they do goes, on the whole.
        let shows = |night: &mut Night, energy: f32| {
            let mut shown = 0.0;
            for _ in 0..60 {
                play(night, 2.0, |at| Some(song(energy)(at)));
                let player = night.people().last().expect("somebody plays");
                assert_eq!((player.position, player.heading), (decks.at, decks.heading));
                let clip = &clips[player.next.map_or(player.dance, |(next, _)| next).clip];
                assert!(clip.performs, "{} at the decks", clip.name);
                shown += clip.energy / 60.0;
            }
            shown
        };
        play(&mut night, 20.0, |at| Some(song(0.5)(at)));
        let (calm, wild) = (shows(&mut night, 0.1), shows(&mut night, 1.0));
        assert!(wild > calm + 0.1, "{calm} then {wild}");
        let performing = |person: &Person| clips[person.dance.clip].performs;
        assert_eq!(night.people().filter(performing).count(), 1);
    }

    #[test]
    fn a_breakdown_calms_the_floor() {
        let mut night = night(500);
        play(&mut night, 60.0, |at| Some(song(1.0)(at)));
        let loud = mean(&night, |mood| mood.energy);
        play(&mut night, 20.0, |at| Some(song(0.1)(at)));
        assert!(mean(&night, |mood| mood.energy) < loud * 0.75);
    }

    /// How many have a phone in their hand.
    fn phones(night: &Night) -> usize {
        let holds = night.people().map(|person| person.holds);
        holds.filter(|it| *it == Some(Prop::Phone)).count()
    }

    /// Everyone on a floor where this many take their phones out.
    fn night_of(phones: f32, count: usize) -> Night {
        let floors: Vec<Floor> = night(1)
            .floors
            .into_iter()
            .map(|floor| Floor { phones, ..floor })
            .collect();
        Night::new(&floors, &[], count, 5)
    }

    #[test]
    fn nobody_has_a_phone_where_there_are_none() {
        let mut night = night_of(0.0, 600);
        let music = |at: f64| {
            let drop = Some(63.0);
            (at > 10.0).then(|| Music {
                drop,
                ..song(0.9)(at)
            })
        };
        for _ in 0..50 {
            assert_eq!(phones(&night), 0);
            play(&mut night, 1.0, music);
        }
    }

    #[test]
    fn more_phones_come_out_where_more_people_film() {
        let out = [0.1, 0.4, 1.0].map(|share| {
            let mut night = night_of(share, 600);
            play(&mut night, 60.0, |at| Some(song(0.9)(at)));
            let out = phones(&night);
            assert!(out as f32 <= share * 600.0 * 1.3, "{out} of {share}");
            out
        });
        assert!(out[0] > 0 && out[0] < out[1] && out[1] < out[2], "{out:?}");
    }

    #[test]
    fn phones_go_away_without_anybody_else_changing_place() {
        let mut night = night_of(1.0, 600);
        play(&mut night, 40.0, |at| Some(song(0.9)(at)));
        assert!(phones(&night) > 0);
        let stood: Vec<_> = night.people().map(|person| person.position).collect();
        let without = |night: &Night| -> Vec<Floor> {
            let floors = night.floors.iter().cloned();
            floors
                .map(|floor| Floor {
                    phones: 0.0,
                    ..floor
                })
                .collect()
        };
        let mut floors = without(&night);
        assert!(night.refit(&floors, &[]));
        let stand: Vec<_> = night.people().map(|person| person.position).collect();
        assert_eq!(stood, stand);
        play(&mut night, 5.0, |at| Some(song(0.9)(at)));
        assert_eq!(phones(&night), 0);
        floors[0].density = 0.5;
        assert!(!night.refit(&floors, &[]));
    }

    #[test]
    fn phones_are_not_held_up_in_step() {
        let mut night = night_of(1.0, 600);
        play(&mut night, 60.0, |at| Some(song(0.9)(at)));
        let clips = &Library::shipped().clips;
        let filming: Vec<Vec2> = night
            .people()
            .filter_map(|person| {
                let (_, motion, _) = person.limbs?;
                let clip = &clips[motion.clip];
                let round = std::f32::consts::TAU * motion.beat / clip.beats as f32;
                (clip.holds == Some(Prop::Phone)).then(|| Vec2::from_angle(round))
            })
            .collect();
        assert!(filming.len() > 10, "{} film", filming.len());
        // All at one point of the clip this is 1, spread over it 0.
        let together = filming.iter().sum::<Vec2>().length() / filming.len() as f32;
        assert!(together < 0.5, "{together}");
    }

    #[test]
    fn they_wait_for_the_drop_and_go_off_on_it() {
        const DROP: f64 = 126.0;
        let mut night = night(600);
        // 126 beats a minute: the drop is a minute in, after a quiet stretch.
        let music = |at: f64| {
            let energy = if at < 60.0 { 0.2 } else { 1.0 };
            Some(Music {
                drop: Some(DROP),
                ..song(energy)(at)
            })
        };
        let clips = &Library::shipped().clips;
        let share = |night: &Night, on: Moment| {
            let moods = night.moods.iter();
            let danced = moods.filter(|mood| clips[mood.dance.clip].is_danced());
            let (all, those) = danced.fold((0, 0), |(all, those), mood| {
                let is = clips[mood.dance.clip].on == Some(on);
                (all + 1, those + usize::from(is))
            });
            those as f32 / all as f32
        };
        play(&mut night, 45.0, music);
        assert_eq!(share(&night, Moment::Build), 0.0);
        let calm = mean(&night, |mood| mood.energy);
        play(&mut night, 9.0, music);
        let early = share(&night, Moment::Build);
        play(&mut night, 5.0, music);
        let late = share(&night, Moment::Build);
        assert!(late > early && late > 0.3, "{early} then {late}");
        play(&mut night, 2.0, music);
        assert_eq!(share(&night, Moment::Build), 0.0);
        assert!(share(&night, Moment::Drop) > 0.15);
        assert!(mean(&night, |mood| mood.energy) > calm + 0.2);
    }
}
