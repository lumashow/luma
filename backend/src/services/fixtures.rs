use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::error::CommandError;
use crate::fixtures::imported;
use crate::fixtures::library::{Index, Package};
use crate::models::fixtures::FixtureEntry;
use crate::services::group_derivation;
use crate::sync::supabase::STALL;
use crate::sync::triggers::Attribution;
use crate::sync::venue_files::{FileHash, VenueFiles};

/// Where a package's file is published, named by its SHA-256.
const PACKAGES_URL: &str = "https://download.luma.show/fixtures/objects";

/// Every fixture a venue can be patched with, in the order search lists them.
pub struct FixtureIndex {
    pub entries: Vec<FixtureEntry>,
}

pub struct FixtureState(pub Mutex<Option<FixtureIndex>>);

impl FixtureState {
    #[must_use]
    pub fn empty() -> Self {
        Self(Mutex::new(None))
    }

    /// This lets a reader build it on demand
    /// instead of handing its caller an error nobody can act on.
    #[must_use]
    pub fn is_indexed(&self) -> bool {
        self.0.lock().unwrap().is_some()
    }
}

pub async fn initialize_fixtures(root: &Path, state: &FixtureState) -> Result<usize, String> {
    let index = catalogue(root)?;
    let count = index.entries.len();
    *state.0.lock().unwrap() = Some(index);
    Ok(count)
}

/// The library's fixtures and the built-in ones. A resources root with no
/// library offers the built-ins alone.
pub fn catalogue(root: &Path) -> Result<FixtureIndex, String> {
    let mut entries: Vec<FixtureEntry> = match library_index(root)? {
        Some(index) => index
            .fixtures
            .iter()
            .map(|entry| FixtureEntry {
                manufacturer: entry.manufacturer.clone(),
                model: entry.model.clone(),
                path: crate::fixtures::library::fixture_path(&entry.id),
                library: Some(entry.clone()),
            })
            .collect(),
        None => Vec::new(),
    };
    for path in crate::fixtures::built_in::PATHS {
        let built_in = crate::fixtures::definition(root, path)?;
        entries.push(FixtureEntry {
            manufacturer: built_in.manufacturer.clone(),
            model: built_in.model.clone(),
            path: path.into(),
            library: None,
        });
    }
    entries.sort_by(|a, b| {
        a.manufacturer
            .to_lowercase()
            .cmp(&b.manufacturer.to_lowercase())
            .then(a.model.to_lowercase().cmp(&b.model.to_lowercase()))
    });
    Ok(FixtureIndex { entries })
}

fn library_index(root: &Path) -> Result<Option<Arc<Index>>, String> {
    crate::resources::fixture_library_root(Some(root))
        .map(|library| crate::fixtures::library::index(&library))
        .transpose()
}

/// The library's packages that answer `query`, nearest first. Apart from
/// [`search_fixtures`], whose fixtures can all be placed as they are.
pub fn search_packages(root: &Path, query: &str) -> Result<Vec<Package>, String> {
    let index = library_index(root)?;
    let mut found: Vec<Package> = index
        .iter()
        .flat_map(|index| &index.packages)
        .filter(|package| matches(&package.manufacturer, &package.model, query))
        .cloned()
        .collect();
    found.sort_by_key(|package| distance(&package.manufacturer, &package.model, query));
    Ok(found)
}

/// Import the library's package `id` into the venue, as [`import_gdtf`] does a
/// file. It is downloaded only if the venue has no copy this device can get.
pub async fn acquire_package(
    files: &VenueFiles,
    root: &Path,
    venue_id: &str,
    id: &str,
    attribution: Attribution<'_>,
) -> Result<(Vec<FixtureEntry>, imported::Modes), CommandError> {
    acquire_from(PACKAGES_URL, files, root, venue_id, id, attribution).await
}

