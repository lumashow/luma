//! Self-update in the window: the hourly poll, the "update ready" dialog, the
//! status bar's "Restart to update" item, and the About section's controls.
//!
//! The work is [`luma_update::Updater`]'s, on a thread of its own; this module
//! mirrors its status into the area's state and draws it. Checking,
//! downloading and installing are silent. Once the new version is on disk,
//! one dialog says so: relaunch now, or later. The install has already
//! replaced the old tree, so "later" means the next launch runs the new
//! version. The app is never restarted under someone mid-show; only the
//! button restarts it.
//!
//! An update the server requires is not a dialog: the window shows
//! [`required`] in place of the app (`Gate::UpdateRequired`) and the check
//! runs whatever the `auto_update` setting says. "Not now" puts the screen
//! away for this run, for someone in the middle of a show.

use std::sync::Arc;
use std::time::Duration;

use luma_core::Luma;
use luma_core::keymap::context;
use luma_core::runtime::Runtime;
use luma_core::shell::{AreaOverlay, Gate};
use luma_ui::dialog::morph::{self, MorphSize};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{Enabled, float, fonts, glass};
use luma_update::manifest::Change;
use luma_update::{Channel, Status, Updater};
use rune::{Cx, El, Tx, col, el, row, text};

use crate::{me, me_mut};

/// Past the settings read that says whether to check at all, and out of the
/// way of a cold start.
const FIRST_CHECK: Duration = Duration::from_secs(10);

/// How often an installed update that found a dialog up asks again.
const ANNOUNCE_RETRY: Duration = Duration::from_millis(250);

pub(crate) struct AutoUpdate {
    updater: Arc<Updater>,
    status: Status,
    /// The `auto_update` setting, as last read; `None` before the first
    /// read. Gates the poll only: a manual check runs either way.
    enabled: Option<bool>,
    polling: bool,
    /// The launch read sets the channel the poll follows; only a later
    /// change is a switch.
    channel_read: bool,
    /// The version the ready dialog was raised for, so that a status the
    /// updater reports twice raises it once.
    announced: Option<String>,
    put_off: bool,
    announce_pending: bool,
}

impl Default for AutoUpdate {
    fn default() -> Self {
        let updater = Updater::new(luma_lib::VERSION);
        Self {
            status: updater.status(),
            updater,
            enabled: None,
            polling: false,
            channel_read: false,
            announced: None,
            put_off: false,
            announce_pending: false,
        }
    }
}

impl AutoUpdate {
    /// Every check, polled or asked for, fetches the release manifest and
    /// maybe the release: none with the cloud off.
    fn check(&self, asked: bool) {
        if Runtime::with(|runtime| runtime.cloud) {
            self.updater.check(asked);
        }
    }
}

pub(crate) struct Ready {
    /// By release, newest first: see `Manifest::changes_since`.
    changes: Vec<Change>,
}

/// The most changelog lines the dialog lists before "and N more".
const SHOWN_CHANGES: usize = 8;

fn auto(s: &Luma) -> &AutoUpdate {
    &me(s).update
}

fn auto_mut(s: &mut Luma) -> &mut AutoUpdate {
    &mut me_mut(s).update
}

pub(crate) fn followed(s: &Luma, stored: Option<&str>) -> Channel {
    stored
        .and_then(Channel::parse)
        .unwrap_or(auto(s).updater.build().channel.default_choice())
}

pub(crate) fn build(s: &Luma) -> &luma_update::manifest::Current {
    auto(s).updater.build()
}

/// Mirror the updater's status, and poll it. A no-op for a build that cannot
/// update. A host with the cloud turned off does not poll: it must never
/// reach the network on its own.
pub(crate) fn watch_updates(s: &mut Luma) {
    if Runtime::with(|runtime| runtime.cloud) && luma_update::library::Source::current().is_some() {
        s.after(FIRST_CHECK, poll_fixture_library);
    }
    if auto(s).updater.unavailable().is_some() {
        return;
    }
    mirror_updates(s);
    if !Runtime::with(|runtime| runtime.cloud) {
        return;
    }
    auto_mut(s).polling = true;
    s.after(FIRST_CHECK, poll);
}

fn poll(s: &mut Luma, _: &mut Tx) {
    let update = auto(s);
    if update.enabled == Some(true) {
        update.check(false);
    }
    s.after(luma_update::POLL_INTERVAL, poll);
}

/// The fixture library follows the `auto_update` setting on a poll of its
/// own: a build that cannot replace itself still takes new fixtures. Silent:
/// a library that arrives is the next launch's, and the fixture chooser says
/// so.
fn poll_fixture_library(s: &mut Luma, _: &mut Tx) {
    if auto(s).enabled == Some(true) {
        fetch_fixture_library();
    }
    s.after(luma_update::POLL_INTERVAL, poll_fixture_library);
}

