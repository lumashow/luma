//! A state of the app, not a plane over it: while it is up the shell is not
//! drawn at all. Signing in is a change of identity, and the regions on the
//! far side of it belong to whoever the app admits.
//!
//! There is no card. A dialog is a thing over something, and this screen is
//! over nothing: one centred column on the window's own page. Because nothing
//! encloses the column, the two routes swap rather than morph.
//!
//! Both halves of email OTP are dispatch commands (`send_login_code`,
//! `verify_login_code`). A screen that reached past the `Library` for an HTTP
//! call would need the Supabase URL and key up here, where nothing else needs
//! them, and would then hand the session back down to be persisted anyway.

use luma_core::Luma;
use luma_lib::dispatch::handlers::auth::plausible_email;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::{self, TextInput};
use luma_ui::{Enabled, fonts, ladder, mark, pill};
use rune::{Cx, El, Key, KeyEvent, Tx, col, el, text};

use crate::{door, me, me_mut};

/// What Supabase mails. Anything longer is a paste of something else.
const CODE_LENGTH: usize = 6;

const MARK_SIZE: f32 = 44.0;
const MARK_GAP: f32 = 20.0;

/// The one heading. Large and regular rather than small and bold: it is the
/// only sentence on the screen, so it does not have to shout to be found.
const TITLE_SIZE: f32 = 28.0;

const SUBTITLE_GAP: f32 = 8.0;

/// Half a [`pill::GAP`]: an error belongs to the field above it.
const TIGHT_GAP: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Email,
    Code,
}

/// `sent_to` is deliberately not the email field: the code belongs to the
/// address it was mailed to, and a person who edits the field on the way back
/// would otherwise verify a code against an address that never received one.
pub(crate) struct SignIn {
    generation: u64,
    route: Route,
    email: TextInput,
    code: TextInput,
    sent_to: Option<String>,
    /// The code on its way is not the first one this address was sent.
    resent: bool,
    /// Every step is one round trip and none may be sent twice.
    busy: bool,
    error: Option<String>,
    /// Raised because a session this machine held stopped proving anyone,
    /// rather than because nobody had signed in: the one thing the screen says
    /// differently.
    pub(crate) expired: bool,
}

impl SignIn {
    pub(crate) fn new(generation: u64, expired: bool) -> Self {
        let mut email = TextInput::search("Email");
        email.focus();
        Self {
            generation,
            route: Route::Email,
            email,
            code: TextInput::search("Code"),
            sent_to: None,
            resent: false,
            busy: false,
            error: None,
            expired,
        }
    }

    fn can_submit(&self) -> bool {
        !self.busy
            && match self.route {
                Route::Email => plausible_email(self.email.text().trim()),
                Route::Code => entered_code(self.code.text()).is_some(),
            }
    }

    fn field_empty(&self) -> bool {
        match self.route {
            Route::Email => self.email.is_empty(),
            Route::Code => self.code.is_empty(),
        }
    }
}

/// What was typed or pasted, without the spaces and dashes a mail client or
/// a careful copy puts around the digits.
fn typed(code: &str) -> impl Iterator<Item = char> + '_ {
    code.chars().filter(|c| !c.is_whitespace() && *c != '-')
}

/// The code to verify, once exactly the six digits are there.
fn entered_code(code: &str) -> Option<String> {
    let code: String = typed(code).collect();
    (code.len() == CODE_LENGTH && code.bytes().all(|b| b.is_ascii_digit())).then_some(code)
}

fn state(s: &mut Luma) -> Option<&mut SignIn> {
    me_mut(s).door.sign_in.as_mut()
}

fn current(s: &mut Luma, generation: u64) -> Option<&mut SignIn> {
    state(s).filter(|state| state.generation == generation)
}

fn email_edited(s: &mut Luma) {
    if let Some(state) = state(s) {
        state.error = None;
    }
}

fn code_edited(s: &mut Luma) {
    let Some(state) = state(s) else {
        return;
    };
    state.error = None;
    if state.route == Route::Code {
        submit(s);
    }
}

fn key(s: &mut Luma, event: &KeyEvent) -> bool {
    let Some(state) = state(s) else {
        return false;
    };
    let (route, empty) = (state.route, state.field_empty());
    match (route, &event.key) {
        (_, Key::Enter) => submit(s),
        (Route::Code, Key::Escape) => back(s),
        (Route::Code, Key::Backspace) if empty => back(s),
        _ => return false,
    }
    true
}

fn back(s: &mut Luma) {
    let Some(state) = state(s) else {
        return;
    };
    if state.busy {
        return;
    }
    state.route = Route::Email;
    state.error = None;
    state.resent = false;
    state.code.blur();
    state.email.focus();
}