async fn acquire_from(
    url: &str,
    files: &VenueFiles,
    root: &Path,
    venue_id: &str,
    id: &str,
    attribution: Attribution<'_>,
) -> Result<(Vec<FixtureEntry>, imported::Modes), CommandError> {
    let package = library_index(root)?
        .and_then(|index| index.packages.iter().find(|p| p.id == id).cloned())
        .ok_or_else(|| CommandError::NotFound(format!("{id}: no such fixture package")))?;
    // Nothing is fetched for a venue this account could not add it to.
    let account = files.editor(venue_id).await?;
    let hash = package.gdtf.sha256.clone();
    let held = match files.fetch(venue_id, &hash).await {
        Ok(path) => tokio::task::spawn_blocking(move || {
            let bytes = imported::read_file(&path).ok()?;
            (FileHash::of(&bytes) == hash).then_some(bytes)
        })
        .await
        .map_err(|error| CommandError::Internal(error.to_string()))?,
        Err(_) => None,
    };
    let bytes = match held {
        Some(bytes) => bytes,
        None => download(url, &package)
            .await
            .map_err(|why| CommandError::Internal(format!("{id}: {why}")))?,
    };
    if files.editor(venue_id).await? != account {
        return Err(CommandError::Unauthorized(
            "The account changed during the download".into(),
        ));
    }
    add_gdtf(files, venue_id, format!("{id}.gdtf"), bytes, attribution).await
}

/// The package's file, if what arrives is the length and hash the index gives.
/// Never holds more than that length. It may take any time, but not go
/// [`STALL`] without a byte.
async fn download(url: &str, package: &Package) -> Result<Vec<u8>, String> {
    let failed = |error: reqwest::Error| {
        let error = error.without_url();
        format!("could not download the fixture: {error}")
    };
    let damaged = || "the downloaded fixture is damaged".to_string();
    let file = &package.gdtf;
    let mut response = reqwest::Client::builder()
        .read_timeout(STALL)
        .build()
        .map_err(failed)?
        .get(format!("{url}/{}.gdtf", file.sha256))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(failed)?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        if (bytes.len() + chunk.len()) as u64 > file.bytes {
            return Err(damaged());
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() as u64 != file.bytes || FileHash::of(&bytes) != file.sha256 {
        return Err(damaged());
    }
    Ok(bytes)
}

/// Copy the GDTF file at `path` into the venue and say which fixtures it adds,
/// one per mode Luma can drive, beside what every mode of it came to. A file
/// with no such mode is refused, so that nothing unusable is stored.
pub async fn import_gdtf(
    files: &VenueFiles,
    venue_id: &str,
    path: PathBuf,
    attribution: Attribution<'_>,
) -> Result<(Vec<FixtureEntry>, imported::Modes), CommandError> {
    let label = path.display().to_string();
    let bytes = tokio::task::spawn_blocking(move || imported::read_file(&path))
        .await
        .map_err(|error| CommandError::Internal(error.to_string()))?
        .map_err(|error| CommandError::Invalid(format!("{label}: {error}")))?;
    add_gdtf(files, venue_id, label, bytes, attribution).await
}

/// [`import_gdtf`] of a file's `bytes`. `label` is its path or name: errors
/// say it, and the venue keeps its last part.
async fn add_gdtf(
    files: &VenueFiles,
    venue_id: &str,
    label: String,
    bytes: Vec<u8>,
    attribution: Attribution<'_>,
) -> Result<(Vec<FixtureEntry>, imported::Modes), CommandError> {
    let name = label.clone();
    let (bytes, hash, modes) = tokio::task::spawn_blocking(move || {
        let refused = |why: String| CommandError::Invalid(format!("{label}: {why}"));
        let hash = FileHash::of(&bytes);
        let modes = imported::lower(&bytes, &hash).map_err(refused)?;
        if modes.values().all(Result::is_err) {
            let why = modes.into_values().find_map(Result::err);
            return Err(refused(why.unwrap_or_else(|| "it has no modes".into())));
        }
        Ok((bytes, hash, modes))
    })
    .await
    .map_err(|error| CommandError::Internal(error.to_string()))??;
    let entries = imported::entries_of(venue_id, &hash, &modes);
    let bytes = Cursor::new(bytes);
    files
        .import(venue_id, &name, imported::MEDIA_TYPE, bytes, attribution)
        .await?;
    Ok((entries, modes))
}

pub fn search_fixtures(
    imported: &[FixtureEntry],
    query: String,
    offset: usize,
    limit: usize,
    state: &FixtureState,
) -> Result<Vec<FixtureEntry>, String> {
    let state_guard = state.0.lock().unwrap();

    let index = state_guard
        .as_ref()
        .ok_or("Fixtures not initialized. Call initialize_fixtures first.")?;

    Ok(best_first(imported.iter().chain(&index.entries), &query)
        .into_iter()
        .skip(offset)
        .take(limit)
        .cloned()
        .collect())
}

/// The one match rule, shared by the patch page's search field and the agent's
/// `luma.venue.fixtures`: every whitespace-separated term must appear somewhere
/// in "manufacturer model", case-insensitively. Terms rather than a substring
/// because the two names are written in one order in the file and the other in
/// a person's head — "rogue spot" and "spot rogue" find the same fixture, and
/// an empty query matches everything.
#[must_use]
fn matches(manufacturer: &str, model: &str, query: &str) -> bool {
    let haystack = format!("{manufacturer} {model}").to_lowercase();
    query
        .split_whitespace()
        .all(|term| haystack.contains(&term.to_lowercase()))
}

/// [`matches`] says *whether* an entry answers; this says **how well**, because
/// a substring match has no sense of a word and "robe" found Martin's Strobe
/// before it found anything Robe makes. A term that starts a word beats one
/// buried inside one, and the maker's name beats the model's — searching for a
/// manufacturer is the commonest thing anybody types.
///
/// Among entries as near, a library fixture comes before a built-in: it is
/// the one Luma can draw and drive in full.
///
/// A stable sort, so entries that score alike keep the index's own order.
#[must_use]
pub fn best_first<'a>(
    entries: impl IntoIterator<Item = &'a FixtureEntry>,
    query: &str,
) -> Vec<&'a FixtureEntry> {
    let mut found: Vec<&FixtureEntry> = entries
        .into_iter()
        .filter(|entry| matches(&entry.manufacturer, &entry.model, query))
        .collect();
    if query.split_whitespace().next().is_some() {
        found.sort_by_key(|entry| {
            let distance = distance(&entry.manufacturer, &entry.model, query);
            (distance, entry.library.is_none())
        });
    }
    found
}

