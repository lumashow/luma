//! The listing is cross-venue (`Library::scores_across_venues`) because "the
//! same track, scored in the warehouse too" is the fact the operator cannot
//! otherwise find.

use std::collections::HashMap;
use std::future::Future;
use std::rc::Rc;

use luma_core::shell::Confirm;
use luma_core::workspace::{Mode, Target};
use luma_core::{Event, LibraryError, Luma};
use luma_lib::models::scores::{Score, ScoreSummary};
use luma_lib::models::tracks::TrackBrowserRow;
use luma_ui::float;
use luma_ui::icons::IconName;
use luma_ui::menu::ContextMenu;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::Event as FieldEvent;
use luma_ui::{fonts, glass};
use rune::{El, Tx, col, el, text};

use super::{Column, Lit, ROW_INSET, Tracks, column_row, focus_columns, page, page_mut};
use crate::{library, library_mut};

pub(crate) struct ScoreRow {
    pub(crate) id: String,
    /// The seam's display ordinal within `(track, venue)` — `#2`. A handle,
    /// not a key: it is a rank by creation instant and it renumbers when an
    /// earlier score is deleted, which is why nothing here stores it.
    pub(crate) ordinal: i64,
    pub(crate) venue_id: String,
    pub(crate) venue: String,
    author: String,
    pub(crate) editable: bool,
    /// Most are unnamed, which is why the owner and not this is the row's leading word.
    name: Option<String>,
    clips: i64,
    completeness: Option<f32>,
    /// The authored timestamp when there is one: the score row's `updated_at`
    /// moves for reasons that are not authorship.
    age: String,
    spend: String,
}

/// Order is the seam's — newest-created first —
/// and is preserved, so "which score is newest" is a property of the list and
/// not something this level re-decides per venue.
pub(crate) fn rows(summaries: &[ScoreSummary], user: &str) -> Rc<[ScoreRow]> {
    summaries
        .iter()
        .map(|score| {
            let author = match score.uid.as_deref() {
                Some(uid) if uid == user => "You".to_string(),
                uid => short_uid(uid.unwrap_or_default()),
            };
            ScoreRow {
                id: score.id.clone(),
                ordinal: score.ordinal,
                venue_id: score.venue_id.clone().unwrap_or_default(),
                venue: score
                    .venue_name
                    .clone()
                    .unwrap_or_else(|| "Unknown venue".into()),
                author,
                editable: score.editable,
                name: score.name.clone(),
                clips: score.annotation_count,
                completeness: score.completeness,
                age: relative_age(
                    score
                        .last_authored_at
                        .as_deref()
                        .unwrap_or(&score.updated_at),
                ),
                spend: spend(score.cost_usd, score.total_tokens),
            }
        })
        .collect()
}

/// Money keeps its cents because that is the unit the invoice is in; tokens are
/// abbreviated because nobody reads the last five digits of 1_243_881, and a
/// row that showed them would push the age off the end of the column.
fn spend(cost_usd: Option<f64>, total_tokens: i64) -> String {
    let mut out = String::new();
    if let Some(cost) = cost_usd {
        out.push_str(&format!(" · ${cost:.2}"));
    }
    match total_tokens {
        0 => {}
        n if n < 1_000 => out.push_str(&format!(" · {n} tok")),
        n if n < 1_000_000 => out.push_str(&format!(" · {:.1}k tok", n as f64 / 1e3)),
        n => out.push_str(&format!(" · {:.1}M tok", n as f64 / 1e6)),
    }
    out
}

/// A uid's first segment, which is what distinguishes two principals on a
/// screen with no directory to resolve them against.
fn short_uid(uid: &str) -> String {
    uid.chars().take(6).collect()
}

