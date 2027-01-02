//! The poll lands 25 times a second; between polls a
//! playing deck runs on at its rate, a button's envelope and a colour's fade
//! play on, and the tapped beat moves. Those are painted by `canvas_with_live`
//! closures that read [`Clock`] at paint time. While anything moves,
//! [`on_frame`](crate::backend::on_frame) steps the clock to each frame's
//! time and bumps one [`LiveRev`], so no view is rebuilt for them and
//! everything in a frame is drawn for the same instant.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::time::{Duration, Instant};

use luma_lib::controls::{LiveColor, UNSET_COLOR, UNTAPPED_BPM};
use luma_lib::models::perform::{PerformClock, PerformState, Tempo};
use luma_patterns::press::Button;
use rune::{LiveRev, LiveText};

/// The window's clock as instants. It steps by the display's refreshes, where
/// the moment a frame happens to be painted comes early or late by
/// milliseconds: drawn for that moment, steady motion shakes.
#[derive(Default)]
pub struct FrameTime {
    anchor: Option<(f64, Instant)>,
}

impl FrameTime {
    /// The window's clock stands still or steps short while the window rests.
    const ADRIFT: Duration = Duration::from_millis(50);

    /// The instant to draw the frame at `clock` seconds for, painted at `now`.
    pub fn at(&mut self, clock: f64, now: Instant) -> Instant {
        let (from, instant) = *self.anchor.get_or_insert((clock, now));
        let at = instant + Duration::from_secs_f64((clock - from).max(0.));
        let off = if at > now { at - now } else { now - at };
        if clock >= from && off <= Self::ADRIFT {
            return at;
        }
        self.anchor = Some((clock, now));
        now
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DeckClock {
    pub position: f64,
    pub rate: f64,
    pub playing: bool,
}

pub struct Clock {
    /// What everything is painted for.
    pub now: Instant,
    /// What the rest was read at.
    pub read_at: Instant,
    pub decks: HashMap<u8, DeckClock>,
    pub tap: Option<Tempo>,
    pub buttons: BTreeMap<String, Button>,
    pub colors: BTreeMap<String, LiveColor>,
    pub bpm: f64,
    pub span: f64,
    pub tap_beat: Option<usize>,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            now: Instant::now(),
            read_at: Instant::now(),
            decks: HashMap::new(),
            tap: None,
            buttons: BTreeMap::new(),
            colors: BTreeMap::new(),
            bpm: UNTAPPED_BPM,
            span: crate::deck_strip::DEFAULT_SPAN,
            tap_beat: None,
        }
    }
}

impl Clock {
    /// Seconds from the read to what is painted: less than none when the
    /// read came in after the frame began.
    fn since(&self) -> f64 {
        match self.now.checked_duration_since(self.read_at) {
            Some(since) => since.as_secs_f64(),
            None => -(self.read_at - self.now).as_secs_f64(),
        }
    }

    pub fn deck_now(&self, id: u8) -> f64 {
        match self.decks.get(&id) {
            Some(deck) if deck.playing => deck.position + self.since() * deck.rate,
            Some(deck) => deck.position,
            None => 0.,
        }
    }

    pub fn beat_now(&self) -> Option<(f64, f64)> {
        let tempo = self.tap?;
        Some((tempo.beat + self.since() * tempo.bpm / 60., tempo.bpm))
    }

    pub fn level(&self, name: &str) -> Option<f32> {
        let button = self.buttons.get(name)?.later(self.since());
        Some(button.value(self.bpm) as f32)
    }

    pub fn color(&self, name: &str) -> [f64; 3] {
        self.colors.get(name).map_or(UNSET_COLOR, |color| {
            color.later(self.since()).value(self.bpm)
        })
    }

    pub fn moving(&self) -> bool {
        let since = self.since();
        self.tap.is_some()
            || self.decks.values().any(|deck| deck.playing)
            || self
                .buttons
                .values()
                .any(|button| button.later(since).moving(self.bpm))
            || self
                .colors
                .values()
                .any(|color| color.later(since).moving(self.bpm))
    }
}

pub struct Ticks {
    pub rev: LiveRev,
    pub clock: Rc<RefCell<Clock>>,
    pub texts: RefCell<HashMap<String, (LiveText, String)>>,
}

impl Ticks {
    pub fn new(rev: LiveRev) -> Self {
        Self {
            rev,
            clock: Rc::default(),
            texts: RefCell::default(),
        }
    }

