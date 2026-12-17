pub mod built_in;
pub mod custom;
pub mod engine;
pub mod layout;
pub mod library;
pub mod light;
pub mod sources;

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use once_cell::sync::Lazy;

use crate::models::fixtures::FixtureDefinition;

/// The definition `fixture_path` names, built at most once per spec per
/// process.
///
/// A `builtin:` path names a fixture written in the app ([`built_in`]). A
/// `lib:<id>` path names a fixture of the library under `resources_root`
/// ([`crate::resources::fixture_library_root`]): its spec is read, built and
/// lowered ([`library::load`]). A `custom:<id>` path names a fixture a venue
/// wrote for itself ([`custom`]). Nothing else is a fixture.
///
/// `fixture_path` comes from synced rows and from callers on the seam, and
/// its id is joined onto a directory, so one that would escape the library is
/// refused rather than read.
///
/// A venue's fixtures share a handful of definitions, and re-reading and
/// re-building a spec per fixture was most of the cost of deriving a group
/// tree. The modification time is stored *beside* the entry rather than in its
/// key, so a spec replaced on disk is re-read and the superseded build is
/// dropped: keying on `(path, mtime)` bounds the memo by how many times the
/// library was ever edited, which is not a bound.
///
/// # Errors
/// The path names no fixture, escapes the library, or its spec cannot be
/// read or built.
pub fn definition(
    resources_root: &Path,
    fixture_path: &str,
) -> Result<Arc<FixtureDefinition>, String> {
    /// One entry per spec: when it was last read, and what it built to.
    type Built = HashMap<PathBuf, (Option<SystemTime>, Arc<FixtureDefinition>)>;
    static CACHE: Lazy<Mutex<Built>> = Lazy::new(Default::default);

    if let Some(built_in) = built_in::definition(fixture_path) {
        return Ok(built_in);
    }
    if let Some(custom) = custom::definition(fixture_path) {
        return custom;
    }

    let id = library::id(fixture_path)
        .ok_or_else(|| format!("{fixture_path}: not a fixture of the library"))?;
    confined(id).ok_or_else(|| format!("fixture path escapes the library: {fixture_path}"))?;
    let library = crate::resources::fixture_library_root(Some(resources_root))
        .ok_or_else(|| format!("{fixture_path}: no fixture library is installed"))?;
    let path = library::spec_path(&library, id);
    let changed = std::fs::metadata(&path)
        .map_err(|error| format!("{fixture_path}: {error}"))?
        .modified()
        .ok();
    let cache = || CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, hit)) = cache().get(&path).filter(|(seen, _)| *seen == changed) {
        return Ok(hit.clone());
    }
    let built = Arc::new(library::load(&path).map_err(|error| format!("{fixture_path}: {error}"))?);
    cache().insert(path, (changed, built.clone()));
    Ok(built)
}

/// The `luma-fixture/0` spec behind `fixture_path`: a library fixture's file
/// or the document a venue saved. A built-in has none.
///
/// # Errors
/// The path names no fixture with a spec, or its file cannot be read.
pub fn spec(resources_root: &Path, fixture_path: &str) -> Result<serde_json::Value, String> {
    let text = if let Some(saved) = custom::spec(fixture_path) {
        saved
    } else {
        let id = library::id(fixture_path)
            .ok_or_else(|| format!("{fixture_path}: not a fixture with a spec"))?;
        confined(id).ok_or_else(|| format!("fixture path escapes the library: {fixture_path}"))?;
        let library = crate::resources::fixture_library_root(Some(resources_root))
            .ok_or_else(|| format!("{fixture_path}: no fixture library is installed"))?;
        std::fs::read_to_string(library::spec_path(&library, id))
            .map_err(|error| format!("{fixture_path}: {error}"))?
    };
    serde_json::from_str(&text).map_err(|error| format!("{fixture_path}: {error}"))
}

/// `path`, if it stays inside the directory it is joined onto.
fn confined(path: &str) -> Option<&Path> {
    let relative = Path::new(path);
    let escapes = relative.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    });
    (!escapes).then_some(relative)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAR: &str = "chauvet/slimpar-64";

    #[test]
    fn a_path_that_escapes_the_library_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::test_support::resources_with(directory.path(), &[PAR]);
        for path in ["lib:../../etc/passwd", "lib:a/../../b", "lib:/etc/passwd"] {
            let error = definition(&root, path).expect_err(path);
            assert!(error.contains("escapes"), "{path}: {error}");
        }
        assert!(confined("chauvet/rogue-r2").is_some());
    }

    #[test]
    fn only_built_in_and_library_paths_name_a_fixture() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::test_support::resources_with(directory.path(), &[PAR]);
        assert!(definition(&root, &library::fixture_path(PAR)).is_ok());
        assert!(definition(&root, crate::models::fixtures::HAZER_PATH).is_ok());
        for path in [PAR, "Chauvet/SlimPAR-64", ""] {
            assert!(definition(&root, path).is_err(), "{path}");
        }
    }

    #[test]
    fn a_spec_replaced_on_disk_is_read_again() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::test_support::resources_with(directory.path(), &[PAR]);
        let path = library::fixture_path(PAR);
        let file = library::spec_path(
            &crate::resources::fixture_library_root(Some(&root)).unwrap(),
            PAR,
        );
        let first = definition(&root, &path).unwrap();
        assert!(Arc::ptr_eq(&first, &definition(&root, &path).unwrap()));

        let mut spec: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        spec["meta"]["model"] = "Second".into();
        std::fs::write(&file, serde_json::to_vec(&spec).unwrap()).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(SystemTime::now() + std::time::Duration::from_secs(60))
            .unwrap();
        assert_ne!(first.model, "Second");
        assert_eq!(definition(&root, &path).unwrap().model, "Second");
    }
}