/// An age in one unit, as the welcome screen writes it (a copy of
/// onboarding's `relative_age`: area crates cannot share code).
fn relative_age(timestamp: &str) -> String {
    let Some(then) = parse_utc(timestamp) else {
        return local_date(timestamp);
    };
    let elapsed = chrono::Utc::now().signed_duration_since(then);
    let minutes = elapsed.num_minutes().max(0);
    let hours = minutes / 60;
    let days = hours / 24;
    if minutes < 1 {
        "now".into()
    } else if hours < 1 {
        format!("{minutes}m")
    } else if days < 1 {
        format!("{hours}h")
    } else if days < 14 {
        format!("{days}d")
    } else if days < 60 {
        format!("{}w", days / 7)
    } else if days < 365 {
        format!("{}mo", days / 30)
    } else {
        format!("{}y", days / 365)
    }
}

/// Rows written by the app carry RFC 3339; rows whose column took SQLite's
/// `CURRENT_TIMESTAMP` default carry `YYYY-MM-DD HH:MM:SS`, which is UTC with
/// the offset left off.
fn parse_utc(timestamp: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::TimeZone as _;
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(timestamp) {
        return Some(parsed.with_timezone(&chrono::Utc));
    }
    let naive = chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H:%M:%S").ok()?;
    chrono::Utc.from_local_datetime(&naive).single()
}

fn local_date(timestamp: &str) -> String {
    let date = timestamp.get(..10).unwrap_or(timestamp);
    let mut parts = date.split('-');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(year), Some(month), Some(day)) if year.len() == 4 => format!(
            "{}/{}/{year}",
            month.trim_start_matches('0'),
            day.trim_start_matches('0')
        ),
        _ => date.to_string(),
    }
}

/// The track is a *snapshot*, not an index into the page's rows: the
/// filters behind it can admit a different set while it is selected.
pub(crate) struct Scores {
    pub(crate) track: TrackBrowserRow,
    pub(crate) rows: Rc<[ScoreRow]>,
    /// Written in the same assignment as [`Self::rows`] and
    /// [`Self::load_failed`], so "still loading" and "no scores" can never be
    /// confused for one another.
    pub(crate) loaded: bool,
    pub(crate) load_failed: bool,
    /// The keyboard's place in the column, an index into [`Self::items`].
    pub(crate) cursor: Option<usize>,
    menu: Option<ScoreMenu>,
    rename: Option<Rename>,
}

/// One line of the column the keyboard can stand on: a score, by its index
/// in [`Scores::rows`], or the way to mint another.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Item {
    Score(usize),
    New,
}

impl Scores {
    fn listing_failed(&mut self, error: impl std::fmt::Display) {
        log::warn!("Could not load the scores: {error}");
        self.load_failed = true;
    }

    /// `listed`: the track's scores as last read, shown until they are read
    /// again.
    pub(crate) fn new(track: TrackBrowserRow, listed: Option<Rc<[ScoreRow]>>) -> Self {
        Self {
            track,
            loaded: listed.is_some(),
            rows: listed.unwrap_or_else(|| Vec::new().into()),
            load_failed: false,
            cursor: None,
            menu: None,
            rename: None,
        }
    }

    pub(crate) fn completeness(&self, score_id: &str) -> Option<f32> {
        self.rows
            .iter()
            .find(|row| row.id == score_id)
            .and_then(|row| row.completeness)
    }

    pub(crate) fn items(&self, venue: &str) -> Vec<Item> {
        if !self.loaded {
            return Vec::new();
        }
        let index = |row: &ScoreRow| {
            self.rows
                .iter()
                .position(|other| other.id == row.id)
                .map(Item::Score)
        };
        self.rows
            .iter()
            .filter(|row| row.venue_id == venue)
            .filter_map(index)
            .chain(std::iter::once(Item::New))
            .chain(
                elsewhere(&self.rows, venue)
                    .flat_map(|(_, rows)| rows)
                    .filter_map(index),
            )
            .collect()
    }
}

/// A commit that matches `opened_on` writes nothing, so Enter and blur can
/// both commit without a second write.
struct Rename {
    score_id: String,
    opened_on: String,
}

/// A snapshot rather than an index into [`Scores::rows`]: the listing is
/// re-read whenever a score is minted or archived, and a menu holding a
/// position would be pointing at a different row by the time it was used.
struct ScoreMenu {
    at: (f32, f32),
    score_id: String,
    ordinal: i64,
    venue_id: String,
    /// What the row said when it was clicked. The confirmation quotes it, so
    /// the sentence the operator reads is the number they were looking at.
    clips: i64,
    title: String,
    editable: bool,
}

