//! "Contribute to fixture library": the author picks a `fixture.json`, reads
//! both files as they would be published, and agrees before anything is sent.

use std::path::PathBuf;

use luma_core::Luma;
use luma_lib::fixtures::contribute::{self, Sources};
use luma_ui::dialog::{self, ScrimDismiss};
use luma_ui::float;
use luma_ui::ladder;
use luma_ui::node::{AgentNode as _, NodeFlags, Role};
use rune::machine::Effects;
use rune::{Cx, El, FileDialogOptions, ScrollSpec, Tx, col, el, row, text};

use super::page::{page, page_mut};

#[derive(Debug, Default, PartialEq)]
pub(crate) enum State {
    #[default]
    Closed,
    Review {
        sources: Sources,
        agreed: bool,
    },
    Sending,
    /// The pull request's address, or why there is none.
    Done(Result<String, String>),
}

pub(crate) enum Event {
    /// The chosen files were read, or refused.
    Read(Result<Sources, String>),
    Agree,
    Publish,
    Close,
    Answered(Result<String, String>),
    SignedOut,
}

/// The one effect is sending the sources it returns, and they leave only from
/// a review the person agreed to. Only signing out can dismiss a pending
/// request, since the answer tells us whether publication succeeded.
pub(crate) fn step(state: &mut State, event: Event) -> Effects<Sources> {
    let next = match (std::mem::take(state), event) {
        (_, Event::SignedOut) => State::Closed,
        (State::Closed, Event::Read(Ok(sources))) => State::Review {
            sources,
            agreed: false,
        },
        (State::Closed, Event::Read(Err(why))) => State::Done(Err(why)),
        (State::Review { sources, agreed }, Event::Agree) => State::Review {
            sources,
            agreed: !agreed,
        },
        (
            State::Review {
                sources,
                agreed: true,
            },
            Event::Publish,
        ) => {
            *state = State::Sending;
            return Effects::one(sources);
        }
        (State::Sending, Event::Answered(answer)) => State::Done(answer),
        (State::Sending, _) => State::Sending,
        (_, Event::Close) => State::Closed,
        (held, _) => held,
    };
    *state = next;
    Effects::none()
}

/// Whoever signs in next sees nothing of this: the dialog closes, and a picker,
/// read or answer still on its way finds the count moved and is dropped.
pub(super) fn signed_out(s: &mut Luma) {
    page_mut(s).sign_outs += 1;
    dispatch(s, Event::SignedOut);
}

fn dispatch(s: &mut Luma, event: Event) {
    let asked = page(s).sign_outs;
    for sources in step(&mut page_mut(s).contribute, event) {
        let pending = s.library.contribute_fixture(sources);
        s.spawn(pending, move |s, answer, _| {
            let answer = answer.map_err(|error| {
                error
                    .command()
                    .map_or_else(|| error.to_string(), ToString::to_string)
            });
            if page(s).sign_outs == asked {
                dispatch(s, Event::Answered(answer));
            }
        });
    }
}

pub(super) fn pick(s: &mut Luma, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: "Choose fixture.json (model.py beside it)".into(),
        filters: vec![("fixture.json".into(), vec!["json".into()])],
        ..FileDialogOptions::default()
    };
    let asked = page(s).sign_outs;
    tx.open_file(options, move |s: &mut Luma, chosen, tx| match chosen {
        _ if page(s).sign_outs != asked => {}
        Ok(Some(path)) => {
            // The review takes the chooser's place; a cancelled picker
            // leaves the chooser up.
            super::page::escape(s, tx);
            read(s, path);
        }
        Ok(None) => {}
        Err(error) => s.report_failure("Could not open the file picker", error),
    });
}

fn read(s: &mut Luma, path: PathBuf) {
    let tokio = s.library.tokio();
    let asked = page(s).sign_outs;
    s.spawn(
        async move { tokio.spawn_blocking(move || contribute::read(&path)).await },
        move |s, read, _| {
            let read = read.unwrap_or_else(|error| Err(error.to_string()));
            if page(s).sign_outs == asked {
                dispatch(s, Event::Read(read));
            }
        },
    );
}

const WARNING: &str = "Publishing puts these two files on GitHub for anyone to see, at once and \
                       before any review. You release them under CC0 1.0: anyone may use them \
                       for any purpose. Nothing else from this computer is published.";
const CONSENT: &str = "Make both files public now and release them under CC0 1.0";

fn words(s: impl Into<String>, alpha: f32) -> El {
    let s = s.into();
    text(s.clone())
        .wrap()
        .font(luma_ui::fonts::sans(12.0, luma_ui::fonts::REGULAR))
        .color(ladder::foreground_alpha(alpha))
        .agent_node(Role::Text, s)
}

/// One file's whole text.
fn file(name: &'static str, contents: &str) -> El {
    col()
        .grow(1.0)
        .min_h(0.0)
        .gap(4.0)
        .child(float::label(name))
        .child(
            float::viewport()
                .key(name)
                .scroll(ScrollSpec::default())
                .fill(luma_ui::glass::ink(0.04))
                .radius(8.0)
                .child(
                    // A long token wraps and bidi controls reorder nothing, so
                    // what is read is what is sent.
                    text(contents.to_owned())
                        .wrap_anywhere()
                        .text_byte_order(true)
                        .selectable(true)
                        .font(luma_ui::fonts::mono(11.0, luma_ui::fonts::REGULAR))
                        .color(ladder::foreground())
                        .padding(8.0),
                )
                .agent_node(Role::Card, name),
        )
}