/// How far one entry is from a query — lower is nearer. See [`best_first`].
fn distance(manufacturer: &str, model: &str, query: &str) -> u32 {
    let maker = manufacturer.to_lowercase();
    let model = model.to_lowercase();
    query
        .split_whitespace()
        .map(|term| {
            let term = term.to_lowercase();
            if starts_a_word(&maker, &term) {
                0
            } else if starts_a_word(&model, &term) {
                1
            } else {
                2
            }
        })
        .sum()
}

fn starts_a_word(text: &str, term: &str) -> bool {
    text.match_indices(term).any(|(at, _)| {
        at == 0
            || text[..at]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_alphanumeric())
    })
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryMode {
    /// The exact string `distribute` takes as its `mode`.
    pub name: String,
    pub channels: usize,
    /// Whether *this* mode patches a pan or a tilt — see
    /// [`crate::services::group_derivation::aims`]. A mover in a stripped-down
    /// mode does not move.
    pub moves: bool,
    /// What the derivation will file this mode under: `wash`, `spot`, `beam`,
    /// `strobe`, `blinder`, `pixel`, `fx`, `other`.
    pub role: String,
    /// How many cells it has: what `"<fixture>:<cell>"` counts, from 0.
    pub cells: usize,
    /// The emitter colours its channels drive (`red`, `warm_white`, `uv`,
    /// ...), in channel order. Empty for a mode whose colour comes from a
    /// lamp, flags or a wheel, and for a built-in.
    pub colours: Vec<String>,
    /// Which cells make which colours: each distinct set of emitter colours
    /// (`"red+green+blue"`, `"white"`) and the cells, from 0, that have
    /// exactly it. Empty for a built-in.
    pub cell_colours: std::collections::BTreeMap<String, Vec<usize>>,
    pub supported: bool,
}

