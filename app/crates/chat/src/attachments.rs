//! Pictures and files waiting in the composer to go with the next message:
//! files picked with the composer's + button, files dropped on the panel or
//! copied in a file manager and pasted, and pasted screenshots. Attaching a
//! file is how a person lets the agent open it. The backend reads and bounds each one
//! ([`luma_lib::agent::attachment`]); this module holds them while that runs,
//! shows them as chips and says why one could not be attached.

use std::path::{Path, PathBuf};

use luma_core::Luma;
use luma_lib::agent::Attachment;
use luma_lib::agent::attachment::Source;
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role as NodeRole};
use luma_ui::{Enabled, glass};
use rune::{ClipboardContent, El, FileDialogOptions, SurfaceFit, Tx, col, el, row, text};

use crate::panel::Panel;
use crate::theme::{self, Theme};
use crate::{PanelKey, panel_mut};

/// A thumbnail's footprint, in the composer and in a sent message.
const THUMB: (f32, f32) = (64.0, 48.0);
/// A file chip's width: its name is cut to it.
const CARD_W: f32 = 168.0;

/// Under the name of a PDF that was attached on another device.
const ELSEWHERE: &str = "Not on this device";

#[derive(Default)]
pub struct Draft {
    /// A press answers the frame it was drawn in, so a chip is named by an
    /// id, never by its place.
    chips: Vec<Chip>,
    next: u64,
    /// Why the last paste or drop attached nothing, until the next one.
    refused: Option<String>,
    /// A drag with files is over the panel.
    pub(crate) hovering: bool,
}

struct Chip {
    id: u64,
    name: String,
    /// `None` while the backend reads it.
    ready: Option<Attachment>,
}

impl Draft {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.chips.is_empty()
    }

    /// A message waits for every chip: one sent while a file is still being
    /// read would leave it behind.
    #[must_use]
    pub fn reading(&self) -> bool {
        self.chips.iter().any(|chip| chip.ready.is_none())
    }

    #[must_use]
    pub fn has_images(&self) -> bool {
        self.chips
            .iter()
            .any(|chip| chip.ready.as_ref().is_some_and(Attachment::is_image))
    }

    #[must_use]
    pub fn refused(&self) -> Option<&str> {
        self.refused.as_deref()
    }

    /// What goes with the message; the chips leave the composer with it.
    pub fn take(&mut self) -> Vec<Attachment> {
        self.refused = None;
        std::mem::take(&mut self.chips)
            .into_iter()
            .filter_map(|chip| chip.ready)
            .collect()
    }

    /// What a message took and never delivered was attached before anything
    /// waiting now.
    pub fn give_back(&mut self, attachments: Vec<Attachment>) {
        let chips: Vec<_> = attachments
            .into_iter()
            .map(|attachment| {
                let id = self.id();
                Chip {
                    id,
                    name: attachment.name().to_string(),
                    ready: Some(attachment),
                }
            })
            .collect();
        self.chips.splice(0..0, chips);
    }

    fn begin(&mut self, name: String) -> u64 {
        self.refused = None;
        let id = self.id();
        self.chips.push(Chip {
            id,
            name,
            ready: None,
        });
        id
    }

    fn settle(&mut self, id: u64, read: Result<Attachment, String>) {
        let Some(at) = self.chips.iter().position(|chip| chip.id == id) else {
            // Removed while it was read.
            return;
        };
        match read {
            Ok(attachment) => self.chips[at].ready = Some(attachment),
            Err(why) => {
                self.chips.remove(at);
                self.refused = Some(why);
            }
        }
    }

    fn remove(&mut self, id: u64) {
        self.chips.retain(|chip| chip.id != id);
    }

    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn pasted_name(&self) -> String {
        pasted_name(|name| self.chips.iter().any(|chip| chip.name == name))
    }
}

/// A clipboard image has no name of its own. The lowest number not on a chip,
/// so removing one frees its number.
fn pasted_name(taken: impl Fn(&str) -> bool) -> String {
    (1..)
        .map(|n| format!("pasted-image-{n}.png"))
        .find(|name| !taken(name))
        .expect("an unbounded range has a free name")
}

/// Word, Excel and other Office apps put RTF and a rendered picture beside the
/// text they copy. That picture is not what the person meant to paste.
fn is_rich_text(content: &ClipboardContent) -> bool {
    !content.text().is_empty()
        && (content.rtf().is_some()
            || content.offered_types().iter().any(|ty| {
                ty.eq_ignore_ascii_case("text/rtf") || ty.eq_ignore_ascii_case("application/rtf")
            }))
}

