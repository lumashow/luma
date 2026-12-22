use luma_ui::Borders as _;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use luma_core::{LibraryError, Luma};
use luma_lib::fixtures::contribute;
use luma_lib::fixtures::gdtf::Note;
use luma_lib::fixtures::imported;
use luma_lib::fixtures::library::{EntryMode, Package};
use luma_lib::models::fixtures::{FixtureDefinition, FixtureEntry, GdtfImport, SkippedMode};
use luma_scene::catalog::{PaletteGroup, pieces};
use luma_scene::venue::NodeKind;
use luma_ui::dialog::{self, ScrimDismiss};
use luma_ui::float::{self, RowState};
use luma_ui::icons::IconName;
use luma_ui::ladder;
use luma_ui::node::{AgentNode as _, NodeFlags, Role};
use rune::{
    Cursor, Cx, El, FileDialogOptions, Key, KeyEvent, Phase, Pixels, ScrollSpec, SurfaceFit, Tx,
    col, el, row, text,
};

use super::fixture_library::{self, FixtureLibrary, Import};
use super::hand::{self, Hand, Held, Holding, Offer};
use super::page::{Page, build_mut, page_mut};
use super::preview;

/// A tower and a stick are the same generator on different footings, so the
/// palette is a list of *rows* rather than a list of pieces — the row is what
/// carries the operator's intent.
pub(crate) struct PaletteRow {
    pub(crate) catalog_ref: &'static str,
    pub(crate) label: String,
    pub(crate) group: PaletteGroup,
    pub(crate) tower: bool,
}

pub(crate) fn palette_rows() -> Vec<PaletteRow> {
    let mut rows: Vec<PaletteRow> = pieces()
        .iter()
        .map(|piece| PaletteRow {
            catalog_ref: piece.id,
            label: piece.display_name.to_string(),
            group: piece.palette_group,
            tower: false,
        })
        .collect();
    let at = rows
        .iter()
        .position(|row| row.catalog_ref == hand::TRUSS_STRAIGHT)
        .map_or(rows.len(), |i| i + 1);
    rows.insert(
        at,
        PaletteRow {
            catalog_ref: hand::TRUSS_STRAIGHT,
            label: "Truss · tower".to_string(),
            group: PaletteGroup::Trusses,
            tower: true,
        },
    );
    rows
}

/// Rig's Stage tab adds structure, every other tab adds lights. The tab is
/// Rig's, so the stage asks whether its element table is laid out.
pub(crate) fn open_chooser_focused(tx: &mut Tx) {
    tx.read_layout(
        super::page::ELEMENTS_KEY,
        |s: &mut Luma, rect: Option<[f32; 4]>, tx: &mut Tx| {
            let offer = if rect.is_some() {
                Offer::Pieces
            } else {
                Offer::Fixtures
            };
            open_chooser(s, offer);
            page_mut(s).library.field.focus();
            tx.focus_when_shown(fixture_library::FIELD_KEY, false);
        },
    );
}

fn open_chooser(s: &mut Luma, offer: Offer) {
    let Some(build) = build_mut(s) else {
        return;
    };
    build.hand = Hand::Choosing(hand::Choosing {
        offer,
        ..Default::default()
    });
    // The preview pane's thumbnails render on their own thread; the first
    // open kicks them off and this poll repaints as the files land.
    preview::warm();
    poll_previews(s);
    // Opened on a fresh question. A dialog that came back holding the last
    // search would be answering one nobody asked — and the field is the
    // page's, not the hand's, so nothing else clears it.
    let page = page_mut(s);
    page.library.set_query(String::new());
    page.library.field.set_text("");
    if matches!(page.library.import, Import::Refused(_)) {
        page.library.import = Import::Idle;
    }
    fetch_fixture_page(s);
    let tokio = s.library.tokio();
    s.spawn(
        async move { tokio.spawn_blocking(fixture_library::read_shelf).await },
        |s, line, _| page_mut(s).library.shelf = line.ok().flatten(),
    );
}

/// A thumbnail lands as a file, with nothing to wake the window.
fn poll_previews(s: &mut Luma) {
    let page = page_mut(s);
    if page.polling {
        return;
    }
    page.polling = true;
    s.after(PREVIEW_POLL, tick_previews);
}

