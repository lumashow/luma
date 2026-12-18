//! What a person adds to a message beside its words: a pasted screenshot, a
//! picture, a PDF, a text file.
//!
//! An image is bounded and re-encoded as PNG, then kept with the thread's
//! figures ([`super::figures`]): synced rows name it by `path` and never carry
//! its bytes. A text file travels in the row as text, under a size bound.
//! Anything else is refused with a sentence that says why.
//!
//! A PDF, and the original of an image picked or dropped as a file, is copied
//! to [`StorageRoot::attachment_path`] and never uploaded. What leaves the
//! device is what the chat shows and what the model is sent: an image's PNG,
//! which syncs with the chat whether it was pasted or picked, and whatever the
//! agent reads out of a file it opens, which is part of its request as any
//! cell's output is.
//!
//! The chat refers to a local copy by an attachment ID. The attachments list
//! follows the conversation and its delegated tasks across page changes.
//! Python can also read local files directly.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use super::figures;
use super::model::ContentBlock;
use crate::storage::StorageRoot;

/// The longest side an attached image keeps. The providers scale anything
/// larger down before the model sees it, so the extra pixels would only cost
/// upload, storage and tokens.
pub const MAX_IMAGE_EDGE: u32 = 1568;
/// The most pixels an attached image keeps, about Anthropic's 1.15 megapixel
/// budget. With [`MAX_IMAGE_EDGE`], a Retina screenshot stays legible and its
/// PNG stays far under every provider's per-image limit.
pub const MAX_IMAGE_PIXELS: u64 = 1_150_000;
/// A text file rides in every request of its thread, so it is held to about
/// 25,000 tokens.
pub const MAX_TEXT_BYTES: usize = 100 * 1024;
/// What is read of a file before it is turned away: a source larger than this
/// is no screenshot and no text file.
const MAX_SOURCE_BYTES: u64 = 50 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Attachment {
    /// A PNG named by its figure `path`.
    Image {
        name: String,
        path: String,
        width: u32,
        height: u32,
        /// The SHA-256 of the file the PNG was made from, which only the
        /// device it was attached on has. `None` when the PNG is all there is
        /// to open, for example a pasted screenshot.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        original: Option<String>,
    },
    Text {
        name: String,
        text: String,
    },
    /// A PDF, by the SHA-256 of its bytes. Only the device it was attached on
    /// has them.
    Document {
        name: String,
        sha: String,
        bytes: u64,
    },
}

/// What an [`Attachment::address`] starts with.
const ADDRESS: &str = "attachment:";

