//! `luma-perf`: play a real score in the real window and say where each frame
//! went.
//!
//! ```sh
//! LUMA_CONFIG_DIR=/path/to/a/library/copy \
//!     luma-perf --venue mainstage --track Nexum --from 60 --seconds 20
//! ```
//!
//! It opens the window `Luma` opens, walks to the venue and the track's
//! newest score by pressing what a person presses, moves the playhead to
//! `--from`, plays, and records every frame for `--seconds`. The report is
//! the stage's frame rate, shown and drawn, the rate the window redrew at,
//! what the UI thread spent on each of its frames, and what the GPU spent on
//! the stage.
//!
//! `--attach 'perf record -g -p {pid} -o perf.data'` runs a profiler over
//! exactly the recorded seconds: the command starts when recording does, with
//! `{pid}` replaced by this process's id, and is interrupted when it stops.
//!
//! `--vsync off` presents without waiting for the display, so the frame rate
//! is what the frames cost rather than the refresh rate.
//!
//! `--press ROLE:LABEL`, repeated, presses those controls in order once the
//! score is open, to compare a view switch on and off:
//! `--press 'toggle:Render settings' --press toggle:Debug --press 'toggle:Bounced light'`.
//!
//! `--still FILE` writes a PNG of the window paused where the playhead
//! landed, before playing: the same picture from run to run, to compare.
//!
//! `--report FILE` writes the report as JSON. Rune reads this process's
//! arguments too, so a flag of its own (`--out`, `--snap`) is never one of
//! these.
//!
//! `LUMA_CONFIG_DIR` must be a copy of a library (`scripts/perf/copy_library.py`):
//! opening one runs migrations and stores session state. It never syncs.
//!
//! Build it into a target directory of its own, so the app's is left alone:
//! `CARGO_TARGET_DIR=$PWD/app/target-perf cargo build --release -p luma-app
//! --features perf --bin luma-perf`.

#[cfg(unix)]
mod drive;
#[cfg(unix)]
mod frames;
#[cfg(unix)]
mod gpu;
#[cfg(unix)]
mod unix;

#[cfg(unix)]
fn main() {
    unix::main();
}

#[cfg(not(unix))]
fn main() {
    eprintln!("luma-perf requires Unix inspect sockets and is not supported on this platform.");
    std::process::exit(2);
}