fn tick_previews(s: &mut Luma, _tx: &mut Tx) {
    let choosing = super::page::build_state(s).is_some_and(|build| build.hand.choosing().is_some());
    let rendering = page_mut(s).previews.get_mut().rendering;
    if choosing && (rendering || !preview::all_ready()) {
        s.after(PREVIEW_POLL, tick_previews);
    } else {
        page_mut(s).polling = false;
    }
}

const PREVIEW_POLL: Duration = Duration::from_millis(250);

pub(super) fn offer(s: &mut Luma, offer: Offer) {
    if let Some(build) = build_mut(s)
        && let Hand::Choosing(choosing) = &mut build.hand
    {
        choosing.offer = offer;
        choosing.cursor = 0;
    }
}

fn choosing_mut(s: &mut Luma) -> Option<&mut hand::Choosing> {
    match build_mut(s).map(|build| &mut build.hand) {
        Some(Hand::Choosing(choosing)) => Some(choosing),
        _ => None,
    }
}

fn grab_preview(s: &mut Luma, at: f32) {
    if let Some(choosing) = choosing_mut(s) {
        choosing.turning = Some((at, choosing.turn));
    }
}

fn turn_preview(s: &mut Luma, at: f32) {
    if let Some(choosing) = choosing_mut(s)
        && let Some((from, turn)) = choosing.turning
    {
        let steps = ((at - from) / PREVIEW_TURN_PX).round() as i32;
        // Dragging right brings the subject's left side round, as if it were
        // held by the edge nearest the pointer.
        choosing.turn = turn - steps;
    }
}

fn release_preview(s: &mut Luma) {
    if let Some(choosing) = choosing_mut(s) {
        choosing.turning = None;
    }
}

pub(super) fn fixture_query(s: &mut Luma, query: String, _tx: &mut Tx) {
    if let Some(choosing) = choosing_mut(s) {
        choosing.cursor = 0;
    }
    page_mut(s).library.set_query(query);
    fetch_fixture_page(s);
}

fn open_venue(s: &Luma) -> Option<String> {
    super::page::build_state(s).map(|build| build.venue_id.clone())
}

fn fetch_fixture_page(s: &mut Luma) {
    let Some(venue) = open_venue(s) else {
        return;
    };
    let library = &mut page_mut(s).library;
    let generation = library.generation();
    let Some((query, offset, package_offset)) = library.next_page() else {
        return;
    };
    let pending = s.library.search_fixtures(
        &venue,
        &query,
        offset,
        package_offset,
        fixture_library::PAGE,
    );
    s.spawn(pending, move |s, page, _| {
        if let Ok((fixtures, _)) = &page {
            describe(s, fixtures);
        }
        page_mut(s).library.landed(generation, page);
    });
}

/// Reads what the preview says of each imported fixture among `entries`.
fn describe(s: &mut Luma, entries: &[FixtureEntry]) {
    for entry in entries {
        if !entry.path.starts_with(imported::PREFIX) {
            continue;
        }
        let path = entry.path.clone();
        let pending = s.library.fixture_definition(&path);
        s.spawn(pending, move |s, definition, _| {
            // Taking the row asks again, so a failure has its say there.
            if let Ok(definition) = definition {
                let detail = imported_detail(&definition);
                page_mut(s).library.imported.insert(path, detail);
            }
        });
    }
}

fn pick_gdtf(s: &mut Luma, tx: &mut Tx) {
    let Some(venue) = open_venue(s) else {
        return;
    };
    let options = FileDialogOptions {
        title: "Import GDTF".into(),
        filters: vec![("GDTF fixtures".into(), vec!["gdtf".into()])],
        ..FileDialogOptions::default()
    };
    tx.open_file(options, move |s: &mut Luma, chosen, _| match chosen {
        Ok(Some(path)) => import_gdtf(s, venue, path),
        Ok(None) => {}
        Err(error) => s.report_failure("Could not open the file picker", error),
    });
}

fn import_gdtf(s: &mut Luma, venue: String, path: PathBuf) {
    // A download can start while the file picker is open.
    if page_mut(s).library.import.busy() {
        s.report(format!(
            "{} not imported: another fixture is still on its way",
            file_name(&path)
        ));
        return;
    }
    page_mut(s).library.import = Import::Running;
    let pending = s.library.import_gdtf(&venue, &path);
    let file = file_name(&path).into_owned();
    adopt(s, venue, file.clone(), pending, move |error| {
        let path = path.display().to_string();
        refusal(&format!("import {file}"), &path, error)
    });
}

