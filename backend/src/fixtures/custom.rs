//! A venue's own fixtures: `luma-fixture/0` specs stored as rows of
//! `fixture_specs` and synced with the venue, for a fixture the library does
//! not have.
//!
//! A patch row names one as `custom:<row id>` in `fixture_path`. Its spec is
//! the document the library ships one of per fixture, so it is built and
//! lowered by the same code ([`super::library::parse`]) and everything that
//! reads a definition reads it through the same type.
//!
//! [`super::definition`] has a path and no database, and is called from
//! places that cannot wait for one, so the specs are held here for the
//! process. They are the table and nothing else: [`read`] makes them its rows,
//! and whoever changes the rows calls it — the database when it opens, a save
//! once it has committed, sync when a download touched the table or an account
//! was evicted. A row that is gone, or that this build cannot read, is a
//! fixture no path names any more, so a corrected or removed one is never
//! drawn or driven from the spec it had.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use luma_fixture::Fixture;
use once_cell::sync::Lazy;
use sqlx::SqlitePool;
use tokio::sync::Mutex;

use crate::models::fixtures::{FixtureDefinition, FixtureEntry};

/// What a venue fixture's `fixture_path` starts with.
pub const PREFIX: &str = "custom:";

/// A spec is tens of kilobytes; this refuses a document that is not one.
pub const MAX_SPEC_BYTES: usize = 512 * 1024;

#[must_use]
pub fn id(fixture_path: &str) -> Option<&str> {
    fixture_path.strip_prefix(PREFIX)
}

#[must_use]
pub fn fixture_path(id: &str) -> String {
    format!("{PREFIX}{id}")
}

struct Held {
    /// The database file its row is in. A process may open more than one, and
    /// reading one says nothing about the rows of another.
    database: Arc<str>,
    venue_id: String,
    spec: String,
    manufacturer: String,
    model: String,
    /// Built when first asked for: a venue holds specs it has not patched.
    definition: OnceLock<Result<Arc<FixtureDefinition>, String>>,
}

static HELD: Lazy<RwLock<HashMap<String, Arc<Held>>>> = Lazy::new(Default::default);

/// Held across [`read`]'s query and what it does with the answer, so an older
/// answer never lands on a newer one.
static READING: Lazy<Mutex<()>> = Lazy::new(Default::default);

static REVISION: AtomicU64 = AtomicU64::new(0);

/// Changes whenever a `custom:` path comes to name another spec, or none. The
/// path stays the same when a venue corrects its fixture, so whoever keeps
/// what it named compares this.
#[must_use]
pub fn revision() -> u64 {
    REVISION.load(Ordering::Acquire)
}

impl Held {
    fn parse(database: &Arc<str>, venue_id: &str, spec: &str) -> Result<Self, String> {
        let fixture = Fixture::from_json(spec).map_err(|error| error.to_string())?;
        let meta = &fixture.meta;
        Ok(Self {
            database: Arc::clone(database),
            venue_id: venue_id.to_owned(),
            spec: spec.to_owned(),
            manufacturer: meta.manufacturer.clone().unwrap_or_default(),
            model: meta.model.clone().unwrap_or_else(|| meta.id.clone()),
            definition: OnceLock::new(),
        })
    }
}

/// Make the specs held for `database` the `rows` it has, as `(id, venue,
/// spec)`. One that did not change keeps its built definition.
fn replace(database: &Arc<str>, rows: &[(String, String, String)]) {
    let known = HELD.read().unwrap_or_else(PoisonError::into_inner).clone();
    let mut next: HashMap<String, Arc<Held>> = HashMap::new();
    for (id, venue_id, spec) in rows {
        let same = known.get(id).filter(|held| {
            held.spec == *spec && held.venue_id == *venue_id && held.database == *database
        });
        if let Some(held) = same {
            next.insert(id.clone(), Arc::clone(held));
            continue;
        }
        match Held::parse(database, venue_id, spec) {
            Ok(held) => {
                next.insert(id.clone(), Arc::new(held));
            }
            Err(error) => log::warn!("fixture spec {id} is not one this build reads: {error}"),
        }
    }
    let mut held = HELD.write().unwrap_or_else(PoisonError::into_inner);
    let gone: Vec<String> = held
        .iter()
        .filter(|(id, held)| held.database == *database && !next.contains_key(*id))
        .map(|(id, _)| id.clone())
        .collect();
    let mut changed = !gone.is_empty();
    for id in &gone {
        held.remove(id);
    }
    for (id, new) in next {
        let old = held.insert(id, Arc::clone(&new));
        changed |= !old.is_some_and(|old| Arc::ptr_eq(&old, &new));
    }
    drop(held);
    if changed {
        REVISION.fetch_add(1, Ordering::Release);
    }
}

/// Hold `spec` as the fixture `custom:<id>` of `venue_id`, with no database
/// behind it.
#[cfg(test)]
pub(crate) fn hold(id: &str, venue_id: &str, spec: &str) {
    let alone = Arc::from(format!("test:{id}"));
    replace(
        &alone,
        &[(id.to_owned(), venue_id.to_owned(), spec.to_owned())],
    );
}

