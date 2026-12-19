//! One invitation per local library, when the track list first has the window.
use std::time::Duration;

use luma_core::Luma;
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{float, fonts, glass};
use luma_update::Channel;
use rune::machine::Effects;
use rune::{El, Tx, col, row, text};

use crate::{me, me_mut};

const SEEN: &str = "discord-invite-seen";
const INVITE: &str = "https://discord.gg/AQZ59emkvg";

#[derive(Default, PartialEq)]
pub(crate) enum State {
    #[default]
    Waiting,
    Ready,
    Showing,
    Done,
}

enum Event {
    Unseen,
    Mounted,
    Dismiss,
}

enum Effect {
    Remember,
    Expire,
}

fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (&*state, event) {
        (State::Waiting, Event::Unseen) => *state = State::Ready,
        (State::Ready, Event::Mounted) => {
            *state = State::Showing;
            return Effects::two(Effect::Remember, Effect::Expire);
        }
        (State::Waiting | State::Ready, Event::Dismiss) => {
            *state = State::Done;
            return Effects::one(Effect::Remember);
        }
        (State::Showing, Event::Dismiss) => *state = State::Done,
        _ => {}
    }
    Effects::none()
}

fn remember(s: &Luma) {
    s.spawn_if(s.library.set_session_item(SEEN, "1"), |_, result, _| {
        if let Err(error) = result {
            log::warn!("Could not mark the Discord invitation as seen: {error}");
        }
        false
    });
}

fn dispatch(s: &mut Luma, event: Event) {
    for effect in step(&mut me_mut(s).invite, event) {
        match effect {
            Effect::Remember => remember(s),
            Effect::Expire => {
                s.after_if(Duration::from_secs(20), |s, _| {
                    let visible = me(s).invite == State::Showing;
                    dispatch(s, Event::Dismiss);
                    visible
                });
            }
        }
    }
}

// Promoted nightlies use the same stable binary. Respect the channel selected
// at launch even when automatic updates are switched off.
pub(crate) fn load(s: &Luma, followed: Channel) {
    if Channel::CURRENT == Channel::Stable && followed == Channel::Stable {
        s.spawn(s.library.get_session_item(SEEN), |s, seen, _| match seen {
            Ok(None) => dispatch(s, Event::Unseen),
            Ok(Some(_)) => {}
            Err(error) => log::warn!("Could not read the Discord invitation status: {error}"),
        });
    }
}

pub(crate) fn join(s: &mut Luma, tx: &mut Tx) {
    match tx.open_url(INVITE) {
        Ok(_) => dispatch(s, Event::Dismiss),
        Err(error) => s.report_failure("Could not open Discord", error),
    }
}

pub fn invite(s: &Luma) -> Option<El> {
    if !matches!(me(s).invite, State::Ready | State::Showing) {
        return None;
    }
    let copy = col()
        .gap(3.)
        .child(
            text("Luma is on Discord")
                .font(fonts::sans(14., fonts::SEMIBOLD))
                .color(glass::ink(0.95)),
        )
        .child(
            text("Share your shows and get help.")
                .font(fonts::sans(13., fonts::REGULAR))
                .color(glass::ink(glass::TEXT_SECONDARY)),
        );
    let card = row()
        .items_center()
        .pl(16.)
        .pr(6.)
        .py(12.)
        .gap(8.)
        .child(copy.pr(10.))
        .child(
            float::btn_primary("Join Discord")
                .key("discord-join")
                .on_press_tx(join),
        )
        .child(
            float::icon_btn(IconName::Close, "discord-close")
                .agent_node(Role::Button, "Dismiss Discord invite")
                .on_press(|s: &mut Luma| dispatch(s, Event::Dismiss)),
        );
    Some(
        float::frosted_card(card)
            .key("discord-invite")
            .agent_node(Role::Card, "Luma is on Discord")
            .on_mount(|s: &mut Luma, _| dispatch(s, Event::Mounted)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_first_mount_starts_the_invite_timer() {
        let mut invite = State::default();
        assert!(step(&mut invite, Event::Unseen).is_empty());
        assert!(matches!(
            step(&mut invite, Event::Mounted),
            Effects::Two(Effect::Remember, Effect::Expire)
        ));
        assert!(step(&mut invite, Event::Mounted).is_empty());
        assert!(step(&mut invite, Event::Dismiss).is_empty());
        assert!(step(&mut invite, Event::Mounted).is_empty());
        assert!(matches!(invite, State::Done));
    }

    #[test]
    fn joining_from_about_before_the_read_finishes_suppresses_the_invite() {
        let mut invite = State::default();
        assert!(matches!(
            step(&mut invite, Event::Dismiss),
            Effects::One(Effect::Remember)
        ));
        step(&mut invite, Event::Unseen);
        assert!(matches!(invite, State::Done));
    }
}