impl Attachment {
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Attachment::Image { name, .. }
            | Attachment::Text { name, .. }
            | Attachment::Document { name, .. } => name,
        }
    }

    /// The hash of the file the agent may open, or `None` for a text file,
    /// which the message already carries whole.
    fn sha(&self) -> Option<&str> {
        let sha = match self {
            Attachment::Image {
                original: Some(sha),
                ..
            }
            | Attachment::Document { sha, .. } => sha,
            Attachment::Image { path, .. } => figures::sha_of(path),
            Attachment::Text { .. } => return None,
        };
        // It comes from a synced row and is joined onto a directory.
        (sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit())).then_some(sha)
    }

    /// What the agent calls this file. It says nothing about where it is.
    #[must_use]
    pub fn address(&self) -> Option<String> {
        self.sha().map(|sha| format!("{ADDRESS}{}", &sha[..12]))
    }

    /// The file itself, when this device has it. The PNG of an image whose
    /// original is elsewhere must never stand in for that file.
    #[must_use]
    pub fn file(&self, storage: &StorageRoot) -> Option<PathBuf> {
        let sha = self.sha()?;
        [storage.attachment_path(sha), storage.agent_figure_path(sha)]
            .into_iter()
            .find(|path| path.is_file())
    }

    #[must_use]
    pub fn is_image(&self) -> bool {
        matches!(self, Attachment::Image { .. })
    }

    /// What the model reads for this attachment: an image it sees, a text it
    /// reads, and the address it opens a file by. An image whose PNG is not on
    /// this machine (attached on another device and never opened here) is
    /// named rather than sent, as a Python figure is left out, and a file that
    /// is not here is given no address to try.
    #[must_use]
    pub fn blocks(&self, storage: &StorageRoot) -> Vec<ContentBlock> {
        match self {
            Attachment::Image {
                name,
                path,
                original,
                ..
            } => {
                let png = std::fs::read(figures::cached(storage, path)).ok();
                let mut note = match (&png, original) {
                    (Some(_), Some(_)) => {
                        format!("That is a copy, made for this chat, of the picture {name}.")
                    }
                    (Some(_), None) => format!("That is the image {name}."),
                    (None, _) => format!(
                        "The attached image {name} is not shown: the chat's copy of it is not on \
                         this device."
                    ),
                };
                match (self.address(), self.file(storage)) {
                    (Some(address), Some(_)) => {
                        note += &format!(" luma.files.open(\"{address}\") opens it.");
                    }
                    _ if original.is_some() => note += &format!(" {}", self.elsewhere()),
                    _ => {}
                }
                png.map(|png| ContentBlock::Image {
                    media_type: "image/png".into(),
                    data: base64::engine::general_purpose::STANDARD.encode(png),
                })
                .into_iter()
                .chain([ContentBlock::Text(format!("({note})"))])
                .collect()
            }
            Attachment::Document { name, bytes, .. } => {
                let note = match (self.address(), self.file(storage)) {
                    (Some(address), Some(_)) => format!(
                        "(The user attached the PDF {name}, {}. Open it in Python with \
                         luma.files.open(\"{address}\").)",
                        size(*bytes)
                    ),
                    _ => format!("({})", self.elsewhere()),
                };
                vec![ContentBlock::Text(note)]
            }
            Attachment::Text { name, text } => vec![ContentBlock::Text(format!(
                "<attachment name=\"{name}\">\n{text}\n</attachment>"
            ))],
        }
    }

    /// Why this file cannot be opened here, and what would help.
    #[must_use]
    pub fn elsewhere(&self) -> String {
        let name = self.name();
        match self {
            Attachment::Image {
                original: Some(_), ..
            } => format!(
                "The original file of the picture {name} is not on this device: only the chat's \
                 copy of it syncs. To open it here, the \
                 user has to attach it again."
            ),
            Attachment::Image { .. } => format!(
                "The attached image {name} is not on this device yet: it syncs with the chat, and \
                 is here once the chat has shown it."
            ),
            _ => format!(
                "The attached file {name} is not on this device: the chat syncs its name and not \
                 the file. To open it here, the user has to attach it again."
            ),
        }
    }
}

/// A file's size in words: `640 KB`, `2.1 MB`.
#[must_use]
pub fn size(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        format!("{} KB", bytes.div_ceil(1024))
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Copy a file's bytes to where attachments are kept. Answers with their
/// SHA-256. Blocking.
///
/// # Errors
///
/// When they cannot be written.
pub fn keep(storage: &StorageRoot, bytes: &[u8]) -> Result<String, String> {
    let sha = figures::sha(bytes);
    let path = storage.attachment_path(&sha);
    if !path.is_file() {
        figures::write_atomic(&path, bytes)?;
    }
    Ok(sha)
}

/// Attachment addresses follow a conversation even when its venue changes.
/// A missing local copy still has a name, so the agent can ask for it again.
pub(crate) async fn list_files(
    pool: &SqlitePool,
    storage: &StorageRoot,
    thread: &str,
) -> Result<serde_json::Value, String> {
    let files = of_conversation(pool, thread).await?;
    let entries: Vec<_> = files
        .into_iter()
        .filter_map(|file| {
            let address = file.address()?;
            Some(serde_json::json!({
                "address": address,
                "name": file.name(),
                "path": file.file(storage),
            }))
        })
        .collect();
    Ok(serde_json::Value::Array(entries))
}

/// Files from the conversation and its parents. A delegated task is the
/// agent's own words and carries no attachment, so nothing but a person's
/// attaching adds to this.
///
/// # Errors
///
/// When the conversation cannot be read.
pub(crate) async fn of_conversation(
    pool: &SqlitePool,
    thread: &str,
) -> Result<Vec<Attachment>, String> {
    let rows: Vec<String> = sqlx::query_scalar(
        "WITH RECURSIVE line(id, parent) AS (
             SELECT id, parent_thread_id FROM agent_threads WHERE id = ?
             UNION ALL
             SELECT thread.id, thread.parent_thread_id
               FROM agent_threads thread JOIN line ON thread.id = line.parent),
         messages(parent_message_id, role, parts_json, depth) AS (
             SELECT message.parent_message_id, message.role, message.parts_json, message.depth
               FROM line
               JOIN agent_thread_transcript_heads head ON head.thread_id = line.id
               JOIN agent_thread_messages message ON message.id = head.head_message_id
             UNION ALL
             SELECT parent.parent_message_id, parent.role, parent.parts_json, parent.depth
               FROM agent_thread_messages parent
               JOIN messages child ON child.parent_message_id = parent.id)
         SELECT json_extract(part.value, '$.data')
           FROM messages, json_each(messages.parts_json) part
          WHERE messages.role = 'user'
            AND json_extract(part.value, '$.type') = 'data-attachment'
          ORDER BY messages.depth, part.key",
    )
    .bind(thread)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("Failed to read the conversation's attachments: {error}"))?;
    // A kind a later build added is not one this build can open.
    Ok(rows
        .iter()
        .filter_map(|row| serde_json::from_str(row).ok())
        .collect())
}

