//! Not a condition of entry: either question can be left open, and with
//! nothing taken the page's one capsule is Skip. The server's row is the
//! record, and it records a skip too, so nobody is asked twice.
//!
//! An account that was signed in before the page existed is not interrupted.

use luma_core::Luma;
use luma_lib::dispatch::handlers::auth::ProfileBackground;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::TextInput;
use luma_ui::{Enabled, fonts, ladder, pill};
use rune::{Cx, El, col, el, row, text};

use crate::{door, me, me_mut};

pub(crate) const PENDING: &str = "about_you_pending";

const TITLE: &str = "About you";
const TITLE_SIZE: f32 = 28.0;
/// The lead promises nothing the app does not do.
const LEAD: &str = "This helps us understand who uses Luma and make it better for people like you.";

const REFUSED: &str = "Could not record that. Check your connection and try again.";

const OTHER: &str = "other";
const OTHER_PROMPT: &str = "What do you do?";
/// How much of its own word the server keeps.
const OTHER_LIMIT: usize = 80;

struct Question {
    asks: &'static str,
    many: bool,
    /// The words are the ones
    /// `supabase/migrations/20261113120000_provenance.sql` accepts.
    answers: &'static [(&'static str, &'static str)],
}

/// What the person does first, because how much of it they have done only
/// means something next to that.
const QUESTIONS: [Question; 2] = [
    Question {
        asks: "What describes you? Pick any that fit.",
        many: true,
        answers: &[
            ("lighting_designer", "Lighting designer"),
            ("dj", "DJ"),
            ("musician", "Musician"),
            ("venue_tech", "Venue tech"),
            ("hobbyist", "Hobbyist"),
            (OTHER, "Other"),
        ],
    },
    Question {
        asks: "How often have you programmed lights?",
        many: false,
        answers: &[
            ("none", "Never"),
            ("some", "A few times"),
            ("regular", "Often"),
            ("professional", "It's my job"),
        ],
    },
];

pub(crate) struct AboutYou {
    chosen: [Vec<&'static str>; 2],
    other: TextInput,
    busy: bool,
    error: Option<&'static str>,
    /// The account has just signed in, so its library is still on its way
    /// down and the venue waits for it.
    after_sign_in: bool,
}

impl AboutYou {
    fn answered(&self) -> bool {
        self.chosen.iter().any(|taken| !taken.is_empty())
    }

    fn toggle(&mut self, index: usize, word: &'static str) {
        let taken = &mut self.chosen[index];
        if let Some(held) = taken.iter().position(|&held| held == word) {
            taken.remove(held);
        } else {
            if !QUESTIONS[index].many {
                taken.clear();
            }
            taken.push(word);
        }
    }

