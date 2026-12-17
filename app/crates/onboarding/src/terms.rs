//! The server's row is the record. This device keeps only [`PENDING`], which
//! says the signed-in account was shown the page and has not accepted, so
//! quitting on the page and launching again lands back on it rather than in
//! the app. An account that signed in before the page existed has no such
//! item and is not asked until it signs in again.

use luma_core::{Event, Luma};
use luma_ui::Borders as _;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{Enabled, fonts, glass, ladder, pill, radius};
use rune::{Cx, El, ScrollSpec, col, el, text};

use crate::{me, me_mut, pick_agent};

/// Raise it when the text changes in a way people should be asked about
/// again.
pub(crate) const VERSION: i32 = 4;

pub(crate) const PENDING: &str = "terms_pending";

macro_rules! contact {
    () => {
        "legal@luma.show"
    };
}

const TITLE: &str = "Terms of Service";
const TITLE_SIZE: f32 = 28.0;

/// The text box: wider than the capsules under it, because it holds
/// paragraphs, and no taller than a page someone would scroll.
const BOX_WIDTH: f32 = 600.0;
const BOX_MAX_HEIGHT: f32 = 560.0;

const REFUSED: &str = "Could not record that. Check your connection and try again.";

const SECTIONS: &[(&str, &[&str])] = &[
    (
        "Using Luma",
        &[
            "These terms are an agreement between you and Luma. By pressing Accept you agree to them.",
            "You must be 18 or older to use Luma. If you use Luma for a venue, company or other organization, you confirm that you may accept these terms for it.",
            "Keep your sign-in email secure. You are responsible for what happens under your account.",
        ],
    ),
    (
        "Your content",
        &[
            "You own the scores, venues and other content you make in Luma.",
            "You grant Luma a license to host, process and use that content to run and improve Luma, including to train models. You can turn off training on your scores and venues in Settings, and Luma then leaves them out of training from that point on. For content already used in training, the license continues after you turn training off, delete the content or close your account.",
        ],
    ),
    (
        "Audio",
        &[
            "You confirm that you have the right to upload any audio you upload, and to share it with anyone you share it with.",
            "Luma may process uploaded audio, and may train on it and on data derived from it.",
        ],
    ),
    (
        "Sharing",
        &[
            "Sharing is by invitation only, and you are responsible for who you invite. People you invite can see, use and copy what you share with them, and may keep copies after you stop sharing.",
        ],
    ),
    (
        "AI features",
        &[
            "Agent chats and score content are sent to third-party AI providers so they can be processed.",
            "You may use what the model and the agent generate for you, including commercially, subject to the restrictions below. Generated output can be wrong, and other people may receive similar output. Check it before you rely on it in a show.",
        ],
    ),
    (
        "Restrictions",
        &[
            "Luma's source code is free software under the GNU Affero General Public License, version 3. That license, not these terms, says how you may copy, change and share the code, and nothing here limits the rights it gives you.",
            "The model weights Luma downloads have licenses of their own, listed with the source code. Luma's own weights are licensed for use in Luma only. Nothing in these terms transfers ownership of Luma's models, weights or datasets to you.",
            "You must not use Luma's model weights, hosted models or datasets in any other software or service, and you must not bypass protections in Luma's service except where the law allows.",
            "You must not use Luma's models or the output Luma generates (including scores, clips, lighting renders or agent responses) to train, fine-tune, distill or benchmark any machine learning model, and you must not scrape or automate bulk collection from Luma's service.",
        ],
    ),
    (
        "Hardware and safety",
        &[
            "You are responsible for the safe and legal operation of all hardware you connect to Luma. That includes laser safety and permits, strobe use, and warning your audience.",
            "Luma's own display can flash and strobe. Take care if you or people near your screen are sensitive to flashing light.",
            "You must not use Luma to control pyrotechnics, flame, hoists, motorized rigging or any other device that could injure someone if it failed or fired at the wrong time.",
        ],
    ),
    (
        "No warranty",
        &[
            "Luma is provided as is, with no warranty of any kind. It may fail, including during a show, and you should keep a manual fallback.",
            "Content can be lost. Keep your own copies of anything you cannot afford to lose.",
            "Luma updates itself, and features may change or be removed.",
        ],
    ),
    (
        "Liability",
        &[
            "Luma's liability to you is limited to the maximum extent the law allows.",
            "If you break these terms, you will cover the costs and losses Luma incurs as a result, including claims other people bring.",
        ],
    ),
    (
        "Removal and closing accounts",
        &[
            concat!(
                "Luma may remove content and may suspend or close accounts, including in response to copyright complaints and for accounts that infringe repeatedly. Send copyright complaints to ",
                contact!(),
                "."
            ),
            "You may stop using Luma at any time, and you can ask for your account to be closed.",
            "The license for content already used in training, the restrictions on Luma's models and outputs, the limits on liability and your duty to cover Luma's costs continue after your account is closed.",
        ],
    ),
    (
        "Your data",
        &[
            "Luma collects the email address you sign in with, the content you make and upload, and the technical records needed to run and sync the service.",
            "Your agent chats sync to your account so they follow you between devices. If you turn that off in Settings, a chat you start while it is off is stored only on the device you start it on, for good, and is still sent to the AI provider that answers it. Chats that already sync keep syncing until you delete them.",
            "Unless you turn it off in Settings, the app also sends anonymous usage data: which screens you open, which controls you use and what kinds of changes you and the agent make, what fails, and what hardware it runs on. It carries no email address and none of your files, and it names nothing you made.",
            concat!(
                "Luma does not sell your data. You can ask for your account and data to be deleted by writing to ",
                contact!(),
                "."
            ),
        ],
    ),
    (
        "Changes",
        &[
            "These terms can change. Luma will give you notice of a new version, and continuing to use Luma after you accept it means you agree to it.",
        ],
    ),
    (
        "General",
        &[
            "California law applies to these terms.",
            "If part of these terms cannot be enforced, the rest still applies. These terms are the whole agreement between you and Luma about the service.",
            concat!("Questions about these terms go to ", contact!(), "."),
        ],
    ),
];

