//! Fixtures a venue imported as GDTF files. A patch row names one mode of one
//! of its venue's files (`gdtf:<venue>/<sha256>/<mode>`), and the file is a
//! venue file ([`crate::sync::venue_files`]): it never changes, so neither
//! does what a path names.
//!
//! Like a library fixture, one is read from disk when first asked for and
//! kept, within bounds ([`Kept`]). A device that does not have the file yet has
//! no definition for it until [`crate::sync::media`] has downloaded it.
//!
//! What is kept is named by venue, and nothing here says who may see it: a
//! path comes from a patch row or a listing, both read through
//! [`VenueAccess`](crate::database::local::venue_access::VenueAccess), and a
//! row may only name a file of its own venue ([`belongs_to`]).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use luma_gdtf::Breaks;
use once_cell::sync::Lazy;

use crate::database::local::venue_access::AuthorizedVenue;
use crate::fixtures::gdtf::File;
use crate::models::fixtures::{FixtureDefinition, FixtureEntry};
use crate::sync::venue_files::{is_path_segment, FileHash, MAX_FILE_BYTES, ORPHAN};

pub const PREFIX: &str = "gdtf:";

/// What a venue file holding a GDTF is imported as.
pub const MEDIA_TYPE: &str = "application/x-gdtf";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named<'a> {
    pub venue_id: &'a str,
    pub hash: FileHash,
    pub mode: &'a str,
}

/// The file and mode `fixture_path` names, if it is an imported fixture's.
#[must_use]
pub fn parse(fixture_path: &str) -> Option<Named<'_>> {
    let (venue_id, rest) = fixture_path.strip_prefix(PREFIX)?.split_once('/')?;
    // A mode's name is the maker's and may hold anything, `/` included.
    let (hash, mode) = rest.split_once('/')?;
    Some(Named {
        venue_id: Some(venue_id).filter(|id| is_path_segment(id))?,
        hash: hash.parse().ok()?,
        mode,
    })
}

#[must_use]
pub fn fixture_path(venue_id: &str, hash: &FileHash, mode: &str) -> String {
    format!("{PREFIX}{venue_id}/{hash}/{mode}")
}

/// Whether a patch row of `venue_id` may name `fixture_path`: anything but
/// another venue's file.
#[must_use]
pub fn belongs_to(fixture_path: &str, venue_id: &str) -> bool {
    !fixture_path.starts_with(PREFIX)
        || parse(fixture_path).is_some_and(|named| named.venue_id == venue_id)
}

/// Refuse a new patch row that names a file the venue does not have.
///
/// # Errors
/// `fixture_path` is an imported fixture's, and its file is not this venue's.
pub(crate) async fn admit(
    access: &mut impl AuthorizedVenue,
    fixture_path: &str,
) -> Result<(), String> {
    if !fixture_path.starts_with(PREFIX) {
        return Ok(());
    }
    let venue_id = access.venue_id().to_owned();
    let held = match parse(fixture_path).filter(|named| named.venue_id == venue_id) {
        Some(named) => sqlx::query_scalar("SELECT 1 FROM venue_files WHERE id = ?")
            .bind(format!("{venue_id}:{}", named.hash))
            .fetch_optional(access.connection())
            .await
            .map_err(|error| format!("Failed to check the fixture's file: {error}"))?,
        None => None::<i64>,
    };
    held.map(drop)
        .ok_or_else(|| format!("{fixture_path}: not a fixture this venue imported"))
}

/// The venue-file folders of the libraries this process has opened. A file is
/// named by its venue and its bytes, so any folder that has one has the same.
static FOLDERS: Lazy<Mutex<BTreeSet<PathBuf>>> = Lazy::new(Default::default);

pub(crate) fn read_from(folder: PathBuf) {
    FOLDERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(folder);
}

/// Every mode of a file, by name: its definition, or why Luma cannot drive it.
pub type Modes = BTreeMap<String, Result<Arc<FixtureDefinition>, String>>;

