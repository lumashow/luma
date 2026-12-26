//! The stage's bounced light is baked while it already shows (`luma_render`'s
//! `bounce`): this tells the status bar how far the slow bake is, and wakes
//! the window for a bake that lands while the stage is at rest.

use std::time::{Duration, Instant};

use luma_core::Luma;
use luma_render::Baking;
use rune::Tx;

/// A small stage's is over sooner, and not worth a word.
const HOLD: Duration = Duration::from_millis(800);
const POLL: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(crate) struct Watch {
    since: Option<Instant>,
    percent: Option<u8>,
    landed: u64,
}

impl Watch {
    /// Whether anything on screen changes.
    fn observe(&mut self, now: Option<Baking>, landed: u64, at: Instant) -> bool {
        let percent = match now {
            Some(Baking::Slow(share)) => {
                let since = *self.since.get_or_insert(at);
                (at.duration_since(since) >= HOLD).then_some((share * 100.0) as u8)
            }
            Some(Baking::Quick) | None => {
                self.since = None;
                None
            }
        };
        let changed = percent != self.percent || landed != self.landed;
        self.percent = percent;
        self.landed = landed;
        changed
    }
}

pub(crate) fn sync(s: &mut Luma, tx: &mut Tx) -> bool {
    let now = luma_render::baking();
    if now.is_some() {
        tx.wake_after(POLL);
    }
    let landed = luma_render::bakes_landed();
    crate::area_mut(s)
        .baking
        .observe(now, landed, Instant::now())
}

/// How far the open venue's slow bake is, in percent, while there is one.
#[must_use]
pub fn percent(s: &Luma) -> Option<u8> {
    crate::area(s).baking.percent
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_bake_says_nothing_and_a_long_one_says_how_far() {
        let start = Instant::now();
        let mut watch = Watch::default();
        assert!(!watch.observe(Some(Baking::Quick), 0, start));
        assert!(!watch.observe(Some(Baking::Slow(0.1)), 0, start));
        assert_eq!(watch.percent, None);
        assert!(watch.observe(Some(Baking::Slow(0.4)), 0, start + HOLD));
        assert_eq!(watch.percent, Some(40));
        assert!(watch.observe(None, 1, start + HOLD * 2), "it is done");
        assert_eq!(watch.percent, None);
        assert!(!watch.observe(None, 1, start + HOLD * 2));
    }

    /// A stage at rest draws nothing until something says to.
    #[test]
    fn a_bake_that_lands_draws_the_stage() {
        let mut watch = Watch::default();
        assert!(watch.observe(Some(Baking::Quick), 1, Instant::now()));
    }
}