impl ScoreRow {
    pub(crate) fn title(&self) -> String {
        self.name.clone().unwrap_or_else(|| self.author.clone())
    }

    pub(crate) fn detail(&self) -> String {
        format!("{} patterns · {}{}", self.clips, self.age, self.spend)
    }
}

impl Tracks {
    fn scores_of(&self, track_id: &str) -> Option<&Scores> {
        self.scores
            .as_ref()
            .filter(|level| level.track.id == track_id)
    }

    fn scores_of_mut(&mut self, track_id: &str) -> Option<&mut Scores> {
        self.scores
            .as_mut()
            .filter(|level| level.track.id == track_id)
    }
}

pub(crate) fn choose_score_item(s: &mut Luma, track_id: &str, item: Item, tx: &mut Tx) {
    let Some(tracks) = page_mut(s) else {
        return;
    };
    let here = tracks.venue_id().to_string();
    let here_name = tracks.venue_name().to_string();
    let Some(level) = tracks.scores_of_mut(track_id) else {
        return;
    };
    let items = level.items(&here);
    level.cursor = items.iter().position(|other| *other == item);
    let row = match item {
        Item::New => return create_listed_score(s, track_id),
        Item::Score(index) => level.rows.get(index).map(|row| {
            (
                row.venue_id.clone(),
                row.venue.clone(),
                row.id.clone(),
                row.ordinal,
            )
        }),
    };
    let Some((venue_id, venue, score_id, ordinal)) = row else {
        return;
    };
    if venue_id == here {
        open_score(s, &venue_id, track_id, &score_id, tx);
    } else {
        ask_to_switch_venue(
            s,
            venue_id,
            venue,
            here_name,
            track_id.to_string(),
            score_id,
            ordinal,
        );
    }
}

/// `venue` is the window's venue: Arrange builds it.
pub(crate) fn open_score(s: &mut Luma, venue: &str, track: &str, score: &str, tx: &mut Tx) {
    s.emit(
        Event::Open {
            target: Target::Score {
                venue: venue.to_string(),
                track: track.to_string(),
                score: score.to_string(),
            },
            thread: None,
        },
        tx,
    );
}

fn ask_to_switch_venue(
    s: &mut Luma,
    venue_id: String,
    venue: String,
    here: String,
    track_id: String,
    score_id: String,
    ordinal: i64,
) {
    s.ask(Confirm {
        title: format!("Switch to {venue}?"),
        body: format!(
            "The window will switch to {venue} and open score #{ordinal} there. {here} stays as you left it."
        ),
        verb: "Switch".into(),
        destructive: false,
        then: Rc::new(move |s, _tx| {
            open_score_in_venue(s, venue_id.clone(), track_id.clone(), score_id.clone())
        }),
    });
}

/// The score opens once the venue's catalogue has landed — see
/// [`super::Tracks::arrival`].
fn open_score_in_venue(s: &mut Luma, venue_id: String, track_id: String, score_id: String) {
    let venues = s.library.venues();
    s.spawn(venues, move |s, venues, tx| {
        let venue = match venues {
            Ok(venues) => venues.into_iter().find(|venue| venue.id == venue_id),
            Err(error) => {
                s.report_failure("Could not switch to that venue", error);
                return;
            }
        };
        let Some(venue) = venue else {
            return;
        };
        s.emit(Event::OpenVenue(venue), tx);
        if let Some(tracks) = page_mut(s).filter(|tracks| tracks.venue_id == venue_id) {
            tracks.arrival = Some((track_id, score_id));
        }
    });
}

/// Read fresh on every selection rather than cached with the row: a score
/// minted in another window is exactly the thing this exists to show.
pub(crate) fn load_track_scores(s: &mut Luma, track_id: &str) {
    let pending = s.library.scores_across_venues(track_id);
    let track_id = track_id.to_string();
    s.spawn(pending, move |s, listing, _tx| {
        let listed = match &listing {
            Ok(summaries) => remember(s, &track_id, summaries),
            Err(_) => None,
        };
        with_scores(s, &track_id, |level, _| {
            level.loaded = true;
            match (listing, listed) {
                (Ok(_), Some(listed)) => {
                    level.rows = listed;
                    level.load_failed = false;
                }
                (Ok(_), None) => {}
                (Err(error), _) => level.listing_failed(error),
            }
        });
    });
}

