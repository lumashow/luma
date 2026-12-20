//! The picker and the venue menu share one review. Only a clean file skips it.
use std::path::PathBuf;

use luma_core::Luma;
use luma_core::keymap::context;
use luma_core::shell::AreaOverlay;
use luma_lib::dispatch::handlers::mvr::{self, Finished, Prepared, Request};
use luma_ui::dialog::morph::{self, MorphSize};
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{float, fonts, glass, ladder};
use rune::machine::Effects;
use rune::{Cx, El, FileDialogOptions, ScrollSpec, Tx, col, row, text};

use crate::{me, me_mut, picker};

pub use mvr::ENABLED;

#[derive(Default)]
pub(super) struct Transfer {
    generation: u64,
    state: State,
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Reading,
    Review(Box<Prepared>),
    Saving,
    Failed(String),
}

enum Event {
    Start,
    Read(Box<Prepared>),
    Accept,
    Failed(String),
    Cancel,
}

fn step(state: &mut State, event: Event) -> Effects<Box<Prepared>> {
    *state = match (std::mem::take(state), event) {
        (State::Idle, Event::Start) => State::Reading,
        (State::Reading, Event::Read(plan)) if !plan.notices.is_empty() => State::Review(plan),
        (State::Review(plan), Event::Accept) | (State::Reading, Event::Read(plan)) => {
            *state = State::Saving;
            return Effects::one(plan);
        }
        (State::Reading | State::Saving, Event::Failed(why)) => State::Failed(why),
        (State::Saving, _) => State::Saving,
        (_, Event::Cancel) => State::Idle,
        (held, _) => held,
    };
    Effects::none()
}

fn options(title: &str) -> FileDialogOptions {
    FileDialogOptions {
        title: title.into(),
        filters: vec![("MVR scenes".into(), vec!["mvr".into()])],
        ..Default::default()
    }
}

pub(super) fn pick(s: &mut Luma, tx: &mut Tx) {
    let account = s.library.user_id();
    tx.open_file(
        options("Import MVR"),
        move |s: &mut Luma, chosen, _| match chosen {
            Ok(Some(path)) if account == s.library.user_id() => start(s, Request::Import(path)),
            Err(error) => s.report_failure("Could not open the file picker", error),
            _ => {}
        },
    );
}

pub(super) fn save(s: &mut Luma, venue: String, name: String, tx: &mut Tx) {
    let mut options = options("Export MVR");
    options.file_name = Some(format!("{}.mvr", name.replace(['/', '\\'], "-")));
    let account = s.library.user_id();
    tx.save_file(options, move |s: &mut Luma, chosen, _| match chosen {
        Ok(Some(path)) if account == s.library.user_id() => {
            start(s, Request::Export { venue, path })
        }
        Err(error) => s.report_failure("Could not open the save dialog", error),
        _ => {}
    });
}

pub fn drop_files(s: &mut Luma, paths: &[PathBuf], _: &mut Tx) {
    if paths.iter().any(|path| mvr::is_mvr(path)) {
        if let [path] = paths {
            start(s, Request::Import(path.clone()));
        } else {
            s.report("Drop one MVR file at a time");
        }
    }
}

fn start(s: &mut Luma, request: Request) {
    if !ENABLED
        || s.shell.gate.is_some()
        || s.shell.signing_out
        || !matches!(me(s).transfer.state, State::Idle)
        || (s.shell.overlay.is_some() && !crate::picker_overlay_up(s))
    {
        return;
    }
    me_mut(s).menu = false;
    let generation = me(s).transfer.generation;
    dispatch(s, Event::Start);
    s.spawn(s.library.prepare_mvr(request), move |s, result, _| {
        if me(s).transfer.generation == generation {
            dispatch(
                s,
                match result {
                    Ok(plan) => Event::Read(Box::new(plan)),
                    Err(why) => Event::Failed(why.prose()),
                },
            );
        }
    });
}

pub(super) fn reset(s: &mut Luma) {
    let transfer = &mut me_mut(s).transfer;
    transfer.generation = transfer.generation.wrapping_add(1);
    transfer.state = State::Idle;
    if s.shell
        .overlay
        .as_ref()
        .is_some_and(|overlay| overlay.context() == context::MVR)
    {
        s.shell.overlay = None;
    }
}

