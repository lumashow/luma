//! Anonymous usage events (`luma_lib::usage`): what the app counts, never
//! what a person made. Recording is a push onto a bounded queue, so a screen
//! may call it from a press without waiting on anything.

use luma_lib::usage::{Event, Hardware};

use super::Library;

impl Library {
    /// Count `event`. Does nothing when usage data is off or this build
    /// never sends it.
    pub fn usage(&self, event: Event) {
        self.services.usage().record(event);
    }

    /// Where a panic hook leaves its note for the next launch
    /// (`luma_lib::usage::note_crash`); `None` in a build that sends nothing.
    pub fn crash_notes(&self) -> Option<std::path::PathBuf> {
        self.services
            .usage()
            .is_armed()
            .then(|| self.services.storage().path().to_path_buf())
    }

    /// Start sending, and say what machine this is. For the first frame's
    /// ready hook: reading the machine and opening the queue are not work a
    /// launch waits for. `display` is the window's display in physical
    /// pixels and its scale.
    pub fn start_usage(&self, display: Option<((u32, u32), f64)>) {
        let services = self.services.clone();
        self.runtime().spawn(async move {
            services.start_usage();
            if services.usage().is_armed() {
                let (size, scale) = display.unwrap_or(((0, 0), 1.0));
                services
                    .usage()
                    .record(Event::app_opened(Hardware::read(size, scale)));
            }
        });
    }
}
