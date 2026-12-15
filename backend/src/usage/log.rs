//! Every warning and error the app logs, counted by the line that logged it.
//! The line and the version say which failure it was; the message, which can
//! quote anything, is not read.

use std::sync::OnceLock;

use log::{Level, Log, Metadata, Record};

use super::{Event, Usage};

/// The target of a warning whose words were put in front of the person.
pub const SHOWN: &str = "luma::shown";

/// Where the lines are counted: the process's one armed [`Usage`]. Unset, a
/// line is only logged.
static COUNTED: OnceLock<Usage> = OnceLock::new();

/// Count what [`Watched`] logs from here on.
pub(crate) fn count_into(usage: &Usage) {
    let _ = COUNTED.set(usage.clone());
}

/// The host's logger, with its warnings and errors counted.
pub struct Watched<L>(pub L);

impl<L: Log> Log for Watched<L> {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.0.enabled(metadata)
    }

    fn log(&self, record: &Record<'_>) {
        self.0.log(record);
        if let (Some(usage), Some(event)) = (COUNTED.get(), problem(record)) {
            usage.record(event);
        }
    }

    fn flush(&self) {
        self.0.flush();
    }
}

fn problem(record: &Record<'_>) -> Option<Event> {
    let level = match record.level() {
        Level::Error => "error",
        Level::Warn => "warning",
        _ => return None,
    };
    Some(Event::problem(
        level,
        record.file()?,
        record.line().unwrap_or(0),
        record.target() == SHOWN,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_warning_is_counted_by_its_line_and_never_by_its_words() {
        let event = problem(
            &Record::builder()
                .level(Level::Warn)
                .target(SHOWN)
                .file(Some("/build/app/crates/core/src/shell.rs"))
                .line(Some(12))
                .args(format_args!("Could not open {}", "Halcyon Hall"))
                .build(),
        )
        .expect("a warning is counted");
        assert_eq!(
            event,
            Event::problem("warning", "core/src/shell.rs", 12, true)
        );
        assert!(!format!("{event:?}").contains("Halcyon"));
    }

    #[test]
    fn what_is_not_a_failure_is_not_counted() {
        let info = Record::builder()
            .level(Level::Info)
            .file(Some("src/lib.rs"))
            .build();
        assert_eq!(problem(&info), None);
    }
}