pub(crate) struct Terms {
    busy: bool,
    error: Option<&'static str>,
}

pub(crate) fn show(s: &mut Luma) {
    let door = &mut me_mut(s).door;
    door.restoring_venue = false;
    door.terms = Some(Terms {
        busy: false,
        error: None,
    });
}

pub(crate) fn settled(s: &mut Luma, key: &str) {
    me_mut(s).door.terms = None;
    let clear = s.library.remove_session_item(key);
    s.spawn(clear, |_, result, _| {
        if let Err(error) = result {
            log::warn!("could not clear the owed terms: {error}");
        }
    });
    pick_agent::offer(s);
}

fn accept(s: &mut Luma) {
    let Some(state) = me_mut(s).door.terms.as_mut() else {
        return;
    };
    if state.busy {
        return;
    }
    state.busy = true;
    state.error = None;
    let key = s.account_key(PENDING);
    // Whose acceptance this is: a sign-out raises the gate, and the next
    // account's page must not be closed by this one's answer.
    let generation = me(s).door.generation;
    let pending = s.library.accept_terms(VERSION);
    s.spawn(pending, move |s, result, _| {
        if me(s).door.generation != generation || me(s).door.terms.is_none() {
            return;
        }
        match result {
            Ok(()) => settled(s, &key),
            Err(error) => {
                log::warn!("could not record the terms acceptance: {error}");
                if let Some(state) = me_mut(s).door.terms.as_mut() {
                    state.busy = false;
                    state.error = Some(REFUSED);
                }
            }
        }
        crate::door::derive_gate(s);
    });
}

pub(crate) fn screen(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let Some(state) = me(s).door.terms.as_ref() else {
        return el();
    };
    let accept_label = if state.busy { "Accepting…" } else { "Accept" };
    let sign_out_label = if s.shell.signing_out {
        "Signing out…"
    } else {
        "Sign out"
    };
    let mut actions = col().items_center().gap(pill::GAP);
    if let Some(error) = state.error {
        actions = actions.child(luma_ui::notice::line(error));
    }
    let mut accept_capsule = pill::primary(accept_label, Enabled::from(!state.busy))
        .key("terms-accept")
        .on_press(accept)
        .agent_node(Role::Button, "Accept");
    if !state.busy {
        // Enter accepts only from the capsule itself: agreeing is a press on
        // the thing that says so, not whatever key lands on the page.
        accept_capsule = accept_capsule.map(|el| el.focusable(true));
    }
    actions = actions
        .child(accept_capsule.el())
        // Declining is leaving: the account stays signed out of this device
        // until someone accepts for it.
        .child(
            pill::link(sign_out_label)
                .key("terms-sign-out")
                .focusable(true)
                .on_press_tx(|s: &mut Luma, tx| s.emit(Event::SignOut, tx))
                .agent_node(Role::Button, "Sign out"),
        );
    col()
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .py(pill::HEAD_GAP)
        .items_center()
        .justify_center()
        .gap(pill::HEAD_GAP)
        .child(
            text(TITLE)
                .font(fonts::sans(TITLE_SIZE, fonts::REGULAR))
                .color(ladder::foreground())
                .agent_node(Role::Text, TITLE),
        )
        .child(text_box())
        .child(actions)
}

fn text_box() -> El {
    let body = fonts::sans(13.5, fonts::REGULAR).lh(21.0);
    let heading = fonts::sans(13.5, fonts::MEDIUM).lh(21.0);
    let mut sections = col().w_full().gap(22.0).px(28.0).py(24.0);
    for (title, paragraphs) in SECTIONS {
        let mut section = col().gap(8.0).child(
            text(*title)
                .font(heading)
                .color(ladder::foreground())
                .agent_node(Role::Text, *title),
        );
        for paragraph in *paragraphs {
            section = section.child(
                text(*paragraph)
                    .wrap()
                    .font(body)
                    .color(ladder::foreground_alpha(0.78)),
            );
        }
        sections = sections.child(section);
    }
    col()
        .key("terms-text")
        .w(BOX_WIDTH)
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .max_h(BOX_MAX_HEIGHT)
        .radius(radius::CARD)
        .fill(glass::ink(0.04))
        .border_all(1.0, glass::hairline(0.12))
        .clip_rounded(radius::CARD)
        .scroll(ScrollSpec::default())
        .child(sections)
        .agent_node(Role::Card, "Terms")
}