/// Image formats by the names Linux (MIME), macOS (UTI) and Windows give
/// them, best first.
const IMAGE_FORMATS: &[(&[&str], &str)] = &[
    (&["image/png", "public.png", "png"], "image/png"),
    (
        &["image/webp", "org.webmproject.webp", "webp"],
        "image/webp",
    ),
    (
        &["image/jpeg", "image/jpg", "public.jpeg", "jfif"],
        "image/jpeg",
    ),
    (&["image/gif", "com.compuserve.gif", "gif"], "image/gif"),
];

/// The clipboard's own name for the best image it offers, and that image's
/// MIME type.
fn image_format(offered: &[String]) -> Option<(String, &'static str)> {
    IMAGE_FORMATS.iter().find_map(|&(aliases, mime)| {
        offered
            .iter()
            .find(|entry| {
                let ty = entry.split(';').next().unwrap_or_default().trim();
                aliases.iter().any(|alias| ty.eq_ignore_ascii_case(alias))
            })
            .map(|found| (found.clone(), mime))
    })
}

fn has_image_magic(mime: &str, bytes: &[u8]) -> bool {
    match mime {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}

/// The composer's paste, ahead of the field's. True when it attached
/// something, or is reading the clipboard to.
pub(crate) fn paste(s: &mut Luma, key: &PanelKey, content: &ClipboardContent, tx: &mut Tx) -> bool {
    if is_rich_text(content) {
        return false;
    }
    if !content.files().is_empty() {
        drop_files(s, key, content.files());
        return true;
    }
    if let Some(image) = content.image() {
        paste_image(s, key, image.png().to_vec());
        return true;
    }
    // A format the platform did not decode for the hook (WebP, GIF). Text
    // beside it is pasted as text instead: once the field has let this paste
    // go there is no putting the text back.
    if !content.text().is_empty() {
        return false;
    }
    let Some((format, mime)) = image_format(content.offered_types()) else {
        return false;
    };
    let key = key.clone();
    tx.read_clipboard_format(format, move |s: &mut Luma, bytes, _| {
        if let Some(bytes) = bytes.filter(|bytes| has_image_magic(mime, bytes)) {
            paste_image(s, &key, bytes);
        }
    });
    true
}

fn paste_image(s: &mut Luma, key: &PanelKey, bytes: Vec<u8>) {
    let Some(name) = crate::panel(s, key).map(|p| p.composer.files.pasted_name()) else {
        return;
    };
    attach(s, key, name.clone(), Source::Image { name, bytes });
}

pub(crate) fn drop_files(s: &mut Luma, key: &PanelKey, paths: &[PathBuf]) {
    for path in paths {
        attach(s, key, file_name(path), Source::File(path.clone()));
    }
}

/// The composer's + button: the system's own dialog, for any number of files.
pub(crate) fn choose(key: &PanelKey, tx: &mut Tx) {
    let kinds = [
        "pdf", "png", "jpg", "jpeg", "webp", "gif", "txt", "md", "csv", "json",
    ];
    let options = FileDialogOptions {
        title: "Attach files".into(),
        filters: vec![(
            "PDFs, pictures and text".into(),
            kinds.map(str::to_owned).to_vec(),
        )],
        ..FileDialogOptions::default()
    };
    let key = key.clone();
    tx.open_files(options, move |s: &mut Luma, chosen, _| match chosen {
        Ok(Some(paths)) => drop_files(s, &key, &paths),
        Ok(None) => {}
        Err(error) => s.report_failure("Could not open the file dialog", error),
    });
}

pub(crate) fn hover(s: &mut Luma, key: &PanelKey, over: bool) {
    if let Some(p) = panel_mut(s, key) {
        p.composer.files.hovering = over;
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn attach(s: &mut Luma, key: &PanelKey, name: String, source: Source) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    let id = p.composer.files.begin(name);
    let read = p.agent.attach(source);
    let key = key.clone();
    s.spawn(read, move |s, read, _| {
        if let Some(p) = panel_mut(s, &key) {
            if read.is_ok() {
                p.cells.borrow_mut().look_again();
                p.bump();
            }
            p.composer.files.settle(id, read);
        }
    });
}

/// Why the message cannot go as it stands, said under the composer: the last
/// refusal, or a picture the chosen model cannot see.
pub(crate) fn notice(p: &Panel) -> Option<String> {
    if let Some(refused) = p.composer.files.refused() {
        return Some(refused.to_string());
    }
    blocked(p)
}

/// `Some` while the message cannot be sent: a chip is still being read, or a
/// picture is attached for a model that cannot see it.
pub(crate) fn blocked(p: &Panel) -> Option<String> {
    let files = &p.composer.files;
    if files.reading() {
        return Some("Reading the attachment…".into());
    }
    if files.has_images()
        && let Some(model) = p
            .selection
            .as_ref()
            .and_then(|selection| p.model_picker.refuses_images(selection))
    {
        return Some(format!(
            "{model} can't see pictures. Pick another model or remove the picture."
        ));
    }
    None
}

/// The composer's chips, each with its remove button.
pub(crate) fn strip(s: &Luma, p: &Panel, theme: &Theme) -> Option<El> {
    let files = &p.composer.files;
    if files.is_empty() {
        return None;
    }
    let mut chips = row()
        .key(format!("{}/attachments", p.key.scope()))
        .w_full()
        .flex_wrap()
        .gap(theme::SPACE_SM)
        .px(theme::SPACE_MD)
        .pt(theme::SPACE_MD)
        .transition(rune::Transition::none());
    for chip in &files.chips {
        let face = match &chip.ready {
            Some(attachment) => face(s, p, attachment, theme),
            None => card(&chip.name, "Reading…", theme),
        };
        chips = chips.child(removable(&p.key, chip.id, &chip.name, face));
    }
    Some(chips)
}

/// What a sent message carried, under its words.
pub(crate) fn sent(
    s: &Luma,
    p: SentCtx<'_>,
    attachments: &[Attachment],
    theme: &Theme,
) -> Option<El> {
    if attachments.is_empty() {
        return None;
    }
    let mut chips = row()
        .w_full()
        .flex_wrap()
        .justify_end()
        .gap(theme::SPACE_SM)
        .pb(theme::SPACE_XS);
    for attachment in attachments {
        chips = chips.child(face_with(s, p, attachment, theme));
    }
    Some(chips)
}

/// What a sent row needs to load its pictures.
#[derive(Clone, Copy)]
pub(crate) struct SentCtx<'a> {
    pub key: &'a PanelKey,
    pub cells: &'a std::cell::RefCell<crate::python_cell::Cells>,
    pub agent: &'a crate::Agent,
}

fn face(s: &Luma, p: &Panel, attachment: &Attachment, theme: &Theme) -> El {
    let ctx = SentCtx {
        key: &p.key,
        cells: &p.cells,
        agent: &p.agent,
    };
    face_with(s, ctx, attachment, theme)
}

fn face_with(s: &Luma, ctx: SentCtx<'_>, attachment: &Attachment, theme: &Theme) -> El {
    match attachment {
        Attachment::Image {
            name,
            path,
            width,
            height,
            original,
        } => {
            let mut label = format!("{name}, {width}×{height}");
            // The picture itself is the chat's copy, which syncs.
            if original.is_some()
                && !crate::python_cell::has_file(s, ctx.key, ctx.cells, ctx.agent, attachment)
            {
                label += ", original file not on this device";
            }
            let thumb = el()
                .size(THUMB.0, THUMB.1)
                .radius(luma_ui::radius::CONTROL)
                .clip_rounded(luma_ui::radius::CONTROL)
                .fill(glass::wash(glass::WASH_PRESSED));
            match crate::python_cell::picture(s, ctx.key, ctx.cells, ctx.agent, path) {
                Some(pixels) => thumb.pixels_fit(&pixels, SurfaceFit::Fill),
                None => thumb,
            }
            .help(label.clone())
            .agent_node(NodeRole::Chip, label)
        }
        Attachment::Text { name, text } => {
            let size = format!("{} lines", text.lines().count().max(1));
            card(name, &size, theme)
        }
        Attachment::Document { name, bytes, .. } => {
            if crate::python_cell::has_file(s, ctx.key, ctx.cells, ctx.agent, attachment) {
                let size = luma_lib::agent::attachment::size(*bytes);
                card(name, &format!("PDF, {size}"), theme)
            } else {
                card(name, ELSEWHERE, theme)
            }
        }
    }
}

fn card(name: &str, detail: &str, theme: &Theme) -> El {
    row()
        .w(CARD_W)
        .h(THUMB.1)
        .items_center()
        .gap(theme::SPACE_SM)
        .px(theme::SPACE_SM)
        .radius(luma_ui::radius::CONTROL)
        .fill(glass::wash(glass::WASH_PRESSED))
        .child(IconName::File.el(14.0).color(theme.text_muted))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .child(
                    text(name.to_string())
                        .font(crate::transcript::style(12.0, 16.0, 500.0))
                        .color(theme.text)
                        .truncate_middle(),
                )
                .child(
                    text(detail.to_string())
                        .font(crate::transcript::style(11.0, 14.0, 400.0))
                        .color(theme.text_muted)
                        .truncate(),
                ),
        )
        .help(name.to_string())
        .agent_node(NodeRole::Chip, format!("{name}, {detail}"))
}

