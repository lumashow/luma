//! The score crumb's menu lists the track's scores in other venues too, since
//! "the same track, scored in the warehouse too" is what the operator cannot
//! otherwise find from a timeline.

use std::future::Future;
use std::rc::Rc;

use luma_core::shell::Confirm;
use luma_core::workspace::Target;
use luma_core::{Event, LibraryError, Luma};
use luma_lib::models::scores::{Score, ScoreSummary};
use luma_ui::float::{self, Dismiss, RowState};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::{self, TextInput};
use luma_ui::{fonts, glass};
use rune::{El, Tx, el, text};

const MENU_WIDTH: f32 = 300.;
const TRIGGER: &str = "score-switcher";

pub(crate) struct Switcher {
    open: Option<Menu>,
    name: TextInput,
    arrival: Option<(String, String, String)>,
}

impl Default for Switcher {
    fn default() -> Self {
        Self {
            open: None,
            name: TextInput::search(""),
            arrival: None,
        }
    }
}

struct Menu {
    track: String,
    rows: Option<Result<Vec<ScoreSummary>, ()>>,
    renaming: Option<String>,
}

fn toggle(s: &mut Luma) {
    if dismiss(s) {
        return;
    }
    let Some(editor) = crate::arranged(s) else {
        return;
    };
    let track = editor.track_id.clone();
    let pending = s.library.scores_across_venues(&track);
    crate::arrange(s).switcher.open = Some(Menu {
        track: track.clone(),
        rows: None,
        renaming: None,
    });
    s.spawn(pending, move |s, listing, _| {
        // An answer about another track is a stale one: the menu was closed
        // and reopened over a different score meanwhile.
        let Some(menu) = crate::arrange(s)
            .switcher
            .open
            .as_mut()
            .filter(|menu| menu.track == track)
        else {
            return;
        };
        menu.rows =
            Some(listing.map_err(|error| log::warn!("Could not load the track's scores: {error}")));
    });
}

pub(crate) fn dismiss(s: &mut Luma) -> bool {
    crate::arrange(s).switcher.open.take().is_some()
}

fn open(target: Target, tx: &mut Tx, s: &mut Luma) {
    s.emit(
        Event::Open {
            target,
            thread: None,
        },
        tx,
    );
}

/// Another venue's score is asked about first, since taking it switches the
/// whole window there.
fn switch_to(s: &mut Luma, row: &ScoreSummary, tx: &mut Tx) {
    dismiss(s);
    let Some(editor) = crate::arranged(s) else {
        return;
    };
    let (track, here) = (editor.track_id.clone(), editor.venue_id.clone());
    let venue = row.venue_id.clone().unwrap_or_default();
    let score = row.id.clone();
    if venue == here {
        open(
            Target::Score {
                venue,
                track,
                score,
            },
            tx,
            s,
        );
        return;
    }
    let there = row.venue_name.clone().unwrap_or_default();
    let here_name = s.venues.current_name().unwrap_or_default().to_owned();
    let ordinal = row.ordinal;
    s.ask(Confirm {
        title: format!("Switch to {there}?"),
        body: format!(
            "The window will switch to {there} and open score #{ordinal} there. {here_name} stays as you left it."
        ),
        verb: "Switch".into(),
        destructive: false,
        then: Rc::new(move |s, _| open_in_venue(s, venue.clone(), track.clone(), score.clone())),
    });
}

fn open_in_venue(s: &mut Luma, venue: String, track: String, score: String) {
    let venues = s.library.venues();
    s.spawn(venues, move |s, venues, tx| {
        let found = match venues {
            Ok(venues) => venues.into_iter().find(|listed| listed.id == venue),
            Err(error) => {
                s.report_failure("Could not switch to that venue", error);
                return;
            }
        };
        let Some(found) = found else {
            return;
        };
        crate::arrange(s).switcher.arrival = Some((venue, track, score));
        s.emit(Event::OpenVenue(found), tx);
    });
}

pub(crate) fn arrived(s: &mut Luma, venue: &str, tx: &mut Tx) {
    let switcher = &mut crate::arrange(s).switcher;
    if switcher
        .arrival
        .as_ref()
        .is_none_or(|(waiting, ..)| waiting != venue)
    {
        return;
    }
    let Some((venue, track, score)) = switcher.arrival.take() else {
        return;
    };
    open(
        Target::Score {
            venue,
            track,
            score,
        },
        tx,
        s,
    );
}

