//! Building [`Gpu`] compiles every pipeline in the renderer. That work has to
//! happen once for each device, and the only choice is *when*: inside the
//! first frame somebody asked for, where it reads as the app hanging, or at
//! launch, where it can be named. This module is the second option.
//!
//! # Why the status is process-wide and not a handle
//!
//! There is one device at a time, so there is one warmup, so there is one
//! answer to "is it ready". Handing out a handle would mean every screen that
//! wants to show the answer has to be threaded one from wherever launch
//! happens — and a screen that could not reach it would have to invent a
//! second, weaker answer.
//! [`warm`] is idempotent for the same reason: whoever gets there first starts
//! it, everyone after that just asks.

use std::panic::AssertUnwindSafe;
use std::sync::{Mutex, MutexGuard, Once, OnceLock, PoisonError};
use std::time::Duration;

use crate::gpu::Gpu;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warming {
    /// Nothing is built or being built: before the first device, and between
    /// a lost one and the next.
    Cold,
    /// Pipelines are compiling. Nothing can render until this finishes.
    Compiling,
    /// Reported whoever triggered the build, including a renderer that asked
    /// for a device directly without going through [`warm`] — the indicator's
    /// question is whether the GPU is ready, not who woke it.
    Ready { took: Duration },
    /// This machine has no usable GPU. The message is fit to show a user.
    Unavailable(String),
}

/// What the device itself cannot report. Readiness is read from the device,
/// so the two can never disagree.
enum Warmup {
    Idle,
    /// `again`: [`warm`] was called meanwhile, perhaps for a device lent since
    /// the build began on one now lost.
    Building {
        again: bool,
    },
    Failed(String),
}

static WARMUP: Mutex<Warmup> = Mutex::new(Warmup::Idle);

fn warmup() -> MutexGuard<'static, Warmup> {
    WARMUP.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Call it as early in launch as there is a process —
/// the earlier this starts, the less of it is left when the first stage opens
/// — and once more for each device that replaces a lost one. Calling it more
/// than once is harmless. While the window owes its next device it does
/// nothing: lending that one is what calls it again.
pub fn warm() {
    let mut warmup = warmup();
    if let Warmup::Building { again } = &mut *warmup {
        *again = true;
        return;
    }
    if Gpu::built().is_some() || crate::device::awaits_window() {
        return;
    }
    *warmup = Warmup::Building { again: false };
    drop(warmup);
    std::thread::Builder::new()
        .name("luma-warm".into())
        .spawn(build)
        .expect("warmup thread must start");
}

/// Whether what draws a [`crate::Frame::crowd`] is built. [`warm`] leaves it
/// out, for most stages have nobody on the floor: the first to ask starts it
/// on a thread of its own. A frame with people in it before then builds it
/// itself, and waits.
#[must_use]
pub fn crowd_ready() -> bool {
    static READY: OnceLock<()> = OnceLock::new();
    static ASKED: Once = Once::new();
    ASKED.call_once(|| {
        std::thread::Builder::new()
            .name("crowd-warmup".into())
            .spawn(|| {
                // Without a device there is no frame to draw anybody in.
                if let Ok(gpu) = Gpu::shared() {
                    gpu.crowd();
                    luma_crowd::library::Library::shipped();
                    let _ = READY.set(());
                }
            })
            .expect("warmup thread must start");
    });
    READY.get().is_some()
}

fn build() {
    loop {
        // wgpu panics when the device is lost under a build.
        let built = std::panic::catch_unwind(AssertUnwindSafe(|| Gpu::shared().map(drop)))
            .unwrap_or_else(|payload| {
                Err(anyhow::anyhow!(
                    "{}",
                    crate::viewport::panic_reason(&payload)
                ))
            });
        let mut warmup = warmup();
        if matches!(*warmup, Warmup::Building { again: true }) {
            *warmup = Warmup::Building { again: false };
            continue;
        }
        *warmup = match built {
            Err(error) if !crate::device::awaits_window() => Warmup::Failed(error.to_string()),
            _ => Warmup::Idle,
        };
        return;
    }
}

#[must_use]
pub fn warming() -> Warming {
    // The device first, always: it is the fact, and the state below is only
    // ever a claim about work that may already have finished.
    if let Some(gpu) = Gpu::built() {
        return Warming::Ready {
            took: gpu.built_in(),
        };
    }
    match &*warmup() {
        Warmup::Idle => Warming::Cold,
        Warmup::Building { .. } => Warming::Compiling,
        Warmup::Failed(error) => Warming::Unavailable(error.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::{warm, warming, Warming};

    /// Readiness is read from the device rather than from the warmup flag, so
    /// a renderer built without ever calling [`warm`] still reports ready. The
    /// alternative — a screen showing "compiling" over a stage that is already
    /// drawing — is the exact confusion this indirection exists to prevent.
    #[test]
    fn a_device_built_by_anyone_reports_ready() {
        if crate::Renderer::new().is_err() {
            // No GPU on this host; the honest answer is the unavailable one and
            // there is nothing here to assert about readiness.
            return;
        }
        assert!(matches!(warming(), Warming::Ready { .. }));
        warm();
        assert!(matches!(warming(), Warming::Ready { .. }));
    }
}