fn cancel(s: &mut Luma, _: &mut Tx) {
    dispatch(s, Event::Cancel);
}

fn dispatch(s: &mut Luma, event: Event) {
    let transfer = &mut me_mut(s).transfer;
    let generation = transfer.generation;
    let writes = step(&mut transfer.state, event);
    if matches!(transfer.state, State::Idle) {
        reset(s);
        picker::sync_overlay(s);
        return;
    }
    let saving = matches!(transfer.state, State::Saving);
    s.open_overlay(AreaOverlay {
        context: context::MVR,
        view,
        dismiss: if saving { None } else { Some(cancel) },
    });
    for plan in writes {
        s.spawn(s.library.finish_mvr(*plan), move |s, result, tx| {
            if me(s).transfer.generation != generation {
                return;
            }
            match result {
                Ok(Finished::Imported(venue)) => {
                    reset(s);
                    s.shell.settings_open = false;
                    let id = venue.id.clone();
                    picker::open_rig(s, venue, tx);
                    s.emit(luma_core::Event::ShowStage(id), tx);
                }
                Ok(Finished::Exported(_)) => reset(s),
                Err(why) => dispatch(s, Event::Failed(why.prose())),
            }
        });
    }
}

fn view(s: &Luma, _: &mut Cx<Luma>) -> El {
    let state = &me(s).transfer.state;
    let mut buttons = row().justify_end().gap(8.);
    if !matches!(state, State::Saving) {
        buttons = buttons.child(
            float::btn(
                if matches!(state, State::Failed(_)) {
                    "Close"
                } else {
                    "Cancel"
                },
                "mvr-cancel",
            )
            .on_press_tx(cancel),
        );
    }
    let (title, detail) = match state {
        State::Idle => return rune::el(),
        State::Reading => ("Checking the scene…", None),
        State::Saving => ("Saving…", None),
        State::Failed(why) => ("Couldn’t finish the transfer", Some(why.clone())),
        State::Review(plan) => {
            let accept = if plan.replacing() {
                float::btn_danger("Replace file", "mvr-accept")
            } else {
                float::btn_primary(if plan.importing() {
                    "Import venue"
                } else {
                    "Export MVR"
                })
                .key("mvr-accept")
            };
            buttons = buttons.child(accept.on_press(|s: &mut Luma| dispatch(s, Event::Accept)));
            let heading = if plan.importing() {
                "Review before importing"
            } else {
                "Review before exporting"
            };
            (heading, Some(plan.notices.clone()))
        }
    };
    let height = if matches!(state, State::Review(_)) {
        380.
    } else {
        166.
    };
    let mut body = col()
        .w_full()
        .h_full()
        .padding(20.)
        .gap(16.)
        .justify_between()
        .child(
            text(title)
                .font(fonts::sans(17., fonts::MEDIUM))
                .color(ladder::foreground())
                .agent_node(Role::Text, title),
        );
    if let Some(detail) = detail {
        body = body.child(
            col()
                .key("mvr-review")
                .w_full()
                .grow(1.)
                .min_h(0.)
                .scroll(ScrollSpec::default())
                .child(
                    text(detail.clone())
                        .w_full()
                        .wrap()
                        .font(fonts::sans(13., fonts::REGULAR).lh(18.))
                        .color(glass::ink(0.82))
                        .agent_node(Role::Text, detail),
                ),
        );
    }
    morph::fixed_card(
        "MVR dialog",
        MorphSize::new(540., height),
        body.child(buttons),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_closes_preparation_and_errors_but_never_abandons_a_write() {
        let mut state = State::Idle;
        for event in [
            Event::Start,
            Event::Cancel,
            Event::Failed("late read".into()),
        ] {
            let _ = step(&mut state, event);
        }
        assert!(matches!(state, State::Idle));
        state = State::Saving;
        let _ = step(&mut state, Event::Cancel);
        assert!(matches!(state, State::Saving));
        let _ = step(&mut state, Event::Failed("disk full".into()));
        assert!(matches!(state, State::Failed(_)));
        let _ = step(&mut state, Event::Cancel);
        assert!(matches!(state, State::Idle));
    }
}
