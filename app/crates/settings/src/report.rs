//! The "Report a problem" dialog: what happened, in the person's words, and
//! the app's recent log if they leave it in. The log is shown as it is sent,
//! and nothing is sent before they press Send.

use luma_core::Luma;
use luma_core::keymap::context;
use luma_core::library::LibraryError;
use luma_core::shell::AreaOverlay;
use luma_ui::dialog::morph::{self, MorphSize};
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::{self, TextInput};
use luma_ui::{float, fonts, glass};
use rune::{Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::{me, me_mut};

const WIDTH: f32 = 560.;
const HEIGHT: f32 = 480.;
const SENT_HEIGHT: f32 = 150.;
const NOTE_LINES: f32 = 4.;
const PLACEHOLDER: &str = "What happened, and what did you expect?";

/// The log the report would carry.
enum Details {
    Reading,
    Read(String),
    /// It could not be read. The report goes without it.
    Missing,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Writing,
    /// The last Send did not get through; the words are still there.
    NotSent,
    Sending,
    Sent,
}

pub(crate) struct Report {
    details: Details,
    include: bool,
    phase: Phase,
}

impl Report {
    /// What Send sends beside the note.
    fn enclosed(&self) -> Option<&str> {
        match &self.details {
            Details::Read(details) if self.include => Some(details),
            _ => None,
        }
    }
}

pub(crate) fn note_field() -> TextInput {
    TextInput::note(PLACEHOLDER, NOTE_LINES * text_input::LINE_HEIGHT)
}

pub(crate) fn watch_drafts(s: &mut Luma) {
    let drafts = s.library.problem_drafts();
    s.watch(drafts, |s, note, _| me_mut(s).report_draft = Some(note));
}

/// A draft waits while a dialog is up, a report being written included.
pub(crate) fn on_frame(s: &mut Luma) -> bool {
    if s.shell.overlay.is_some() {
        return false;
    }
    let Some(note) = me_mut(s).report_draft.take() else {
        return false;
    };
    open(s, &note);
    true
}

/// `note` is what the field starts with.
pub(crate) fn open(s: &mut Luma, note: &str) {
    let settings = me_mut(s);
    settings.report = Some(Report {
        details: Details::Reading,
        include: true,
        phase: Phase::Writing,
    });
    settings.report_note.set_text(note);
    settings.report_note.focus();
    s.open_overlay(AreaOverlay {
        context: context::REPORT,
        view,
        dismiss: Some(close),
    });
    let reading = s.library.report_details();
    s.spawn(reading, |s, read, _| {
        let Some(report) = me_mut(s).report.as_mut() else {
            return;
        };
        report.details = match read {
            Ok(details) => Details::Read(details),
            Err(error) => {
                log::warn!("Could not read the log for a report: {error}");
                Details::Missing
            }
        };
    });
}

/// Closing while a report is on its way lets it arrive.
fn close(s: &mut Luma, _: &mut Tx) {
    let settings = me_mut(s);
    settings.report = None;
    settings.report_note.blur();
    s.shell.overlay = None;
}

fn send(s: &mut Luma, _: &mut Tx) {
    let settings = me_mut(s);
    let note = settings.report_note.text().trim().to_owned();
    let Some(report) = settings.report.as_mut() else {
        return;
    };
    if note.is_empty() || !matches!(report.phase, Phase::Writing | Phase::NotSent) {
        return;
    }
    report.phase = Phase::Sending;
    let details = report.enclosed().map(str::to_owned);
    let sending = s.library.report_problem(note, details);
    s.spawn(sending, |s, sent: Result<(), LibraryError>, _| {
        if let Err(error) = &sent {
            log::warn!("Could not send a report: {error}");
        }
        if let Some(report) = me_mut(s).report.as_mut() {
            report.phase = if sent.is_ok() {
                Phase::Sent
            } else {
                Phase::NotSent
            };
        }
    });
}

fn words(content: &str, size: f32, alpha: f32) -> El {
    text(content.to_owned())
        .wrap()
        .font(fonts::sans(size, fonts::REGULAR))
        .color(glass::ink(alpha))
        .agent_node(Role::Text, content.to_owned())
}

fn view(s: &Luma, _: &mut Cx<Luma>) -> El {
    let settings = me(s);
    let Some(report) = &settings.report else {
        return el();
    };
    let sent = report.phase == Phase::Sent;
    let body = if sent {
        col()
            .grow(1.)
            .justify_between()
            .child(words(
                "Sent. Thank you. If we have a question, we will write to the address you sign in with.",
                13.,
                0.8,
            ))
            .child(
                row().justify_end().child(
                    float::btn_primary("Close")
                        .key("settings/report-close")
                        .on_press_tx(close)
                        .agent_node(Role::Button, "Close"),
                ),
            )
    } else {
        writing(report, &settings.report_note)
    };
    morph::fixed_card(
        "Report a problem dialog",
        MorphSize::new(WIDTH, if sent { SENT_HEIGHT } else { HEIGHT }),
        col()
            .w_full()
            .h_full()
            .padding(20.)
            .gap(14.)
            .child(words("Report a problem", 15., 0.95))
            .child(body),
    )
}

fn writing(report: &Report, note: &TextInput) -> El {
    let said = note.text();
    let field = luma_ui::field()
        .h(NOTE_LINES * text_input::LINE_HEIGHT + 20.)
        .items_start()
        .py(10.)
        .child(
            el().grow(1.).min_w(0.).child(
                note.view(|s: &mut Luma| &mut me_mut(s).report_note)
                    .key("settings/report-note")
                    .on_event(|s: &mut Luma, event, tx| match event {
                        text_input::Event::Submitted => send(s, tx),
                        text_input::Event::Cancelled => close(s, tx),
                        _ => {}
                    })
                    .build(),
            ),
        )
        .agent_node(
            Role::Input,
            if said.is_empty() { PLACEHOLDER } else { said }.to_owned(),
        );
    let include = row()
        .key("settings/report-include")
        .items_center()
        .gap(8.)
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut Luma| {
            if let Some(report) = me_mut(s).report.as_mut() {
                report.include = !report.include;
            }
        })
        .child(float::checkbox(report.include))
        .child(
            text("Include the recent log")
                .font(fonts::sans(13., fonts::REGULAR))
                .color(glass::ink(0.9)),
        )
        .agent_node(Role::Checkbox, "Include the recent log")
        .agent_focused(report.include);
    let sending = report.phase == Phase::Sending;
    let ready = !said.trim().is_empty() && !sending;
    let label = if sending { "Sending…" } else { "Send" };
    let mut button = float::btn_primary(label)
        .key("settings/report-send")
        .agent_node(Role::Button, label)
        .agent_disabled(!ready);
    button = if ready {
        button.on_press_tx(send)
    } else {
        button.opacity(float::INERT_OPACITY)
    };
    col()
        .grow(1.)
        .min_h(0.)
        .gap(12.)
        .child(field)
        .child(include)
        .child(enclosure(report))
        .child(luma_ui::caption(
            "Goes to the people who make Luma, with your account. The log can name your tracks and files.",
        ))
        .children(
            (report.phase == Phase::NotSent).then(|| {
                luma_ui::notice::line("The report was not sent. Check your connection and try again.")
            }),
        )
        .child(
            row()
                .justify_end()
                .gap(8.)
                .child(
                    float::btn("Cancel", "settings/report-cancel")
                        .on_press_tx(close)
                        .agent_node(Role::Button, "Cancel"),
                )
                .child(button),
        )
}

/// The log as it would be sent, or why there is none.
fn enclosure(report: &Report) -> El {
    let shown = match &report.details {
        Details::Reading => "Reading the log…",
        Details::Missing => "The log could not be read, so the report goes without it.",
        Details::Read(_) if !report.include => "The report goes without the log.",
        Details::Read(details) => details,
    };
    col()
        .key("settings/report-log")
        .grow(1.)
        .min_h(0.)
        .w_full()
        .padding(10.)
        .radius(8.)
        .fill(glass::wash(glass::WASH_SUBTLE))
        .scroll(ScrollSpec::default())
        .child(
            text(shown.to_owned())
                .wrap()
                .w_full()
                .font(fonts::mono(11., fonts::REGULAR))
                .color(glass::ink(0.6)),
        )
}