/// Mail a fresh code to the address the last one went to. The field is
/// emptied with it: the old code stopped working when the new one was made.
fn resend(s: &mut Luma) {
    let Some(state) = state(s) else {
        return;
    };
    let Some(email) = state.sent_to.clone() else {
        return;
    };
    if state.busy {
        return;
    }
    let generation = state.generation;
    state.busy = true;
    state.error = None;
    let pending = s.library.send_login_code(&email);
    s.spawn(pending, move |s, result, _| {
        let Some(state) = current(s, generation) else {
            return;
        };
        state.busy = false;
        match result {
            Ok(()) => {
                state.resent = true;
                state.code.set_text("");
            }
            Err(error) => state.error = Some(error.prose()),
        }
        state.code.focus();
    });
}

fn submit(s: &mut Luma) {
    let Some(state) = state(s) else {
        return;
    };
    if !state.can_submit() {
        return;
    }
    match state.route {
        Route::Email => send_login_code(s),
        Route::Code => verify_login_code(s),
    }
}

fn send_login_code(s: &mut Luma) {
    let Some(state) = state(s) else {
        return;
    };
    let email = state.email.text().trim().to_string();
    let generation = state.generation;
    state.busy = true;
    state.error = None;
    let pending = s.library.send_login_code(&email);
    s.spawn(pending, move |s, result, _| {
        let Some(state) = current(s, generation) else {
            return;
        };
        state.busy = false;
        match result {
            Ok(()) => {
                state.sent_to = Some(email);
                state.resent = false;
                state.code.set_text("");
                state.route = Route::Code;
                state.email.blur();
                state.code.focus();
            }
            Err(error) => state.error = Some(error.prose()),
        }
    });
}

fn verify_login_code(s: &mut Luma) {
    let Some(state) = state(s) else {
        return;
    };
    let Some(email) = state.sent_to.clone() else {
        return;
    };
    let Some(code) = entered_code(state.code.text()) else {
        return;
    };
    let generation = state.generation;
    state.busy = true;
    state.error = None;
    let pending = s.library.verify_login_code(&email, &code);
    s.spawn(pending, move |s, result, _| match result {
        // Nothing above the seam cached the old identity except
        // `Library::user_id`, and the sign-in wrote through it.
        Ok(_) => {
            if current(s, generation).is_none() {
                return;
            }
            me_mut(s).door.sign_in = None;
            door::enter_after_sign_in(s);
        }
        Err(error) => {
            if let Some(state) = current(s, generation) {
                state.busy = false;
                state.error = Some(error.prose());
                state.code.set_text("");
                state.code.focus();
            }
        }
    });
}

pub(crate) fn screen(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let Some(state) = me(s).door.sign_in.as_ref() else {
        return el();
    };
    col()
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .items_center()
        .justify_center()
        .gap(pill::HEAD_GAP)
        .child(head(state))
        .child(stack(state))
        .on_key(|s: &mut Luma, event: &KeyEvent, _: &mut Tx| key(s, event))
}

fn head(state: &SignIn) -> El {
    let title = match state.route {
        Route::Email => "Sign in to Luma",
        Route::Code => "Check your email",
    };
    let mut words = col().items_center().gap(SUBTITLE_GAP).child(
        text(title)
            .font(fonts::sans(TITLE_SIZE, fonts::REGULAR))
            .color(ladder::foreground())
            .agent_node(Role::Text, title),
    );
    if let Some(line) = subtitle(state) {
        words = words.child(
            text(line.clone())
                .wrap()
                .font(fonts::sans(13.0, fonts::REGULAR))
                .color(ladder::muted_foreground())
                .agent_node(Role::Text, line),
        );
    }
    col()
        .items_center()
        .gap(MARK_GAP)
        .child(mark::luma(MARK_SIZE))
        .child(words)
}

fn subtitle(state: &SignIn) -> Option<String> {
    match state.route {
        Route::Email => Some(
            match state.expired {
                true => "Your session expired. Sign in again to continue.",
                false => "We'll email you a six-digit code.",
            }
            .to_string(),
        ),
        Route::Code => Some(match (&state.sent_to, state.resent) {
            (Some(address), false) => format!("We sent a code to {address}"),
            (Some(address), true) => format!("We sent a new code to {address}"),
            (None, _) => "We sent you a six-digit code".to_string(),
        }),
    }
}

fn stack(state: &SignIn) -> El {
    let mut stack = col()
        .items_center()
        .gap(pill::GAP)
        .child(field(state))
        .child(primary(state));
    if state.route == Route::Code {
        stack = stack.child(secondary()).child(resend_link(state));
    }
    stack
}

