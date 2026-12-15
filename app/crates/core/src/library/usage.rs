//! Anonymous usage events (`luma_lib::usage`): what the app counts, never
//! what a person made. Recording is a push onto a bounded queue, so a screen
//! may call it from a press without waiting on anything.

use std::future::Future;

use luma_lib::usage::{By, Event, Hardware, Usage};

use super::{Cause, Library, LibraryError};

/// Count how a command ended: one that changed something, by its name, and
/// one that failed, by its name and the kind of failure.
pub(super) fn count<T>(usage: &Usage, command: &'static str, answer: &Result<T, LibraryError>) {
    match answer {
        Ok(_) => {
            if let Some(area) = edits(command) {
                usage.record(Event::edited(By::Person, area, command));
            }
        }
        Err(error) => {
            let (kind, cause) = match &error.cause {
                Cause::Command(error) => (error.kind(), error.to_string()),
                Cause::Shape(cause) => ("shape", cause.clone()),
                Cause::Cancelled(cause) => ("cancelled", cause.clone()),
            };
            usage.record(Event::command_failed(
                By::Person,
                error.command,
                kind,
                &cause,
            ));
        }
    }
}

/// The part of the app a command changes; `None` for one that only reads, or
/// that has an event of its own. The agent's side of this is
/// `agent_execution::cell_host`.
fn edits(command: &str) -> Option<&'static str> {
    Some(match command {
        "attach" | "place_free" | "constrain" | "set_params" | "extend" | "extend_reach"
        | "duplicate" | "delete_subtrees" | "restore_graph" | "set_room" | "distribute"
        | "redistribute" | "move_light" => "stage",
        "auto_patch"
        | "set_fixture_address"
        | "set_fixture_mode"
        | "set_address_pinned"
        | "rename_patched_fixture"
        | "remove_patched_fixture"
        | "bind_route"
        | "unbind_route"
        | "pair_hue_bridge"
        | "forget_hue_bridge"
        | "add_hue_lights"
        | "bind_hue_route"
        | "unbind_hue_route"
        | "set_hue_played"
        | "set_hue_output"
        | "bind_laser_route"
        | "unbind_laser_route"
        | "set_laser_settings" => "patch",
        "save_venue_group" | "delete_group" | "generate_venue_groups" => "groups",
        "set_venue_environment"
        | "set_venue_haze"
        | "join_venue"
        | "remove_venue_member"
        | "rotate_share_code"
        | "revoke_share_code" => "venue",
        "create_score"
        | "ensure_venue_score"
        | "delete_score"
        | "rename_score"
        | "duplicate_score"
        | "edit_score_document" => "score",
        "create_folder"
        | "rename_folder"
        | "delete_folder"
        | "set_folder_track"
        | "reprocess_track"
        | "adjust_track_beat_grid"
        | "set_track_beat_validation" => "library",
        "perform_start"
        | "perform_stop"
        | "perform_open_set"
        | "perform_press"
        | "perform_control"
        | "perform_set_bpm"
        | "perform_judge_light"
        | "perform_add_busk_page"
        | "save_perform_pattern"
        | "delete_perform_pattern"
        | "save_perform_layout"
        | "input_learn"
        | "input_map_page"
        | "input_update_binding"
        | "input_unbind"
        | "input_rename_controller" => "perform",
        "set_feedback" => "feedback",
        _ => return None,
    })
}

impl Library {
    /// Count `event`. Does nothing when usage data is off or this build
    /// never sends it.
    pub fn usage(&self, event: Event) {
        self.services.usage().record(event);
    }

    /// Send what waits before the app goes, for at most a second.
    pub fn leave_usage(&self) -> impl Future<Output = ()> + use<> {
        let usage = self.services.usage().clone();
        async move { usage.leave().await }
    }

    /// Where a panic hook leaves its note (`luma_lib::usage::note_crash`) and
    /// whom it tells; `None` in a build that sends nothing.
    pub fn crash_notes(&self) -> Option<(std::path::PathBuf, Usage)> {
        let usage = self.services.usage();
        usage
            .is_armed()
            .then(|| (self.services.storage().path().to_path_buf(), usage.clone()))
    }

    /// Start sending, and say what machine this is. For the first frame's
    /// ready hook: reading the machine and opening the queue are not work a
    /// launch waits for. `display` is the window's display in physical
    /// pixels and its scale.
    pub fn start_usage(&self, display: Option<((u32, u32), f64)>) {
        let services = self.services.clone();
        self.runtime().spawn(async move {
            services.start_usage();
            if services.usage().is_armed() {
                let (size, scale) = display.unwrap_or(((0, 0), 1.0));
                services
                    .usage()
                    .record(Event::app_opened(Hardware::read(size, scale)));
            }
        });
    }
}