fn download(s: &mut Luma, package: &Package) {
    let Some(venue) = open_venue(s) else {
        return;
    };
    if page_mut(s).library.import.busy() {
        return;
    }
    let name = format!("{} {}", package.manufacturer, package.model);
    page_mut(s).library.import = Import::Downloading(name.clone());
    let pending = s.library.acquire_fixture_package(&venue, &package.id);
    let id = package.id.clone();
    adopt(s, venue, name.clone(), pending, move |error| {
        refusal(&format!("add {name}"), &id, error)
    });
}

/// Lists the fixtures a file added to `venue`, and says what it did not.
fn adopt(
    s: &mut Luma,
    venue: String,
    name: String,
    pending: impl Future<Output = Result<GdtfImport, LibraryError>> + Send + 'static,
    why_not: impl FnOnce(&LibraryError) -> String + Send + 'static,
) {
    // A new search, a reopened dialog, the other tab or another venue is a
    // different list from the one asked on, and is left alone.
    let asked = page_mut(s).library.generation();
    s.spawn(pending, move |s, imported, _| {
        page_mut(s).library.import = Import::Idle;
        let here = open_venue(s).as_ref() == Some(&venue)
            && page_mut(s).library.generation() == asked
            && choosing_mut(s).is_some_and(|choosing| choosing.offer == Offer::Fixtures);
        let refused = match imported {
            Ok(imported) => {
                if here {
                    describe(s, &imported.added);
                    page_mut(s).library.show(imported.added);
                    offer(s, Offer::Fixtures);
                }
                skipped(&name, &imported.skipped)
            }
            Err(error) => {
                log::warn!("{error}");
                Some(why_not(&error))
            }
        };
        match refused {
            Some(why) if here => page_mut(s).library.import = Import::Refused(why),
            Some(why) => s.report(why),
            None => {}
        }
    });
}

fn file_name(path: &Path) -> std::borrow::Cow<'_, str> {
    path.file_name().unwrap_or_default().to_string_lossy()
}

/// Which modes of an imported file are not among its fixtures, and why.
fn skipped(file: &str, modes: &[SkippedMode]) -> Option<String> {
    let count = match modes.len() {
        0 => return None,
        1 => "1 mode".to_owned(),
        many => format!("{many} modes"),
    };
    let each: Vec<String> = modes
        .iter()
        .map(|mode| format!("{} ({})", mode.name, mode.reason))
        .collect();
    let each = each.join(", ");
    Some(format!("{count} in {file} not imported: {each}"))
}

/// Why `what` was refused, without the path or package id the backend calls it.
fn refusal(what: &str, called: &str, error: &LibraryError) -> String {
    let why = error
        .command()
        .map_or_else(|| error.to_string(), ToString::to_string);
    let why = [format!("{called}: "), format!("{called}.gdtf: ")]
        .iter()
        .find_map(|prefix| why.strip_prefix(prefix))
        .unwrap_or(&why);
    format!("Could not {what}: {why}")
}

/// A library fixture arrives without its mode or its measurements — the
/// definition is a file read — so the hand takes it immediately and the two
/// facts land when they land. What the hand *cannot* do until they do is
/// commit, which is what [`super::row::ConfigureView::ready`] gates.
pub(crate) fn take(s: &mut Luma, what: Holding, tx: &mut Tx) {
    let was_choosing =
        super::page::build_state(s).is_some_and(|build| build.hand.choosing().is_some());
    let path = match &what {
        Holding::Fixture { path, .. } => Some(path.clone()),
        _ => None,
    };
    if let Some(build) = build_mut(s) {
        build.hand = Hand::Placing(Held::new(what));
    }
    if was_choosing {
        // The field held focus; the dialog it lived in is gone. Focus goes
        // back to the room, where the stage's own keys (W/E/A/F, escape)
        // route from.
        tx.blur();
        tx.focus("stage/viewport", false);
    }
    let Some(path) = path else {
        return;
    };
    let pending = s.library.fixture_definition(&path);
    s.spawn(pending, move |s, definition, _| {
        let Ok(definition) = definition else {
            return;
        };
        // The room draws a fixture from its definition, and one this venue
        // has never held is not among the rig's.
        if let Some(stage) = crate::visualizer_mut(s) {
            stage.learn_definition(&path, &definition);
        }
        let mode = definition.modes.first().map(|mode| mode.name.clone());
        let width = luma_lib::services::distribute::body_width_m(&definition);
        // Millimetres in the file, metres in the room — the same fallback the
        // renderer's `dimensions_m` uses, so the collision box is the drawn
        // housing's box.
        let body = definition
            .physical
            .as_ref()
            .and_then(|p| p.dimensions.as_ref())
            .map(|d| {
                let axis = |v: f32| if v > 0.0 { f64::from(v) / 1000.0 } else { 0.3 };
                [axis(d.width), axis(d.height), axis(d.depth)]
            });
        if let Some(build) = build_mut(s) {
            build.set_fixture_facts(mode, width, body);
            build.repreview();
        }
    });
}

