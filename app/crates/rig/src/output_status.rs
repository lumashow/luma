use std::time::Duration;

use luma_core::Luma;
use luma_core::keymap::context;
use luma_core::shell::{AreaOverlay, Overlay};
use luma_lib::models::patch::{Arriving, DmxRoute, NetworkInterface, OutputDevice, OutputHealth};
use luma_lib::settings::{AppSettings, key};
use luma_ui::dialog::morph::{self, MorphSize, MorphTransition};
use luma_ui::float;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{fonts, ladder, rpx};
use rune::{Cursor, Cx, El, Span, Tx, col, el, row, text};

use crate::page;
use crate::{rig, rig_ref};

const POLL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub(crate) enum OutputTab {
    #[default]
    Overview,
    Lasers,
    Hue,
}

impl OutputTab {
    fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Lasers => "Lasers",
            Self::Hue => "Hue",
        }
    }

    fn order(self) -> u8 {
        match self {
            Self::Overview => 0,
            Self::Lasers => 1,
            Self::Hue => 2,
        }
    }
}

#[derive(Default)]
pub(crate) struct OutputStatus {
    /// `None` until a read lands, or on a host with no output.
    pub(crate) health: Option<OutputHealth>,
    pub(crate) devices: Vec<OutputDevice>,
    pub(crate) unavailable: Option<String>,
    pub(crate) routes: Vec<DmxRoute>,
    polling: bool,
    pub(crate) dialog_tab: OutputTab,
    tab_forward: bool,
    output_hover: bool,
    pub(crate) sending: bool,
    send_epoch: u64,
    pub(crate) hue_on: bool,
    pub(crate) hue_epoch: u64,
    pub(crate) laser_on: bool,
    pub(crate) max_dimmer: u8,
    /// The address Art-Net binds, `0.0.0.0` for all.
    pub(crate) artnet_interface: String,
    pub(crate) interfaces: Vec<NetworkInterface>,
    dimmer: DimmerWrite,
    pub(crate) interface_menu: bool,
}

#[derive(Default)]
struct DimmerWrite {
    /// A read of the settings in the meantime keeps this, not the older
    /// answer.
    wanted: Option<u8>,
    writing: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Verdict {
    Clean,
    /// Output is off: the stage shows the light, the rig does not.
    Preview,
    NotAnswering {
        device: String,
        /// The universes it leaves without any device.
        dark: Vec<i64>,
    },
    /// `none` when no universe is routed at all.
    Unrouted {
        universes: Vec<i64>,
        none: bool,
    },
}

impl Verdict {
    pub(crate) fn of(health: &OutputHealth) -> Option<Self> {
        if health.universes.is_empty() {
            return None;
        }
        if !health.sending {
            return Some(Self::Preview);
        }
        let missing = health.universes.iter().find_map(|u| match &u.arriving {
            Arriving::Missing { devices, .. } => devices.first().cloned(),
            _ => None,
        });
        if let Some(device) = missing {
            let dark = health
                .universes
                .iter()
                .filter(|u| matches!(&u.arriving, Arriving::Missing { dark: true, .. }))
                .map(|u| u.universe)
                .collect();
            return Some(Self::NotAnswering { device, dark });
        }
        let unrouted: Vec<i64> = health
            .universes
            .iter()
            .filter(|u| u.arriving == Arriving::Unrouted)
            .map(|u| u.universe)
            .collect();
        if !unrouted.is_empty() {
            return Some(Self::Unrouted {
                none: unrouted.len() == health.universes.len(),
                universes: unrouted,
            });
        }
        Some(Self::Clean)
    }