fn rename(s: &mut Luma) {
    let Some(editor) = crate::arranged(s) else {
        return;
    };
    let (score, name) = (
        editor.score.id.clone(),
        editor.score.name.clone().unwrap_or_default(),
    );
    let switcher = &mut crate::arrange(s).switcher;
    let Some(menu) = switcher.open.as_mut() else {
        return;
    };
    menu.renaming = Some(score);
    switcher.name.set_text(name);
    switcher.name.focus();
}

fn commit_rename(s: &mut Luma) {
    let name = crate::arrange_ref(s)
        .switcher
        .name
        .text()
        .trim()
        .to_string();
    let Some(score) = crate::arrange(s)
        .switcher
        .open
        .take()
        .and_then(|menu| menu.renaming)
    else {
        return;
    };
    crate::arrange(s).switcher.name.blur();
    if name.is_empty() {
        return;
    }
    let pending = s.library.rename_score(&score, &name);
    s.spawn(pending, move |s, result, tx| match result {
        Ok(()) => s.emit(Event::ScoreRenamed { score, name }, tx),
        Err(error) => s.report_failure("Could not rename the score", error),
    });
}

fn new_score(s: &mut Luma) {
    dismiss(s);
    let Some(editor) = crate::arranged(s) else {
        return;
    };
    let (venue, track) = (editor.venue_id.clone(), editor.track_id.clone());
    let pending = s.library.create_score(&track, &venue, None);
    open_minted(s, venue, track, pending, "Could not create the score");
}

fn duplicate(s: &mut Luma) {
    dismiss(s);
    let Some(editor) = crate::arranged(s) else {
        return;
    };
    let (venue, track) = (editor.venue_id.clone(), editor.track_id.clone());
    let pending = s
        .library
        .duplicate_score(&editor.score.id, &format!("{} copy", editor.score_title()));
    open_minted(s, venue, track, pending, "Could not duplicate the score");
}

/// Opens the score `pending` mints once it exists. The listings are told
/// first: the track list re-reads its scores on `DocumentsChanged`, and a copy
/// it has not read is a row it cannot show.
pub(crate) fn open_minted(
    s: &mut Luma,
    venue: String,
    track: String,
    pending: impl Future<Output = Result<Score, LibraryError>> + Send + 'static,
    failure: &'static str,
) {
    s.spawn(pending, move |s, created, tx| match created {
        Ok(score) => {
            s.emit(Event::DocumentsChanged, tx);
            s.emit(
                Event::Open {
                    target: Target::Score {
                        venue,
                        track,
                        score: score.id,
                    },
                    thread: None,
                },
                tx,
            );
        }
        Err(error) => s.report_failure(failure, error),
    });
}

fn crumb_label(words: String, ink: f32) -> El {
    text(words)
        .font(fonts::sans(13., fonts::MEDIUM))
        .color(glass::ink(ink))
        .truncate()
}

/// Which of the track's scores is up, in the Arrange toolbar: the track is
/// its tab.
pub(crate) fn trigger(s: &Luma, editor: &crate::editor::Editor) -> El {
    let open = crate::arrange_ref(s).switcher.open.as_ref();
    let shown = editor.score_title();
    float::nav_row(RowState::of(open.is_some(), false), TRIGGER)
        .shrink()
        .min_w(0.)
        .max_w(320.)
        .gap(4.)
        .on_press(toggle)
        .child(crumb_label(shown.clone(), 0.95).agent_node(Role::Text, shown))
        .child(luma_ui::icons::icon(IconName::ChevronDown, 12.).color(glass::ink(0.5)))
        .agent_node(
            Role::Button,
            format!(
                "{} · {}",
                s.tracks.name(&editor.track_id).unwrap_or_default(),
                editor.score_label()
            ),
        )
}

/// Mounted from the page rather than the trigger, which is built more than
/// once a frame.
pub(crate) fn mount(s: &Luma) {
    if let Some(menu) = crate::arrange_ref(s).switcher.open.as_ref() {
        float::mount(float::anchored_below(
            "score-switcher-menu",
            TRIGGER,
            Dismiss::on_press_out(|s: &mut Luma, _| {
                dismiss(s);
            }),
            card(s, menu),
        ));
    }
}