/// Apply the venue file limit even if the source grows during the read.
pub(crate) fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    let metadata = path.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    let too_large = || io::Error::other("the file is too large");
    if metadata.len() > MAX_FILE_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

/// The modes of a file's `bytes`.
///
/// # Errors
/// The bytes are not a GDTF file.
pub fn lower(bytes: &[u8], hash: &FileHash) -> Result<Modes, String> {
    Ok(modes_of(File::read(bytes)?, hash))
}

pub(crate) fn modes_of(mut file: File, hash: &FileHash) -> Modes {
    let names: Vec<_> = file.mode_names().map(str::to_owned).collect();
    names
        .into_iter()
        .map(|name| {
            let definition = super::gdtf::definition(&mut file, hash.as_str(), &name);
            (name, definition.map(Arc::new))
        })
        .collect()
}

/// More files than a venue has kinds of fixture: listing a venue reads each,
/// and must not push out what it is about to read.
const KEPT_FILES: usize = 256;
/// Decoded models and the estimated cost of the modes that use them.
const KEPT_BYTES: usize = 512 << 20;

/// The files asked for last, the latest at the back, with what each takes up.
/// An oversized file may be used by the caller but is never cached.
#[derive(Default)]
struct Kept(VecDeque<(FileKey, Arc<Modes>, usize)>);

/// A file's venue and hash, and whether it was read for a patch with an address
/// for each break.
type FileKey = (String, FileHash, bool);

impl Kept {
    fn get(&mut self, key: &FileKey) -> Option<Arc<Modes>> {
        let at = self.0.iter().position(|(kept, ..)| kept == key)?;
        let file = self.0.remove(at)?;
        let modes = file.1.clone();
        self.0.push_back(file);
        Some(modes)
    }

    fn insert(&mut self, key: FileKey, modes: Arc<Modes>, bytes: usize) {
        if bytes > KEPT_BYTES {
            return;
        }
        self.0.retain(|(kept, ..)| *kept != key);
        self.0.push_back((key, modes, bytes));
        while self.0.len() > KEPT_FILES
            || self.0.iter().map(|file| file.2).sum::<usize>() > KEPT_BYTES
        {
            self.0.pop_front();
        }
    }
}

fn kept() -> std::sync::MutexGuard<'static, Kept> {
    static KEPT: Lazy<Mutex<Kept>> = Lazy::new(Default::default);
    KEPT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The modes of a venue's file, read from this device unless [`Kept`].
/// Reads a disk and parses: not for the UI thread the first time.
///
/// # Errors
/// The file is not on this device, or is not a GDTF file.
fn modes(venue_id: &str, hash: &FileHash, by_break: bool) -> Result<Arc<Modes>, String> {
    let key = (venue_id.to_owned(), hash.clone(), by_break);
    if let Some(known) = kept().get(&key) {
        return Ok(known);
    }
    let bytes = bytes_on_device(venue_id, hash)?;
    let read = if by_break {
        File::read_breaks
    } else {
        File::read
    };
    let modes = Arc::new(modes_of(read(&bytes)?, hash));
    let mut counted = BTreeSet::new();
    let bytes = modes
        .values()
        .flatten()
        .map(|mode| super::gdtf::held(mode, &mut counted))
        .sum();
    kept().insert(key, modes.clone(), bytes);
    Ok(modes)
}

fn bytes_on_device(venue_id: &str, hash: &FileHash) -> Result<Vec<u8>, String> {
    let path = file_on_device(venue_id, hash)
        .ok_or("this fixture's file has not been downloaded to this device")?;
    read_file(&path).map_err(|error| error.to_string())
}

fn file_on_device(venue_id: &str, hash: &FileHash) -> Option<PathBuf> {
    FOLDERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|folder| folder.join(venue_id).join(hash.as_str()))
        // A returning account can read its file before the next media
        // pass restores its name. Only venue-authorized paths reach here.
        .flat_map(|path| [path.clone(), path.with_extension(ORPHAN)])
        .find(|path| path.is_file())
}