    fn alert(&self) -> bool {
        matches!(self, Self::NotAnswering { .. } | Self::Unrouted { .. })
    }
}

fn status(s: &mut Luma) -> &mut OutputStatus {
    &mut rig(s).output
}

pub(crate) fn watch(s: &mut Luma) {
    if status(s).polling {
        return;
    }
    status(s).polling = true;
    load_settings(s);
    poll(s);
}

fn poll(s: &mut Luma) {
    if s.venues.current().is_none() {
        status(s).polling = false;
        return;
    }
    let epoch = rig_ref(s).output.send_epoch;
    let (health, devices, routes) = (
        s.library.output_health(),
        s.library.output_devices(),
        s.library.dmx_routes(),
    );
    let read = async move { (health.await, devices.await, routes.await) };
    s.spawn_if(read, move |s, (health, devices, routes), _| {
        s.after(POLL, |s, _| poll(s));
        let mut health = health.ok();
        // A host with no output says so in the seam's own sentence, as a
        // not-found; anything else is a bug, logged.
        let (devices, unavailable) = match devices {
            Ok(devices) => (devices, None),
            Err(error) => (
                Vec::new(),
                Some(match error.command() {
                    Some(luma_lib::error::CommandError::NotFound(message)) => message.clone(),
                    _ => {
                        log::warn!("could not list DMX devices: {error}");
                        "Could not list the DMX devices.".into()
                    }
                }),
            ),
        };
        let routes = routes.unwrap_or_default();
        let status = status(s);
        // If the user flipped Send to fixtures while this poll was in flight,
        // keep the user's newer sending bit instead of snapping back for 1s.
        if status.send_epoch != epoch
            && let Some(h) = health.as_mut()
        {
            h.sending = status.sending;
        }
        if status.health == health
            && status.devices == devices
            && status.unavailable == unavailable
            && status.routes == routes
        {
            return false;
        }
        status.health = health;
        status.devices = devices;
        status.unavailable = unavailable;
        status.routes = routes;
        true
    });
}

pub(crate) fn load_settings(s: &mut Luma) {
    let epoch = rig_ref(s).output.send_epoch;
    let pending = s.library.settings();
    s.spawn(pending, move |s, values, _| match values {
        Ok(values) => {
            if rig_ref(s).output.send_epoch == epoch {
                settings_landed(s, &values);
            }
        }
        Err(error) => log::warn!("could not read the output settings: {error}"),
    });
}

pub(crate) fn settings_landed(s: &mut Luma, values: &AppSettings) {
    let status = status(s);
    status.max_dimmer = status.dimmer.wanted.unwrap_or(values.max_dimmer);
    status.artnet_interface = values.artnet_interface.clone();
    status.sending = values.dmx_output_enabled;
}

fn verdict(s: &Luma) -> Option<Verdict> {
    rig_ref(s).output.health.as_ref().and_then(Verdict::of)
}

/// Lasers keep their own switch, under Rig's Output: a beam is not a lamp,
/// and nothing should arm one on the way to turning the wash on.
fn set_sending(s: &mut Luma, on: bool) {
    let epoch = {
        let st = status(s);
        st.send_epoch = st.send_epoch.wrapping_add(1);
        st.hue_epoch = st.hue_epoch.wrapping_add(1);
        st.sending = on;
        st.hue_on = on;
        if let Some(health) = st.health.as_mut() {
            health.sending = on;
        }
        st.send_epoch
    };
    // Optimistically flip the Hue page's cached toggle so it switches on the
    // exact same frame as Send to fixtures.
    if let Some(venue) = s.venues.current().map(str::to_owned)
        && let Some(hue_out) = crate::page_mut(s, &venue)
            .and_then(|p| p.data.as_mut())
            .and_then(|d| d.hue.output.as_mut())
    {
        hue_out.on = on;
    }
    let dmx = s
        .library
        .set_setting(key::DMX_OUTPUT_ENABLED, if on { "true" } else { "false" });
    let hue = s.library.set_hue_output(on);
    let both = async move { (dmx.await, hue.await) };
    s.spawn(both, move |s, (dmx, hue), _| {
        if rig_ref(s).output.send_epoch != epoch {
            return;
        }
        if let Err(error) = dmx {
            let st = status(s);
            st.sending = !on;
            if let Some(health) = st.health.as_mut() {
                health.sending = !on;
            }
            s.report_failure("Output was not switched", error);
        }
        if let Ok(output) = hue {
            status(s).hue_on = output.on;
            if let Some(venue) = s.venues.current().map(str::to_owned)
                && let Some(data) = crate::page_mut(s, &venue).and_then(|p| p.data.as_mut())
            {
                data.hue.output = Some(output);
            }
        }
    });
}

/// The level goes on screen at once and the write
/// follows it: a fill that waited for the write would trail the pointer.
///
/// One write at a time, and the last level asked for is the last one
/// written: a drag is a burst of moves, and writes sent side by side land in
/// any order, so the database could end on a level from halfway along.
pub(crate) fn set_max_dimmer(s: &mut Luma, level: u8) {
    let status = status(s);
    status.max_dimmer = level;
    status.dimmer.wanted = Some(level);
    if !status.dimmer.writing {
        write_max_dimmer(s, level);
    }
}

fn write_max_dimmer(s: &mut Luma, level: u8) {
    status(s).dimmer.writing = true;
    let pending = s.library.set_setting(key::MAX_DIMMER, &level.to_string());
    s.spawn(pending, move |s, result, _| {
        let dimmer = &mut status(s).dimmer;
        dimmer.writing = false;
        match result {
            Ok(()) => match dimmer.wanted {
                Some(next) if next != level => write_max_dimmer(s, next),
                _ => dimmer.wanted = None,
            },
            Err(error) => {
                dimmer.wanted = None;
                s.report_failure("The brightness limit was not saved", error);
                load_settings(s);
            }
        }
    });
}

fn set_artnet_interface(s: &mut Luma, address: String) {
    status(s).artnet_interface = address.clone();
    let pending = s.library.set_setting(key::ARTNET_INTERFACE, &address);
    s.spawn(pending, |s, result, _| {
        if let Err(error) = result {
            s.report_failure("The network port was not saved", error);
        }
        load_settings(s);
    });
}

pub(crate) fn toggle_interface_menu(s: &mut Luma) {
    let status = status(s);
    status.interface_menu = !status.interface_menu;
    if status.interface_menu {
        let pending = s.library.network_interfaces();
        s.spawn(pending, |s, found, _| {
            self::status(s).interfaces = found.unwrap_or_default();
        });
    }
}

pub(crate) fn close_interface_menu(s: &mut Luma) {
    status(s).interface_menu = false;
}

pub(crate) fn choose_interface(s: &mut Luma, address: String) {
    status(s).interface_menu = false;
    set_artnet_interface(s, address);
}

pub(crate) fn rescan(s: &mut Luma) {
    let pending = s.library.rescan_outputs();
    s.spawn(pending, |s, result, _| {
        if let Err(error) = result {
            s.report_failure("Could not look for devices", error);
        }
    });
}

pub(crate) fn dialog_open(s: &Luma) -> bool {
    matches!(&s.shell.overlay, Some(Overlay::Area(area)) if area.context == context::OUTPUT)
}

pub(crate) fn showing_tab(s: &Luma, tab: OutputTab) -> bool {
    dialog_open(s) && rig_ref(s).output.dialog_tab == tab
}

pub(crate) fn open_dialog(s: &mut Luma, tab: OutputTab) {
    if let Some(venue) = s.venues.current().map(str::to_owned) {
        page::open(s, venue.clone());
        match tab {
            OutputTab::Lasers => crate::lasers::watch(s, venue),
            OutputTab::Hue => crate::hue::watch(s, venue),
            OutputTab::Overview => {}
        }
    }
    load_settings(s);
    status(s).dialog_tab = tab;
    if !dialog_open(s) {
        s.open_overlay(AreaOverlay {
            context: context::OUTPUT,
            view: output_dialog,
            dismiss: Some(|s, _| close_dialog(s)),
        });
    }
}

pub(crate) fn show_tab(s: &mut Luma, tab: OutputTab) {
    let st = status(s);
    if st.dialog_tab != tab {
        st.tab_forward = tab.order() >= st.dialog_tab.order();
        st.dialog_tab = tab;
    }
    if let Some(venue) = s.venues.current().map(str::to_owned) {
        match tab {
            OutputTab::Lasers => crate::lasers::watch(s, venue),
            OutputTab::Hue => crate::hue::watch(s, venue),
            OutputTab::Overview => load_settings(s),
        }
    }
}

fn close_dialog(s: &mut Luma) {
    status(s).interface_menu = false;
    if let Some(venue) = s.venues.current().map(str::to_owned) {
        page::close_menus(s, &venue);
    }
    if dialog_open(s) {
        s.shell.overlay = None;
    }
}

pub(crate) fn open_rig_output(s: &mut Luma, _tx: &mut Tx) {
    open_dialog(s, OutputTab::Overview);
}

fn output_dialog(s: &Luma, cx: &mut Cx<Luma>) -> El {
    let tab = rig_ref(s).output.dialog_tab;
    let venue = s.venues.current();
    let page = venue.and_then(|v| rig_ref(s).pages.get(v));

    let mut tabs = vec![OutputTab::Overview];
    if page.is_some_and(|p| p.has_lasers()) || tab == OutputTab::Lasers {
        tabs.push(OutputTab::Lasers);
    }
    tabs.push(OutputTab::Hue);

    let mut segments = float::segmented();
    for item in tabs {
        let active = tab == item;
        segments = segments.child(
            float::segment(
                item.label(),
                active,
                &format!("rig/out-tab-{}", item.label()),
            )
            .on_press(move |s: &mut Luma| show_tab(s, item))
            .agent_node(Role::Toggle, item.label())
            .agent_focused(active),
        );
    }

    let header = float::header_band()
        .child(segments)
        .child(el().grow(1.0))
        .child(send_to_fixtures(
            rig_ref(s).output.sending,
            "rig/output-dialog-send",
        ));

    let body = match page {
        None => float::empty_row("Reading output…"),
        Some(page) => match tab {
            OutputTab::Overview => crate::outputs::outputs(page, &rig_ref(s).output, s),
            OutputTab::Lasers => crate::lasers::lasers(page, cx),
            OutputTab::Hue => crate::hue::hue(page),
        },
    };

    let transition = if rig_ref(s).output.tab_forward {
        MorphTransition::Forward
    } else {
        MorphTransition::Back
    };

    let content = col()
        .key("rig/output-dialog")
        .w_full()
        .h_full()
        .child(header)
        .child(morph::pane("rig/output", &tab, transition, body));

    morph::fixed_card("Output", MorphSize::new(760.0, 540.0), content)
}

pub fn lasers_on(s: &Luma) -> bool {
    rig_ref(s).output.laser_on
}

pub fn stop_lasers(s: &mut Luma) {
    let pending = s.library.set_laser_output(false);
    s.spawn(pending, |s, result, _| {
        if result.is_ok() {
            status(s).laser_on = false;
        }
    });
}

pub fn footer_items(s: &Luma, _cx: &mut Cx<Luma>) -> Vec<El> {
    if s.venues.current().is_none() {
        return Vec::new();
    }
    vec![footer_output(s, verdict(s).as_ref())]
}

const VERDICT_KEY: &str = "rig/output-verdict";

fn footer_output(s: &Luma, verdict: Option<&Verdict>) -> El {
    let sending = rig_ref(s).output.sending;
    let hovered = rig_ref(s).output.output_hover;
    let open = dialog_open(s);

    let label = match verdict {
        Some(Verdict::Clean) => "Physical output · Live".to_string(),
        Some(Verdict::NotAnswering { device, .. }) => format!("Physical output · {device} offline"),
        Some(Verdict::Unrouted { .. }) => "Physical output · Not routed".to_string(),
        Some(Verdict::Preview) | None => "Physical output".to_string(),
    };
    let fault = matches!(verdict, Some(Verdict::NotAnswering { .. }));
    let alert = verdict.is_some_and(Verdict::alert);
    let fg = if fault {
        at_lightness(ladder::danger(), 0.80)
    } else if hovered || open {
        ladder::foreground()
    } else {
        ladder::foreground_90()
    };

    let dot = match verdict {
        Some(Verdict::Clean) => Some(
            el().size(rpx(6.), rpx(6.))
                .radius(rpx(3.))
                .fill(ladder::status_ok()),
        ),
        Some(Verdict::NotAnswering { .. }) => Some(
            el().size(rpx(6.), rpx(6.))
                .radius(rpx(3.))
                .fill(ladder::danger()),
        ),
        Some(Verdict::Unrouted { .. }) => Some(
            el().size(rpx(6.), rpx(6.))
                .radius(rpx(3.))
                .fill(ladder::status_warn()),
        ),
        _ => None,
    };

    let mut label_text = text(label.clone())
        .font(fonts::sans(
            rpx(12.),
            if alert {
                fonts::SEMIBOLD
            } else {
                fonts::REGULAR
            },
        ))
        .color(fg);
    if hovered || open {
        label_text = label_text.spans(vec![Span {
            start: 0,
            end: u32::try_from(label.len()).unwrap_or(u32::MAX),
            color: Some(fg),
            underline: Some(fg.alpha(0.55)),
            ..Span::default()
        }]);
    }

    let trigger = row()
        .key(VERDICT_KEY)
        .h(rpx(24.))
        .px(rpx(4.))
        .items_center()
        .gap(rpx(6.))
        .cursor(Cursor::Pointer)
        .on_hover_change(|s: &mut Luma, over: bool, _: &mut Tx| {
            status(s).output_hover = over;
        })
        .on_press(|s: &mut Luma| {
            if dialog_open(s) {
                close_dialog(s);
            } else {
                open_dialog(s, OutputTab::Overview);
            }
        })
        .children(dot)
        .child(label_text)
        .agent_node(Role::Button, label)
        .agent_focused(open);

    row()
        .key("rig/footer-output")
        .items_center()
        .gap(rpx(6.))
        .child(
            el().key("rig/send-to-fixtures")
                .h(rpx(24.))
                .items_center()
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut Luma| set_sending(s, !sending))
                .child(float::checkbox(sending))
                .agent_node(Role::Toggle, "Send to fixtures")
                .agent_focused(sending),
        )
        .child(trigger)
}