fn card(s: &Luma, menu: &Menu) -> El {
    let Some(editor) = crate::arranged(s) else {
        return el();
    };
    let here = editor.venue_id.clone();
    let open = editor.score.id.clone();
    let renaming = menu.renaming.clone();
    let user = s.library.user_id();
    let row = |row: &ScoreSummary, elsewhere: bool| {
        if renaming.as_deref() == Some(row.id.as_str()) {
            let field = crate::arrange_ref(s)
                .switcher
                .name
                .view(|s: &mut Luma| &mut crate::arrange(s).switcher.name)
                .key("score-switcher-name")
                .on_event(|s: &mut Luma, event, _| match event {
                    text_input::Event::Submitted => commit_rename(s),
                    text_input::Event::Cancelled => {
                        if let Some(menu) = crate::arrange(s).switcher.open.as_mut() {
                            menu.renaming = None;
                        }
                    }
                    _ => {}
                })
                .build()
                .label("Score name");
            return el()
                .px(float::ROW_INSET)
                .py(2.)
                .child(field)
                .agent_node(Role::Input, format!("Score name #{}", row.ordinal));
        }
        // Most scores are unnamed, and then the owner is the row's word.
        let name = row
            .name
            .clone()
            .unwrap_or_else(|| match row.uid.as_deref() {
                Some(uid) if Some(uid) == user.as_deref() => "You".to_owned(),
                uid => uid.unwrap_or_default().chars().take(6).collect(),
            });
        let venue_name = row.venue_name.clone().unwrap_or_default();
        let label = if elsewhere {
            format!("#{} {} · {}", row.ordinal, name, venue_name)
        } else {
            format!("#{} {}", row.ordinal, name)
        };
        let listed = row.clone();
        float::menu_row(RowState::Rest, format!("score-switcher:{}", row.id))
            .child(
                text(format!("#{}", row.ordinal))
                    .font(fonts::sans(13., fonts::REGULAR))
                    .color(glass::ink(0.6)),
            )
            .child(
                el().grow(1.)
                    .shrink()
                    .min_w(0.)
                    .child(float::row_label(name)),
            )
            .child(float::check(open == row.id))
            .on_press_tx(move |s: &mut Luma, tx| switch_to(s, &listed, tx))
            .agent_node(Role::Row, label)
    };
    let mut card = float::popover_card().w(MENU_WIDTH);
    match &menu.rows {
        None => card = card.child(float::empty_row("Loading scores…")),
        Some(Err(())) => card = card.child(float::empty_row("Could not load the scores")),
        Some(Ok(rows)) => {
            let venue_name = rows
                .iter()
                .find(|listed| listed.venue_id.as_deref() == Some(here.as_str()))
                .and_then(|listed| listed.venue_name.clone())
                .unwrap_or_default();
            card = card.child(float::section_heading(venue_name));
            for listed in rows
                .iter()
                .filter(|listed| listed.venue_id.as_deref() == Some(here.as_str()))
            {
                card = card.child(row(listed, false));
            }
            card = card.child(act(
                "score-switcher-new",
                "New score",
                Some(IconName::Plus),
                new_score,
            ));
            let mut venues: Vec<(String, Vec<&ScoreSummary>)> = Vec::new();
            for listed in rows
                .iter()
                .filter(|listed| listed.venue_id.as_deref() != Some(here.as_str()))
            {
                let venue = listed.venue_name.clone().unwrap_or_default();
                match venues.iter_mut().find(|(name, _)| *name == venue) {
                    Some((_, scores)) => scores.push(listed),
                    None => venues.push((venue, vec![listed])),
                }
            }
            for (venue, listed) in venues {
                card = card.child(rule()).child(float::section_heading(venue));
                for listed in listed {
                    card = card.child(row(listed, true));
                }
            }
        }
    }
    card = card.child(rule());
    if editor.score.editable {
        card = card.child(act("score-switcher-rename", "Rename", None, rename));
    }
    card.child(act(
        "score-switcher-duplicate",
        "Duplicate",
        None,
        duplicate,
    ))
    .agent_node(Role::Card, "Scores menu")
}

fn act(key: &'static str, label: &'static str, icon: Option<IconName>, run: fn(&mut Luma)) -> El {
    let mut row = float::menu_row(RowState::Rest, key).on_press(run);
    if let Some(icon) = icon {
        row = row.child(icon.el(11.).color(glass::ink(glass::TEXT_TERTIARY)));
    }
    row.child(el().grow(1.).child(float::row_label(label)))
        .agent_node(Role::Row, label)
}

fn rule() -> El {
    el().my(4.).h(1.).w_full().fill(glass::inner_rule())
}