pub(super) fn dialog(s: &Luma, cx: &mut Cx<Luma>) -> Option<El> {
    let state = &page(s).contribute;
    if *state == State::Closed {
        return None;
    }
    let close = |label: &'static str| {
        float::btn(label, "contribute-close").on_press(|s: &mut Luma| dispatch(s, Event::Close))
    };
    let mut content = col().grow(1.0).min_h(0.0).padding(16.0).gap(12.0);
    let mut actions = float::footer_band().child(el().grow(1.0));
    match state {
        State::Closed => {}
        State::Review { sources, agreed } => {
            content = content
                .child(words(WARNING, 0.72))
                .child(file("fixture.json", &sources.fixture))
                .child(file("model.py", &sources.model))
                .child(
                    row()
                        .key("contribute-agree")
                        .items_center()
                        .gap(8.0)
                        .cursor(rune::Cursor::Pointer)
                        .on_press(|s: &mut Luma| dispatch(s, Event::Agree))
                        .child(float::checkbox(*agreed))
                        .child(words(CONSENT, 1.0))
                        .agent_node_with(Role::Toggle, CONSENT, NodeFlags::focused(*agreed)),
                );
            let publish = float::btn_primary("Publish to GitHub").key("contribute-publish");
            actions = actions.child(close("Cancel")).child(if *agreed {
                publish.on_press(|s: &mut Luma| dispatch(s, Event::Publish))
            } else {
                publish.opacity(float::INERT_OPACITY)
            });
        }
        State::Sending => content = content.child(words("Publishing…", 0.72)),
        State::Done(answer) => {
            let said = match answer {
                Ok(url) => format!("Published for review: {url}"),
                Err(why) => why.clone(),
            };
            content = content.child(words(said, 1.0).selectable(true));
            actions = actions.child(close("Close"));
        }
    }
    let body = col()
        .w_full()
        .h_full()
        .child(float::header_band().child(words("Contribute to fixture library", 1.0)))
        .child(content)
        .child(actions);
    // No larger than the window leaves room for, so the actions are never
    // clipped off; the two files take what is left.
    let (width, height) = cx.window_size();
    let size = dialog::morph::MorphSize {
        width: (width - 2.0 * dialog::VIEWPORT_GUTTER).min(680.0),
        height: (height - dialog::TITLEBAR_CLEARANCE - dialog::VIEWPORT_GUTTER).min(600.0),
    };
    Some(
        dialog::Host::<Luma> {
            key: "stage-contribute".into(),
            viewport: (width, height),
            label: "Contribute fixture dialog".into(),
            scrim_dismiss: ScrimDismiss::enabled(|s: &mut Luma, _| dispatch(s, Event::Close)),
        }
        .render(dialog::morph::fixed_card(
            "Contribute fixture card",
            size,
            body,
        )),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources() -> Sources {
        Sources {
            fixture: "{}".into(),
            model: "pass".into(),
        }
    }

    fn review() -> State {
        let mut state = State::Closed;
        step(&mut state, Event::Read(Ok(sources())));
        state
    }

    fn sent(state: &mut State, event: Event) -> Vec<Sources> {
        step(state, event).into_iter().collect()
    }

    #[test]
    fn nothing_is_sent_without_consent() {
        let mut state = review();
        assert!(sent(&mut state, Event::Publish).is_empty());
        // Consent given and taken back is no consent.
        step(&mut state, Event::Agree);
        step(&mut state, Event::Agree);
        assert!(sent(&mut state, Event::Publish).is_empty());
        // Declined after agreeing: the next review starts unagreed.
        step(&mut state, Event::Agree);
        step(&mut state, Event::Close);
        assert_eq!(state, State::Closed);
        step(&mut state, Event::Read(Ok(sources())));
        assert!(sent(&mut state, Event::Publish).is_empty());
    }

    #[test]
    fn consent_sends_the_reviewed_texts_once_and_waits_for_the_answer() {
        let mut state = review();
        step(&mut state, Event::Agree);
        assert_eq!(sent(&mut state, Event::Publish), [sources()]);
        for event in [Event::Publish, Event::Close, Event::Read(Ok(sources()))] {
            assert!(sent(&mut state, event).is_empty());
            assert_eq!(state, State::Sending);
        }
        step(&mut state, Event::Answered(Ok("https://pull".into())));
        assert_eq!(state, State::Done(Ok("https://pull".into())));
        step(&mut state, Event::Close);
        assert_eq!(state, State::Closed);
    }

    #[test]
    fn signing_out_drops_every_phase() {
        let done = State::Done(Ok("https://pull".into()));
        let agreed = State::Review {
            sources: sources(),
            agreed: true,
        };
        for mut state in [State::Closed, review(), agreed, State::Sending, done] {
            assert!(sent(&mut state, Event::SignedOut).is_empty());
            assert_eq!(state, State::Closed);
        }
    }
}