/// `color` with its HSL lightness set to `l`.
fn at_lightness(color: rune::Color, l: f32) -> rune::Color {
    let [r, g, b, _] = luma_ui::color::to_srgb(color);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let delta = max - min;
    if delta <= f32::EPSILON {
        return luma_ui::color::hsla(0.0, 0.0, l, 1.0);
    }
    let lightness = (max + min) / 2.0;
    let s = delta / (1.0 - (2.0 * lightness - 1.0).abs());
    let h = if max == r {
        ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    } / 6.0;
    luma_ui::color::hsla(h, s, l, 1.0)
}

fn send_to_fixtures(on: bool, key: &'static str) -> El {
    row()
        .key(key)
        .h(rpx(24.))
        .px(rpx(4.))
        .items_center()
        .gap(rpx(8.))
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut Luma| set_sending(s, !on))
        .child(float::checkbox(on))
        .child(
            text("Send to fixtures")
                .font(fonts::sans(rpx(12.), fonts::REGULAR))
                .color(ladder::foreground_90()),
        )
        .agent_node(Role::Toggle, "Send to fixtures")
        .agent_focused(on)
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_lib::models::patch::UniverseHealth;

    fn health(sending: bool, universes: &[(i64, Arriving)]) -> OutputHealth {
        OutputHealth {
            sending,
            rate: None,
            notices: Vec::new(),
            universes: universes
                .iter()
                .map(|(universe, arriving)| UniverseHealth {
                    universe: *universe,
                    fixtures: 1,
                    arriving: arriving.clone(),
                })
                .collect(),
        }
    }

    #[test]
    fn a_device_not_answering_outranks_a_universe_with_no_route() {
        let verdict = Verdict::of(&health(
            true,
            &[
                (1, Arriving::Yes),
                (
                    2,
                    Arriving::Missing {
                        devices: vec!["Node 2".into()],
                        dark: true,
                    },
                ),
                (3, Arriving::Unrouted),
            ],
        ));
        assert_eq!(
            verdict,
            Some(Verdict::NotAnswering {
                device: "Node 2".into(),
                dark: vec![2]
            })
        );
    }

    #[test]
    fn output_off_is_preview_and_a_venue_with_no_routes_has_no_output() {
        assert_eq!(
            Verdict::of(&health(false, &[(1, Arriving::Off)])),
            Some(Verdict::Preview)
        );
        assert_eq!(
            Verdict::of(&health(true, &[(1, Arriving::Unrouted)])),
            Some(Verdict::Unrouted {
                none: true,
                universes: vec![1]
            })
        );
        assert_eq!(
            Verdict::of(&health(
                true,
                &[(1, Arriving::Yes), (2, Arriving::Unrouted)]
            )),
            Some(Verdict::Unrouted {
                none: false,
                universes: vec![2]
            })
        );
        assert_eq!(Verdict::of(&health(true, &[])), None);
    }
}
