//! Rune has no rem, but a view is built synchronously on one thread, so the
//! rem in force is a thread-local that [`rem_scaled`] sets while it builds its
//! subtree and [`crate::rpx`] reads. Layout, text size included, then scales
//! whole; a visual `El::scale` would leave the subtree's box unscaled.

use std::cell::Cell;

use crate::BASE_REM;

thread_local! {
    static REM: Cell<f32> = const { Cell::new(BASE_REM) };
}

pub(crate) fn rem() -> f32 {
    REM.with(Cell::get)
}

pub fn rem_scaled<R>(rem: f32, build: impl FnOnce() -> R) -> R {
    let outer = REM.with(|cell| cell.replace(rem));
    let restore = Restore(outer);
    let built = build();
    drop(restore);
    built
}

/// Puts the outer rem back even when `build` unwinds, so a panic caught
/// further up cannot leave every later view drawn at the canvas's zoom.
struct Restore(f32);

impl Drop for Restore {
    fn drop(&mut self) {
        REM.with(|cell| cell.set(self.0));
    }
}
