//! Which copy of the fixture library a process reads.
//!
//! The library is a directory per version, `<version>/index.json` and
//! `<version>/fixtures/<id>.json`. One ships with the app; newer ones are
//! downloaded into the user's config directory as they are published. A
//! launch reads the newer of the two, and keeps reading it: a library
//! installed while the app runs is the next launch's.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The `format` of an index this build can read.
pub const FORMAT: &str = "luma-fixtures/0";

/// `YYYY.MM.DD`, or `YYYY.MM.DD.N` for a later release on the same day.
/// Ordered as numbers, so `2026.12.12.10` follows `2026.12.12.9`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(Vec<u32>);

impl Version {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let parts: Vec<u32> = text
            .split('.')
            .map(|part| part.parse().ok())
            .collect::<Option<_>>()?;
        matches!(parts.len(), 3 | 4).then_some(Self(parts))
    }

    /// The version a library directory is named for.
    #[must_use]
    pub fn of(library: &Path) -> Option<Self> {
        Self::parse(library.file_name()?.to_str()?)
    }

    /// `(year, month, day)`.
    #[must_use]
    pub fn date(&self) -> (u32, u32, u32) {
        (self.0[0], self.0[1], self.0[2])
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (year, month, day) = self.date();
        write!(f, "{year}.{month:02}.{day:02}")?;
        match self.0.get(3) {
            Some(n) => write!(f, ".{n}"),
            None => Ok(()),
        }
    }
}

/// The newest library in `versions`, a directory of version directories.
#[must_use]
pub fn newest(versions: &Path) -> Option<PathBuf> {
    std::fs::read_dir(versions)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .filter_map(|path| Some((Version::of(&path)?, path)))
        .max()
        .map(|(_, path)| path)
}

static DOWNLOADED: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Fix the downloaded library this launch reads: the newest in `versions` as
/// it is now. Called once, before anything reads a fixture; a library
/// installed later does not move a running process onto it.
pub fn use_downloads(versions: &Path) {
    DOWNLOADED.get_or_init(|| newest(versions));
}

/// The library this process reads. `LUMA_FIXTURE_LIBRARY_ROOT` wins.
/// Otherwise the newer of the one shipped in `bundled` and the downloaded
/// one. A downloaded library only stands in for a shipped one: a caller with
/// no library beside its fixtures (a test, the sample library) still has none.
#[must_use]
pub fn root(bundled: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("LUMA_FIXTURE_LIBRARY_ROOT") {
        return Some(PathBuf::from(path));
    }
    let shipped = newest(bundled?)?;
    Some(newer(shipped, DOWNLOADED.get().cloned().flatten()))
}

fn newer(shipped: PathBuf, downloaded: Option<PathBuf>) -> PathBuf {
    match downloaded {
        Some(downloaded) if Version::of(&downloaded) > Version::of(&shipped) => downloaded,
        _ => shipped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn versions_order_as_numbers_and_print_as_they_parse() {
        let ordered = ["2026.11.12", "2026.12.12", "2026.12.12.9", "2026.12.12.10"];
        for pair in ordered.windows(2) {
            assert!(version(pair[0]) < version(pair[1]), "{pair:?}");
        }
        for text in ordered {
            assert_eq!(version(text).to_string(), text);
        }
        for bad in ["", "2026.12", "2026.12.12.1.1", "2026.12.x", ".tmp-install"] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_newest_library_is_the_highest_version_not_the_last_name() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(newest(dir.path()), None);
        for name in ["2026.12.12.9", "2026.12.12.10", "2026.12.12", "scratch"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::fs::write(dir.path().join("2027.01.01"), b"a file, not a library").unwrap();
        assert_eq!(newest(dir.path()), Some(dir.path().join("2026.12.12.10")));
    }

    #[test]
    fn a_download_replaces_the_shipped_library_only_when_it_is_newer() {
        let shipped = PathBuf::from("/app/fixture-library/2026.12.12");
        let older = PathBuf::from("/config/fixture-library/2026.11.12");
        let later = PathBuf::from("/config/fixture-library/2026.12.12.1");
        assert_eq!(newer(shipped.clone(), None), shipped);
        assert_eq!(newer(shipped.clone(), Some(older)), shipped);
        assert_eq!(newer(shipped.clone(), Some(later.clone())), later);
        // An app update that ships the same version keeps its own copy.
        assert_eq!(
            newer(
                shipped.clone(),
                Some("/config/fixture-library/2026.12.12".into())
            ),
            shipped
        );
    }
}