/// The definition `fixture_path` names, or `None` for a path that is not a
/// venue fixture's.
pub fn definition(fixture_path: &str) -> Option<Result<Arc<FixtureDefinition>, String>> {
    let id = id(fixture_path)?;
    let held = HELD
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(id)
        .cloned();
    Some(match held {
        Some(held) => held
            .definition
            .get_or_init(|| super::library::parse(&held.spec).map(Arc::new))
            .clone()
            .map_err(|error| format!("{fixture_path}: {error}")),
        None => Err(format!("{fixture_path}: not a fixture this library holds")),
    })
}

/// The spec `fixture_path` names, as it was saved.
#[must_use]
pub fn spec(fixture_path: &str) -> Option<String> {
    HELD.read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(id(fixture_path)?)
        .map(|held| held.spec.clone())
}

/// The fixtures `venue_id` holds, as the search lists them, by name.
#[must_use]
pub fn entries(venue_id: &str) -> Vec<FixtureEntry> {
    let mut entries: Vec<FixtureEntry> = HELD
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|(_, held)| held.venue_id == venue_id)
        .map(|(id, held)| FixtureEntry {
            manufacturer: held.manufacturer.clone(),
            model: held.model.clone(),
            path: fixture_path(id),
            library: None,
        })
        .collect();
    entries.sort_by_cached_key(|entry| {
        (
            entry.manufacturer.to_lowercase(),
            entry.model.to_lowercase(),
            entry.path.clone(),
        )
    });
    entries
}

/// Make the specs held the ones the database has. A row whose spec this build
/// cannot read (written by a newer one) is skipped, and its fixtures are ones
/// this device cannot draw.
///
/// # Errors
/// The table could not be read. What was held stays.
pub async fn read(pool: &SqlitePool) -> Result<(), String> {
    let _reading = READING.lock().await;
    let rows: Vec<(String, String, String)> =
        sqlx::query_as("SELECT id, venue_id, spec FROM fixture_specs")
            .fetch_all(pool)
            .await
            .map_err(|error| format!("Failed to read the venues' fixtures: {error}"))?;
    let options = pool.connect_options();
    let database = Arc::from(options.get_filename().to_string_lossy());
    replace(&database, &rows);
    Ok(())
}

/// A par of the library's, to hold as a venue's own.
#[cfg(test)]
pub(crate) fn par_for_tests() -> serde_json::Value {
    let directory = tempfile::tempdir().unwrap();
    let root = crate::test_support::resources_with(directory.path(), &["chauvet/slimpar-64"]);
    let library = crate::resources::fixture_library_root(Some(&root)).unwrap();
    let path = crate::fixtures::library::spec_path(&library, "chauvet/slimpar-64");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(model: &str) -> String {
        let mut spec = par_for_tests();
        spec["meta"]["model"] = model.into();
        spec.to_string()
    }

    #[test]
    fn a_held_spec_is_a_fixture_of_its_venue_alone() {
        let id = uuid::Uuid::new_v4().to_string();
        let venue = uuid::Uuid::new_v4().to_string();
        hold(&id, &venue, &spec("Held"));

        let path = fixture_path(&id);
        let built = definition(&path).unwrap().unwrap();
        assert_eq!(built.model, "Held");
        assert!(!built.modes.is_empty());
        let listed = entries(&venue);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, path);
        assert!(entries("another venue").is_empty());
    }

    #[test]
    fn holding_a_changed_spec_replaces_the_definition() {
        let id = uuid::Uuid::new_v4().to_string();
        hold(&id, "venue", &spec("First"));
        let path = fixture_path(&id);
        let first = definition(&path).unwrap().unwrap();

        hold(&id, "venue", &spec("First"));
        assert!(Arc::ptr_eq(&first, &definition(&path).unwrap().unwrap()));

        hold(&id, "venue", &spec("Second"));
        assert_eq!(definition(&path).unwrap().unwrap().model, "Second");
    }

    #[test]
    fn a_database_holds_its_rows_and_nothing_it_no_longer_has() {
        let database: Arc<str> = Arc::from(uuid::Uuid::new_v4().to_string());
        let row = |id: &str, spec: String| (id.to_owned(), "venue".to_owned(), spec);
        let [kept, removed, unreadable, elsewhere] =
            std::array::from_fn(|_| uuid::Uuid::new_v4().to_string());
        hold(&elsewhere, "venue", &spec("Elsewhere"));
        replace(
            &database,
            &[
                row(&kept, spec("Kept")),
                row(&removed, spec("Removed")),
                row(&unreadable, spec("Readable")),
            ],
        );
        let built = definition(&fixture_path(&kept)).unwrap().unwrap();
        assert!(definition(&fixture_path(&removed)).unwrap().is_ok());

        // One is deleted, and one is replaced by what this build cannot read.
        let before = revision();
        replace(
            &database,
            &[row(&kept, spec("Kept")), row(&unreadable, "{}".to_owned())],
        );
        assert!(revision() > before);
        for gone in [&removed, &unreadable] {
            assert!(definition(&fixture_path(gone)).unwrap().is_err());
            assert!(super::spec(&fixture_path(gone)).is_none());
        }
        let still = definition(&fixture_path(&kept)).unwrap().unwrap();
        assert!(Arc::ptr_eq(&built, &still));
        assert!(definition(&fixture_path(&elsewhere)).unwrap().is_ok());
    }

    #[test]
    fn only_a_custom_path_is_answered() {
        assert!(definition("lib:chauvet/slimpar-64").is_none());
        let unknown = definition("custom:nobody").unwrap();
        assert!(unknown.is_err());
    }
}
