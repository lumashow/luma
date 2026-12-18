pub mod db;
pub mod performance;
pub mod types;

use std::path::{Path, PathBuf};

/// Resolve an Engine DJ relative path to an absolute path.
/// Engine DJ stores paths like `../../Music Library/track.mp3` relative to Database2/.
/// We resolve relative to the Engine Library root.
pub fn resolve_engine_path(library_path: &str, relative_path: &str) -> PathBuf {
    let base = Path::new(library_path);
    let combined = base.join(relative_path);
    // Try to canonicalize (resolves ..) — fall back to the joined path
    combined.canonicalize().unwrap_or(combined)
}

/// The library a person means by `chosen`: the `Engine Library` folder
/// itself, the folder it is in, or its `Database2`.
#[must_use]
pub fn library_in(chosen: &Path) -> PathBuf {
    let holds = |root: &Path| root.join("Database2").join("m.db").exists();
    let inside = chosen.join("Engine Library");
    if holds(&inside) {
        return inside;
    }
    match chosen.parent() {
        Some(parent) if chosen.ends_with("Database2") && holds(parent) => parent.to_path_buf(),
        _ => chosen.to_path_buf(),
    }
}

pub fn default_library_path() -> PathBuf {
    dirs::audio_dir()
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Music"))
        .join("Engine Library")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_library_its_parent_and_its_database_all_name_the_library() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("Engine Library");
        let database = library.join("Database2");
        std::fs::create_dir_all(&database).unwrap();
        std::fs::write(database.join("m.db"), "").unwrap();

        for chosen in [root.path(), &library, &database] {
            assert_eq!(library_in(chosen), library, "{}", chosen.display());
        }
        let other = root.path().join("Music");
        assert_eq!(library_in(&other), other);
    }

    #[tokio::test]
    async fn a_folder_with_no_library_is_not_found() {
        let root = tempfile::tempdir().unwrap();
        let error = db::open_engine_db(&root.path().to_string_lossy())
            .await
            .unwrap_err();
        assert!(matches!(error, crate::error::CommandError::NotFound(_)));
    }
}