/// The remove button sits on the chip's corner and shows while the pointer is
/// over the chip.
fn removable(key: &PanelKey, id: u64, name: &str, face: El) -> El {
    let panel = key.clone();
    let remove = luma_ui::icon_button(IconName::Close, Enabled::Yes)
        .key(format!("{}/attachment-remove/{id}", key.scope()))
        .on_press(move |s: &mut Luma| {
            if let Some(p) = panel_mut(s, &panel) {
                p.composer.files.remove(id);
            }
        })
        .agent_node(NodeRole::Button, format!("Remove {name}"))
        .el()
        .pin(None, Some(-6.0), Some(-6.0), None)
        .fill(glass::wash(glass::WASH_EMPHASIS))
        .group_opacity(0.0, 1.0);
    el().key(format!("{}/attachment/{id}", key.scope()))
        .hover_group_pointer()
        .child(face)
        .child(remove)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_file(name: &str) -> Attachment {
        Attachment::Text {
            name: name.into(),
            text: "x".into(),
        }
    }

    #[test]
    fn a_pasted_image_takes_the_lowest_free_number() {
        let mut draft = Draft::default();
        let first = draft.begin(draft.pasted_name());
        draft.begin(draft.pasted_name());
        assert_eq!(draft.pasted_name(), "pasted-image-3.png");
        draft.remove(first);
        assert_eq!(draft.pasted_name(), "pasted-image-1.png");
    }

    #[test]
    fn a_message_takes_only_what_was_read_and_waits_while_one_is_reading() {
        let mut draft = Draft::default();
        let read = draft.begin("a.txt".into());
        let reading = draft.begin("b.txt".into());
        draft.settle(read, Ok(text_file("a.txt")));
        assert!(draft.reading());
        draft.settle(reading, Ok(text_file("b.txt")));
        assert!(!draft.reading());
        assert_eq!(draft.take(), vec![text_file("a.txt"), text_file("b.txt")]);
        assert!(draft.is_empty());
    }

    #[test]
    fn a_refused_file_leaves_no_chip_and_says_why_until_the_next_attach() {
        let mut draft = Draft::default();
        let id = draft.begin("movie.mov".into());
        draft.settle(id, Err("movie.mov is not a picture, a PDF or text.".into()));
        assert!(draft.is_empty());
        assert_eq!(
            draft.refused(),
            Some("movie.mov is not a picture, a PDF or text.")
        );
        draft.begin("notes.txt".into());
        assert_eq!(draft.refused(), None);
    }

    #[test]
    fn a_chip_removed_while_it_is_read_stays_removed() {
        let mut draft = Draft::default();
        let id = draft.begin("a.txt".into());
        draft.remove(id);
        draft.settle(id, Ok(text_file("a.txt")));
        assert!(draft.is_empty());
    }

    #[test]
    fn what_comes_back_goes_ahead_of_what_was_attached_since() {
        let mut draft = Draft::default();
        let id = draft.begin("later.txt".into());
        draft.settle(id, Ok(text_file("later.txt")));
        draft.give_back(vec![text_file("earlier.txt")]);
        assert_eq!(
            draft.take(),
            vec![text_file("earlier.txt"), text_file("later.txt")]
        );
    }

    #[test]
    fn office_text_pastes_as_text_and_a_browser_image_does_not() {
        let office = ClipboardContent::new("Q3 numbers").with_rtf("{\\rtf1 Q3 numbers}");
        assert!(is_rich_text(&office));
        assert!(!is_rich_text(&ClipboardContent::new("Q3 numbers")));
        assert!(!is_rich_text(&ClipboardContent::new("")));
    }

    #[test]
    fn the_best_offered_image_format_wins_whatever_the_platform_calls_it() {
        let offered = vec![
            "public.jpeg".to_string(),
            "image/png; charset=binary".into(),
        ];
        assert_eq!(
            image_format(&offered),
            Some(("image/png; charset=binary".into(), "image/png"))
        );
        assert_eq!(image_format(&["text/plain".into()]), None);
        assert!(has_image_magic("image/gif", b"GIF89a..."));
        assert!(!has_image_magic("image/png", b"GIF89a..."));
    }
}