/// How big the add-element card is. Fixed, for the reason every palette in the
/// app is: a card that resized as the query narrowed would move the row under
/// the pointer between one keystroke and the next.
const CHOOSER_SIZE: dialog::morph::MorphSize = dialog::morph::MorphSize {
    width: 640.0,
    height: 420.0,
};

pub(crate) struct ChooserRow {
    pub(crate) label: String,
    pub(crate) section: String,
    pub(crate) detail: Option<String>,
    pub(crate) pick: Pick,
}

/// What choosing a row does.
#[derive(Clone)]
pub(crate) enum Pick {
    Take(Holding),
    /// Drawn on the floor instead of held.
    DrawAudience,
    /// Not a fixture of this venue until its file is downloaded.
    Download(Package),
}

fn pick(s: &mut Luma, picked: Pick, tx: &mut Tx) {
    match picked {
        Pick::Take(what) => take(s, what, tx),
        Pick::DrawAudience => super::audience::start(s, tx),
        Pick::Download(package) => download(s, &package),
    }
}

/// Already narrowed, because the two narrow differently and only this function
/// knows which is which: the catalog is in memory and filtered here, while the
/// library's rows *are* the answer to the query — `search_fixtures` matched
/// them, and re-filtering the page it returned would drop rows it matched on a
/// field the label does not carry.
pub(crate) fn chooser_rows(library: &FixtureLibrary, offer: Offer) -> Vec<ChooserRow> {
    match offer {
        Offer::Fixtures => library
            .entries()
            .iter()
            .map(|entry| {
                let label = format!("{} {}", entry.manufacturer, entry.model);
                ChooserRow {
                    label: label.clone(),
                    section: entry.manufacturer.clone(),
                    detail: entry
                        .library
                        .as_ref()
                        .map(library_detail)
                        .or_else(|| library.imported.get(&entry.path).cloned()),
                    pick: Pick::Take(Holding::Fixture {
                        path: entry.path.clone(),
                        label,
                        mode: None,
                        width_m: DEFAULT_FIXTURE_WIDTH_M,
                        dims: None,
                        moving: None,
                    }),
                }
            })
            .chain(library.packages().iter().map(|package| ChooserRow {
                label: format!("{} {}", package.manufacturer, package.model),
                section: "Download from the library".to_string(),
                detail: Some(format!(
                    "Downloads into this venue · {}",
                    mode_list(&package.modes)
                )),
                pick: Pick::Download(package.clone()),
            }))
            .collect(),
        Offer::Pieces => {
            let needle = library.query().trim().to_lowercase();
            let matches = |label: &str, section: &str| {
                needle.is_empty()
                    || label.to_lowercase().contains(&needle)
                    || section.to_lowercase().contains(&needle)
            };
            palette_rows()
                .into_iter()
                .filter(|row| matches(&row.label, row.group.as_str()))
                .map(|row| ChooserRow {
                    label: row.label.clone(),
                    section: row.group.as_str().to_string(),
                    detail: None,
                    pick: Pick::Take(Holding::Piece {
                        catalog_ref: row.catalog_ref.to_string(),
                        kind: NodeKind::Piece,
                        display_name: row.label,
                        footing: hand::footing_for(row.catalog_ref, row.tower),
                        params: BTreeMap::new(),
                    }),
                })
                .chain(matches("Audience area", "Audience").then(|| ChooserRow {
                    label: "Audience area".to_string(),
                    section: "Audience".to_string(),
                    detail: Some("Click its corners on the floor".to_string()),
                    pick: Pick::DrawAudience,
                }))
                .collect()
        }
    }
}

