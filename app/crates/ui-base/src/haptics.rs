//! Adapted from Zeron (`crates/ui/src/haptics.rs`), MIT, (c) 2026 Wing.

use rune::{Haptic, Tx};

/// One detent's tap on a haptic trackpad (AppKit's level change). Nothing
/// happens on another platform, or on a Mac without one.
pub fn selection_step(tx: &mut Tx) {
    tx.haptic(Haptic::Selection);
    #[cfg(test)]
    STEPS.with(|steps| steps.set(steps.get() + 1));
}

#[cfg(test)]
thread_local! { static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

#[cfg(test)]
pub fn step_count() -> usize {
    STEPS.with(|steps| steps.get())
}
