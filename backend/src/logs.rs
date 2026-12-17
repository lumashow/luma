//! The log the app keeps on disk, so that a person who reports a problem can
//! send it ([`crate::dispatch::handlers::report`]). A release build has no
//! other: on Windows it has no console at all.
//!
//! Two files are kept, the one being written and the one before it, because
//! whoever reports a crash has reopened the app first. Nothing reads them and
//! nothing leaves the machine until that person presses Send.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};

use log::{Log, Metadata, Record};

const FILE: &str = "recent.log";
const BEFORE: &str = "recent.log.1";
/// A file this long becomes the one before.
const FILE_CAP: u64 = 512 * 1024;
/// How many lines wait for the disk. Past it a line is only on stderr: the
/// thread that logs never waits.
const QUEUE: usize = 1024;

/// The host's logger, with every line it accepts also kept on disk.
pub struct Kept<L> {
    logger: L,
    lines: SyncSender<String>,
}

impl<L: Log> Kept<L> {
    /// Starts a new file in `folder`. A folder that cannot be written keeps
    /// nothing, and the logger works as before.
    pub fn new(logger: L, folder: &Path) -> Self {
        let (lines, arriving) = sync_channel(QUEUE);
        let folder = folder.to_owned();
        std::thread::spawn(move || {
            if let Err(error) = write(&folder, &arriving, FILE_CAP) {
                // Not logged: this is the log.
                eprintln!("[luma] the log is not kept on disk: {error}");
            }
        });
        Self { logger, lines }
    }
}

impl<L: Log> Log for Kept<L> {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.logger.enabled(metadata)
    }

    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata()) {
            let _ = self.lines.try_send(format!(
                "{} {} {}\n",
                chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ"),
                record.level(),
                record.args()
            ));
        }
        self.logger.log(record);
    }

    fn flush(&self) {
        self.logger.flush();
    }
}

fn write(folder: &Path, lines: &Receiver<String>, cap: u64) -> std::io::Result<()> {
    fs::create_dir_all(folder)?;
    let mut file = fresh(folder)?;
    let mut written = 0;
    for line in lines {
        if written >= cap {
            file = fresh(folder)?;
            written = 0;
        }
        file.write_all(line.as_bytes())?;
        written += line.len() as u64;
    }
    Ok(())
}

/// An empty [`FILE`], with what was there now [`BEFORE`].
fn fresh(folder: &Path) -> std::io::Result<File> {
    let path = folder.join(FILE);
    if path.exists() {
        fs::rename(&path, folder.join(BEFORE))?;
    }
    OpenOptions::new().create(true).append(true).open(path)
}

/// The last `most` bytes kept in `folder`, oldest first, in whole lines.
#[must_use]
pub fn recent(folder: &Path, most: usize) -> String {
    let newest = tail(&folder.join(FILE), most);
    let mut kept = tail(&folder.join(BEFORE), most.saturating_sub(newest.len()));
    kept.push_str(&newest);
    kept
}

/// The last `most` bytes of a file from a line's start, or nothing for a file
/// that cannot be read.
fn tail(path: &Path, most: usize) -> String {
    let read = || -> std::io::Result<String> {
        let mut file = File::open(path)?;
        let skipped = file.metadata()?.len().saturating_sub(most as u64);
        // From the byte before, so a cut that falls on a line's start keeps it.
        file.seek(SeekFrom::Start(skipped.saturating_sub(1)))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes);
        Ok(match (skipped, text.split_once('\n')) {
            (0, _) => text.into_owned(),
            (_, Some((_, whole))) => whole.to_owned(),
            (_, None) => String::new(),
        })
    };
    read().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One run of the app that logs `lines`, over files of `cap` bytes.
    fn run(folder: &Path, lines: &[&str], cap: u64) {
        let (send, arriving) = sync_channel(QUEUE);
        for line in lines {
            send.send(format!("{line}\n")).expect("the queue is open");
        }
        drop(send);
        write(folder, &arriving, cap).expect("the folder takes a file");
    }

    #[test]
    fn the_run_before_is_still_there_after_a_restart() {
        let folder = tempfile::tempdir().expect("a folder");
        run(folder.path(), &["it broke"], FILE_CAP);
        run(folder.path(), &["reopened"], FILE_CAP);
        assert_eq!(recent(folder.path(), 1000), "it broke\nreopened\n");
    }

    #[test]
    fn a_cut_keeps_the_newest_whole_lines() {
        let folder = tempfile::tempdir().expect("a folder");
        run(folder.path(), &["first", "second", "third"], FILE_CAP);
        assert_eq!(recent(folder.path(), 13), "second\nthird\n");
        assert_eq!(recent(folder.path(), 12), "third\n");
        assert_eq!(recent(folder.path(), 3), "");
    }

    #[test]
    fn a_long_run_does_not_fill_the_disk() {
        let folder = tempfile::tempdir().expect("a folder");
        let lines = vec!["again and again"; 500];
        run(folder.path(), &lines, 160);
        let kept: u64 = fs::read_dir(folder.path())
            .expect("the folder")
            .map(|entry| entry.expect("a file").metadata().expect("its size").len())
            .sum();
        assert!(kept <= 2 * (160 + 16), "{kept} bytes are kept");
    }

    #[test]
    fn nothing_kept_is_nothing_to_send() {
        let folder = tempfile::tempdir().expect("a folder");
        assert_eq!(recent(folder.path(), 1000), "");
    }
}