/// Reads the scores of every track not read yet, one track at a time so a
/// listing someone asks for never waits behind the rest, and each landing
/// starts the next: choosing any track then lists its scores at once.
pub(crate) fn read_ahead(s: &mut Luma) {
    let Some(page) = page(s).filter(|page| !page.reading_ahead) else {
        return;
    };
    let Some(track) = s
        .tracks
        .rows()
        .iter()
        .find(|track| !page.listings.contains_key(&track.id))
        .map(|track| track.id.clone())
    else {
        return;
    };
    if let Some(page) = page_mut(s) {
        page.reading_ahead = true;
    }
    let pending = s.library.scores_across_venues(&track);
    s.spawn(pending, move |s, listing, _tx| {
        if let Some(page) = page_mut(s) {
            page.reading_ahead = false;
        }
        match listing {
            Ok(summaries) => {
                remember(s, &track, &summaries);
                read_ahead(s);
            }
            // Stop rather than ask again at once; the next catalogue load
            // takes it up.
            Err(error) => log::warn!("Could not read ahead the scores of {track}: {error}"),
        }
    });
}

/// Keeps a track's scores for the next time it is chosen.
fn remember(s: &mut Luma, track_id: &str, summaries: &[ScoreSummary]) -> Option<Rc<[ScoreRow]>> {
    let page = page_mut(s)?;
    let listed = rows(summaries, &page.user);
    page.listings.insert(track_id.to_string(), listed.clone());
    Some(listed)
}

pub(crate) fn reload_venue_tracks(s: &mut Luma) {
    let Some(tracks) = page(s) else {
        return;
    };
    let venue = tracks.venue_id().to_owned();
    let generation = tracks.load_generation();
    let tracks = s.library.tracks(&venue);
    s.spawn(tracks, move |s, result, tx| {
        super::tracks_landed(s, &venue, generation, result, tx);
    });
}

pub(crate) fn refresh_score_listing(s: &mut Luma) {
    let selected =
        page(s).and_then(|tracks| tracks.scores.as_ref().map(|scores| scores.track.id.clone()));
    reload_venue_tracks(s);
    if let Some(track) = selected {
        load_track_scores(s, &track);
    }
}

fn with_scores(s: &mut Luma, track_id: &str, edit: impl FnOnce(&mut Scores, &str)) {
    let Some(tracks) = page_mut(s) else {
        return;
    };
    let user = tracks.user.clone();
    if let Some(level) = tracks.scores_of_mut(track_id) {
        edit(level, &user);
    }
}

/// `create_score`, not `ensure_track_in_venue`: the row says *new*, and the
/// idempotent form would silently hand back the score already there.
fn create_listed_score(s: &mut Luma, track_id: &str) {
    let Some(tracks) = page(s) else {
        return;
    };
    let venue_id = tracks.venue_id().to_string();
    let pending = s.library.create_score(track_id, &venue_id, None);
    open_minted_score(s, track_id, pending, "Could not create the score");
}

pub(crate) fn new_score(s: &mut Luma, _tx: &mut Tx) -> bool {
    let Some(track) = super::front_track(s).map(str::to_string) else {
        return false;
    };
    create_listed_score(s, &track);
    true
}

fn duplicate_score(s: &mut Luma, track_id: &str, score_id: &str, title: &str) {
    let pending = s
        .library
        .duplicate_score(score_id, &format!("{title} copy"));
    open_minted_score(s, track_id, pending, "Could not duplicate the score");
}

