//! The fixture library updates itself as the app does: a manifest names the
//! newest release, and a release is taken only if the library's own key
//! signed it. It is installed beside the ones already downloaded, where the
//! next launch finds it (`luma_fixture::library`); the running app keeps the
//! library it started with.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use luma_fixture::library::{Version, FORMAT};

/// Our own domain, for the reason the app's manifest is: an install keeps
/// this URL for life.
pub const MANIFEST_URL: &str = "https://download.luma.show/fixtures/latest.json";

/// Minisign key id `DFE4191C9CEA6C57`, held by the fixtures repository's
/// release workflow. Not the app's release key: the people who can publish a
/// fixture cannot publish code.
pub const PUBLIC_KEY: &str = "RWRXbOqcHBnk36ltS07aPeM6cv3PAso0YBl0QgkkMIspij/YIYUdmEWz";

/// The library is under a megabyte. This bounds what a wrong manifest can
/// make an install download before the signature is checked.
const MAX_BYTES: u64 = 64 << 20;

#[derive(Debug, Clone)]
pub struct Source {
    pub manifest: String,
    pub public_key: String,
}

impl Source {
    /// Where this build looks: `LUMA_FIXTURE_LIBRARY_MANIFEST` when it is
    /// set, as `LUMA_UPDATE_MANIFEST` is for the app, and the published
    /// manifest for an installed release. A development build reads the
    /// repository's library and looks nowhere.
    #[must_use]
    pub fn current() -> Option<Self> {
        let manifest = match std::env::var("LUMA_FIXTURE_LIBRARY_MANIFEST") {
            Ok(manifest) => manifest,
            Err(_) if crate::Channel::CURRENT == crate::Channel::Dev => return None,
            Err(_) => MANIFEST_URL.into(),
        };
        Some(Self {
            manifest,
            public_key: PUBLIC_KEY.into(),
        })
    }
}

#[derive(serde::Deserialize)]
struct Latest {
    format: String,
    version: String,
    url: String,
    bytes: u64,
    /// The text of the archive's `.minisig`.
    signature: String,
}

#[derive(serde::Deserialize)]
struct Index {
    format: String,
    version: String,
    fixtures: Vec<Entry>,
}

