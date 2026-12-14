//! The poll lands 25 times a second; between polls a
//! playing deck runs on at its rate, a button's envelope and a colour's fade
//! play on, and the tapped beat moves. Those are painted by `canvas_with_live`
//! closures that read [`Clock`] at paint time; a thread bumps one [`LiveRev`]
//! each frame while anything moves, so no view is rebuilt for them.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use luma_lib::controls::{LiveColor, UNSET_COLOR, UNTAPPED_BPM};
use luma_lib::models::perform::{PerformClock, PerformState, Tempo};
use luma_patterns::press::Button;
use rune::{LiveRev, LiveText};

const FRAME: Duration = Duration::from_micros(16_667);
const IDLE: Duration = Duration::from_millis(50);

#[derive(Clone)]
pub struct Frames {
    pub rev: LiveRev,
    pub moving: Arc<AtomicBool>,
    _alive: Arc<()>,
}

impl Frames {
    pub fn start() -> Self {
        let rev = LiveRev::new();
        let moving = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(());
        let (thread_rev, thread_moving, token): (_, _, Weak<()>) =
            (rev.clone(), moving.clone(), Arc::downgrade(&alive));
        std::thread::Builder::new()
            .name("live-frames".into())
            .spawn(move || {
                while token.strong_count() > 0 {
                    if thread_moving.load(Ordering::Relaxed) {
                        thread_rev.bump();
                        std::thread::sleep(FRAME);
                    } else {
                        std::thread::sleep(IDLE);
                    }
                }
            })
            .ok();
        Self {
            rev,
            moving,
            _alive: alive,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DeckClock {
    pub position: f64,
    pub rate: f64,
    pub playing: bool,
}

pub struct Clock {
    pub polled_at: Instant,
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
            polled_at: Instant::now(),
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
    fn since(&self) -> f64 {
        self.polled_at.elapsed().as_secs_f64()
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

    pub fn land(&self, follow: &PerformState, bpm: f64, span: f64, tap_beat: Option<usize>) {
        let mut clock = self.clock.borrow_mut();
        clock.polled_at = Instant::now();
        clock.decks = follow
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
        clock.tap = match &follow.clock {
            Some(PerformClock::Tap(tempo)) => Some(*tempo),
            _ => None,
        };
        clock.buttons = follow.bank.buttons.clone();
        clock.colors = follow.bank.colors.clone();
        clock.bpm = bpm;
        clock.span = span;
        clock.tap_beat = tap_beat;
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
