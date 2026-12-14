//! A packaged Luma carries one resource directory, laid out as the release
//! bundler writes it (`scripts/release/stage-resources`):
//!
//! ```text
//! python-runtime/   standalone CPython that seeds the managed venv
//! ffmpeg-runtime/   the ffmpeg binary
//! python/           the analysis workers (`backend/python`)
//! resources/        fixture-library/, meshes/, skills/
//! ```
//!
//! It sits at `Luma.app/Contents/Resources` on macOS, at
//! `luma.app/share/luma` beside `luma.app/bin/luma` in the Linux tarball, and
//! beside `Luma.exe` in the Windows archive. `LUMA_RESOURCE_DIR` overrides all
//! three. A source build has none, and every caller falls back to the
//! repository through `CARGO_MANIFEST_DIR`.

use std::path::{Path, PathBuf};

/// Not memoized: it is a handful of `stat`s, read at startup and when a worker
/// launches, and a cached answer would let the first reader decide for a test
/// that sets `LUMA_RESOURCE_DIR` afterwards.
#[must_use]
pub fn resource_dir() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("LUMA_RESOURCE_DIR") {
        return Some(PathBuf::from(root));
    }
    packaged(&std::env::current_exe().ok()?)
}

/// Recognised by its fixture library, which every bundle carries and a cargo
/// `target/` directory never does — so a dev binary answers `None` rather than
/// adopting some unrelated `Resources` folder above it.
fn packaged(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    [
        dir.join("../Resources"),
        dir.join("../share/luma"),
        dir.to_path_buf(),
    ]
    .into_iter()
    .find(|candidate| candidate.join("resources/fixture-library").is_dir())
}

/// The `resources` directory: the fixture library, the meshes and the
/// skills. The repository's copy first, so a developer build sees today's,
/// and then the installed bundle's.
pub fn resources_root() -> Result<PathBuf, String> {
    source_resources_root()
        .or_else(|| Some(resource_dir()?.join("resources")))
        .ok_or_else(|| "Could not find Luma's resources directory".to_string())
}

#[must_use]
pub fn source_resources_root() -> Option<PathBuf> {
    let resources = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()?
        .join("resources");
    resources
        .join("fixture-library")
        .is_dir()
        .then_some(resources)
}

/// The Luma fixture library's version directory (`index.json` and
/// `fixtures/<id>.json`), shipped as `resources/fixture-library/<version>/`.
/// [`luma_fixture::library::root`] picks between the one that ships under
/// `resources_root` and a downloaded one, and `LUMA_FIXTURE_LIBRARY_ROOT`
/// overrides both: a test or the sample library supplies its own fixtures
/// that way.
#[must_use]
pub fn fixture_library_root(resources_root: Option<&Path>) -> Option<PathBuf> {
    let bundled = resources_root.map(|resources| resources.join("fixture-library"));
    luma_fixture::library::root(bundled.as_deref())
}

/// The meshes beside the fixture library under `resources_root`. A caller
/// with no resources root (the desktop viewport), or with one of its own that
/// carries no meshes, gets the installed bundle's copy, and the repository's
/// is the last resort.
#[must_use]
pub fn meshes_root(resources_root: Option<&Path>) -> PathBuf {
    let sibling = resources_root.map(|resources| resources.join("meshes"));
    let bundled = resource_dir().map(|root| root.join("resources/meshes"));
    match [sibling, bundled]
        .into_iter()
        .flatten()
        .find(|path| path.is_dir())
    {
        Some(path) => path,
        None => Path::new(env!("CARGO_MANIFEST_DIR")).parent().map_or_else(
            || PathBuf::from("resources/meshes"),
            |repo| repo.join("resources/meshes"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle(layout: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let (exe, resources) = match layout {
            "macos" => (
                root.path().join("Luma.app/Contents/MacOS/luma"),
                root.path().join("Luma.app/Contents/Resources"),
            ),
            "linux" => (
                root.path().join("luma.app/bin/luma"),
                root.path().join("luma.app/share/luma"),
            ),
            "windows" => (root.path().join("Luma/Luma.exe"), root.path().join("Luma")),
            _ => unreachable!(),
        };
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"").unwrap();
        std::fs::create_dir_all(resources.join("resources/fixture-library")).unwrap();
        (root, exe, resources)
    }

    #[test]
    fn finds_each_bundle_layout_from_its_executable() {
        for layout in ["macos", "linux", "windows"] {
            let (_root, exe, resources) = bundle(layout);
            let found = packaged(&exe).expect(layout);
            assert_eq!(
                found.canonicalize().unwrap(),
                resources.canonicalize().unwrap(),
                "{layout}"
            );
        }
    }

    #[test]
    fn the_fixture_library_is_the_newest_under_the_resources_root() {
        let root = tempfile::tempdir().unwrap();
        let resources = root.path().join("resources");
        std::fs::create_dir_all(&resources).unwrap();
        // A resources root that carries no library has none.
        assert_eq!(fixture_library_root(Some(&resources)), None);
        for version in ["2026.10.01", "2026.11.09"] {
            std::fs::create_dir_all(resources.join("fixture-library").join(version)).unwrap();
        }
        assert_eq!(
            fixture_library_root(Some(&resources)),
            Some(resources.join("fixture-library/2026.11.09"))
        );
        let repo = source_resources_root().unwrap();
        assert!(fixture_library_root(Some(&repo))
            .unwrap()
            .join("index.json")
            .is_file());
    }

    #[test]
    fn a_bare_executable_has_no_resource_directory() {
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("target/release/luma-app");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        // A `Resources` folder without a fixture library is not a bundle.
        std::fs::create_dir_all(root.path().join("target/Resources")).unwrap();
        assert_eq!(packaged(&exe), None);
    }
}