/// The projection the agent surface hands out: everything needed to pick a
/// fixture and a mode, and nothing needed only to drive DMX. The channel list
/// itself stays behind — a caller choosing between "8 Channel" and "18 Channel"
/// wants the count, and the parse is thirty kilobytes.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFixture {
    /// The `fixture` argument of `distribute`: a built-in's path (`builtin:<name>`) or
    /// `lib:<id>` for a library fixture.
    pub path: String,
    pub manufacturer: String,
    pub model: String,
    /// The definition's own `Type` string, free text.
    pub kind: String,
    pub moves: bool,
    /// Lens half-range in degrees, `(min, max)`, when the definition measures
    /// one. Absent on a definition that does not.
    pub beam_deg: Option<(f32, f32)>,
    pub modes: Vec<LibraryMode>,
    /// How well a library fixture has been checked (geometry, and how each
    /// mode was settled). Absent on a built-in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<crate::fixtures::library::Quality>,
}

/// Reads the same index the patch page searches — [`catalogue`] is a
/// directory walk and one index file, not a parse — and then parses only the page it returns, so
/// naming a fixture costs one file read per row rather than one per library.
/// A definition that will not parse is dropped rather than failing the call:
/// the answer to "what can I use" must not be an error because of a file
/// nobody asked about.
pub fn library(
    root: &Path,
    imported: &[FixtureEntry],
    query: &str,
    limit: usize,
) -> Result<Vec<LibraryFixture>, String> {
    let index = catalogue(root)?;
    Ok(best_first(imported.iter().chain(&index.entries), query)
        .into_iter()
        .filter_map(|entry| resolve_entry(root, entry))
        .take(limit)
        .collect())
}

