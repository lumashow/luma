//! What a person adds to a message beside its words: a pasted screenshot, a
//! dropped image, a text file.
//!
//! An image is bounded and re-encoded as PNG, then kept with the thread's
//! figures ([`super::figures`]): synced rows name it by `path` and never carry
//! its bytes. A text file travels in the row as text, under a size bound.
//! Anything else is refused with a sentence that says why.

use std::io::Cursor;
use std::path::Path;

use base64::Engine as _;
use serde::{Deserialize, Serialize};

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
    },
    Text {
        name: String,
        text: String,
    },
}

impl Attachment {
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Attachment::Image { name, .. } | Attachment::Text { name, .. } => name,
        }
    }

    #[must_use]
    pub fn is_image(&self) -> bool {
        matches!(self, Attachment::Image { .. })
    }

    /// What the model reads for this attachment. An image that is not on this
    /// machine (attached on another device and never opened here) is named
    /// rather than sent, as a Python figure is left out.
    #[must_use]
    pub fn blocks(&self, storage: &StorageRoot) -> Vec<ContentBlock> {
        match self {
            Attachment::Image { name, path, .. } => {
                match std::fs::read(figures::cached(storage, path)) {
                    Ok(png) => vec![ContentBlock::Image {
                        media_type: "image/png".into(),
                        data: base64::engine::general_purpose::STANDARD.encode(png),
                    }],
                    Err(_) => vec![ContentBlock::Text(format!(
                        "(The attached image {name} is not on this device.)"
                    ))],
                }
            }
            Attachment::Text { name, text } => vec![ContentBlock::Text(format!(
                "<attachment name=\"{name}\">\n{text}\n</attachment>"
            ))],
        }
    }
}

/// Where an attachment comes from.
#[derive(Debug)]
pub enum Source {
    /// A file dropped or pasted from a file manager.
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

/// An attachment read and bounded, before its image is stored.
#[derive(Debug, PartialEq)]
pub enum Prepared {
    Image {
        name: String,
        png: Vec<u8>,
        width: u32,
        height: u32,
    },
    Text {
        name: String,
        text: String,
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
    let refused = || format!("{name} is not an image or a text file.");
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

/// A file from disk: an image when its bytes are one, else a text file.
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
        return Err(format!("{name} is too large to attach."));
    }
    if image::guess_format(&bytes).is_ok() {
        image(name, &bytes)
    } else {
        text(name, &bytes)
    }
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
        };
        let blocks = attached.blocks(&storage);
        let [ContentBlock::Image { media_type, data }] = blocks.as_slice() else {
            panic!("one image block");
        };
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