fn library_detail(entry: &luma_lib::fixtures::library::Entry) -> String {
    format!(
        "Fixture library · geometry {} · {}",
        entry.quality.geometry,
        mode_list(&entry.modes)
    )
}

fn mode_list(modes: &[EntryMode]) -> String {
    let modes: Vec<String> = modes
        .iter()
        .map(|mode| {
            if mode.name == format!("{}ch", mode.footprint) {
                mode.name.clone()
            } else {
                format!("{} ({}ch)", mode.name, mode.footprint)
            }
        })
        .collect();
    modes.join(", ")
}

/// The preview's words under an imported fixture.
fn imported_detail(definition: &FixtureDefinition) -> String {
    let channels = definition.modes.first().map_or(0, |m| m.channels.len());
    let notes = definition
        .library
        .as_ref()
        .and_then(|source| source.import.as_ref())
        .map_or(&[][..], |import| &import.notes);
    let mut lines = vec![format!("Imported GDTF · {channels} channels")];
    lines.extend(limits(notes));
    lines.join("\n")
}

/// What of an imported mode Luma does not act on, a line for each kind.
fn limits(notes: &[Note]) -> Vec<String> {
    const NAMED: usize = 4;
    let mut held: Vec<&str> = Vec::new();
    let (mut unused, mut linked, mut undrawn) = (0, false, false);
    for note in notes {
        match note {
            Note::Held { attribute, .. } if !held.contains(&attribute.as_str()) => {
                held.push(attribute);
            }
            Note::Unused { .. } => unused += 1,
            Note::Relation { .. } => linked = true,
            Note::Undrawn { .. } | Note::Omitted { .. } => undrawn = true,
            // Slots the file itself gives nothing to do.
            Note::Held { .. } | Note::Unassigned { .. } | Note::Virtual { .. } => {}
        }
    }
    let mut lines = Vec::new();
    if !held.is_empty() {
        let more = held.len().saturating_sub(NAMED);
        let mut line = format!("Not controlled: {}", held[..held.len() - more].join(", "));
        if more > 0 {
            line.push_str(&format!(" and {more} more"));
        }
        lines.push(line);
    }
    if unused > 0 {
        lines.push(format!("Channel functions not used: {unused}"));
    }
    if linked {
        lines.push("Channel links are ignored".into());
    }
    if undrawn {
        lines.push("Model is not drawn in full".into());
    }
    lines
}

/// The width a fixture is assumed to be until its definition lands. The same
/// fallback `luma_lib`'s `body_width_m` uses, so an un-fetched preview and a
/// fetched one differ only where the definition actually says something.
const DEFAULT_FIXTURE_WIDTH_M: f64 = 0.3;

/// The preview pictures decoded so far, by file, and the one last shown of a
/// subject: what stays up while the same subject's next angle renders.
#[derive(Default)]
pub(crate) struct Previews {
    decoded: HashMap<PathBuf, Pixels>,
    last: Option<(preview::Subject, PathBuf)>,
    pub(crate) rendering: bool,
}

/// Every turn of every subject is its own file; a long browse would hold them
/// all.
const DECODED_CAP: usize = 96;

impl Previews {
    fn pixels(&mut self, path: &PathBuf) -> Option<Pixels> {
        if let Some(pixels) = self.decoded.get(path) {
            return Some(pixels.clone());
        }
        let bytes = std::fs::read(path)
            .map_err(|error| log::warn!("could not read {}: {error}", path.display()))
            .ok()?;
        let (width, height, rgba) = rune::image::png_rgba_bytes(&bytes)?;
        let pixels = Pixels::from_rgba(width, height, rgba);
        if self.decoded.len() >= DECODED_CAP {
            self.decoded.clear();
        }
        self.decoded.insert(path.clone(), pixels.clone());
        Some(pixels)
    }

    fn shown(&mut self, subject: preview::Subject, turn: i32) -> Option<Pixels> {
        let view = preview::View::of(subject.clone(), turn);
        match preview::thumbnail(&view) {
            preview::Thumbnail::Ready(path) => {
                self.last = Some((subject, path.clone()));
                self.pixels(&path)
            }
            preview::Thumbnail::Rendering => {
                self.rendering = true;
                let path = self
                    .last
                    .as_ref()
                    .filter(|(shown, _)| *shown == subject)
                    .map(|(_, path)| path.clone())?;
                self.pixels(&path)
            }
            preview::Thumbnail::Unavailable => None,
        }
    }
}

