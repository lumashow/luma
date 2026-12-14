//! The switches that change what one launched app does, for a one-off run.
//!
//! A real binary installs [`Runtime::default`], which reads the environment.
//! A developer tool that opens an app of its own (`luma-perf`) installs one
//! with its own answers instead, so a library copy it points at never needs
//! the variables set by hand. The values live on the thread that installed
//! them; any other thread reads the environment.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

#[derive(Debug, Clone)]
pub struct Runtime {
    /// `None` leaves it to the backend, which honours
    /// `LUMA_CONFIG_DIR` and otherwise uses the platform directory.
    pub config_dir: Option<PathBuf>,
    /// Snaps every animation to its end (`LUMA_MOTION=off`).
    pub reduced_motion: bool,
    /// Off leaves the stage pane,
    /// its chrome and its node tree exactly as they are and skips only the
    /// device — which is what a headless run wants, since it pays a full
    /// shader compilation for a viewport it never looks at.
    pub stage_gpu: bool,
    /// On for a launched app. Off (`LUMA_CLOUD=off`) for a run on a copy of
    /// someone's library, whose credentials must not act on their account.
    pub cloud: bool,
}

impl Default for Runtime {
    /// Every variable here is a dev escape hatch: unset is production.
    fn default() -> Self {
        Self {
            config_dir: None,
            reduced_motion: std::env::var("LUMA_MOTION").as_deref() == Ok("off"),
            stage_gpu: !matches!(
                std::env::var("LUMA_STAGE_GPU").as_deref(),
                Ok("off") | Ok("0")
            ),
            cloud: !matches!(std::env::var("LUMA_CLOUD").as_deref(), Ok("off") | Ok("0")),
        }
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Rc<Runtime>>> = const { RefCell::new(None) };
}

impl Runtime {
    /// Call before the window opens, on the thread that runs the app.
    pub fn install(self) {
        CURRENT.with(|current| *current.borrow_mut() = Some(Rc::new(self)));
    }

    pub fn with<R>(read: impl FnOnce(&Runtime) -> R) -> R {
        match CURRENT.with(|current| current.borrow().clone()) {
            Some(runtime) => read(&runtime),
            None => read(&Runtime::default()),
        }
    }
}
