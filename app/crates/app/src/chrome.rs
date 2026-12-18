use luma_core::Luma;
use luma_core::agent_links::ChatStatus;
use luma_core::keymap::{Action, Shortcut};
use luma_core::workspace::Mode;
use luma_ui::glass;
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, NodeFlags, Role};
use luma_ui::ladder;
use rune::{Cursor, Cx, El, Titlebar, Tx, el, row};

use crate::pages;

/// The chat header's height, so the two line up.
pub const HEIGHT: f32 = 44.0;
const CONTROL: f32 = 24.0;
const BAND_PAD: f32 = 12.0;
const BAND_GAP: f32 = 10.0;
#[cfg(target_os = "macos")]
const LIGHT: f32 = 14.0;
#[cfg(target_os = "macos")]
const LIGHT_GAP: f32 = 9.0;
#[cfg(not(target_os = "macos"))]
const LIGHT: f32 = 12.0;
#[cfg(not(target_os = "macos"))]
const LIGHT_GAP: f32 = 8.0;
const LIGHTS_WIDTH: f32 = BAND_PAD + 3.0 * LIGHT + 2.0 * LIGHT_GAP;
const MODE_SWITCH_WIDTH: f32 = 210.0;
const RIGHT_ANCHOR: f32 = BAND_PAD + MODE_SWITCH_WIDTH + BAND_GAP;

/// macOS keeps its own traffic lights, moved into the band; elsewhere the band
/// draws its own (`window_controls`).
pub fn titlebar() -> Titlebar {
    let bar = Titlebar::new(HEIGHT).traffic_lights(BAND_PAD, (HEIGHT - LIGHT) / 2.0);
    if cfg!(target_os = "macos") {
        bar
    } else {
        bar.controls(false)
    }
}

/// Whether the band's left corner holds the window's lights: not in macOS
/// full screen, where the system hides them.
pub fn corner_lit(cx: &Cx<Luma>) -> bool {
    !(cfg!(target_os = "macos") && cx.is_full_screen())
}

fn left_toggle_x(lights: bool) -> f32 {
    if lights {
        LIGHTS_WIDTH + BAND_GAP
    } else {
        BAND_PAD
    }
}

/// The band: `trail` between the agent toggle on the left and the mode switch
/// on the right, both anchored over its ends so the trail never moves them.
pub fn band(s: &Luma, cx: &mut Cx<Luma>, bare: bool) -> El {
    let lights = corner_lit(cx);
    let anchored = !s.shell.settings_open && !bare;
    let (left, right) = if anchored {
        (left_toggle_x(lights) + CONTROL + BAND_GAP, RIGHT_ANCHOR)
    } else {
        (left_toggle_x(lights), BAND_PAD)
    };
    let mut trail = row()
        .key("title-bar/trail")
        .h_full()
        .grow(1.0)
        .shrink()
        .items_center()
        .gap(2.0);
    if s.shell.settings_open && !bare {
        trail = trail.child(luma_settings::back(s, cx));
    } else if !bare {
        // Tabs on the left; the venue beside the modes, the other setting
        // that holds in every mode.
        let tabs = pages::song_tabs(s, cx).unwrap_or_else(|| el().grow(1.0));
        trail = trail.child(tabs).child(pages::venue_crumb(s, cx));
    } else if pages::welcoming(s) && !s.shell.settings_open {
        trail = trail
            .child(el().grow(1.0))
            .child(pages::welcome_sign_out(s, cx));
    }
    let mut band = row()
        .key("title-bar")
        .w_full()
        .h(HEIGHT)
        .items_center()
        .gap(BAND_GAP)
        .pl(left)
        .pr(right)
        .fill(glass::window_trim())
        .window_drag()
        .child(trail)
        .agent_node(Role::Card, "Title bar");
    if anchored {
        band = band.child(agent_toggle(s, lights)).child(mode_switch(s));
    }
    band
}

