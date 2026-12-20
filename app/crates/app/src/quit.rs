use luma_core::Luma;
use luma_core::keymap::context;
use luma_core::shell::{AreaOverlay, Overlay};
use luma_lib::models::sync::SyncStatus;
use luma_ui::dialog::morph::{self, MorphSize};
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{float, progress};
use rune::{Cx, El, Tx, col, row};

use crate::status::Status;

/// The most changes the dialog has seen waiting, so its bar fills as the
/// queue drains rather than from whatever was left when it opened.
#[derive(Default)]
pub struct QuitSync {
    peak: usize,
}

pub fn request(s: &mut Luma, tx: &mut Tx) {
    // Release a prepared scene and invalidate any late read before the quit
    // dialog takes its place. An in-flight write owns the dialog until it ends.
    if transferring(s) && !s.dismiss_overlay(tx) {
        s.report("Wait for the MVR file to finish saving before quitting");
        return;
    }
    if !s.library.cloud_sync_enabled() {
        return leave(s, tx);
    }
    if showing(s) {
        return;
    }
    let read = s.library.sync_status();
    s.spawn(read, |s, status, tx| match status {
        // A new transfer started while we looked up the queue.
        _ if transferring(s) => {}
        Ok(status) if status.unsynced() > 0 => {
            s.area_mut::<Status>().sync.status = status;
            *s.area_mut::<QuitSync>() = QuitSync::default();
            s.open_overlay(AreaOverlay {
                context: context::QUIT_SYNC,
                view,
                dismiss: Some(cancel),
            });
            sync_changed(s, tx);
        }
        _ => leave(s, tx),
    });
}

pub fn sync_changed(s: &mut Luma, tx: &mut Tx) {
    if !showing(s) {
        return;
    }
    let left = s.area::<Status>().sync.status.unsynced();
    let state = s.area_mut::<QuitSync>();
    state.peak = state.peak.max(left);
    if left == 0 {
        leave(s, tx);
    }
}

fn cancel(s: &mut Luma, _: &mut Tx) {
    s.shell.overlay = None;
    // The initial picker can be the only way into a venue.
    luma_onboarding::restore_picker(s);
}

fn transferring(s: &Luma) -> bool {
    s.shell
        .overlay
        .as_ref()
        .is_some_and(|overlay| overlay.context() == context::MVR)
}

fn showing(s: &Luma) -> bool {
    matches!(&s.shell.overlay, Some(Overlay::Area(area)) if area.context == context::QUIT_SYNC)
}

/// A programmatic close does not ask again.
fn leave(s: &mut Luma, tx: &mut Tx) {
    s.wind_down(tx, |tx| tx.close_window());
}

fn changes(n: usize) -> String {
    if n == 1 {
        "1 change".into()
    } else {
        format!("{n} changes")
    }
}

struct Words {
    title: &'static str,
    body: String,
    quit: &'static str,
    progress: Option<f32>,
}

fn words(state: &QuitSync, status: &SyncStatus) -> Words {
    let left = status.unsynced();
    if status.connected {
        let peak = state.peak.max(left).max(1);
        Words {
            title: "Syncing your changes",
            body: format!("{} left. Luma quits when they are uploaded.", changes(left)),
            quit: "Quit Now",
            progress: Some(1.0 - left as f32 / peak as f32),
        }
    } else {
        Words {
            title: "You are offline",
            body: format!("{} will sync the next time you open Luma.", changes(left)),
            quit: "Quit",
            progress: None,
        }
    }
}

fn view(s: &Luma, _: &mut Cx<Luma>) -> El {
    let words = words(s.area::<QuitSync>(), &s.area::<Status>().sync.status);
    let mut prose = col()
        .gap(8.0)
        .child(crate::confirm::prose(words.title, &words.body));
    if let Some(done) = words.progress {
        prose = prose.child(progress::bar(done).agent_node(
            Role::Text,
            format!("Uploaded {}%", (done * 100.0).round() as u32),
        ));
    }
    let answers = row()
        .justify_end()
        .gap(8.0)
        .child(float::btn("Cancel", "quit-sync-cancel").on_press_tx(cancel))
        .child(
            float::btn_primary(words.quit)
                .key("quit-sync-quit")
                .on_press_tx(|s: &mut Luma, tx: &mut Tx| leave(s, tx)),
        );
    let body = col()
        .w_full()
        .h_full()
        .justify_between()
        .padding(20.0)
        .gap(16.0)
        .child(prose)
        .child(answers);
    morph::fixed_card("Quit sync dialog", MorphSize::new(400.0, 188.0), body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(connected: bool, pending: usize) -> SyncStatus {
        SyncStatus {
            connected,
            pending_uploads: pending,
            ..SyncStatus::default()
        }
    }

    #[test]
    fn the_bar_fills_as_the_queue_drains() {
        let state = QuitSync { peak: 4 };
        let at = |left| words(&state, &waiting(true, left)).progress.unwrap();
        assert!(at(4) < at(2));
        assert!(at(2) < at(0));
        assert_eq!(at(0), 1.0);
    }

    #[test]
    fn offline_promises_next_time_and_offers_quit() {
        let offline = words(&QuitSync::default(), &waiting(false, 3));
        assert!(offline.progress.is_none());
        assert_eq!(offline.quit, "Quit");
        assert!(offline.body.contains("3 changes"));
    }
}