/// How close to the end of the loaded rows the next page is asked for.
const PAGE_AHEAD_PX: f32 = 240.0;

const CHOOSER_PREVIEW_PAD: f32 = 16.0;
const PREVIEW_ASPECT: f32 = 0.75;
const PREVIEW_TURN_PX: f32 = 6.0;

/// How wide the dialog's preview pane is — a third of the card, so the list
/// beside it still shows a full row without truncating.
const CHOOSER_PREVIEW_W: f32 = 208.0;

fn download_mark(size: f32) -> El {
    IconName::ArrowDown
        .el(size)
        .color(ladder::foreground_alpha(0.45))
}

/// A pane and not a tooltip, because choosing between two trusses is a
/// comparison and a comparison wants one place the answer always appears.
fn chooser_preview(page: &Page, row: Option<&ChooserRow>, turn: i32) -> El {
    // Clipped: a long name over many modes is taller than the card.
    let pane = col()
        .min_h(0.0)
        .clip_rounded(0.0)
        .w(CHOOSER_PREVIEW_W)
        .gap(6.0)
        .padding(CHOOSER_PREVIEW_PAD);
    // Set again below if this row has a picture still on its way.
    page.previews.borrow_mut().rendering = false;
    let Some(row) = row else {
        return pane.child(float::empty_row("Nothing highlighted"));
    };
    let detail = match &row.pick {
        Pick::Take(Holding::Piece { footing, .. }) => footing.map_or_else(
            || "Seats on its own underside".to_string(),
            |footing| format!("Stands on {footing}"),
        ),
        // The dialog never offers one — a duplicate comes off a selection.
        Pick::Take(Holding::Duplicate { .. }) => "A copy of what is selected".to_string(),
        Pick::Take(Holding::Fixture { .. }) | Pick::Download(_) | Pick::DrawAudience => row
            .detail
            .clone()
            .unwrap_or_else(|| "Placed as a row along a face".to_string()),
    };
    let subject = match &row.pick {
        Pick::Take(Holding::Piece { catalog_ref, .. }) => {
            Some(preview::Subject::Piece(catalog_ref.clone()))
        }
        Pick::Take(Holding::Fixture { path, .. }) => Some(preview::Subject::Fixture(path.clone())),
        Pick::Take(Holding::Duplicate { .. }) | Pick::Download(_) | Pick::DrawAudience => None,
    };
    let image = subject.and_then(|subject| page.previews.borrow_mut().shown(subject, turn));
    // A box of the picture's own shape whether or not the picture has
    // landed, so the words under it never move. A drag that starts on the
    // picture keeps turning it past its edge: the drag holds the pointer.
    let mut frame = el()
        .key("stage-chooser-preview")
        .w_full()
        .h((CHOOSER_PREVIEW_W - 2.0 * CHOOSER_PREVIEW_PAD) * PREVIEW_ASPECT)
        .cursor(Cursor::Grab)
        .on_drag(
            |s: &mut Luma, drag: &mut rune::Drag, _tx: &mut Tx| match drag.phase {
                Phase::Down => grab_preview(s, drag.x),
                Phase::Move => turn_preview(s, drag.x),
                Phase::Up => release_preview(s),
            },
        )
        .agent_node(Role::Card, format!("Preview picture at {turn}"));
    // A package has no picture until it is downloaded.
    if matches!(row.pick, Pick::Download(_)) {
        frame = frame
            .items_center()
            .justify_center()
            .child(download_mark(32.0));
    }
    if let Some(pixels) = image {
        frame = frame.child(
            el().w_full()
                .h_full()
                .radius(6.0)
                .clip_rounded(6.0)
                .pixels_fit(&pixels, SurfaceFit::Fit),
        );
    }
    pane.child(frame)
        .child(float::label(row.section.to_string()))
        .child(
            text(row.label.clone())
                .wrap()
                .font(luma_ui::fonts::sans(15.0, luma_ui::fonts::REGULAR))
                .color(ladder::foreground())
                .agent_node(Role::Text, format!("Preview {}", row.label)),
        )
        .child(
            text(detail)
                .wrap()
                .font(luma_ui::fonts::sans(11.5, luma_ui::fonts::REGULAR))
                .color(ladder::foreground_alpha(0.5)),
        )
}