/// Delete the kept files of `attachments` that no message names any more.
///
/// # Errors
///
/// When the messages cannot be read.
pub async fn forget(
    pool: &SqlitePool,
    storage: &StorageRoot,
    attachments: &[Attachment],
) -> Result<(), String> {
    for sha in attachments.iter().filter_map(Attachment::sha) {
        let named: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM agent_thread_messages WHERE instr(parts_json, ?) > 0)",
        )
        .bind(sha)
        .fetch_one(pool)
        .await
        .map_err(|error| format!("Failed to look for an attachment's messages: {error}"))?;
        if !named {
            let _ = std::fs::remove_file(storage.attachment_path(sha));
        }
    }
    Ok(())
}

/// Where an attachment comes from.
#[derive(Debug)]
pub enum Source {
    /// A file picked in a dialog, dropped, or pasted from a file manager.
    File(std::path::PathBuf),
    /// Image bytes from the clipboard, which have no file name of their own.
    Image { name: String, bytes: Vec<u8> },
}

impl Source {
    /// Blocking: call it off the UI thread.
    ///
    /// # Errors
    ///
    /// With the sentence to show the person.
    pub fn prepare(self) -> Result<Prepared, String> {
        match self {
            Source::File(path) => file(&path),
            Source::Image { name, bytes } => image(name, &bytes),
        }
    }
}

/// An attachment read and bounded, before its bytes are stored.
#[derive(Debug, PartialEq)]
pub enum Prepared {
    Image {
        name: String,
        png: Vec<u8>,
        width: u32,
        height: u32,
        /// The file it was made from, when that is one to open.
        original: Option<Vec<u8>>,
    },
    Text {
        name: String,
        text: String,
    },
    Document {
        name: String,
        pdf: Vec<u8>,
    },
}

/// Image bytes in any format the clipboard or a file may hold, bounded to
/// [`MAX_IMAGE_EDGE`] and [`MAX_IMAGE_PIXELS`] and re-encoded as PNG — without
/// an alpha channel when every pixel is opaque, which halves a screenshot.
///
/// # Errors
///
/// When the bytes are not an image this build can read.
pub fn image(name: String, bytes: &[u8]) -> Result<Prepared, String> {
    let unreadable = |error: image::ImageError| format!("{name} could not be read: {error}");
    let decoded = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| format!("{name} could not be read: {error}"))?
        .decode()
        .map_err(unreadable)?;
    let (width, height) = bounded(decoded.width(), decoded.height());
    let resized = if (width, height) == (decoded.width(), decoded.height()) {
        decoded
    } else {
        decoded.resize_exact(width, height, image::imageops::FilterType::CatmullRom)
    };
    let rgba = resized.to_rgba8();
    let flat = if rgba.pixels().all(|pixel| pixel[3] == u8::MAX) {
        image::DynamicImage::ImageRgb8(image::DynamicImage::ImageRgba8(rgba).to_rgb8())
    } else {
        image::DynamicImage::ImageRgba8(rgba)
    };
    let mut png = Vec::new();
    flat.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(unreadable)?;
    Ok(Prepared::Image {
        name,
        png,
        width,
        height,
        original: None,
    })
}

/// The size an image of `width` by `height` is kept at: its own, or the
/// largest of the same shape inside both bounds.
#[must_use]
pub fn bounded(width: u32, height: u32) -> (u32, u32) {
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let scale = (f64::from(MAX_IMAGE_EDGE) / w.max(h))
        .min((MAX_IMAGE_PIXELS as f64 / (w * h)).sqrt())
        .min(1.0);
    if scale >= 1.0 {
        return (width, height);
    }
    let side = |v: f64| ((v * scale).floor() as u32).max(1);
    (side(w), side(h))
}

