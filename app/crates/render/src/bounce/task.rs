//! A bake's run on its threads: how far it is, and whether to stop.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError, Weak};

/// How many items a thread takes at a time.
const RUN: usize = 32;

/// The live views' bakes, for [`baking`].
static SHOWN: Mutex<Vec<Weak<Task>>> = Mutex::new(Vec::new());
/// See [`landed`].
static LANDED: AtomicU64 = AtomicU64::new(0);

/// A bake that runs for a stage on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Baking {
    /// The first, of a second or two.
    Quick,
    /// The good one, and how much of it is done, 0 to 1.
    Slow(f32),
}

/// What is being baked for a stage on screen, if anything is.
#[must_use]
pub fn baking() -> Option<Baking> {
    let mut shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
    shown.retain(|task| task.upgrade().is_some_and(|task| !task.stopped()));
    let task = shown.last()?.upgrade()?;
    Some(if task.slow {
        Baking::Slow(task.share())
    } else {
        Baking::Quick
    })
}

/// How many bakes for live views have come in. A stage at rest draws again
/// when this moves: the renderer takes a bake with the next frame.
#[must_use]
pub fn landed() -> u64 {
    LANDED.load(Ordering::Relaxed)
}

pub(super) fn land() {
    LANDED.fetch_add(1, Ordering::Relaxed);
}

pub(crate) struct Task {
    threads: usize,
    /// Whether it gives way to everything else the computer does.
    slow: bool,
    stop: AtomicBool,
    /// The rays it has cast, about, of those it will.
    done: AtomicU64,
    whole: AtomicU64,
}

impl Task {
    fn new(threads: usize, slow: bool) -> Self {
        Self {
            threads,
            slow,
            stop: AtomicBool::new(false),
            done: AtomicU64::new(0),
            whole: AtomicU64::new(0),
        }
    }

    /// On every core but one, which is left to the frames that go on meanwhile.
    pub(crate) fn quick() -> Self {
        Self::new(cores().saturating_sub(1).max(1), false)
    }

    /// On half the cores, behind everything else.
    pub(crate) fn slow() -> Self {
        Self::new((cores() / 2).max(1), true)
    }

    /// Tell of it ([`baking`]) until it is stopped.
    pub(super) fn show(self: &std::sync::Arc<Self>) {
        SHOWN
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(std::sync::Arc::downgrade(self));
    }

    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub(crate) fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// That many more rays to come, for [`Self::share`].
    pub(super) fn expect(&self, rays: usize) {
        self.whole.fetch_add(rays as u64, Ordering::Relaxed);
    }

    fn share(&self) -> f32 {
        let whole = self.whole.load(Ordering::Relaxed).max(1) as f32;
        (self.done.load(Ordering::Relaxed) as f32 / whole).min(1.0)
    }

    /// `work` over `0..count` in runs, `rays` cast for each. In order; `None`
    /// if stopped.
    pub(super) fn run<T: Send, S: Default>(
        &self,
        count: usize,
        rays: usize,
        work: impl Fn(std::ops::Range<usize>, &mut S) -> T + Sync,
    ) -> Option<Vec<T>> {
        let runs = count.div_ceil(RUN);
        let next = AtomicUsize::new(0);
        let done: Mutex<Vec<Option<T>>> = Mutex::new((0..runs).map(|_| None).collect());
        std::thread::scope(|scope| {
            for _ in 0..self.threads {
                scope.spawn(|| {
                    if self.slow {
                        give_way();
                    }
                    let mut scratch = S::default();
                    loop {
                        let run = next.fetch_add(1, Ordering::Relaxed);
                        if run >= runs || self.stopped() {
                            return;
                        }
                        let items = run * RUN..((run + 1) * RUN).min(count);
                        let cast = items.len() * rays;
                        let out = work(items, &mut scratch);
                        done.lock().unwrap_or_else(PoisonError::into_inner)[run] = Some(out);
                        self.done.fetch_add(cast as u64, Ordering::Relaxed);
                    }
                });
            }
        });
        if self.stopped() {
            return None;
        }
        done.into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .into_iter()
            .collect()
    }
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
}

/// Put this thread behind the window's and the renderer's.
fn give_way() {
    #[cfg(target_os = "macos")]
    // SAFETY: it sets the calling thread's own class and touches no memory.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_keeps_order_and_says_how_far_it_is() {
        let task = Task::quick();
        task.expect(200);
        let runs = task
            .run(100, 1, |items, (): &mut ()| items.collect::<Vec<_>>())
            .unwrap();
        assert_eq!(runs.concat(), (0..100).collect::<Vec<_>>());
        assert!((task.share() - 0.5).abs() < 1e-6);
        task.stop();
        assert!(task.run(1, 1, |_, (): &mut ()| ()).is_none());
    }
}