fn emitter_colours(
    definition: &crate::models::fixtures::FixtureDefinition,
    mode: &crate::models::fixtures::Mode,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for channel in &mode.channels {
        let Some(lowered) = definition
            .channels
            .iter()
            .find(|c| c.name == channel.name)
            .and_then(|c| c.lowered.as_deref())
        else {
            continue;
        };
        if let Some(colour) = luma_fixture::EmitterColour::of(lowered.param.attr) {
            let name = snake(&format!("{colour:?}"));
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// For each cell of `mode`, the emitter colours its channels drive there and
/// its dies can make (or the firmware emulates), grouped by identical sets.
fn cell_colours(
    definition: &crate::models::fixtures::FixtureDefinition,
    mode: &crate::models::fixtures::Mode,
) -> std::collections::BTreeMap<String, Vec<usize>> {
    use luma_fixture::{CellEmitters, EmitterColour};
    let mut out = std::collections::BTreeMap::new();
    let Some(library) = definition.library.as_ref() else {
        return out;
    };
    let built = &library.built;
    let params: Vec<&luma_fixture::control::Param> = mode
        .channels
        .iter()
        .filter_map(|channel| {
            definition
                .channels
                .iter()
                .find(|c| c.name == channel.name)
                .and_then(|c| c.lowered.as_deref())
                .filter(|lowered| lowered.rank == 0)
                .map(|lowered| &*lowered.param)
        })
        .collect();
    for cell in 0..built.cells.len() {
        let dies = match built.cell_emitters(cell) {
            CellEmitters::Known(set) => Some(set),
            _ => None,
        };
        let mut colours: Vec<String> = Vec::new();
        for param in &params {
            let covers = param.cell.is_none_or(|span| {
                let [a, z] = span.span();
                (a as usize..=z as usize).contains(&cell)
            });
            let Some(colour) = EmitterColour::of(param.attr).filter(|_| covers) else {
                continue;
            };
            if !(param.emulated || dies.is_none_or(|d| d.lit_by(colour))) {
                continue;
            }
            let name = snake(&format!("{colour:?}"));
            if !colours.contains(&name) {
                colours.push(name);
            }
        }
        if !colours.is_empty() {
            out.entry(colours.join("+"))
                .or_insert_with(Vec::new)
                .push(cell);
        }
    }
    out
}

fn snake(camel: &str) -> String {
    let mut out = String::new();
    for (i, c) in camel.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            out.push('_');
        }
        out.extend(c.to_lowercase());
    }
    out
}

pub(crate) fn resolve_entry(root: &Path, entry: &FixtureEntry) -> Option<LibraryFixture> {
    let definition = crate::fixtures::definition(root, &entry.path).ok()?;
    let modes: Vec<LibraryMode> = definition
        .modes
        .iter()
        .map(|mode| LibraryMode {
            name: mode.name.clone(),
            channels: mode.channels.len(),
            moves: group_derivation::aims(&definition, mode),
            role: crate::models::groups::FixtureRole::of(&definition, mode)
                .as_str()
                .to_string(),
            cells: mode.heads.len().max(1),
            colours: emitter_colours(&definition, mode),
            cell_colours: cell_colours(&definition, mode),
            supported: definition.supports_mode(&mode.name),
        })
        .collect();
    let lens = definition
        .physical
        .as_ref()
        .and_then(|physical| physical.lens.as_ref());
    Some(LibraryFixture {
        path: entry.path.clone(),
        manufacturer: definition.manufacturer.clone(),
        model: definition.model.clone(),
        kind: definition.type_.clone(),
        moves: modes.iter().any(|mode| mode.moves),
        beam_deg: lens
            .and_then(|lens| Some((lens.degrees_min?, lens.degrees_max?)))
            .filter(|(min, max)| *max > 0.0 && max >= min),
        modes,
        quality: entry.library.as_ref().map(|l| l.quality.clone()),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;
    use crate::dispatch::{dispatch, AppServices};

    const ID: &str = "maker/light";
    /// Nothing listens here: acquiring from it is acquiring offline.
    const OFFLINE: &str = "http://127.0.0.1:1";

    /// The package host: answers every request with what `body` holds, or
    /// with a 404, and records the paths asked for.
    #[derive(Clone, Default)]
    struct Host {
        body: Arc<Mutex<Option<Vec<u8>>>>,
        asked: Arc<Mutex<Vec<String>>>,
    }

    impl Host {
        async fn start(&self) -> String {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let host = self.clone();
            tokio::spawn(async move {
                loop {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let head = request(&mut socket).await;
                    let path = head.split(' ').nth(1).unwrap().to_owned();
                    host.asked.lock().unwrap().push(path);
                    let body = host.body.lock().unwrap().clone();
                    let status = if body.is_some() {
                        "200 OK"
                    } else {
                        "404 Not Found"
                    };
                    let body = body.unwrap_or_default();
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    // The client hangs up on a body that is too long.
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                }
            });
            url
        }

        fn serve(&self, body: Option<&[u8]>) {
            *self.body.lock().unwrap() = body.map(<[u8]>::to_vec);
        }

        fn requests(&self) -> usize {
            self.asked.lock().unwrap().len()
        }
    }

    /// The head of the request that arrives.
    async fn request(socket: &mut TcpStream) -> String {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(socket.read_u8().await.unwrap());
        }
        String::from_utf8(head).unwrap()
    }

    /// Services over a library that offers `file` as a package, and a venue.
    async fn offered(directory: &Path, file: &[u8]) -> (AppServices, String) {
        let resources = crate::test_support::resources_with(directory, &[]);
        let library = resources.join("fixture-library/2026.01.01");
        std::fs::create_dir_all(&library).unwrap();
        let index = json!({
            "version": "2026.01.01",
            "fixtures": [],
            "packages": [{
                "id": ID,
                "manufacturer": "Maker",
                "model": "Light",
                "modes": [{ "name": "Dim", "footprint": 1 }, { "name": "Empty", "footprint": 0 }],
                "gdtf": { "sha256": FileHash::of(file).as_str(), "bytes": file.len() },
            }],
        });
        std::fs::write(library.join("index.json"), index.to_string()).unwrap();
        let services = crate::test_support::signed_in(directory, resources).await;
        let args = json!({ "name": "Room", "description": null });
        let venue = dispatch(&services, "create_venue", &args).await.unwrap();
        (services, venue["id"].as_str().unwrap().to_owned())
    }

    #[tokio::test]
    async fn a_package_is_listed_downloaded_only_whole_and_then_kept() {
        let directory = tempfile::tempdir().unwrap();
        let file = imported::test_file("Light", &[("Dim", 1), ("Empty", 0)]);
        let (services, room) = offered(directory.path(), &file).await;
        let host = Host::default();
        let url = host.start().await;
        let acquire = async |url: &str, venue: &str, id: &str| {
            let files = services.venue_files();
            let root = &services.resources_root;
            acquire_from(url, files, root, venue, id, Attribution::PERSON).await
        };
        let kept = async || services.venue_files().list(&room).await.unwrap();

        // Listed by name with its modes, apart from what can already be placed.
        let args = json!({ "query": "light maker", "offset": 0, "limit": 5 });
        let listed = dispatch(&services, "search_fixture_packages", &args)
            .await
            .unwrap();
        assert_eq!(listed[0]["id"], ID);
        assert_eq!(listed[0]["modes"][0]["name"], "Dim");
        assert_eq!(listed[0].get("gdtf"), None::<&Value>);
        let args = json!({ "query": "light maker", "offset": 0, "limit": 5, "venueId": room });
        let placeable = dispatch(&services, "search_fixtures", &args).await.unwrap();
        assert_eq!(placeable, json!([]));

        assert!(matches!(
            acquire(&url, &room, "maker/other").await,
            Err(CommandError::NotFound(_))
        ));
        assert!(acquire(&url, "not-my-venue", ID).await.is_err());
        assert_eq!(host.requests(), 0);

        let mut flipped = file.clone();
        flipped[40] ^= 1;
        let longer = [&file[..], b"more"].concat();
        for body in [None, Some(&flipped[..]), Some(&longer), Some(&file[..10])] {
            host.serve(body);
            let error = acquire(&url, &room, ID).await.unwrap_err().to_string();
            assert!(!error.contains(&url), "{error}");
            assert!(kept().await.is_empty());
        }

        host.serve(Some(&file));
        let (added, modes) = acquire(&url, &room, ID).await.unwrap();
        assert_eq!(added.len(), 1);
        assert!(modes["Empty"].is_err());
        let [venue_file] = &kept().await[..] else {
            panic!("one file");
        };
        assert_eq!(venue_file.name, "light.gdtf");
        let path = format!("/{}.gdtf", venue_file.hash);
        assert_eq!(host.asked.lock().unwrap().last(), Some(&path));

        // The venue's copy serves, with no network.
        let asked = host.requests();
        let (again, _) = acquire(OFFLINE, &room, ID).await.unwrap();
        assert_eq!(again[0].path, added[0].path);
        let args = json!({ "venueId": room, "packageId": ID });
        let dispatched = dispatch(&services, "acquire_fixture_package", &args)
            .await
            .unwrap();
        assert_eq!(dispatched["added"][0]["path"], added[0].path.as_str());
        assert_eq!(dispatched["skipped"][0]["name"], "Empty");
        assert_eq!(host.requests(), asked);

        // A damaged copy is not trusted: it is downloaded again.
        let crate::sync::venue_files::Availability::Local(local) = &venue_file.availability else {
            panic!("on this device");
        };
        std::fs::write(local, &flipped).unwrap();
        assert!(acquire(OFFLINE, &room, ID).await.is_err());
        acquire(&url, &room, ID).await.unwrap();
        assert_eq!(std::fs::read(local).unwrap(), file);
        assert_eq!(kept().await.len(), 1);
    }

    #[tokio::test]
    async fn a_download_may_be_slow_but_not_stall() {
        let file = b"slow light";
        let package: Package = serde_json::from_value(json!({
            "id": ID, "manufacturer": "Maker", "model": "Light", "modes": [],
            "gdtf": { "sha256": FileHash::of(file).as_str(), "bytes": file.len() },
        }))
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        // Sends half the file, and the rest only if the host is merely slow.
        let host = async |stalls: bool| {
            let (mut socket, _) = listener.accept().await.unwrap();
            request(&mut socket).await;
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", file.len());
            socket.write_all(head.as_bytes()).await.unwrap();
            let (half, rest) = file.split_at(file.len() / 2);
            socket.write_all(half).await.unwrap();
            tokio::time::pause();
            if !stalls {
                tokio::time::advance(STALL * 3 / 4).await;
                tokio::time::resume();
                socket.write_all(rest).await.unwrap();
            }
            socket
        };
        let (slow, _socket) = tokio::join!(download(&url, &package), host(false));
        assert_eq!(slow.unwrap(), file);
        let (stalled, _socket) = tokio::join!(download(&url, &package), host(true));
        assert!(stalled.is_err());
    }
}