fn field(state: &SignIn) -> El {
    let (input, placeholder) = match state.route {
        Route::Email => (&state.email, "Email"),
        Route::Code => (&state.code, "Code"),
    };
    // The semantic label is the value once there is one: a driver asking what
    // this field says wants what it says, not what it would say if empty.
    let label = if input.is_empty() {
        placeholder.to_string()
    } else {
        input.text().to_string()
    };
    let focused = input.is_focused();
    let control = match state.route {
        Route::Email => pill::field().child(
            el().grow(1.0).min_w(0.0).child(
                state
                    .email
                    .view(email_field)
                    .key("sign-in/email")
                    .on_key(|s: &mut Luma, event: &KeyEvent, _: &mut Tx| key(s, event))
                    .on_event(|s: &mut Luma, event, _| {
                        if event == text_input::Event::Edited {
                            email_edited(s);
                        }
                    })
                    .build(),
            ),
        ),
        Route::Code => {
            let typed: Vec<(char, bool)> = typed(state.code.text())
                .take(CODE_LENGTH)
                .map(|c| (c, !c.is_ascii_digit()))
                .collect();
            let input = state
                .code
                .view(code_field)
                .key("sign-in/code")
                .on_key(|s: &mut Luma, event: &KeyEvent, _: &mut Tx| key(s, event))
                .on_event(|s: &mut Luma, event, _| {
                    if event == text_input::Event::Edited {
                        code_edited(s);
                    }
                });
            luma_ui::code_entry::places(&typed, CODE_LENGTH, None, Some(input), !state.busy)
        }
    };
    let mut column = col().items_center().gap(TIGHT_GAP).child(
        control
            .agent_node(Role::Input, label)
            .agent_focused(focused),
    );
    // One line, bounded and clipped: GoTrue's prose is short, but a proxy or
    // a captive portal can answer with a page, and one enormous token has no
    // wrap point. The semantic node keeps the whole string.
    if let Some(error) = &state.error {
        column = column.child(
            rune::row()
                .w(pill::WIDTH)
                .clip_rounded(0.0)
                .justify_center()
                .child(luma_ui::notice::line(error.clone())),
        );
    }
    column
}

fn email_field(s: &mut Luma) -> &mut TextInput {
    let me = me_mut(s);
    match me.door.sign_in.is_some() {
        true => &mut me.door.sign_in.as_mut().unwrap().email,
        false => &mut me.scratch,
    }
}

fn code_field(s: &mut Luma) -> &mut TextInput {
    let me = me_mut(s);
    match me.door.sign_in.is_some() {
        true => &mut me.door.sign_in.as_mut().unwrap().code,
        false => &mut me.scratch,
    }
}

fn primary(state: &SignIn) -> El {
    let label = match (state.route, state.busy) {
        (Route::Email, false) => "Continue",
        (Route::Email, true) => "Sending…",
        (Route::Code, false) => "Sign in",
        (Route::Code, true) => "Verifying…",
    };
    let enabled = state.can_submit();
    let mut capsule = pill::primary(label, Enabled::from(enabled))
        .key(match state.route {
            Route::Email => "sign-in-submit/email",
            Route::Code => "sign-in-submit/code",
        })
        .on_press(submit)
        .agent_node(Role::Button, label);
    if enabled {
        capsule = capsule.map(|el| el.focusable(true));
    }
    capsule.el()
}

/// An outlined capsule, because it answers the same question as the
/// primary: "not this".
fn secondary() -> El {
    let label = "Use a different email";
    pill::secondary(label)
        .key("sign-in-back")
        .focusable(true)
        .on_press(back)
        .agent_node(Role::Button, label)
}

/// A link, not a third capsule: asking again is the rare way out, and the
/// code that is already on its way is usually the answer.
fn resend_link(state: &SignIn) -> El {
    let label = "Send a new code";
    let mut link = pill::link(label)
        .key("sign-in-resend")
        .agent_node(Role::Button, label);
    if !state.busy {
        link = link.focusable(true).on_press(resend);
    }
    link
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A code is the six digits however they were copied; anything that is
    /// not six digits is not sent.
    #[test]
    fn a_pasted_code_is_its_digits() {
        for pasted in ["123456", " 123456\n", "123 456", "123-456", "1 2 3 4 5 6"] {
            assert_eq!(
                entered_code(pasted).as_deref(),
                Some("123456"),
                "{pasted:?}"
            );
        }
        for pasted in ["", "12345", "1234567", "12345a", "abcdef", "123 45"] {
            assert_eq!(entered_code(pasted), None, "{pasted:?}");
        }
    }
}