fn open_minted_score(
    s: &mut Luma,
    track_id: &str,
    pending: impl Future<Output = Result<Score, LibraryError>> + Send + 'static,
    failure: &'static str,
) {
    let track_id = track_id.to_string();
    s.spawn(pending, move |s, created, _tx| {
        if created.is_ok() {
            reload_venue_tracks(s);
        }
        // Sequential on purpose: the listing has to be taken *after* the
        // score exists, or the row about to be opened is not in it yet.
        let listing = s.library.scores_across_venues(&track_id);
        s.spawn(listing, move |s, listing, tx| {
            let open = match (&created, &listing, page(s)) {
                (Ok(score), Ok(summaries), Some(tracks)) => rows(summaries, tracks.user())
                    .iter()
                    .find(|row| row.id == score.id)
                    .map(|row| (row.venue_id.clone(), row.id.clone())),
                _ => None,
            };
            with_scores(s, &track_id, |level, user| match (&created, listing) {
                (Ok(_), Ok(summaries)) => level.rows = rows(&summaries, user),
                (Err(_), _) => {}
                (_, Err(error)) => level.listing_failed(error),
            });
            if let Err(error) = created {
                s.report_failure(failure, error);
            }
            if let Some((venue, score)) = open {
                open_score(s, &venue, &track_id, &score, tx);
            }
        });
    });
}

fn open_score_menu(s: &mut Luma, track_id: &str, menu: ScoreMenu) {
    if let Some(level) = page_mut(s).and_then(|tracks| tracks.scores_of_mut(track_id)) {
        level.menu = Some(menu);
    }
}

fn close_score_menu(s: &mut Luma) -> bool {
    page_mut(s)
        .and_then(|tracks| tracks.scores.as_mut())
        .is_some_and(|level| level.menu.take().is_some())
}

/// The count decides, not a preference: a confirmation on an empty score is a
/// dialog that can only ever be answered one way, and one that is always
/// answered the same way stops being read.
fn request_delete_score(s: &mut Luma, track_id: String, tx: &mut Tx) {
    let Some(menu) = page(s)
        .and_then(|tracks| tracks.scores_of(&track_id))
        .and_then(|level| level.menu.as_ref())
    else {
        return;
    };
    let (score_id, venue_id, ordinal, clips) = (
        menu.score_id.clone(),
        menu.venue_id.clone(),
        menu.ordinal,
        menu.clips,
    );
    close_score_menu(s);
    if clips == 0 {
        delete_score(s, &track_id, &score_id, &venue_id, tx);
        return;
    }
    s.ask(Confirm {
        title: format!("Delete score #{ordinal}?"),
        body: format!(
            "It holds {clips} {}. Deleting archives the document — its history is kept, but it leaves this list.",
            if clips == 1 { "pattern" } else { "patterns" }
        ),
        verb: "Delete score".into(),
        destructive: true,
        then: Rc::new(move |s, tx| delete_score(s, &track_id, &score_id, &venue_id, tx)),
    });
}

/// The score closes *first*, before the seam has answered: a timeline that
/// kept drawing a document that no longer exists for as long as the round
/// trip takes, and then vanished, would be worse.
fn delete_score(s: &mut Luma, track_id: &str, score_id: &str, venue_id: &str, tx: &mut Tx) {
    close_score_menu(s);
    let pending = s.library.delete_score(score_id);
    let doomed = Target::Score {
        venue: venue_id.to_string(),
        track: track_id.to_string(),
        score: score_id.to_string(),
    };
    s.close_where(|target| target != &doomed, tx);
    let track_id = track_id.to_string();
    s.spawn(pending, move |s, deleted, _tx| {
        if let Err(error) = deleted {
            s.report_failure("Could not delete the score", error);
            return;
        }
        // Re-read the venue's track rows together with the track's scores so
        // removing the last score drops the track row, its coverage dot and
        // its score column in the same frame.
        let venue = page(s).map(|tracks| (tracks.venue_id().to_owned(), tracks.load_generation()));
        let tracks = venue.as_ref().map(|(id, _)| s.library.tracks(id));
        let listing = s.library.scores_across_venues(&track_id);
        s.spawn(
            async move {
                let tracks = match tracks {
                    Some(fut) => Some(fut.await),
                    None => None,
                };
                let listing = listing.await;
                (tracks, listing)
            },
            move |s, (tracks, listing), tx| {
                if let (Some((venue_id, generation)), Some(result)) = (venue, tracks) {
                    super::tracks_landed(s, &venue_id, generation, result, tx);
                }
                with_scores(s, &track_id, |level, user| match listing {
                    Ok(summaries) => level.rows = rows(&summaries, user),
                    Err(error) => level.listing_failed(error),
                });
            },
        );
    });
}