fn fetch_fixture_library() {
    let Some(source) = luma_update::library::Source::current() else {
        return;
    };
    let Ok(storage) = luma_core::library::config_dir() else {
        return;
    };
    luma_update::library::check(source, storage.fixture_library_dir(), || {
        let resources_root = luma_lib::resources::resources_root().ok()?;
        luma_lib::fixtures::library::in_use(&resources_root)
    });
}

/// Mirror the updater's status into the state as it changes, for as long as
/// it is the updater in use.
fn mirror_updates(s: &mut Luma) {
    let updater = Arc::clone(&auto(s).updater);
    let statuses = updater.subscribe();
    listen(s, updater, statuses);
}

fn listen(s: &Luma, updater: Arc<Updater>, mut statuses: tokio::sync::watch::Receiver<Status>) {
    s.spawn(
        async move {
            let open = statuses.changed().await.is_ok();
            (open, statuses)
        },
        move |s, (open, mut statuses), tx| {
            if !open || !Arc::ptr_eq(&auto(s).updater, &updater) {
                return;
            }
            auto_mut(s).status = statuses.borrow_and_update().clone();
            announce_update(s, tx);
            listen(s, updater, statuses);
        },
    );
}

/// Apply a read of the `auto_update` setting. Turning it on checks now rather
/// than at the next tick of the hourly poll; the launch read is not a turn,
/// and leaves the first check to the poll.
pub(crate) fn set_auto_update(s: &mut Luma, enabled: bool) {
    let update = auto_mut(s);
    let turned_on = enabled && update.enabled == Some(false);
    update.enabled = Some(enabled);
    if turned_on && update.polling {
        update.check(false);
    }
}

/// Apply a read of the `update_channel` setting: the stored channel, or the
/// build's own while none is. A change after the launch read is someone
/// switching, and checks the new channel now, polling or not, like "Check
/// for Updates…": they asked.
pub(crate) fn set_update_channel(s: &mut Luma, stored: Option<&str>) {
    let channel = followed(s, stored);
    let update = auto_mut(s);
    let switched = update.updater.set_channel(channel);
    let first = !std::mem::replace(&mut update.channel_read, true);
    if switched && !first {
        update.check(true);
    }
}

/// The menu's "Check for Updates…": ask now, and show the answer where the
/// About section says it.
pub fn check_for_updates(s: &mut Luma, tx: &mut Tx) {
    auto(s).check(true);
    crate::page::open_about(s, tx);
}

/// Sync found this build behind the server's data: fetch the update now,
/// polling or not, as a check someone asked for, so a failure is said.
pub fn fetch_required_update(s: &mut Luma) {
    auto(s).check(true);
}

/// Someone answered [`required`] with "Not now": the app shows for the rest
/// of this run.
pub fn update_put_off(s: &Luma) -> bool {
    auto(s).put_off
}

/// Raise the ready dialog the first time a version is on disk. A dialog
/// already up is waited out: the venue picker is up at every launch, and an
/// update that landed under it would otherwise never be announced.
fn announce_update(s: &mut Luma, tx: &mut Tx) {
    let update = auto(s);
    let Status::Updated {
        version, changes, ..
    } = &update.status
    else {
        return;
    };
    if update.announced.as_ref() == Some(version) {
        return;
    }
    // The required screen has the restart button already.
    if s.shell.gate == Some(Gate::UpdateRequired) && !update.put_off {
        return;
    }
    if s.shell.overlay.is_some() {
        if !update.announce_pending {
            auto_mut(s).announce_pending = true;
            s.after(ANNOUNCE_RETRY, |s, tx| {
                auto_mut(s).announce_pending = false;
                announce_update(s, tx);
            });
        }
        return;
    }
    let (version, changes) = (version.clone(), changes.clone());
    auto_mut(s).announced = Some(version);
    me_mut(s).ready = Some(Ready { changes });
    raise_ready(s);
    let _ = tx;
}

fn raise_ready(s: &mut Luma) {
    s.open_overlay(AreaOverlay {
        context: context::UPDATE_READY,
        view: ready_view,
        dismiss: Some(close_ready),
    });
}

/// A dialog raised over the ready prompt (the launch's venue picker) takes
/// the one overlay slot; the prompt comes back once that one has gone.
pub(crate) fn on_frame(s: &mut Luma) -> bool {
    if me(s).ready.is_some() && s.shell.overlay.is_none() {
        raise_ready(s);
        return true;
    }
    false
}

fn close_ready(s: &mut Luma, _: &mut Tx) {
    me_mut(s).ready = None;
    s.shell.overlay = None;
}