/// Whether `fixture_path` is an imported fixture whose file is still to come.
#[must_use]
pub fn awaiting_file(fixture_path: &str) -> bool {
    parse(fixture_path).is_some_and(|named| file_on_device(named.venue_id, &named.hash).is_none())
}

pub(crate) fn is_path(fixture_path: &str) -> bool {
    fixture_path.starts_with(PREFIX)
}

/// The definition `fixture_path` names, or `None` for a path that is not an
/// imported fixture's.
pub(super) fn definition(fixture_path: &str) -> Option<Result<Arc<FixtureDefinition>, String>> {
    is_path(fixture_path).then(|| find(fixture_path, false))
}

/// A mode already in the venue may have more than one address.
pub(super) fn placed(fixture_path: &str) -> Result<Arc<FixtureDefinition>, String> {
    find(fixture_path, true)
}

/// What has an address of its own in the mode of a fixture in a venue: each DMX
/// break's number in a patch and its channels. Luma need not be able to light
/// the mode.
///
/// # Errors
/// As [`placed`], and for a mode whose file does not say where its channels go.
pub(crate) fn layout(fixture_path: &str) -> Result<Vec<(u32, usize)>, String> {
    let pairs = |breaks: &Breaks| {
        let breaks = breaks.as_slice().iter();
        breaks.map(|b| (b.patch(), b.footprint)).collect()
    };
    let named = parse(fixture_path).ok_or("not a path of an imported fixture")?;
    // Reuse a placed definition, but avoid decoding models just to patch a light.
    let key = (named.venue_id.to_owned(), named.hash.clone(), true);
    let cached = kept().get(&key);
    if let Some(Ok(definition)) = cached.as_ref().and_then(|modes| modes.get(named.mode)) {
        let library = definition.library.as_ref();
        if let Some(import) = library.and_then(|source| source.import.as_ref()) {
            return Ok(pairs(&import.breaks));
        }
    }
    let bytes = bytes_on_device(named.venue_id, &named.hash)?;
    let file = File::read_breaks(&bytes)?;
    let mode = file.mode(named.mode)?;
    match &mode.breaks {
        Ok(breaks) => Ok(pairs(breaks)),
        // Channels that share a slot have no certain break, but their span was
        // always enough to patch a mode at one address.
        Err(why) => match mode.footprint {
            Some(channels) => Ok(vec![(0, channels)]),
            None => Err(why.to_string()),
        },
    }
}

fn find(fixture_path: &str, by_break: bool) -> Result<Arc<FixtureDefinition>, String> {
    let found = || {
        let named = parse(fixture_path).ok_or("not a path of an imported fixture")?;
        modes(named.venue_id, &named.hash, by_break)?
            .get(named.mode)
            .cloned()
            .unwrap_or_else(|| Err("the file has no such mode".into()))
    };
    found().map_err(|error: String| format!("{fixture_path}: {error}"))
}

/// What search lists for one file: a fixture for each mode Luma can drive,
/// because GDTF gives every mode a build of its own.
#[must_use]
pub fn entries_of(venue_id: &str, hash: &FileHash, modes: &Modes) -> Vec<FixtureEntry> {
    modes
        .iter()
        .filter_map(|(mode, definition)| {
            let definition = definition.as_ref().ok()?;
            Some(FixtureEntry {
                manufacturer: definition.manufacturer.clone(),
                model: format!("{} ({mode})", definition.model),
                path: fixture_path(venue_id, hash, mode),
                library: None,
            })
        })
        .collect()
}