/// Only this venue's scores get here:
/// another venue's is not this list's subject.
fn start_score_rename(s: &mut Luma, track_id: &str, score_id: &str) {
    let Some(row) = page(s)
        .and_then(|tracks| tracks.scores_of(track_id))
        .and_then(|level| level.rows.iter().find(|row| row.id == score_id))
    else {
        return;
    };
    let opened_on = row.name.clone().unwrap_or_default();
    let me = library_mut(s);
    me.score_field.set_text(opened_on.clone());
    me.score_field.focus();
    if let Some(level) = me
        .tracks
        .as_mut()
        .and_then(|tracks| tracks.scores_of_mut(track_id))
    {
        level.menu = None;
        level.rename = Some(Rename {
            score_id: score_id.to_string(),
            opened_on,
        });
    }
}

/// `refocus` is set when a key
/// ended it, and the keyboard then goes back to the columns; on a blur, focus
/// has already gone where the person sent it.
fn finish_score_rename(s: &mut Luma, save: bool, refocus: bool, tx: &mut Tx) {
    let taken = page_mut(s).and_then(|tracks| {
        let level = tracks.scores.as_mut()?;
        Some((level.track.id.clone(), level.rename.take()?))
    });
    let Some((track_id, rename)) = taken else {
        return;
    };
    if refocus {
        focus_columns(tx);
    }
    let name = library(s).score_field.text().trim().to_string();
    if !save || name.is_empty() || name == rename.opened_on {
        return;
    }
    let pending = s.library.rename_score(&rename.score_id, &name);
    let score_id = rename.score_id;
    s.spawn(pending, move |s, renamed, _tx| {
        // The listing is read after the write: before it, the old name is
        // still in it.
        let listing = s.library.scores_across_venues(&track_id);
        s.spawn(listing, move |s, listing, tx| {
            if renamed.is_ok() {
                s.emit(
                    Event::ScoreRenamed {
                        score: score_id.clone(),
                        name: name.clone(),
                    },
                    tx,
                );
            }
            with_scores(s, &track_id, |level, user| match (&renamed, listing) {
                (Ok(()), Ok(summaries)) => level.rows = rows(&summaries, user),
                (Err(_), _) => {}
                (_, Err(error)) => level.listing_failed(error),
            });
            if let Err(error) = renamed {
                s.report_failure("Could not rename the score", error);
            }
        });
    });
}