    /// Takes what a poll read, and draws it unless it is where it was: a
    /// paused deck moves when it is sought.
    pub fn land(&self, follow: &PerformState, bpm: f64, span: f64, tap_beat: Option<usize>) {
        let mut clock = self.clock.borrow_mut();
        clock.read_at = follow.read_at;
        // No frame has been painted since the window went to rest.
        clock.now = clock.now.max(follow.read_at);
        let decks = follow
            .decks
            .iter()
            .map(|deck| {
                (
                    deck.id,
                    DeckClock {
                        position: deck.position,
                        rate: deck.rate,
                        playing: deck.playing,
                    },
                )
            })
            .collect();
        let moved = clock.decks != decks;
        clock.decks = decks;
        clock.tap = match &follow.clock {
            Some(PerformClock::Tap(tempo)) => Some(*tempo),
            _ => None,
        };
        clock.buttons = follow.bank.buttons.clone();
        clock.colors = follow.bank.colors.clone();
        clock.bpm = bpm;
        clock.span = span;
        clock.tap_beat = tap_beat;
        if moved || clock.moving() {
            self.rev.bump();
        }
    }

    /// An element starts with the words the text says now so it is measured
    /// for them.
    pub fn text(&self, key: &str, initial: &str) -> (LiveText, String) {
        self.texts
            .borrow_mut()
            .entry(key.to_owned())
            .or_insert_with(|| (LiveText::new(initial), initial.to_owned()))
            .clone()
    }

    pub fn set_text(&self, key: &str, value: String) {
        if let Some((text, said)) = self.texts.borrow_mut().get_mut(key) {
            text.set(value.clone());
            *said = value;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f64 = 1. / 120.;

    fn clock(position: f64, rate: f64, playing: bool, read_at: Instant) -> Clock {
        Clock {
            read_at,
            decks: HashMap::from([(
                1,
                DeckClock {
                    position,
                    rate,
                    playing,
                },
            )]),
            ..Clock::default()
        }
    }

    #[test]
    fn a_read_that_lands_late_does_not_move_the_deck() {
        let t0 = Instant::now();
        let now = t0 + Duration::from_millis(400);
        let at = |position: f64, read_at: Instant| {
            let mut clock = clock(position, 1.05, true, read_at);
            clock.now = now;
            clock.deck_now(1)
        };
        // Both say the same of the deck: one read just now, one that took
        // most of half a second to arrive.
        let fresh = at(60. + 0.39 * 1.05, t0 + Duration::from_millis(390));
        let late = at(60., t0);
        assert!((fresh - late).abs() < 1e-9, "{fresh} {late}");
    }

    #[test]
    fn a_read_newer_than_the_frame_counts_back_to_it() {
        let now = Instant::now();
        let mut clock = clock(10., 1., true, now + Duration::from_millis(5));
        clock.now = now;
        assert!((clock.deck_now(1) - 9.995).abs() < 1e-9);
    }

    #[test]
    fn a_paused_deck_stands_still() {
        let t0 = Instant::now();
        let mut clock = clock(10., 1., false, t0);
        clock.now = t0 + Duration::from_secs(3);
        assert_eq!(clock.deck_now(1), 10.);
    }

    #[test]
    fn frames_painted_unevenly_are_drawn_evenly() {
        let t0 = Instant::now();
        let mut time = FrameTime::default();
        let late = [0., 0.004, 0.001, 0.006, 0., 0.003];
        let drawn: Vec<Instant> = (0..60)
            .map(|frame| {
                let clock = 7. + f64::from(frame) * FRAME;
                let painted = f64::from(frame) * FRAME + late[frame as usize % late.len()];
                time.at(clock, t0 + Duration::from_secs_f64(painted))
            })
            .collect();
        for pair in drawn.windows(2) {
            let step = (pair[1] - pair[0]).as_secs_f64();
            assert!((step - FRAME).abs() < 1e-6, "{step}");
        }
    }

    #[test]
    fn a_window_that_rested_comes_back_to_the_present() {
        let t0 = Instant::now();
        let mut time = FrameTime::default();
        time.at(1., t0);
        let later = t0 + Duration::from_secs(20);
        assert_eq!(time.at(1. + FRAME, later), later);
        let next = later + Duration::from_secs_f64(FRAME);
        let drawn = time.at(1. + 2. * FRAME, next);
        assert!(drawn.max(next) - drawn.min(next) < Duration::from_micros(10));
    }
}
