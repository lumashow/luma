//! The documents a venue's own fixture was written from: its manual, and
//! photos of it.
//!
//! A source is named by the SHA-256 of its bytes, the way the fixture
//! library names one, so a spec says exactly which document it was read from.
//! It comes from the web or from a file a person attached to the chat, and
//! from nowhere else ([`Origin`]). [`keep`] is the only way to get a
//! [`Source`]: it reads the document, checks it is the kind of file it is
//! offered as, and keeps the bytes under [`StorageRoot::fixture_source_path`]
//! on this machine. A hash in a saved spec therefore names bytes somebody
//! held.

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::storage::StorageRoot;

/// A manual is tens of megabytes at most; this refuses what is not one.
const MAX_BYTES: usize = 64 * 1024 * 1024;

/// What a document is offered as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offered {
    /// The fixture's manual or DMX chart: a PDF, or the maker's web page.
    Manual,
    /// A photo of the fixture: an image.
    Photo,
}

/// One kept document, as `meta.provenance.sources` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    sha: String,
    kind: &'static str,
    url: Option<String>,
}

impl Source {
    /// Whether it is what a fixture's DMX modes may be written from.
    #[must_use]
    pub fn is_manual(&self) -> bool {
        matches!(self.kind, "manual" | "webpage")
    }

    #[must_use]
    pub fn sha(&self) -> &str {
        &self.sha
    }

    /// `manual` (a PDF), `webpage` or `photo`.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        self.kind
    }

    #[must_use]
    pub fn json(&self) -> Value {
        match &self.url {
            Some(url) => json!({ "sha": self.sha, "kind": self.kind, "url": url }),
            None => json!({ "sha": self.sha, "kind": self.kind }),
        }
    }
}

/// Whether `sources` (a spec's `meta.provenance.sources`) names a manual.
#[must_use]
pub fn names_a_manual(sources: Option<&Value>) -> bool {
    sources.and_then(Value::as_array).is_some_and(|sources| {
        sources.iter().any(|source| {
            matches!(source["kind"].as_str(), Some("manual" | "webpage"))
                && source["sha"].as_str().is_some_and(|sha| sha.len() == 64)
        })
    })
}

/// How many photos `sources` names.
#[must_use]
pub fn photos(sources: &Value) -> usize {
    sources.as_array().map_or(0, |sources| {
        sources
            .iter()
            .filter(|source| source["kind"] == "photo")
            .count()
    })
}

/// Where a document is read from.
#[derive(Debug, Clone, Copy)]
pub enum Origin<'a> {
    /// An `https://` address, and once it has been opened, the hash it was
    /// kept under: what is cited is the copy that was read.
    Web { url: &'a str, sha: Option<&'a str> },
    /// A file the person attached to the chat, under the name they know it by.
    Attached { name: &'a str, file: &'a Path },
}

/// Read a document and keep it.
///
/// # Errors
/// It cannot be read, is too large, or is not a file of the kind it is
/// offered as: a PDF or an image by its bytes, whatever it is called.
pub async fn keep(
    storage: &StorageRoot,
    origin: Origin<'_>,
    offered: Offered,
) -> Result<Source, String> {
    let (from, url, bytes) = match origin {
        Origin::Web { url, sha } => {
            if !url.starts_with("https://") {
                return Err(format!("{url}: a source on the web is an https:// address"));
            }
            let held = match sha {
                Some(sha) if sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()) => {
                    read(&storage.fixture_source_path(sha)).await.ok()
                }
                _ => None,
            };
            let bytes = match held {
                Some(bytes) => bytes,
                None => fetch(url).await?,
            };
            (url, Some(url.to_owned()), bytes)
        }
        Origin::Attached { name, file } => {
            let bytes = read(file)
                .await
                .map_err(|error| format!("{name}: {error}"))?;
            (name, None, bytes)
        }
    };
    let kind = match (offered, sniff(&bytes)) {
        (Offered::Manual, Some(Sniffed::Pdf)) => "manual",
        (Offered::Manual, Some(Sniffed::Html)) if url.is_some() => "webpage",
        (Offered::Photo, Some(Sniffed::Image)) => "photo",
        (Offered::Manual, _) => {
            return Err(format!(
                "{from}: a manual is a PDF, or the maker's web page by its address"
            ))
        }
        (Offered::Photo, _) => return Err(format!("{from}: a photo is a PNG, JPEG or WebP")),
    };
    let sha = format!("{:x}", Sha256::digest(&bytes));
    let path = storage.fixture_source_path(&sha);
    if !path.exists() {
        let parent = path.parent().expect("a source has a directory");
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| format!("{}: {error}", parent.display()))?;
        // Beside its place and renamed onto it, so a reader never finds half.
        let partial = parent.join(format!("{sha}.{}", uuid::Uuid::new_v4()));
        tokio::fs::write(&partial, &bytes)
            .await
            .map_err(|error| format!("{}: {error}", partial.display()))?;
        tokio::fs::rename(&partial, &path)
            .await
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(Source { sha, kind, url })
}

async fn read(path: &Path) -> Result<Vec<u8>, String> {
    let size = tokio::fs::metadata(path)
        .await
        .map_err(|error| error.to_string())?
        .len();
    if usize::try_from(size).map_or(true, |size| size > MAX_BYTES) {
        return Err("larger than a manual".into());
    }
    tokio::fs::read(path)
        .await
        .map_err(|error| error.to_string())
}

async fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let named = |error: reqwest::Error| format!("{url}: {error}");
    let parsed = reqwest::Url::parse(url).map_err(|error| format!("{url}: {error}"))?;
    if !public(&parsed) {
        return Err(format!("{url}: not a public web address"));
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .https_only(true)
        // A maker's server may refuse a request that names no client.
        .user_agent("Mozilla/5.0 (compatible; Luma)")
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() > 5 || !public(attempt.url()) {
                attempt.error("redirected somewhere a manual is not")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .map_err(named)?;
    let mut response = client
        .get(parsed)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(named)?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(named)? {
        if bytes.len() + chunk.len() > MAX_BYTES {
            return Err(format!("{url}: larger than a manual"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Whether `url` names a host on the public internet, not this machine or its
/// network.
fn public(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(|name| {
        let address = name.trim_matches(|c| c == '[' || c == ']');
        address.parse::<std::net::IpAddr>().is_err()
            && name.contains('.')
            && !name.ends_with(".local")
            && !name.ends_with(".internal")
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sniffed {
    Pdf,
    Html,
    Image,
}

/// What `bytes` are, by how they start: a name or a content type is a claim.
fn sniff(bytes: &[u8]) -> Option<Sniffed> {
    if bytes.starts_with(b"%PDF-") {
        return Some(Sniffed::Pdf);
    }
    let image = bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(&[0xff, 0xd8, 0xff])
        || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()));
    if image {
        return Some(Sniffed::Image);
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).to_lowercase();
    (head.contains("<!doctype html") || head.contains("<html")).then_some(Sniffed::Html)
}

#[cfg(test)]
pub(crate) fn manual_for_tests() -> Source {
    Source {
        sha: format!("{:x}", Sha256::digest(b"a manual")),
        kind: "manual",
        url: None,
    }
}

#[cfg(test)]
pub(crate) fn photo_for_tests() -> Source {
    Source {
        sha: format!("{:x}", Sha256::digest(b"a photo")),
        kind: "photo",
        url: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attached(file: &Path) -> Origin<'_> {
        Origin::Attached { name: "it", file }
    }

    #[tokio::test]
    async fn a_kept_document_is_named_by_its_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let storage = StorageRoot::from_path(directory.path().join("storage"));
        let file = directory.path().join("chart.pdf");
        let bytes = b"%PDF-1.7 the chart";
        std::fs::write(&file, bytes).unwrap();

        let kept = keep(&storage, attached(&file), Offered::Manual)
            .await
            .unwrap();
        assert!(kept.is_manual());
        assert_eq!(
            std::fs::read(storage.fixture_source_path(kept.sha())).unwrap(),
            bytes
        );
        assert!(names_a_manual(Some(&json!([kept.json()]))));

        // What was read is what is cited, though the address is not reachable.
        let url = "https://maker.invalid/chart.pdf";
        let web = Origin::Web {
            url,
            sha: Some(kept.sha()),
        };
        let cited = keep(&storage, web, Offered::Manual).await.unwrap();
        assert_eq!(cited.sha(), kept.sha());
        assert_eq!(cited.json()["url"], url);
        assert!(kept.json().get("url").is_none());
    }

    #[tokio::test]
    async fn a_file_is_kept_only_as_what_it_is() {
        let directory = tempfile::tempdir().unwrap();
        let storage = StorageRoot::from_path(directory.path().join("storage"));
        let file = |name: &str, bytes: &[u8]| {
            let path = directory.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let notes = file("notes.pdf", b"not a pdf at all");
        // A web page is a source by its address, not as a file somebody saved.
        let page = file("page.html", b"<html><body>chart</body></html>");
        let front = file("front.png", b"\x89PNG\r\n\x1a\nxx");

        for (file, offered) in [
            (notes.as_path(), Offered::Manual),
            (page.as_path(), Offered::Manual),
            (front.as_path(), Offered::Manual),
            (notes.as_path(), Offered::Photo),
            (Path::new("/missing.pdf"), Offered::Manual),
        ] {
            let refused = keep(&storage, attached(file), offered).await;
            assert!(refused.is_err(), "{} as {offered:?}", file.display());
        }
        for url in [
            "http://example.com/manual.pdf",
            "https://localhost/manual.pdf",
            "https://127.0.0.1/manual.pdf",
        ] {
            let web = Origin::Web { url, sha: None };
            assert!(keep(&storage, web, Offered::Manual).await.is_err(), "{url}");
        }
        // Not even as a document that is already held.
        let chart = file("chart.pdf", b"%PDF-1.7 the chart");
        let held = keep(&storage, attached(&chart), Offered::Manual)
            .await
            .unwrap();
        let local = Origin::Web {
            url: "file:///chart.pdf",
            sha: Some(held.sha()),
        };
        assert!(keep(&storage, local, Offered::Manual).await.is_err());
        let photo = keep(&storage, attached(&front), Offered::Photo)
            .await
            .unwrap();
        assert!(!photo.is_manual());
        assert!(!names_a_manual(Some(&json!([photo.json()]))));
    }
}