pub(super) fn column(s: &Luma, state: &Tracks) -> El {
    let Some(scores) = &state.scores else {
        return float::empty_row(if state.shown.is_empty() {
            ""
        } else {
            "Select a track to see its scores"
        });
    };
    let venue = state.venue_id();
    let open = s
        .workspace
        .of_mode(Mode::Arrange)
        .map(|slot| slot.target.clone());
    let track = &scores.track;
    let items = scores.items(venue);
    let renaming = scores
        .rename
        .as_ref()
        .map(|rename| rename.score_id.as_str());
    let row_state = |item: Item| {
        let at = items.iter().position(|other| *other == item);
        state.path_state(Column::Scores, at.is_some() && at == scores.cursor)
    };
    // `run` is the row's place under its venue's heading: the stripes count
    // from each heading.
    let draw = |run: usize, row: &ScoreRow| {
        let index = scores
            .rows
            .iter()
            .position(|other| other.id == row.id)
            .unwrap_or_default();
        let here = row.venue_id == venue;
        let target = Target::Score {
            venue: row.venue_id.clone(),
            track: track.id.clone(),
            score: row.id.clone(),
        };
        score_row(
            s,
            row,
            index,
            run,
            row_state(Item::Score(index)),
            here,
            open.as_ref() == Some(&target),
            s.chat_status(&target),
            track,
            here && renaming == Some(row.id.as_str()),
        )
    };
    let here: Vec<&ScoreRow> = scores
        .rows
        .iter()
        .filter(|row| row.venue_id == venue)
        .collect();
    col()
        .key("library/scores-column")
        .w_full()
        .h_full()
        .min_h(0.0)
        .scroll(rune::ScrollSpec::default())
        .child(
            float::section_heading(state.venue_name().to_string())
                .px(ROW_INSET)
                .pt(10.),
        )
        .children(
            scores
                .load_failed
                .then(|| float::empty_row("Could not load the scores")),
        )
        .children(
            (!scores.load_failed && !scores.loaded).then(|| float::empty_row("Loading scores…")),
        )
        .children(here.iter().enumerate().map(|(run, row)| draw(run, row)))
        .children(
            (scores.loaded && here.is_empty())
                .then(|| float::empty_row(format!("No scores in {}", state.venue_name()))),
        )
        .children(
            scores
                .loaded
                .then(|| new_score_row(row_state(Item::New), here.len(), &track.id)),
        )
        .children(elsewhere(&scores.rows, venue).map(|(name, rows)| {
            col()
                .w_full()
                .pt(10.)
                .child(float::section_heading(name).px(ROW_INSET))
                .children(
                    rows.into_iter()
                        .enumerate()
                        .map(|(run, row)| draw(run, row)),
                )
        }))
        .agent_node(
            Role::Card,
            format!("Scores of {}", luma_core::tracks::name(track)),
        )
}

pub(super) fn menu(state: &Tracks) -> Option<El> {
    let level = state.scores.as_ref()?;
    let open = level.menu.as_ref()?;
    let track_id = level.track.id.clone();
    let (rename_track, rename_score) = (track_id.clone(), open.score_id.clone());
    let (copy_track, copy_score, copy_title) =
        (track_id.clone(), open.score_id.clone(), open.title.clone());
    let mut menu = ContextMenu::<Luma>::new("library/score-menu", open.at);
    if open.editable {
        menu = menu.item("Rename", move |s, _tx| {
            start_score_rename(s, &rename_track, &rename_score)
        });
    }
    menu = menu.item("Duplicate", move |s, _tx| {
        close_score_menu(s);
        duplicate_score(s, &copy_track, &copy_score, &copy_title)
    });
    if open.editable {
        menu = menu.separator().destructive("Delete score", move |s, tx| {
            request_delete_score(s, track_id.clone(), tx)
        });
    }
    Some(menu.render(|s, _tx| {
        close_score_menu(s);
    }))
}

/// Every other venue's rows, grouped under the venue's name, in the order the
/// venues first appear — which is newest-created first, so the room with the
/// newest score leads.
pub(crate) fn elsewhere<'a>(
    rows: &'a [ScoreRow],
    venue: &str,
) -> impl Iterator<Item = (String, Vec<&'a ScoreRow>)> + use<'a> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<&ScoreRow>> = HashMap::new();
    for row in rows.iter().filter(|row| row.venue_id != venue) {
        if !groups.contains_key(&row.venue_id) {
            order.push(row.venue_id.clone());
        }
        groups.entry(row.venue_id.clone()).or_default().push(row);
    }
    order.into_iter().filter_map(move |id| {
        let rows = groups.remove(&id)?;
        Some((rows.first()?.venue.clone(), rows))
    })
}