/// The venue's imported fixtures whose files are on this device.
///
/// # Errors
/// The venue's files cannot be listed.
pub async fn entries(access: &mut impl AuthorizedVenue) -> Result<Vec<FixtureEntry>, String> {
    let venue_id = access.venue_id().to_owned();
    let hashes: Vec<String> = sqlx::query_scalar(
        "SELECT sha256 FROM venue_files WHERE venue_id = ? AND media_type = ? ORDER BY name, sha256",
    )
    .bind(&venue_id)
    .bind(MEDIA_TYPE)
    .fetch_all(access.connection())
    .await
    .map_err(|error| format!("Failed to list the venue's fixtures: {error}"))?;
    tokio::task::spawn_blocking(move || {
        hashes
            .iter()
            .filter_map(|hash| hash.parse::<FileHash>().ok())
            .filter_map(|hash| match modes(&venue_id, &hash, false) {
                Ok(modes) => Some(entries_of(&venue_id, &hash, &modes)),
                Err(error) => {
                    log::warn!("[fixtures] imported file {hash}: {error}");
                    None
                }
            })
            .flatten()
            .collect()
    })
    .await
    .map_err(|error| error.to_string())
}

/// A GDTF file of an invented par: one mode per `(name, channels)`, each that
/// many slots with a dimmer on the first. A mode of no channels names a
/// geometry the file lacks, so Luma cannot drive it.
#[cfg(test)]
pub(crate) fn test_file(model: &str, modes: &[(&str, usize)]) -> Vec<u8> {
    use std::io::{Cursor, Write};

    let modes: String = modes
        .iter()
        .map(|(name, channels)| {
            let geometry = if *channels == 0 { "Missing" } else { "Base" };
            let channels = (1..=*channels)
                .map(|slot| {
                    let attribute = match slot {
                        1 => "Dimmer".into(),
                        _ => format!("Control{slot}"),
                    };
                    format!(
                        r#"<DMXChannel Offset="{slot}" Geometry="Beam"><LogicalChannel Attribute="{attribute}"><ChannelFunction Attribute="{attribute}" Default="0/1"/></LogicalChannel></DMXChannel>"#
                    )
                })
                .collect::<String>();
            format!(
                r#"<DMXMode Name="{name}" Geometry="{geometry}"><DMXChannels>{channels}</DMXChannels></DMXMode>"#
            )
        })
        .collect();
    let xml = format!(
        r#"<GDTF DataVersion="1.2"><FixtureType Name="{model}" Manufacturer="Synthetic"><Geometries><Geometry Name="Base"><Beam Name="Beam" BeamAngle="20"/></Geometry></Geometries><DMXModes>{modes}</DMXModes></FixtureType></GDTF>"#
    );
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("description.xml", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(xml.as_bytes()).unwrap();
    zip.finish().unwrap().into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_files_are_the_last_asked_for_within_both_bounds() {
        let key = |n: usize| ("room".to_owned(), FileHash::of(&n.to_le_bytes()), false);
        let insert = |kept: &mut Kept, n, bytes| kept.insert(key(n), Arc::default(), bytes);

        let mut kept = Kept::default();
        for n in 0..KEPT_FILES {
            insert(&mut kept, n, 1);
        }
        assert!(kept.get(&key(0)).is_some());
        insert(&mut kept, KEPT_FILES, 1);
        assert_eq!(kept.0.len(), KEPT_FILES);
        assert!(kept.get(&key(0)).is_some(), "asked for since");
        assert!(kept.get(&key(1)).is_none());

        insert(&mut kept, 1, KEPT_BYTES);
        assert_eq!(kept.0.len(), 1);
        insert(&mut kept, 2, KEPT_BYTES + 1);
        assert!(
            kept.get(&key(1)).is_some(),
            "uncacheable files do not evict existing ones"
        );
        assert!(kept.get(&key(2)).is_none());
        // Read twice at once: counted once.
        insert(&mut kept, 3, KEPT_BYTES / 2 + 1);
        insert(&mut kept, 3, KEPT_BYTES / 2 + 1);
        assert_eq!(kept.0.len(), 1);
    }
}