    fn background(&self) -> ProfileBackground {
        let other = self.other.text().trim();
        ProfileBackground {
            roles: self.chosen[0].iter().map(|&word| word.to_owned()).collect(),
            role_other: (self.chosen[0].contains(&OTHER) && !other.is_empty())
                .then(|| other.chars().take(OTHER_LIMIT).collect()),
            experience: self.chosen[1].first().map(|&word| word.to_owned()),
        }
    }
}

pub(crate) fn note_owed(s: &mut Luma) {
    let key = s.account_key(PENDING);
    let asked = s.library.about_you_asked();
    s.spawn(asked, move |s, asked, _| {
        if !matches!(asked, Ok(false)) {
            return;
        }
        let marked = s.library.set_session_item(&key, "1");
        s.spawn(marked, |_, result, _| {
            if let Err(error) = result {
                log::warn!("could not mark the profile questions as owed: {error}");
            }
        });
    });
}

pub(crate) fn show(s: &mut Luma, after_sign_in: bool) {
    let door = &mut me_mut(s).door;
    door.restoring_venue = false;
    door.about_you = Some(AboutYou {
        chosen: [Vec::new(), Vec::new()],
        other: TextInput::search(OTHER_PROMPT),
        busy: false,
        error: None,
        after_sign_in,
    });
}

fn leave(s: &mut Luma) {
    let Some(state) = me_mut(s).door.about_you.take() else {
        return;
    };
    let clear = s.library.remove_session_item(&s.account_key(PENDING));
    s.spawn(clear, |_, result, _| {
        if let Err(error) = result {
            log::warn!("could not clear the owed profile questions: {error}");
        }
    });
    if state.after_sign_in {
        door::restore_venue_once_synced(s);
    } else {
        door::restore_venue(s);
    }
    door::derive_gate(s);
}

/// A skip that cannot be recorded still lets the account in: the page is not
/// a condition of entry, and the server is asked again at the next launch.
fn answer(s: &mut Luma, skip: bool) {
    let Some(state) = me_mut(s).door.about_you.as_mut() else {
        return;
    };
    if state.busy {
        return;
    }
    state.busy = true;
    state.error = None;
    let background = if skip {
        ProfileBackground::default()
    } else {
        state.background()
    };
    // Whose answer this is: a sign-out raises the gate, and the next
    // account's page must not be closed by this one's.
    let generation = me(s).door.generation;
    let pending = s.library.answer_about_you(background);
    s.spawn(pending, move |s, result, _| {
        if me(s).door.generation != generation || me(s).door.about_you.is_none() {
            return;
        }
        match result {
            Ok(()) => leave(s),
            Err(error) => {
                log::warn!("could not record the profile answers: {error}");
                if skip {
                    return leave(s);
                }
                if let Some(state) = me_mut(s).door.about_you.as_mut() {
                    state.busy = false;
                    state.error = Some(REFUSED);
                }
            }
        }
    });
}

fn other_field(s: &mut Luma) -> &mut TextInput {
    let me = me_mut(s);
    match me.door.about_you.is_some() {
        true => &mut me.door.about_you.as_mut().unwrap().other,
        false => &mut me.scratch,
    }
}

/// Everything is the gate's capsule width, so the page is one column.
pub(crate) fn screen(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let Some(state) = me(s).door.about_you.as_ref() else {
        return el();
    };
    let answered = state.answered();
    let names_other = state.chosen[0].contains(&OTHER);
    let mut questions = col().w(pill::WIDTH).gap(26.0);
    for (index, question) in QUESTIONS.iter().enumerate() {
        let mut choices = row().flex_wrap().gap(8.0);
        for &(word, label) in question.answers {
            choices = choices.child(
                pill::choice(label, state.chosen[index].contains(&word))
                    .key(format!("about-you-{word}"))
                    .focusable(true)
                    .on_press(move |s: &mut Luma| {
                        if let Some(state) = me_mut(s).door.about_you.as_mut() {
                            state.toggle(index, word);
                        }
                    })
                    .agent_node(Role::Toggle, label),
            );
        }
        let mut column = col()
            .w_full()
            .gap(12.0)
            .child(
                text(question.asks)
                    .font(fonts::sans(14.5, fonts::MEDIUM))
                    .color(ladder::foreground())
                    .agent_node(Role::Text, question.asks),
            )
            .child(choices);
        if index == 0 && names_other {
            let label = if state.other.is_empty() {
                OTHER_PROMPT.to_string()
            } else {
                state.other.text().to_owned()
            };
            column = column.child(
                pill::field()
                    .child(
                        el().grow(1.0)
                            .min_w(0.0)
                            .child(state.other.view(other_field).key("about-you-other").build()),
                    )
                    .agent_node(Role::Input, label)
                    .agent_focused(state.other.is_focused()),
            );
        }
        questions = questions.child(column);
    }
    let way_off = if answered {
        let label = if state.busy { "Saving…" } else { "Continue" };
        pill::primary(label, Enabled::from(!state.busy))
            .key("about-you-leave")
            .map(|el| el.focusable(true))
            .on_press(move |s: &mut Luma| answer(s, false))
            .agent_node(Role::Button, "Continue")
            .agent_disabled(state.busy)
            .el()
    } else {
        pill::secondary("Skip")
            .key("about-you-leave")
            .focusable(true)
            .on_press(move |s: &mut Luma| answer(s, true))
            .agent_node(Role::Button, "Skip")
            .agent_disabled(state.busy)
    };
    let mut actions = col().items_center().gap(pill::GAP);
    if let Some(error) = state.error {
        actions = actions.child(luma_ui::notice::line(error));
    }
    col()
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .py(pill::HEAD_GAP)
        .items_center()
        .justify_center()
        .gap(pill::HEAD_GAP)
        .child(
            col()
                .w(pill::WIDTH)
                .gap(10.0)
                .child(
                    text(TITLE)
                        .font(fonts::sans(TITLE_SIZE, fonts::REGULAR))
                        .color(ladder::foreground())
                        .agent_node(Role::Text, TITLE),
                )
                .child(
                    text(LEAD)
                        .wrap()
                        .font(fonts::sans(13.5, fonts::REGULAR).lh(20.0))
                        .color(ladder::foreground_alpha(0.62)),
                ),
        )
        .child(questions)
        .child(actions.child(way_off))
}