/// A text file's bytes, refused when they are not UTF-8 text or pass
/// [`MAX_TEXT_BYTES`].
///
/// # Errors
///
/// With the sentence to show the person.
pub fn text(name: String, bytes: &[u8]) -> Result<Prepared, String> {
    let refused = || format!("{name} is not an image, a PDF or a text file.");
    let text = std::str::from_utf8(bytes).map_err(|_| refused())?;
    if text.contains('\0') {
        return Err(refused());
    }
    if bytes.len() > MAX_TEXT_BYTES {
        return Err(format!(
            "{name} is over {} KB, the most a text file can be.",
            MAX_TEXT_BYTES / 1024
        ));
    }
    Ok(Prepared::Text {
        name,
        text: text.to_owned(),
    })
}

/// A file from disk: an image or a PDF when its bytes are one, else a text
/// file.
/// Blocking: call it off the UI thread.
///
/// # Errors
///
/// With the sentence to show the person.
pub fn file(path: &Path) -> Result<Prepared, String> {
    use std::io::Read as _;
    let name = path
        .file_name()
        .map_or_else(|| "file".into(), |name| name.to_string_lossy().into_owned());
    if path.is_dir() {
        return Err(format!("{name} is a folder."));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_SOURCE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("{name} could not be read: {error}"))?;
    if bytes.len() as u64 > MAX_SOURCE_BYTES {
        return Err(format!(
            "{name} is over {} MB, the most a file can be.",
            MAX_SOURCE_BYTES / (1024 * 1024)
        ));
    }
    if bytes.starts_with(b"%PDF-") {
        return Ok(Prepared::Document { name, pdf: bytes });
    }
    let Ok(format) = image::guess_format(&bytes) else {
        return text(name, &bytes);
    };
    let mut prepared = image(name, &bytes)?;
    if let Prepared::Image { original, .. } = &mut prepared {
        // Keep originals for the image formats supported by the document reader.
        use image::ImageFormat::{Jpeg, Png, WebP};
        *original = matches!(format, Png | Jpeg | WebP).then_some(bytes);
    }
    Ok(prepared)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32, alpha: u8) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(width, height, image::Rgba([200, 40, 90, alpha]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn decode(png: &[u8]) -> image::DynamicImage {
        image::load_from_memory_with_format(png, image::ImageFormat::Png).unwrap()
    }

    #[test]
    fn a_large_screenshot_is_kept_inside_both_bounds_at_its_shape() {
        let Prepared::Image {
            png, width, height, ..
        } = image("shot.png".into(), &png(3024, 1964, 255)).unwrap()
        else {
            panic!("an image");
        };
        assert!(width <= MAX_IMAGE_EDGE && height <= MAX_IMAGE_EDGE);
        assert!(u64::from(width) * u64::from(height) <= MAX_IMAGE_PIXELS);
        let (wanted, kept) = (3024.0 / 1964.0, f64::from(width) / f64::from(height));
        assert!((wanted - kept).abs() < 0.01, "{wanted} vs {kept}");
        let decoded = decode(&png);
        assert_eq!((decoded.width(), decoded.height()), (width, height));
        assert!(!decoded.color().has_alpha(), "an opaque image drops alpha");
    }

    #[test]
    fn a_small_image_keeps_its_size_and_its_transparency() {
        let Prepared::Image {
            png, width, height, ..
        } = image("icon.png".into(), &png(40, 30, 128)).unwrap()
        else {
            panic!("an image");
        };
        assert_eq!((width, height), (40, 30));
        assert!(decode(&png).color().has_alpha());
    }

    #[test]
    fn every_bounded_size_fits_and_none_grows() {
        for (w, h) in [(1, 1), (1568, 1), (1, 40_000), (1072, 1072), (8000, 6000)] {
            let (bw, bh) = bounded(w, h);
            assert!(bw <= w && bh <= h);
            assert!(bw <= MAX_IMAGE_EDGE && bh <= MAX_IMAGE_EDGE);
            assert!(u64::from(bw) * u64::from(bh) <= MAX_IMAGE_PIXELS);
            assert!(bw >= 1 && bh >= 1);
        }
    }

    #[test]
    fn only_bounded_utf8_text_is_a_text_file() {
        assert_eq!(
            text("a.txt".into(), b"hello").unwrap(),
            Prepared::Text {
                name: "a.txt".into(),
                text: "hello".into()
            }
        );
        assert!(text("b.bin".into(), &[0xff, 0xfe, 0x00]).is_err());
        assert!(text("c.txt".into(), b"nul\0inside").is_err());
        assert!(text("d.txt".into(), &vec![b'a'; MAX_TEXT_BYTES + 1]).is_err());
    }

    #[test]
    fn a_file_is_an_image_by_its_bytes_not_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let disguised = dir.path().join("notes.txt");
        std::fs::write(&disguised, png(10, 10, 255)).unwrap();
        assert!(matches!(file(&disguised), Ok(Prepared::Image { .. })));
        let notes = dir.path().join("cue.md");
        std::fs::write(&notes, "# Cues").unwrap();
        assert!(matches!(file(&notes), Ok(Prepared::Text { name, .. }) if name == "cue.md"));
        assert!(file(dir.path()).is_err());
    }

    #[test]
    fn an_image_lowers_to_its_png_and_a_missing_one_to_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageRoot::from_path(dir.path().to_path_buf());
        let bytes = png(4, 4, 255);
        let path = figures::path("u1", &figures::cache(&storage, &bytes).unwrap());
        let attached = Attachment::Image {
            name: "pasted-image-1.png".into(),
            path,
            width: 4,
            height: 4,
            original: None,
        };
        let blocks = attached.blocks(&storage);
        let [ContentBlock::Image { media_type, data }, ContentBlock::Text(note)] =
            blocks.as_slice()
        else {
            panic!("the image and what to call it: {blocks:?}");
        };
        assert!(note.contains(&attached.address().unwrap()));
        assert_eq!(media_type, "image/png");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap(),
            bytes
        );

        let elsewhere = StorageRoot::from_path(dir.path().join("other-device"));
        let blocks = attached.blocks(&elsewhere);
        let [ContentBlock::Text(note)] = blocks.as_slice() else {
            panic!("one text block");
        };
        assert!(note.contains("pasted-image-1.png"));
    }

    #[test]
    fn a_pdf_lowers_to_the_address_that_opens_it_and_never_to_its_bytes_or_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rider.PDF");
        std::fs::write(&file, b"%PDF-1.7 the rider").unwrap();
        let Ok(Prepared::Document { name, pdf }) = super::file(&file) else {
            panic!("a document");
        };
        let storage = StorageRoot::from_path(dir.path().join("storage"));
        let attached = Attachment::Document {
            name,
            sha: keep(&storage, &pdf).unwrap(),
            bytes: pdf.len() as u64,
        };
        let address = attached.address().unwrap();
        let blocks = attached.blocks(&storage);
        let [ContentBlock::Text(note)] = blocks.as_slice() else {
            panic!("one text block: {blocks:?}");
        };
        assert!(note.contains("rider.PDF") && note.contains(&address));
        assert!(!note.contains("the rider") && !note.contains(&*dir.path().to_string_lossy()));
        assert_eq!(
            std::fs::read(attached.file(&storage).unwrap()).unwrap(),
            pdf
        );

        // On a device it was not attached on, there is no address to try.
        let elsewhere = StorageRoot::from_path(dir.path().join("other-device"));
        let blocks = attached.blocks(&elsewhere);
        let [ContentBlock::Text(note)] = blocks.as_slice() else {
            panic!("one text block: {blocks:?}");
        };
        assert!(note.contains("rider.PDF") && !note.contains(&address));
    }

    #[test]
    fn a_hash_that_is_not_one_names_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageRoot::from_path(dir.path().join("storage"));
        std::fs::write(dir.path().join("secret"), b"x").unwrap();
        let attached = Attachment::Document {
            name: "a.pdf".into(),
            sha: "../../secret".into(),
            bytes: 1,
        };
        assert_eq!((attached.address(), attached.file(&storage)), (None, None));
    }

    #[test]
    fn a_text_file_lowers_to_its_name_and_contents() {
        let storage = StorageRoot::from_path(std::env::temp_dir());
        let attached = Attachment::Text {
            name: "set.txt".into(),
            text: "intro\nverse".into(),
        };
        let blocks = attached.blocks(&storage);
        let [ContentBlock::Text(block)] = blocks.as_slice() else {
            panic!("one text block");
        };
        assert!(block.contains("set.txt") && block.contains("intro\nverse"));
    }
}