fn agent_toggle(s: &Luma, lights: bool) -> El {
    let open = !s.shell.agent_hidden;
    let label = if open { "Hide agent" } else { "Show agent" };
    let toggle = if crate::shell::page_has_agent(s) {
        luma_ui::icon_toggle(IconName::PanelLeft, open)
            .key("agent-toggle")
            .on_press_tx(crate::shell::toggle_agent)
            .agent_node(Role::Button, label)
    } else {
        luma_ui::icon_button(IconName::PanelLeft, luma_ui::Enabled::No)
            .el()
            .key("agent-toggle")
            .agent_node_with(Role::Button, label, NodeFlags::disabled(true))
    };
    anchor(left_toggle_x(lights), None)
        .key("title-bar/agent")
        .child(toggle)
}

fn mode_switch(s: &Luma) -> El {
    let on = s.workspace.mode();
    let enabled = s.venues.current().is_some();
    let track = luma_ui::float::segmented()
        .key("modes")
        .w(MODE_SWITCH_WIDTH)
        .children(Mode::ALL.into_iter().map(|mode| {
            let label = mode.label();
            let status = s
                .workspace
                .of_mode(mode)
                .and_then(|slot| s.chat_status(&slot.target));
            let cell = luma_ui::float::segment(label, mode == on, format!("modes/{label}"))
                .gap(6.0)
                .children(status.map(|status| status_dot(status, label)))
                .help(mode_help(s, mode));
            let cell = if enabled {
                cell.on_press_tx(move |s: &mut Luma, tx: &mut Tx| {
                    crate::shell::set_mode(s, mode, tx)
                })
            } else {
                cell
            };
            cell.agent_node_with(Role::Toggle, label, NodeFlags::disabled(!enabled))
        }))
        .agent_node(Role::Card, "Modes");
    anchor(0.0, Some(BAND_PAD))
        .key("title-bar/modes")
        .child(track)
}

fn anchor(left: f32, right: Option<f32>) -> El {
    let slot = row().h(HEIGHT).items_center();
    match right {
        Some(right) => slot.pin(None, Some(0.0), Some(right), None),
        None => slot.pin(Some(left), Some(0.0), None, None),
    }
}

/// The tooltip follows a rebind.
fn mode_help(s: &Luma, mode: Mode) -> String {
    let action = match mode {
        Mode::Rig => Action::ShowRig,
        Mode::Arrange => Action::ShowArrange,
        Mode::Live => Action::ShowLive,
    };
    let key = Shortcut::of(action)
        .and_then(|row| row.keys(s.shell.shortcuts.value()).into_iter().next())
        .and_then(luma_ui::shortcut::Keystroke::parse)
        .map(|stroke| luma_ui::shortcut::binding_text(&[stroke]));
    match key {
        Some(key) => format!("{} · {key}", mode.label()),
        None => mode.label().to_owned(),
    }
}

fn status_dot(status: ChatStatus, subject: &str) -> El {
    let (color, word) = match status {
        ChatStatus::Working => (ladder::status_warn(), "working"),
        ChatStatus::Finished => (ladder::status_ok(), "finished"),
    };
    el().size(6.0, 6.0)
        .radius(3.0)
        .fill(color)
        .agent_node(Role::Text, format!("{subject} {word}"))
}

/// The shell draws these last, over any dialog: a modal that covered them
/// would be a window that can neither be moved nor closed.
pub fn window_controls() -> Option<El> {
    if cfg!(target_os = "macos") {
        return None;
    }
    let light = |id: &'static str, color: u32, act: fn(&mut Luma, &mut Tx)| {
        el().key(format!("window/{id}"))
            .size(LIGHT, LIGHT)
            .radius(LIGHT / 2.0)
            .fill(luma_ui::color::rgb(color))
            .cursor(Cursor::Pointer)
            .on_press_tx(act)
            .agent_node(Role::Button, id)
    };
    Some(
        row()
            .key("window")
            .pin(Some(0.0), Some(0.0), None, None)
            .w(LIGHTS_WIDTH)
            .h(HEIGHT)
            .pl(BAND_PAD)
            .items_center()
            .gap(LIGHT_GAP)
            .child(light("close", 0xff5f57, crate::quit::request))
            .child(light("minimize", 0xfebc2e, |_, tx| tx.minimize()))
            .child(light("maximize", 0x28c840, |_, tx| tx.toggle_maximized()))
            .agent_node(Role::Card, "Window controls"),
    )
}