/// The list is walked from the frame, not from the field: the query is short
/// and edited with backspace, so the arrows belong to the rows.
fn chooser_key(s: &mut Luma, key: &KeyEvent, tx: &mut Tx) -> bool {
    let Some((offer_now, cursor)) = choosing_mut(s).map(|c| (c.offer, c.cursor)) else {
        return false;
    };
    let step: isize = match key.key {
        Key::Down => 1,
        Key::Up => -1,
        Key::Tab => {
            let other = match offer_now {
                Offer::Fixtures => Offer::Pieces,
                Offer::Pieces => Offer::Fixtures,
            };
            offer(s, other);
            return true;
        }
        Key::Enter => {
            let row = chooser_rows(&page_mut(s).library, offer_now)
                .into_iter()
                .nth(cursor);
            if let Some(row) = row {
                pick(s, row.pick, tx);
            }
            return true;
        }
        _ => return false,
    };
    let len = chooser_rows(&page_mut(s).library, offer_now).len();
    if let Some(choosing) = choosing_mut(s) {
        // Wraps at both ends, so a list is a ring and neither end is a dead
        // key.
        choosing.cursor = if len == 0 {
            0
        } else {
            (choosing.cursor as isize + step).rem_euclid(len as isize) as usize
        };
    }
    true
}