#[allow(clippy::too_many_arguments)]
fn score_row(
    s: &Luma,
    row: &ScoreRow,
    index: usize,
    run: usize,
    lit: Lit,
    here: bool,
    open: bool,
    status: Option<luma_core::agent_links::ChatStatus>,
    track: &TrackBrowserRow,
    renaming: bool,
) -> El {
    let label = format!(
        "#{} · {} · {} patterns · {}{}{}",
        row.ordinal,
        row.author,
        row.clips,
        row.age,
        row.spend,
        if here {
            String::new()
        } else {
            format!(" · {}", row.venue)
        }
    );
    let pressed_track = track.id.clone();
    let mut el_ = column_row(lit, run, format!("library/score-{}", row.id)).px(ROW_INSET);
    if here {
        let menu_track = track.id.clone();
        let (score_id, venue_id, ordinal, clips) =
            (row.id.clone(), row.venue_id.clone(), row.ordinal, row.clips);
        let editable = row.editable;
        let title = row
            .name
            .clone()
            .unwrap_or_else(|| format!("#{}", row.ordinal));
        el_ = el_.on_secondary_press(move |s: &mut Luma, at, _tx| {
            let menu = ScoreMenu {
                at: (at.x, at.y),
                score_id: score_id.clone(),
                ordinal,
                venue_id: venue_id.clone(),
                clips,
                title: title.clone(),
                editable,
            };
            open_score_menu(s, &menu_track, menu);
        });
    }
    el_.on_press_tx(move |s: &mut Luma, tx| {
        focus_columns(tx);
        choose_score_item(s, &pressed_track, Item::Score(index), tx);
    })
    // The handle leads: a score's own name is usually absent and its uuid is
    // unsayable, so `#2` is the only thing two people can both point at.
    .child(
        el().w(28.).child(
            text(format!("#{}", row.ordinal))
                .font(fonts::sans(11., fonts::BOLD))
                .color(glass::ink(if open { 0.95 } else { glass::TEXT_SECONDARY })),
        ),
    )
    .child(
        el().grow(1.0)
            .min_w(0.0)
            .shrink()
            .clip_rounded(0.0)
            .child(if renaming {
                name_field(s, row)
            } else {
                name_label(row, open)
            }),
    )
    .child(
        text(row.detail())
            .font(fonts::sans(11., fonts::REGULAR))
            .color(glass::ink(glass::TEXT_TERTIARY)),
    )
    .children(row.completeness.map(|completeness| {
        super::completeness::gauge(
            super::completeness::Gauge::Score(row.id.clone()),
            completeness,
            &format!("#{}", row.ordinal),
        )
    }))
    .children(status.map(|status| super::status_dot(status, &format!("#{}", row.ordinal))))
    .child(float::check(open))
    .agent_node(Role::Row, label)
}

fn name_label(row: &ScoreRow, open: bool) -> El {
    let name = row.title();
    text(name.clone())
        .font(fonts::sans(12., fonts::REGULAR))
        .color(glass::ink(if open { 0.95 } else { 0.8 }))
        .truncate()
        .agent_node(
            Role::Text,
            format!("Score name #{} = {}", row.ordinal, name),
        )
}

/// Draft mode gives the field Enter and Escape
/// ahead of the list's own keys. Presses inside it stop here, so placing the
/// caret does not open the score and take focus from the field.
fn name_field(s: &Luma, row: &ScoreRow) -> El {
    float::field()
        .key(format!("library/score-name-field-{}", row.id))
        .w_full()
        .on_press(|_: &mut Luma| {})
        .child(
            library(s)
                .score_field
                .view(|s: &mut Luma| &mut library_mut(s).score_field)
                .key("library/score-name")
                .draft(true)
                .on_event(|s: &mut Luma, event, tx| match event {
                    FieldEvent::Submitted => finish_score_rename(s, true, true, tx),
                    FieldEvent::Cancelled => finish_score_rename(s, false, true, tx),
                    FieldEvent::Blurred => finish_score_rename(s, true, false, tx),
                    _ => {}
                })
                .build(),
        )
        .agent_node(Role::Input, format!("Score name #{}", row.ordinal))
}

fn new_score_row(lit: Lit, run: usize, track_id: &str) -> El {
    let track_id = track_id.to_string();
    column_row(lit, run, format!("library/new-score:{track_id}"))
        .px(ROW_INSET)
        .on_press_tx(move |s: &mut Luma, tx| {
            focus_columns(tx);
            choose_score_item(s, &track_id, Item::New, tx)
        })
        .child(
            IconName::Plus
                .el(11.)
                .color(glass::ink(glass::TEXT_TERTIARY)),
        )
        .child(
            el().grow(1.0).child(
                text("New score")
                    .font(fonts::sans(12., fonts::REGULAR))
                    .color(glass::ink(glass::TEXT_SECONDARY)),
            ),
        )
        .agent_node(Role::Button, "New score")
}