fn relaunch_from_dialog(s: &mut Luma, tx: &mut Tx) {
    close_ready(s, tx);
    restart_to_update(s, tx);
}

// On Linux the running executable moves with the old bundle. Rune's
// default relaunch resolves /proc/self/exe after that path has gone.
#[cfg(target_os = "linux")]
static RESTART: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

#[cfg(target_os = "linux")]
pub fn exec_installed_update() {
    use std::os::unix::process::CommandExt;
    if let Some(path) = RESTART.get() {
        let error = std::process::Command::new(path)
            .args(std::env::args_os().skip(1))
            .exec();
        eprintln!("Could not restart {}: {error}", path.display());
    }
}

fn restart_to_update(s: &mut Luma, tx: &mut Tx) {
    if let Status::Updated { restart, .. } = &auto(s).status {
        #[cfg(target_os = "linux")]
        {
            RESTART.get_or_init(|| restart.clone());
            s.wind_down(tx, |tx| tx.quit());
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = restart;
            s.wind_down(tx, |tx| tx.relaunch());
        }
    }
}

/// Downloading and installing say nothing here: an update the user has
/// not asked for should not ask for attention until it is ready.
pub fn update_item(s: &Luma) -> Option<El> {
    let Status::Updated { version, .. } = &auto(s).status else {
        return None;
    };
    let label = format!("Restart to update to {version}");
    Some(
        row()
            .key("settings/update-restart")
            .gap(6.)
            .items_center()
            .cursor(rune::Cursor::Pointer)
            .hover_group()
            .child(
                IconName::RotateRight
                    .el(11.)
                    .color(glass::ink(glass::TEXT_TERTIARY))
                    .group_color(glass::ink(0.95)),
            )
            .child(
                text(label.clone())
                    .font(fonts::sans(12., fonts::REGULAR))
                    .color(glass::ink(glass::TEXT_TERTIARY))
                    .group_color(glass::ink(0.95)),
            )
            .on_press_tx(restart_to_update)
            .agent_node(Role::Button, label),
    )
}

pub fn required(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    const TITLE: &str = "Update Luma to continue";
    const WHY: &str = "This version can no longer sync with your library.";
    const PUT_OFF: &str = "Changes made before updating are not saved.";
    let update = auto(s);
    let ready = matches!(update.status, Status::Updated { .. });
    let progress = progress(update).unwrap_or_default();
    let line = |words: &'static str| {
        text(words)
            .font(fonts::sans(16., fonts::REGULAR))
            .color(glass::ink(glass::TEXT_SECONDARY))
            .agent_node(Role::Text, words)
    };
    let action = if ready {
        luma_ui::button("Restart to Update", Enabled::Yes)
            .key("settings/required-restart")
            .on_press_tx(restart_to_update)
            .agent_node(Role::Button, "Restart to Update")
    } else {
        luma_ui::button(
            "Check Again",
            Enabled::from(!update.status.busy() && update.updater.unavailable().is_none()),
        )
        .key("settings/required-check")
        .on_press(fetch_required_update)
        .agent_node(Role::Button, "Check Again")
    };
    col()
        .grow(1.0)
        .items_center()
        .justify_center()
        .gap(12.)
        .child(
            text(TITLE)
                .font(fonts::sans(15., fonts::REGULAR))
                .color(glass::ink(0.95))
                .agent_node(Role::Text, TITLE),
        )
        .child(line(WHY))
        .child(
            el().h(LINE)
                .child(
                    text(progress.clone())
                        .font(fonts::sans(16., fonts::REGULAR))
                        .color(glass::ink(glass::TEXT_SECONDARY)),
                )
                .agent_node(Role::Text, progress),
        )
        .child(action.el())
        .child(el().h(12.))
        .child(
            luma_ui::button("Not Now", Enabled::Yes)
                .key("settings/required-not-now")
                .on_press_tx(|s: &mut Luma, tx| {
                    auto_mut(s).put_off = true;
                    if s.shell.gate == Some(Gate::UpdateRequired) {
                        s.shell.gate = None;
                    }
                    announce_update(s, tx);
                })
                .agent_node(Role::Button, "Not Now")
                .el(),
        )
        .child(line(PUT_OFF))
}

fn progress(update: &AutoUpdate) -> Option<String> {
    match (update.updater.unavailable(), &update.status) {
        (Some(reason), _) => Some(reason.to_string()),
        (None, Status::Checking) => Some("Checking for updates…".into()),
        (None, Status::Downloading { version }) => Some(format!("Downloading {version}…")),
        (None, Status::Installing { version }) => Some(format!("Installing {version}…")),
        (None, Status::Updated { version, .. }) => Some(format!(
            "Luma {version} is installed and runs after a restart."
        )),
        (None, Status::UpToDate) => Some("Luma is up to date.".into()),
        // The updater logged why; a person reads that it did not happen.
        (None, Status::Errored(_)) => Some("Could not check for updates.".into()),
        (None, Status::Idle) => None,
    }
}