pub(super) fn chooser(
    page: &Page,
    (offer_now, cursor, turn): (Offer, usize, i32),
    cx: &mut Cx<Luma>,
) -> El {
    let rows = chooser_rows(&page.library, offer_now);

    let mut list = float::list().key("stage-chooser-list");
    let mut section = "";
    for (index, row) in rows.iter().enumerate() {
        if row.section != section {
            section = &row.section;
            list = list.child(float::section_heading(section.to_string()));
        }
        let what = row.pick.clone();
        let download = matches!(what, Pick::Download(_));
        let name = if download {
            format!("Download {}", row.label)
        } else {
            row.label.clone()
        };
        list = list.child(
            float::menu_row(
                RowState::of(false, index == cursor),
                format!("choose:{index}"),
            )
            .child(float::row_label(row.label.clone()))
            .children(download.then(|| el().grow(1.0)))
            .children(download.then(|| download_mark(12.0)))
            .on_press_tx(move |s: &mut Luma, tx: &mut Tx| pick(s, what.clone(), tx))
            .agent_node(Role::Row, name),
        );
    }
    if rows.is_empty() {
        list = list.child(float::empty_row("Nothing matches"));
    }

    let segments = Offer::ALL
        .into_iter()
        .fold(float::segmented(), |track, other| {
            track.child(
                float::segment(other.label(), other == offer_now, other.label())
                    .on_press(move |s: &mut Luma| offer(s, other))
                    .agent_node_with(
                        Role::Toggle,
                        format!("Add {}", other.label().to_lowercase()),
                        NodeFlags::focused(other == offer_now),
                    ),
            )
        });
    let close = float::key_cap_pressable(float::key_cap())
        .key("stage-chooser-close")
        .child(float::cap_text("esc"))
        .on_press_tx(|s: &mut Luma, tx: &mut Tx| super::page::escape(s, tx))
        .agent_node(Role::Button, "Close add element");
    let import = (offer_now == Offer::Fixtures).then(|| {
        let label = if matches!(page.library.import, Import::Running) {
            "Importing…"
        } else {
            "Import GDTF…"
        };
        let button = float::btn(label, "stage-chooser-import");
        if page.library.import.busy() {
            button.opacity(float::INERT_OPACITY)
        } else {
            button.on_press_tx(pick_gdtf)
        }
    });
    // Hidden until the service that takes contributions is deployed.
    let contribute = (offer_now == Offer::Fixtures && contribute::ENDPOINT.is_some()).then(|| {
        float::btn("Contribute…", "stage-chooser-contribute").on_press_tx(super::contribute::pick)
    });
    let notice = match &page.library.import {
        Import::Refused(why) => Some((why.clone(), ladder::status_warn())),
        Import::Downloading(name) => Some((
            format!("Downloading {name}…"),
            ladder::foreground_alpha(0.5),
        )),
        Import::Idle | Import::Running => None,
    }
    .filter(|_| offer_now == Offer::Fixtures)
    .map(|(words, color)| {
        text(words.clone())
            .wrap()
            .max_lines(4)
            .font(luma_ui::fonts::sans(11.5, luma_ui::fonts::REGULAR))
            .color(color)
            .px(12.0)
            .py(8.0)
            .agent_node(Role::Text, words)
    });
    let enter = match rows.get(cursor).map(|row| &row.pick) {
        Some(Pick::Download(_)) => "Download",
        Some(Pick::DrawAudience) => "Draw",
        _ => "Take",
    };
    let body = col()
        .w_full()
        .h_full()
        .clip_rounded(0.0)
        .on_key(chooser_key)
        .child(
            float::header_band()
                .child(segments)
                .child(fixture_library::search_field(&page.library, chooser_key))
                .children(import)
                .children(contribute)
                .child(close),
        )
        .child(
            row()
                .grow(1.0)
                .min_h(0.0)
                .child(chooser_preview(page, rows.get(cursor), turn))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .min_h(0.0)
                        .border_l(1.0, luma_ui::glass::hairline(0.06))
                        .children(notice)
                        .child(
                            float::viewport()
                                .key("stage-chooser-scroll")
                                .scroll(ScrollSpec::default())
                                // The library comes a page at a time: nearing
                                // the end of the rows asks for the next.
                                .on_scroll_tail_gap_if(PAGE_AHEAD_PX, |s: &mut Luma, far| {
                                    let fixtures = choosing_mut(s)
                                        .is_some_and(|choosing| choosing.offer == Offer::Fixtures);
                                    if !far && fixtures {
                                        fetch_fixture_page(s);
                                    }
                                    false
                                })
                                .child(list),
                        ),
                ),
        )
        .child(
            float::footer_band()
                .child(float::key_hint_pair(
                    IconName::ArrowUp,
                    IconName::ArrowDown,
                    "Navigate",
                ))
                .child(float::key_hint_text("tab", "Fixtures or pieces"))
                .child(float::key_hint_text("enter", enter))
                .child(float::key_hint_text("esc", "Close"))
                .child(el().grow(1.0))
                .children(
                    page.library
                        .shelf
                        .clone()
                        .filter(|_| offer_now == Offer::Fixtures)
                        .map(|line| {
                            float::key_hint_label(line.clone()).agent_node(Role::Text, line)
                        }),
                ),
        );

    // Mounted at the window root, not in the page: the stage tab lives inside
    // the room's own box, and a card centred in that box sits off the
    // screen's centre.
    dialog::Host {
        key: "stage-chooser".into(),
        viewport: cx.window_size(),
        label: "Add element dialog".into(),
        scrim_dismiss: ScrimDismiss::enabled(|s: &mut Luma, tx: &mut Tx| {
            super::page::escape(s, tx)
        }),
    }
    .render(dialog::morph::fixed_card(
        "Add element card",
        CHOOSER_SIZE,
        body,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partly_usable_file_names_each_mode_left_out_and_why() {
        let mode = |name: &str, reason: &str| SkippedMode {
            name: name.into(),
            reason: reason.into(),
        };
        assert_eq!(skipped("probe.gdtf", &[]), None);
        let said = skipped(
            "probe.gdtf",
            &[mode("A", "no Beam"), mode("B", "no DMXChannels")],
        )
        .unwrap();
        for part in ["2 modes", "probe.gdtf", "A (no Beam)", "B (no DMXChannels)"] {
            assert!(said.contains(part), "{said}");
        }
    }

    #[test]
    fn limits_name_what_is_not_controlled_once_and_bound_the_list() {
        let held = |attribute: &str| Note::Held {
            attribute: attribute.into(),
            geometry: "Base".into(),
            slots: vec![1],
            value: 0,
        };
        assert!(limits(&[Note::Unassigned { slot: 4 }]).is_empty());
        let lines = limits(&[held("Gobo1"), held("Gobo1")]);
        assert_eq!(lines, ["Not controlled: Gobo1"]);
        let many: Vec<Note> = ["A", "B", "C", "D", "E", "F"].map(held).into();
        assert_eq!(limits(&many), ["Not controlled: A, B, C, D and 2 more"]);
    }
}