#[derive(serde::Deserialize)]
struct Entry {
    id: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Fetched {
    /// Nothing newer that this build can read.
    Current,
    Installed(Version),
}

/// Install the published library into `downloads` if it is newer than
/// `in_use`, the one this launch reads. Nothing is left in `downloads` unless
/// the whole release verified: a version directory there is always complete.
pub fn fetch(source: &Source, downloads: &Path, in_use: &Version) -> Result<Fetched, String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent(concat!("luma-update/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|error| format!("could not start an HTTP client: {error}"))?;
    let latest = client
        .get(&source.manifest)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .and_then(reqwest::blocking::Response::text)
        .map_err(|error| format!("could not read the fixture library manifest: {error}"))?;
    let latest: Latest = serde_json::from_str(&latest)
        .map_err(|error| format!("the fixture library manifest is malformed: {error}"))?;
    // A format this build cannot read is a newer app's library, not an error.
    if latest.format != FORMAT {
        return Ok(Fetched::Current);
    }
    let version = Version::parse(&latest.version)
        .ok_or_else(|| format!("{:?} is not a fixture library version", latest.version))?;
    let target = downloads.join(version.to_string());
    if version <= *in_use || target.is_dir() {
        return Ok(Fetched::Current);
    }
    if latest.bytes > MAX_BYTES {
        return Err(format!("fixture library {version} is implausibly large"));
    }

    std::fs::create_dir_all(downloads)
        .map_err(|error| format!("could not create {}: {error}", downloads.display()))?;
    // Staged inside `downloads`: the rename that installs needs one file
    // system, and a name that is not a version is never read as a library.
    let staging = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(downloads)
        .map_err(|error| format!("could not stage fixture library {version}: {error}"))?;
    let archive = staging.path().join("archive");
    let mut file = std::fs::File::create(&archive)
        .map_err(|error| format!("could not save fixture library {version}: {error}"))?;
    let response = client
        .get(&latest.url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| format!("could not download fixture library {version}: {error}"))?;
    let received = std::io::copy(&mut response.take(latest.bytes + 1), &mut file)
        .map_err(|error| format!("could not download fixture library {version}: {error}"))?;
    file.flush()
        .map_err(|error| format!("could not save fixture library {version}: {error}"))?;
    drop(file);
    if received != latest.bytes {
        return Err(format!(
            "fixture library {version} is {received} bytes, not the {} its manifest gives",
            latest.bytes
        ));
    }
    crate::verify::verify_minisig(&archive, &latest.signature, &source.public_key)?;

    let unpacked = staging.path().join("unpacked");
    let reader = std::fs::File::open(&archive)
        .map_err(|error| format!("could not read fixture library {version}: {error}"))?;
    tar::Archive::new(flate2::read::GzDecoder::new(reader))
        .unpack(&unpacked)
        .map_err(|error| format!("could not unpack fixture library {version}: {error}"))?;
    let library = unpacked.join(format!("luma-fixtures-{version}"));
    complete(&library, &version)?;
    match std::fs::rename(&library, &target) {
        Ok(()) => {}
        // Another Luma installed the same release first.
        Err(_) if target.is_dir() => return Ok(Fetched::Current),
        Err(error) => {
            return Err(format!(
                "could not install fixture library {version}: {error}"
            ))
        }
    }
    forget_older(downloads, in_use);
    Ok(Fetched::Installed(version))
}

/// The signature says who made the archive; this says it is the library it
/// is named for, whole, in a format this build reads.
fn complete(library: &Path, version: &Version) -> Result<(), String> {
    let path = library.join("index.json");
    let index = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let index: Index =
        serde_json::from_slice(&index).map_err(|error| format!("{}: {error}", path.display()))?;
    if index.format != FORMAT {
        return Err(format!(
            "fixture library {version} is in format {:?}",
            index.format
        ));
    }
    if Version::parse(&index.version).as_ref() != Some(version) {
        return Err(format!(
            "the archive for fixture library {version} holds {:?}",
            index.version
        ));
    }
    match index.fixtures.iter().find(|entry| {
        !library
            .join("fixtures")
            .join(format!("{}.json", entry.id))
            .is_file()
    }) {
        Some(missing) => Err(format!("fixture library {version} lacks {}", missing.id)),
        None => Ok(()),
    }
}

/// A downloaded library older than the one in use is never read again. The
/// one in use, and anything newer, stays.
fn forget_older(downloads: &Path, in_use: &Version) {
    let Ok(entries) = std::fs::read_dir(downloads) else {
        return;
    };
    for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
        if Version::of(&path).is_some_and(|version| version < *in_use) {
            if let Err(error) = std::fs::remove_dir_all(&path) {
                log::warn!("could not remove {}: {error}", path.display());
            }
        }
    }
}

/// [`fetch`] on a thread of its own, at most one at a time. Quiet either
/// way: the result is for the log, and the next launch.
pub fn check(
    source: Source,
    downloads: PathBuf,
    in_use: impl FnOnce() -> Option<Version> + Send + 'static,
) {
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("luma-fixture-library".into())
        .spawn(move || {
            // No library in use means none would be read: nothing to fetch.
            match in_use().map(|in_use| fetch(&source, &downloads, &in_use)) {
                None | Some(Ok(Fetched::Current)) => {}
                Some(Ok(Fetched::Installed(version))) => {
                    log::info!("installed fixture library {version}; the next launch reads it");
                }
                Some(Err(error)) => log::warn!("fixture library check failed: {error}"),
            }
            RUNNING.store(false, Ordering::Release);
        });
    if let Err(error) = spawned {
        log::warn!("could not start the fixture library check: {error}");
        RUNNING.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::serve;

    struct Key(minisign::KeyPair);

    impl Key {
        fn new() -> Self {
            Self(minisign::KeyPair::generate_unencrypted_keypair().unwrap())
        }

        fn public(&self) -> String {
            self.0.pk.to_base64()
        }

        fn sign(&self, data: &[u8]) -> String {
            minisign::sign(Some(&self.0.pk), &self.0.sk, data, None, None)
                .unwrap()
                .into_string()
        }
    }

    /// A release archive as `tools/release.py` builds one: the index says
    /// `inside`, and it lists `ids`, of which only `present` have a file.
    fn archive(inside: &str, format: &str, ids: &[&str], present: &[&str]) -> Vec<u8> {
        let index = serde_json::json!({
            "format": format,
            "version": inside,
            "fixtures": ids.iter().map(|id| serde_json::json!({ "id": id })).collect::<Vec<_>>(),
        });
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        let mut add = |path: String, data: &[u8]| {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, path, data).unwrap();
        };
        add(
            format!("luma-fixtures-{inside}/index.json"),
            index.to_string().as_bytes(),
        );
        for id in present {
            add(format!("luma-fixtures-{inside}/fixtures/{id}.json"), b"{}");
        }
        drop(add);
        tar.into_inner().unwrap().finish().unwrap()
    }

    fn whole(version: &str) -> Vec<u8> {
        archive(
            version,
            FORMAT,
            &["acme/par", "acme/spot"],
            &["acme/par", "acme/spot"],
        )
    }

    /// A server publishing `archive` as `version`, signed by `key`, and where
    /// a client reads it.
    fn published(version: &str, format: &str, archive: Vec<u8>, key: &Key) -> Source {
        published_as(version, format, archive.len() as u64, archive, key)
    }

    fn published_as(
        version: &str,
        format: &str,
        bytes: u64,
        archive: Vec<u8>,
        key: &Key,
    ) -> Source {
        let signature = key.sign(&archive);
        // The manifest needs the server's address, and the server its routes:
        // the archive's URL is relative to a base only `serve` knows, so the
        // manifest is served by a second listener.
        let files = serve(vec![("/library.tar.gz", archive)]);
        let manifest = serde_json::json!({
            "format": format,
            "version": version,
            "url": format!("{files}/library.tar.gz"),
            "bytes": bytes,
            "signature": signature,
        });
        let base = serve(vec![("/latest.json", manifest.to_string().into_bytes())]);
        Source {
            manifest: format!("{base}/latest.json"),
            public_key: key.public(),
        }
    }

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    /// What a launch would read from `downloads`.
    fn newest(downloads: &Path) -> Option<Version> {
        luma_fixture::library::newest(downloads).and_then(|path| Version::of(&path))
    }

    #[test]
    fn a_newer_signed_library_is_installed_whole_for_the_next_launch() {
        let (dir, key) = (tempfile::tempdir().unwrap(), Key::new());
        let downloads = dir.path().join("fixture-library");
        let source = published("2026.12.12", FORMAT, whole("2026.12.12"), &key);

        let fetched = fetch(&source, &downloads, &version("2026.11.12")).unwrap();

        assert_eq!(fetched, Fetched::Installed(version("2026.12.12")));
        assert_eq!(newest(&downloads), Some(version("2026.12.12")));
        let library = downloads.join("2026.12.12");
        assert!(library.join("index.json").is_file());
        assert!(library.join("fixtures/acme/spot.json").is_file());
        // Asking again downloads nothing: the release is already there.
        assert_eq!(
            fetch(&source, &downloads, &version("2026.11.12")).unwrap(),
            Fetched::Current
        );
    }

    #[test]
    fn a_library_no_newer_than_the_one_in_use_is_left_alone() {
        let (dir, key) = (tempfile::tempdir().unwrap(), Key::new());
        let source = published("2026.12.12", FORMAT, whole("2026.12.12"), &key);
        for in_use in ["2026.12.12", "2026.12.12.1", "2027.01.01"] {
            assert_eq!(
                fetch(&source, dir.path(), &version(in_use)).unwrap(),
                Fetched::Current,
                "{in_use}"
            );
        }
        assert_eq!(newest(dir.path()), None);
    }

    #[test]
    fn a_library_in_a_format_this_build_cannot_read_is_not_taken() {
        let (dir, key) = (tempfile::tempdir().unwrap(), Key::new());
        let source = published("2026.12.12", "luma-fixtures/9", whole("2026.12.12"), &key);
        assert_eq!(
            fetch(&source, dir.path(), &version("2026.11.12")).unwrap(),
            Fetched::Current
        );
        assert_eq!(newest(dir.path()), None);
    }

    /// Every way a release can be wrong leaves the downloads as they were.
    #[test]
    fn a_release_that_does_not_verify_installs_nothing() {
        let key = Key::new();
        let good = whole("2026.12.12");
        let mut altered = good.clone();
        *altered.last_mut().unwrap() ^= 1;
        let cases: Vec<(&str, Source)> = vec![
            ("signed by another key", {
                let mut source = published("2026.12.12", FORMAT, good.clone(), &Key::new());
                source.public_key = key.public();
                source
            }),
            ("cut short", {
                let whole_length = good.len() as u64;
                let cut = good[..good.len() / 2].to_vec();
                published_as("2026.12.12", FORMAT, whole_length, cut, &key)
            }),
            ("longer than the manifest says", {
                published_as(
                    "2026.12.12",
                    FORMAT,
                    good.len() as u64 - 1,
                    good.clone(),
                    &key,
                )
            }),
            ("an older library under a newer name", {
                published("2026.12.12", FORMAT, whole("2026.10.01"), &key)
            }),
            ("a fixture the index lists is missing", {
                let partial = archive(
                    "2026.12.12",
                    FORMAT,
                    &["acme/par", "acme/spot"],
                    &["acme/par"],
                );
                published("2026.12.12", FORMAT, partial, &key)
            }),
            ("an index in another format", {
                let other = archive("2026.12.12", "luma-fixtures/9", &[], &[]);
                published("2026.12.12", FORMAT, other, &key)
            }),
        ];
        for (what, source) in cases {
            let dir = tempfile::tempdir().unwrap();
            let result = fetch(&source, dir.path(), &version("2026.11.12"));
            assert!(result.is_err(), "{what}: {result:?}");
            assert_eq!(newest(dir.path()), None, "{what}");
        }
        // The control: the same archive, as published, installs.
        let dir = tempfile::tempdir().unwrap();
        let source = published("2026.12.12", FORMAT, good, &key);
        assert!(fetch(&source, dir.path(), &version("2026.11.12")).is_ok());
        // And the altered bytes under the good signature do not.
        let signature = key.sign(&whole("2026.12.12"));
        let files = serve(vec![("/library.tar.gz", altered.clone())]);
        let manifest = serde_json::json!({
            "format": FORMAT, "version": "2026.12.12", "url": format!("{files}/library.tar.gz"),
            "bytes": altered.len(), "signature": signature,
        });
        let base = serve(vec![("/latest.json", manifest.to_string().into_bytes())]);
        let source = Source {
            manifest: format!("{base}/latest.json"),
            public_key: key.public(),
        };
        let dir = tempfile::tempdir().unwrap();
        assert!(fetch(&source, dir.path(), &version("2026.11.12")).is_err());
        assert_eq!(newest(dir.path()), None);
    }

    #[test]
    fn an_unreachable_server_is_an_error_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        // A port nothing listens on: bound, then dropped.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let source = Source {
            manifest: format!("http://127.0.0.1:{port}/latest.json"),
            public_key: Key::new().public(),
        };
        assert!(fetch(&source, dir.path(), &version("2026.11.12")).is_err());
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
    }

    #[test]
    fn installing_keeps_the_library_in_use_and_drops_the_ones_before_it() {
        let (dir, key) = (tempfile::tempdir().unwrap(), Key::new());
        for old in ["2026.09.01", "2026.10.01", "2026.11.12"] {
            std::fs::create_dir(dir.path().join(old)).unwrap();
        }
        let source = published("2026.12.12", FORMAT, whole("2026.12.12"), &key);

        fetch(&source, dir.path(), &version("2026.11.12")).unwrap();

        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["2026.11.12", "2026.12.12"]);
    }
}