pub(crate) fn about(s: &Luma) -> (Option<El>, Option<String>) {
    let update = auto(s);
    let button = matches!(update.status, Status::Updated { .. }).then(|| {
        luma_ui::button("Restart to Update", Enabled::Yes)
            .key("settings/restart-to-update")
            .on_press_tx(restart_to_update)
            .agent_node(Role::Button, "Restart to Update")
            .el()
    });
    (button, progress(update))
}

fn ready_view(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let Some(state) = &me(s).ready else {
        return el();
    };
    const TITLE: &str = "New version ready";
    let (groups, more) = shown(&state.changes);
    let more = (more > 0).then(|| format!("and {more} more"));
    let lines =
        groups.iter().map(|(_, lines)| lines.len()).sum::<usize>() + usize::from(more.is_some());
    let size = MorphSize::new(WIDTH, height(groups.len(), lines));
    let mut list = col().gap(LIST_GAP).child(
        text(TITLE)
            .font(fonts::sans(15., fonts::REGULAR).lh(TITLE_LINE))
            .color(glass::ink(0.95))
            .agent_node(Role::Text, TITLE),
    );
    for (version, lines) in groups {
        list = list.child(header(version));
        for line in lines {
            list = list.child(change(line));
        }
    }
    if let Some(more) = more {
        list = list.child(
            text(more.clone())
                .font(fonts::sans(13., fonts::REGULAR).lh(LINE))
                .color(glass::ink(0.45))
                .agent_node(Role::Text, more),
        );
    }
    let card = col()
        .w_full()
        .h_full()
        .justify_between()
        .padding(20.)
        .gap(16.)
        .child(list)
        .child(
            row()
                .justify_end()
                .gap(8.)
                .child(
                    float::btn("Later", "settings/update-later")
                        .on_press_tx(close_ready)
                        .agent_node(Role::Button, "Later"),
                )
                .child(
                    float::btn_primary("Relaunch")
                        .key("settings/update-relaunch")
                        .on_press_tx(relaunch_from_dialog)
                        .agent_node(Role::Button, "Relaunch"),
                ),
        );
    morph::fixed_card("Update ready dialog", size, card)
}

fn shown(changes: &[Change]) -> (Vec<(String, Vec<String>)>, usize) {
    let mut room = SHOWN_CHANGES;
    let mut more = 0;
    let mut groups = Vec::new();
    for change in changes {
        let take = change.lines.len().min(room);
        room -= take;
        more += change.lines.len() - take;
        if take > 0 {
            groups.push((change.label().to_string(), change.lines[..take].to_vec()));
        }
    }
    (groups, more)
}

fn header(version: String) -> El {
    el().pt(HEADER_GAP).child(
        text(version.clone())
            .font(fonts::sans(11., fonts::REGULAR).lh(LINE))
            .color(glass::ink(0.45))
            .agent_node(Role::Text, version),
    )
}

/// One changelog line: a dot and the words, on one line. The lines are at
/// most eight words, so the ellipsis is a guard rather than the rule.
fn change(line: String) -> El {
    row()
        .items_center()
        .gap(BULLET_INDENT - BULLET)
        .child(
            el().size(BULLET, BULLET)
                .radius(BULLET / 2.)
                .fill(glass::ink(0.4)),
        )
        .child(
            text(line.clone())
                .font(fonts::sans(13., fonts::REGULAR).lh(LINE))
                .color(glass::ink(0.7))
                .truncate()
                .shrink(),
        )
        .agent_node(Role::Text, line)
}

const WIDTH: f32 = 400.0;
const TITLE_LINE: f32 = 20.0;
/// Every row under the title is one line this tall.
const LINE: f32 = 18.0;
const LIST_GAP: f32 = 4.0;
/// Extra room above a version, so it reads as the start of a group.
const HEADER_GAP: f32 = 6.0;
const BULLET: f32 = 4.0;
const BULLET_INDENT: f32 = 14.0;

/// The card's height for `headers` versions and `lines` rows of text under
/// them, which it fits exactly: every row is one line.
fn height(headers: usize, lines: usize) -> f32 {
    // Padding, the title, the gap above the buttons, and the buttons.
    const PROMPT: f32 = 20.0 + TITLE_LINE + 16.0 + 32.0 + 20.0;
    let rows = (headers + lines) as f32;
    PROMPT + rows * (LIST_GAP + LINE) + headers as f32 * HEADER_GAP
}
