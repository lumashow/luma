//! Most rigs hang several of one projector, so what a projector is, its
//! diodes, scanner and beam, is set once for the venue.
//!
//! Laser output is off at every launch, and nothing reaches a DAC until
//! someone turns it on here.

mod window;

use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::time::Duration;

use luma_core::library::{LaserEdits, Lasers};
use luma_core::shell::Confirm;
use luma_core::{Event, LibraryError, Luma};
use luma_lib::laser::{FLICKER_RATE, Key, Preset, Projector, Settings, Window};
use luma_lib::models::lasers::{LaserDevice, LaserLink, LaserRoute};
use luma_ui::Borders as _;
use luma_ui::float::{self, Dismiss, RowState};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::scrub_number::{ScrubNumber, Scrubs};
use luma_ui::{fonts, ladder, rpx};
use rune::{
    Color, Cursor, Cx, Drag, El, Phase, ScrollSpec, Shape, Tx, canvas_with, col, el, row, text,
};

use crate::output_status::{self, OutputTab};
use crate::page::{self, Patch, plural};
use crate::{page_mut, rig};

/// The page's column: as wide as a projector's setup laid side by side.
const PAD: f32 = 16.0;
const GAP: f32 = 12.0;
const W_NAME: f32 = 92.0;
/// Every cell of a table is this wide, so numbers stacked in rows stand in
/// columns.
const CELL: f32 = 104.0;
const LIMIT_BOX: f32 = 220.0;
const HANDLE: f32 = 10.0;
const POLL: Duration = Duration::from_secs(1);
const FIRST_LIMIT: [[f64; 2]; 4] = [[-0.9, -0.9], [0.9, -0.9], [0.9, 0.9], [-0.9, 0.9]];
const EVERY: &str = "Projectors";

#[derive(Default)]
pub(crate) struct State {
    /// The projector whose setup is open.
    more: Option<String>,
    details: bool,
    /// The projector whose DAC list is open.
    binding: Option<String>,
    /// The projector showing its test pattern, here and on its DAC.
    testing: Option<String>,
    /// Edits let go of and not yet written: the newest of each.
    edits: LaserEdits,
    writing: bool,
    /// The writes in hand move the window on the venue's graph, which makes
    /// them, all together, one step of the stage's undo.
    step: bool,
    window: window::State,
    /// The corner being dragged: its projector, which, and where it was
    /// when it was taken.
    limit_drag: Option<(String, usize, [f64; 2])>,
    polling: bool,
    pub(crate) scrubs: Scrubs,
}

impl Patch {
    pub(crate) fn laser_data(&self) -> Option<&Lasers> {
        self.data.as_ref().map(|data| &data.lasers)
    }

    pub(crate) fn has_lasers(&self) -> bool {
        self.laser_data()
            .is_some_and(|lasers| !lasers.rig.is_empty())
    }

    pub(crate) fn projector_name(&self, id: &str) -> String {
        self.row(id)
            .map(|row| row.label.clone().unwrap_or_else(|| row.model.clone()))
            .unwrap_or_else(|| "Projector".into())
    }
}

fn lasers_mut<'a>(s: &'a mut Luma, venue: &str) -> Option<&'a mut State> {
    page_mut(s, venue).map(|page| &mut page.lasers)
}

fn change(
    s: &mut Luma,
    venue: String,
    commit: bool,
    edit: impl FnOnce(&mut Lasers, &mut LaserEdits),
) {
    let Some(page) = page_mut(s, &venue) else {
        return;
    };
    let Some(data) = page.data.as_mut() else {
        return;
    };
    let mut shown_only = LaserEdits::default();
    edit(
        &mut data.lasers,
        if commit {
            &mut page.lasers.edits
        } else {
            &mut shown_only
        },
    );
    let rig_now = data.lasers.rig.clone();
    s.handle().update(move |s, tx| {
        s.emit(
            Event::LasersShown {
                venue: venue.clone(),
                rig: rig_now,
            },
            tx,
        );
        if commit {
            write(s, venue);
        }
    });
}

fn write(s: &mut Luma, venue: String) {
    let Some(page) = page_mut(s, &venue) else {
        return;
    };
    if page.lasers.writing || page.lasers.edits.is_empty() {
        return;
    }
    page.lasers.writing = true;
    let edits = std::mem::take(&mut page.lasers.edits);
    page.lasers.step |= edits.changes_graph();
    let pending = s.library.write_lasers(&venue, edits);
    s.spawn(pending, move |s, result, tx| {
        let failed = result.is_err();
        if let Err(error) = result {
            s.report_failure("The laser change was not saved", error);
        }
        let Some(page) = page_mut(s, &venue) else {
            return;
        };
        page.lasers.writing = false;
        if !failed && !page.lasers.edits.is_empty() {
            return write(s, venue);
        }
        if std::mem::take(&mut page.lasers.step) && !failed {
            s.emit(
                Event::RememberVenue {
                    venue: venue.clone(),
                },
                tx,
            );
        }
        s.emit(Event::VenueWritten { venue }, tx);
    });
}

fn set_settings(
    s: &mut Luma,
    venue: String,
    projector: Option<String>,
    changes: Vec<(Key, f64)>,
    commit: bool,
) {
    change(s, venue, commit, move |lasers, edits| {
        let rig = &mut lasers.rig;
        let queued = edits.settings.entry(projector.clone()).or_default();
        for (key, value) in changes {
            let mut stored = Settings::default();
            stored.set(key, value);
            queued.insert(key.param().to_owned(), stored.get(key));
            match &projector {
                Some(id) => {
                    if let Some(held) = rig.projectors.iter_mut().find(|p| &p.id == id) {
                        held.settings.set(key, value);
                    }
                }
                None => {
                    rig.shared.set(key, value);
                    for held in rig.projectors.iter_mut().filter(|p| !p.own) {
                        held.settings.set(key, value);
                    }
                }
            }
        }
    });
}

fn set_own(s: &mut Luma, venue: String, projector: String, own: bool) {
    change(s, venue, true, move |lasers, edits| {
        let shared = lasers.rig.shared;
        if let Some(held) = lasers.rig.projectors.iter_mut().find(|p| p.id == projector) {
            held.own = own;
            if !own {
                for key in Key::ALL.into_iter().filter(|key| !key.is_own()) {
                    held.settings.set(key, shared.get(key));
                }
            }
            edits.settings.remove(&Some(projector.clone()));
            edits.own.insert(projector, own);
        }
    });
}

pub(super) fn set_window(s: &mut Luma, venue: String, window: Option<Window>, commit: bool) {
    if window.is_some_and(|window| window.check().is_err()) {
        return;
    }
    change(s, venue, commit, move |lasers, edits| {
        lasers.rig.window = window;
        edits.window = Some(window);
    });
}

fn set_limit(s: &mut Luma, venue: String, projector: String, limit: Option<Vec<[f64; 2]>>) {
    change(s, venue, true, move |lasers, edits| {
        if let Some(held) = lasers.rig.projectors.iter_mut().find(|p| p.id == projector) {
            held.limit.clone_from(&limit);
            edits.limits.insert(projector, limit);
        }
    });
}

/// Held here until the button comes up: a limit is written once, where it
/// was let go.
fn drag_limit(s: &mut Luma, venue: &str, travel: [f32; 2]) {
    let Some(page) = page_mut(s, venue) else {
        return;
    };
    let Some((projector, corner, from)) = page.lasers.limit_drag.clone() else {
        return;
    };
    let side = f64::from(rpx(LIMIT_BOX));
    let place = [
        (from[0] + f64::from(travel[0]) * 2. / side).clamp(-1., 1.),
        (from[1] - f64::from(travel[1]) * 2. / side).clamp(-1., 1.),
    ];
    let limit = page
        .data
        .as_mut()
        .and_then(|data| {
            data.lasers
                .rig
                .projectors
                .iter_mut()
                .find(|p| p.id == projector)
        })
        .and_then(|projector| projector.limit.as_mut());
    if let Some(held) = limit.and_then(|limit| limit.get_mut(corner)) {
        *held = place;
    }
}

fn drop_limit(s: &mut Luma, venue: String) {
    let dropped = page_mut(s, &venue).and_then(|page| {
        let (projector, _, _) = page.lasers.limit_drag.take()?;
        let limit = page.laser_data()?.rig.projector(&projector)?.limit.clone();
        Some((projector, limit))
    });
    if let Some((projector, limit)) = dropped {
        set_limit(s, venue, projector, limit);
    }
}

fn set_output(s: &mut Luma, venue: String, on: bool) {
    let pending = s.library.set_laser_output(on);
    s.spawn(pending, move |s, result, _| match result {
        Ok(output) => output_landed(s, &venue, output, None),
        Err(error) => s.report_failure("Laser output did not change", error),
    });
}

fn test(s: &mut Luma, venue: String, projector: Option<String>, tx: &mut Tx) {
    let Some(page) = page_mut(s, &venue) else {
        return;
    };
    page.lasers.testing.clone_from(&projector);
    let on_a_dac = page
        .laser_data()
        .is_some_and(|lasers| lasers.output.is_some());
    s.emit(Event::LaserTest(projector.clone()), tx);
    if !on_a_dac {
        return;
    }
    let pending = s.library.set_laser_test(projector);
    s.spawn(pending, move |s, result, _| match result {
        Ok(output) => output_landed(s, &venue, output, None),
        Err(error) => s.report_failure("The test pattern did not change", error),
    });
}

fn output_landed(
    s: &mut Luma,
    venue: &str,
    output: luma_lib::models::lasers::LaserOutput,
    devices: Option<Vec<LaserDevice>>,
) {
    rig(s).output.laser_on = output.on;
    if let Some(lasers) = page_mut(s, venue)
        .and_then(|page| page.data.as_mut())
        .map(|data| &mut data.lasers)
    {
        lasers.output = Some(output);
        if let Some(devices) = devices {
            lasers.devices = devices;
        }
    }
}

type Write = Pin<Box<dyn Future<Output = Result<(), LibraryError>> + Send>>;

fn bind(s: &mut Luma, venue: String, projector: String, device: Option<LaserDevice>) {
    if let Some(lasers) = lasers_mut(s, &venue) {
        lasers.binding = None;
    }
    let pending: Write = match &device {
        Some(device) => Box::pin(s.library.bind_laser(&projector, device)),
        None => Box::pin(s.library.unbind_laser(&projector)),
    };
    s.spawn(pending, move |s, result, _| {
        if let Err(error) = result {
            s.report_failure("The projector's DAC did not change", error);
        }
        page::reload(s, venue);
    });
}

fn toggle(s: &mut Luma, venue: &str, toggle: impl FnOnce(&mut State)) {
    if let Some(lasers) = lasers_mut(s, venue) {
        toggle(lasers);
    }
}

/// Polled: a link comes and goes on its own, and nothing else would say so.
pub(crate) fn watch(s: &mut Luma, venue: String) {
    let Some(lasers) = lasers_mut(s, &venue) else {
        return;
    };
    if lasers.polling {
        return;
    }
    lasers.polling = true;
    s.after(POLL, move |s, _| poll(s, venue));
}

fn poll(s: &mut Luma, venue: String) {
    let shown = output_status::showing_tab(s, OutputTab::Lasers);
    if !shown {
        if let Some(lasers) = lasers_mut(s, &venue) {
            lasers.polling = false;
        }
        return;
    }
    let pending = s.library.laser_output();
    s.spawn(pending, move |s, read, _| {
        if let Some((output, devices)) = read {
            output_landed(s, &venue, output, Some(devices));
        }
        s.after(POLL, move |s, _| poll(s, venue));
    });
}

pub(crate) fn lasers(page: &Patch, _cx: &mut Cx<Luma>) -> El {
    let Some(lasers) = page.laser_data() else {
        return el().grow(1.0);
    };
    col()
        .key("rig/venue-lasers")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .scroll(ScrollSpec::default())
        .child(
            col()
                .w_full()
                .padding(rpx(PAD))
                .gap(rpx(14.0))
                .child(output(page, lasers))
                .children(
                    lasers
                        .rig
                        .projectors
                        .iter()
                        .map(|projector| projector_card(page, lasers, projector)),
                )
                .child(window_card(page, lasers))
                .child(kind_card(page, lasers)),
        )
        .agent_node(Role::Card, "Lasers")
}

pub(crate) fn card() -> El {
    col()
        .radius(rpx(luma_ui::radius::PANEL))
        .fill(luma_ui::glass::ink(0.035))
        .border_all(1.0, luma_ui::glass::hairline(0.08))
}

pub(crate) fn head(title: impl Into<String>) -> El {
    row()
        .h(rpx(44.0))
        .px(rpx(PAD))
        .items_center()
        .gap(rpx(10.0))
        .child(
            text(title.into())
                .font(fonts::sans(rpx(13.0), fonts::MEDIUM))
                .color(ladder::foreground()),
        )
}

pub(crate) fn quiet(said: impl Into<String>) -> El {
    text(said.into())
        .wrap()
        .shrink()
        .min_w(0.0)
        .font(fonts::sans(rpx(11.5), fonts::REGULAR).lh(rpx(16.0)))
        .color(ladder::foreground_alpha(0.55))
}

/// A plate, so it reads as a button at rest.
pub(crate) fn action(label: &str, key: &str) -> El {
    float::chip()
        .key(key.to_string())
        .child(luma_ui::chip::chip_label(label))
}

pub(crate) fn status(said: impl Into<String>, dot: Color) -> El {
    row()
        .items_center()
        .gap(rpx(6.0))
        .min_w(0.0)
        .child(el().size(rpx(6.0), rpx(6.0)).radius(rpx(3.0)).fill(dot))
        .child(
            text(said.into())
                .truncate()
                .font(fonts::sans(rpx(11.5), fonts::REGULAR))
                .color(ladder::foreground_alpha(0.62)),
        )
}

fn scrubs_of<'a>(s: &'a mut Luma, venue: &str) -> &'a mut Scrubs {
    let rig = rig(s);
    if rig.pages.contains_key(venue) {
        &mut rig
            .pages
            .get_mut(venue)
            .expect("checked above")
            .lasers
            .scrubs
    } else {
        &mut rig.spare_scrubs
    }
}

/// `show` is the value in hand, `set` the one let go of.
#[allow(clippy::too_many_arguments)]
fn number(
    page: &Patch,
    id: String,
    unit: &'static str,
    value: f64,
    [min, max]: [f64; 2],
    step: f64,
    show: impl Fn(&mut Luma, f64) + 'static,
    set: impl Fn(&mut Luma, f64) + 'static,
) -> El {
    let venue = page.venue_id.clone();
    el().w(rpx(CELL)).child(
        ScrubNumber::new(
            id,
            value,
            min..=max,
            step,
            rpx(CELL - GAP),
            unit,
            move |s, value, _| {
                set(s, value);
            },
        )
        .on_preview(move |s, value, _| show(s, value))
        .build(&page.lasers.scrubs, move |s: &mut Luma| {
            scrubs_of(s, &venue)
        }),
    )
}

fn field(name: &'static str, control: El) -> El {
    float::field_row(name, control)
}

fn line(name: &'static str) -> El {
    row()
        .min_h(rpx(luma_ui::CONTROL_HEIGHT))
        .items_center()
        .gap(rpx(GAP))
        .child(float::label(name).w(rpx(W_NAME)))
}

fn group(title: &'static str) -> El {
    col().gap(rpx(8.0)).child(
        text(title)
            .pb(rpx(2.0))
            .font(fonts::sans(rpx(12.0), fonts::MEDIUM))
            .color(ladder::foreground_alpha(0.9)),
    )
}

fn disclosure(label: &'static str, open: bool, key: &str) -> El {
    float::chip()
        .key(key.to_string())
        .child(luma_ui::chip::chip_label(label))
        .child(
            if open {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            }
            .el(rpx(10.0))
            .color(ladder::foreground_alpha(0.55)),
        )
}

fn switch(on: bool) -> El {
    float::switch(if on { 1.0 } else { 0.0 })
}

fn output(page: &Patch, lasers: &Lasers) -> El {
    let Some(output) = &lasers.output else {
        let saying = "Laser output is not running on this machine.";
        return card()
            .child(head("Laser output").child(quiet(saying).agent_node(Role::Text, saying)));
    };
    let on = output.on;
    let venue = page.venue_id.clone();
    let bound = lasers
        .rig
        .projectors
        .iter()
        .filter(|projector| {
            lasers
                .routes
                .iter()
                .any(|route| route.fixture_id == projector.id)
        })
        .count();
    let saying = if on {
        format!("Armed · {}", plural(bound, "projector"))
    } else {
        "Disarmed".into()
    };
    card().child(
        head("Laser output")
            .child(
                quiet(saying.clone())
                    .grow(1.0)
                    .agent_node(Role::Text, saying),
            )
            .child(
                el().key("rig/laser-output")
                    .cursor(Cursor::Pointer)
                    .child(switch(on))
                    .on_press(move |s: &mut Luma| set_output(s, venue.clone(), !on))
                    .agent_node(Role::Toggle, "Laser output")
                    .agent_focused(on),
            ),
    )
}

fn window_card(page: &Patch, lasers: &Lasers) -> El {
    let shown = lasers.rig.window();
    let set = lasers.rig.window.is_some();
    let edge = |index: usize, name: &'static str, range: [f64; 2]| {
        let value = [shown.turn[0], shown.turn[1], shown.tilt[0], shown.tilt[1]][index];
        let to = move |value: f64| {
            let mut window = shown;
            match index {
                0 => window.turn[0] = value,
                1 => window.turn[1] = value,
                2 => window.tilt[0] = value,
                _ => window.tilt[1] = value,
            }
            window
        };
        let change = |commit: bool| {
            let venue = page.venue_id.clone();
            move |s: &mut Luma, value: f64| set_window(s, venue.clone(), Some(to(value)), commit)
        };
        field(
            name,
            number(
                page,
                format!("Laser window {name}"),
                "°",
                value.round(),
                range,
                1.,
                change(false),
                change(true),
            ),
        )
    };
    let saying = if set { "Custom" } else { "Auto-fitted" };
    let mut top = head("Window").child(quiet(saying).grow(1.0).agent_node(Role::Text, saying));
    if set {
        let venue = page.venue_id.clone();
        top = top.child(
            action("Reset", "rig/laser-window-fit")
                .on_press(move |s: &mut Luma| set_window(s, venue.clone(), None, true))
                .agent_node(Role::Button, "Fit to projectors"),
        );
    }
    card()
        .child(top)
        .child(
            col()
                .w_full()
                .px(rpx(PAD))
                .pb(rpx(PAD))
                .gap(rpx(12.0))
                .child(window::editor(page, lasers))
                .child(
                    row()
                        .w_full()
                        .gap(rpx(GAP))
                        .child(edge(0, "Left", [-180., 180.]))
                        .child(edge(1, "Right", [-180., 180.]))
                        .child(edge(2, "Bottom", [-90., 90.]))
                        .child(edge(3, "Top", [-90., 90.])),
                ),
        )
        .agent_node(Role::Row, "Laser window")
}

struct Kind<'a> {
    page: &'a Patch,
    /// `None` for the venue's, which every projector without its own
    /// follows.
    projector: Option<String>,
    name: String,
    settings: Settings,
}

impl Kind<'_> {
    fn key(&self, part: &str) -> String {
        format!(
            "rig/laser-{}-{part}",
            self.projector.as_deref().unwrap_or("every")
        )
    }

    fn change(&self, commit: bool) -> impl Fn(&mut Luma, Vec<(Key, f64)>) + 'static {
        let (venue, projector) = (self.page.venue_id.clone(), self.projector.clone());
        move |s, changes| set_settings(s, venue.clone(), projector.clone(), changes, commit)
    }

    fn number(&self, key: Key, reading: &str, unit: &'static str, scale: f64, step: f64) -> El {
        let (show, set) = (self.change(false), self.change(true));
        number(
            self.page,
            format!("{} {reading}", self.name),
            unit,
            self.settings.get(key) * scale,
            key.range().map(|edge| edge * scale),
            step,
            move |s, value| show(s, vec![(key, value / scale)]),
            move |s, value| set(s, vec![(key, value / scale)]),
        )
    }

    fn switch(&self, key: Key, word: &'static str, reading: &'static str) -> El {
        let on = self.settings.is_on(key);
        let set = self.change(true);
        row()
            .key(self.key(key.param()))
            .w(rpx(CELL))
            .items_center()
            .gap(rpx(6.0))
            .cursor(Cursor::Pointer)
            .child(switch(on))
            .child(quiet(word))
            .on_press(move |s: &mut Luma| set(s, vec![(key, if on { 0. } else { 1. })]))
            .agent_node(Role::Toggle, format!("{} {reading}", self.name))
            .agent_focused(on)
    }

    fn row(&self) -> El {
        let matched = self.settings.matches();
        let mut presets = float::segmented();
        for preset in Preset::ALL {
            let label = preset.name();
            let set = self.change(true);
            presets = presets.child(
                float::segment(label, matched == Some(preset), &self.key(label))
                    .on_press(move |s: &mut Luma| {
                        let to = Settings::preset(preset);
                        set(s, Settings::SHAPE.map(|key| (key, to.get(key))).to_vec());
                    })
                    .agent_node(Role::Toggle, format!("{} {label}", self.name))
                    .agent_focused(matched == Some(preset)),
            );
        }
        row()
            .flex_wrap()
            .items_end()
            .gap(rpx(GAP))
            .child(field("Preset", presets))
            .child(field(
                "Scan angle",
                self.number(Key::Angle, "scan angle", "°", 1., 1.),
            ))
            .child(field(
                "Scanner",
                self.number(Key::Speed, "scanner", "kpps", 1., 1.),
            ))
            .child(field(
                "Power cap",
                self.number(Key::Cap, "power cap", "%", 100., 1.),
            ))
    }

    fn details(&self) -> El {
        let diode = |label: &'static str, hue: f32| {
            row()
                .w(rpx(CELL))
                .items_center()
                .gap(rpx(6.0))
                .child(
                    el().size(rpx(6.0), rpx(6.0))
                        .radius(rpx(3.0))
                        .fill(luma_ui::color::hsla(hue / 360., 0.85, 0.6, 1.)),
                )
                .child(float::label(label))
        };
        let ttl = self.settings.is_on(Key::Ttl);
        let mut modulation = float::segmented();
        for (label, to) in [("Analog", false), ("On or off (TTL)", true)] {
            let set = self.change(true);
            modulation = modulation.child(
                float::segment(label, ttl == to, &self.key(label))
                    .on_press(move |s: &mut Luma| set(s, vec![(Key::Ttl, f64::from(u8::from(to)))]))
                    .agent_node(Role::Toggle, format!("{} {label}", self.name))
                    .agent_focused(ttl == to),
            );
        }
        let lumens = format!("{:.0} lumens of white", self.settings.lumens());
        let diodes = group("Diodes")
            .child(
                line("")
                    .child(diode("Red", 0.))
                    .child(diode("Green", 130.))
                    .child(diode("Blue", 215.)),
            )
            .child(
                line("Power")
                    .child(self.number(Key::PowerRed, "red power", "W", 1., 0.05))
                    .child(self.number(Key::PowerGreen, "green power", "W", 1., 0.05))
                    .child(self.number(Key::PowerBlue, "blue power", "W", 1., 0.05)),
            )
            .child(
                line("Wavelength")
                    .child(self.number(Key::WavelengthRed, "red wavelength", "nm", 1., 1.))
                    .child(self.number(Key::WavelengthGreen, "green wavelength", "nm", 1., 1.))
                    .child(self.number(Key::WavelengthBlue, "blue wavelength", "nm", 1., 1.)),
            )
            .child(
                line("Threshold")
                    .child(self.number(Key::FloorRed, "red threshold", "%", 100., 1.))
                    .child(self.number(Key::FloorGreen, "green threshold", "%", 100., 1.))
                    .child(self.number(Key::FloorBlue, "blue threshold", "%", 100., 1.)),
            )
            .child(line("Brightness").child(
                quiet(lumens.clone()).agent_node(Role::Text, format!("{}: {lumens}", self.name)),
            ))
            .child(line("Modulation").child(modulation));
        let beam = group("Beam")
            .child(line("Width").child(self.number(Key::Beam, "beam width", "mm", 1., 0.5)))
            .child(line("Divergence").child(self.number(
                Key::Divergence,
                "divergence",
                "mrad",
                1.,
                0.1,
            )))
            .child(line("Colour late by").child(self.number(
                Key::ColourDelay,
                "colour delay",
                "pts",
                1.,
                1.,
            )));
        row()
            .flex_wrap()
            .items_start()
            .gaps(rpx(36.0), rpx(24.0))
            .child(diodes)
            .child(beam)
    }
}

fn kind_card(page: &Patch, lasers: &Lasers) -> El {
    let kind = Kind {
        page,
        projector: None,
        name: EVERY.into(),
        settings: lasers.rig.shared,
    };
    let open = page.lasers.details;
    let venue = page.venue_id.clone();
    let following = lasers.rig.projectors.iter().filter(|p| !p.own).count();
    let saying = if following == lasers.rig.projectors.len() {
        "All projectors".to_owned()
    } else {
        format!("{following} of {} projectors", lasers.rig.projectors.len())
    };
    let mut card = card()
        .child(
            head(EVERY)
                .child(
                    quiet(saying.clone())
                        .grow(1.0)
                        .agent_node(Role::Text, saying),
                )
                .child(
                    disclosure("Details", open, "rig/laser-details")
                        .on_press(move |s: &mut Luma| {
                            toggle(s, &venue, |state| state.details = !open)
                        })
                        .agent_node(Role::Button, "Projector details")
                        .agent_focused(open),
                ),
        )
        .child(el().px(rpx(PAD)).pb(rpx(PAD)).child(kind.row()));
    if open {
        card = card.child(
            el().padding(rpx(PAD))
                .border_edges([1.0, 0.0, 0.0, 0.0], luma_ui::glass::hairline(0.08))
                .child(kind.details()),
        );
    }
    card.agent_node(Role::Row, "Projector kind")
}

fn projector_card(page: &Patch, lasers: &Lasers, projector: &Projector) -> El {
    let name = page.projector_name(&projector.id);
    let id = projector.id.clone();
    let open = page.lasers.more.as_deref() == Some(id.as_str());
    let testing = page.lasers.testing.as_deref() == Some(id.as_str());
    let (reading, dot) = link(lasers, projector);
    let test_label = if testing { "Stop test" } else { "Test" };
    let (venue_test, venue_more) = (page.venue_id.clone(), page.venue_id.clone());
    let (id_test, id_more) = (id.clone(), id.clone());
    let mut top = head(name.clone()).child(
        status(reading.clone(), dot)
            .grow(1.0)
            .agent_node(Role::Text, format!("{name}: {reading}")),
    );
    if projector.own {
        top = top.child(float::tag("Own kind"));
    }
    let top = top
        .child(dac(page, lasers, projector))
        .child(
            action(test_label, &format!("rig/laser-test-{id}"))
                .on_press_tx(move |s: &mut Luma, tx| {
                    let projector = (!testing).then(|| id_test.clone());
                    test(s, venue_test.clone(), projector, tx);
                })
                .agent_node(Role::Button, format!("{test_label} {name}"))
                .agent_focused(testing),
        )
        .child(
            disclosure("Setup", open, &format!("rig/laser-more-{id}"))
                .on_press(move |s: &mut Luma| {
                    let id = id_more.clone();
                    toggle(s, &venue_more, |state| {
                        state.more = (state.more.as_ref() != Some(&id)).then_some(id);
                    });
                })
                .agent_node(Role::Button, format!("More about {name}"))
                .agent_focused(open),
        );
    let mut card = card().child(top);
    if open {
        card = card.child(setup(page, lasers, projector));
    }
    card.agent_node(Role::Row, format!("Projector {name}"))
}

fn link(lasers: &Lasers, projector: &Projector) -> (String, Color) {
    let idle = ladder::foreground_alpha(0.3);
    let (ok, warn) = (ladder::status_ok(), ladder::status_warn());
    let Some(route) = lasers
        .routes
        .iter()
        .find(|route| route.fixture_id == projector.id)
    else {
        return ("No DAC".into(), idle);
    };
    let link = lasers
        .output
        .as_ref()
        .and_then(|output| output.links.get(&projector.id));
    match link {
        Some(LaserLink::Playing(scans)) if *scans < FLICKER_RATE => (
            format!("{scans:.0} scans a second: too much to draw steadily"),
            warn,
        ),
        Some(LaserLink::Playing(scans)) => (format!("Playing · {scans:.0} scans a second"), ok),
        Some(LaserLink::Idle) => ("Connected".into(), ok),
        Some(LaserLink::Fault(why)) => (why.clone(), warn),
        Some(LaserLink::Searching) | None => (format!("{} not found", device_name(route)), warn),
    }
}

fn device_name(route: &LaserRoute) -> String {
    route
        .device_name
        .clone()
        .unwrap_or_else(|| route.device_id.clone())
}

fn dac(page: &Patch, lasers: &Lasers, projector: &Projector) -> El {
    const NONE: &str = "None";
    let name = page.projector_name(&projector.id);
    let route = lasers
        .routes
        .iter()
        .find(|route| route.fixture_id == projector.id);
    let shown = route.map_or_else(|| NONE.to_owned(), device_name);
    let key = format!("rig/laser-dac-{}", projector.id);
    let toggled = |venue: String, id: String| {
        move |s: &mut Luma| {
            let id = id.clone();
            toggle(s, &venue, |state| {
                state.binding = (state.binding.as_ref() != Some(&id)).then_some(id);
            });
        }
    };
    let open = page.lasers.binding.as_deref() == Some(projector.id.as_str());
    if open {
        // `to` is the DAC a row binds, `None` for the row that is the one
        // already bound: choosing it changes nothing.
        let choice = |label: String, chosen: bool, to: Option<Option<LaserDevice>>| {
            let (venue, id) = (page.venue_id.clone(), projector.id.clone());
            let close = toggled(venue.clone(), id.clone());
            luma_ui::select::luma_select_item(&label, RowState::of(chosen, false))
                .key(format!("rig/laser-bind-{}-{label}", projector.id))
                .on_press(move |s: &mut Luma| match to.clone() {
                    Some(device) => bind(s, venue.clone(), id.clone(), device),
                    None => close(s),
                })
                .agent_node(Role::Button, format!("{name}: {label}"))
        };
        let free = lasers.devices.iter().filter(|device| {
            !lasers
                .routes
                .iter()
                .any(|route| route.device_kind == device.kind && route.device_id == device.id)
        });
        let mut rows = vec![choice(NONE.into(), route.is_none(), Some(None))];
        rows.extend(route.map(|route| choice(device_name(route), true, None)));
        let before = rows.len();
        rows.extend(free.map(|device| {
            choice(
                format!("{} · {}", device.name, device.address),
                false,
                Some(Some(device.clone())),
            )
        }));
        if rows.len() == before {
            rows.push(float::empty_row("No other DAC found on the network yet."));
        }
        let close = toggled(page.venue_id.clone(), projector.id.clone());
        float::mount(float::anchored_below(
            format!("rig/laser-dac-menu-{}", projector.id),
            &key,
            Dismiss::on_press_out(move |s: &mut Luma, _| close(s)),
            float::popover_card().min_w(rpx(220.)).children(rows),
        ));
    }
    float::picker_chip(&shown, &[shown.as_str()])
        .key(key)
        .on_press(toggled(page.venue_id.clone(), projector.id.clone()))
        .agent_node(Role::Button, format!("Choose a DAC for {name}"))
        .agent_focused(open)
}

fn setup(page: &Patch, lasers: &Lasers, projector: &Projector) -> El {
    let name = page.projector_name(&projector.id);
    let kind = Kind {
        page,
        projector: Some(projector.id.clone()),
        name: name.clone(),
        settings: projector.settings,
    };
    let axis = |label: &'static str| float::label(label).w(rpx(CELL));
    let output = group("DAC output")
        .child(line("").child(axis("Across")).child(axis("Up")))
        .child(
            line("Mirror")
                .child(kind.switch(Key::FlipX, "", "Mirror across"))
                .child(kind.switch(Key::FlipY, "", "Mirror up")),
        )
        .child(
            line("Size")
                .child(kind.number(Key::SizeX, "output width", "%", 100., 1.))
                .child(kind.number(Key::SizeY, "output height", "%", 100., 1.)),
        )
        .child(
            line("Offset")
                .child(kind.number(Key::OffsetX, "output offset across", "%", 100., 1.))
                .child(kind.number(Key::OffsetY, "output offset up", "%", 100., 1.)),
        )
        .child(line("Swap axes").child(kind.switch(Key::Swap, "", "Swap axes")))
        .child(
            quiet(
                "For the way this box hangs and its DAC is wired: upside down, behind a \
                 screen, or with a cable that crosses the axes. It changes what the DAC is \
                 sent, never the picture here.",
            )
            .max_w(rpx(W_NAME + 2.0 * CELL + 2.0 * GAP)),
        );

    let own = projector.own;
    let (venue, id) = (page.venue_id.clone(), projector.id.clone());
    let own_switch = row()
        .key(format!("rig/laser-own-{}", projector.id))
        .items_center()
        .gap(rpx(8.0))
        .cursor(Cursor::Pointer)
        .child(switch(own))
        .child(
            text("A different kind of projector from the rest")
                .font(fonts::sans(rpx(12.0), fonts::REGULAR))
                .color(ladder::foreground()),
        )
        .on_press(move |s: &mut Luma| set_own(s, venue.clone(), id.clone(), !own))
        .agent_node(Role::Toggle, format!("{name} has its own kind"))
        .agent_focused(own);

    let mut setup = col()
        .border_edges([1.0, 0.0, 0.0, 0.0], luma_ui::glass::hairline(0.08))
        .padding(rpx(PAD))
        .gap(rpx(20.0))
        .child(
            row()
                .flex_wrap()
                .items_start()
                .gaps(rpx(36.0), rpx(24.0))
                .child(output)
                .child(limit(page, lasers, projector)),
        )
        .child(own_switch);
    if own {
        setup = setup.child(kind.row()).child(kind.details());
    }
    setup
}

fn limit(page: &Patch, lasers: &Lasers, projector: &Projector) -> El {
    let name = page.projector_name(&projector.id);
    let (venue, id) = (page.venue_id.clone(), projector.id.clone());
    let corners = projector.limit.clone();
    // The window's edge as this projector sees it, in its scan and past its
    // edge: the square cuts off what is outside.
    let window = lasers.rig.window();
    let edge: Vec<[f64; 2]> = [
        ([-1., -1.], [1., -1.]),
        ([1., -1.], [1., 1.]),
        ([1., 1.], [-1., 1.]),
        ([-1., 1.], [-1., -1.]),
    ]
    .into_iter()
    .flat_map(|(from, to): ([f64; 2], [f64; 2])| {
        (0..=8).map(move |k| {
            let t = f64::from(k) / 8.;
            [
                from[0] + (to[0] - from[0]) * t,
                from[1] + (to[1] - from[1]) * t,
            ]
        })
    })
    .filter_map(|[x, y]| projector.galvo_of(window.direction(x, y)))
    .collect();

    let drawn = corners.clone();
    #[allow(clippy::cast_possible_truncation)]
    let picture = canvas_with(move |[w, h], _| {
        let at = |[x, y]: [f64; 2]| [w * ((x as f32 + 1.) / 2.), h * ((1. - y as f32) / 2.)];
        let closed = |points: &[[f64; 2]]| -> Vec<[f32; 2]> {
            let mut out: Vec<[f32; 2]> = points.iter().copied().map(at).collect();
            if let Some(first) = out.first().copied() {
                out.push(first);
            }
            out
        };
        let mut shape = Shape::new();
        if edge.len() > 1 {
            shape = shape.stroke(closed(&edge), 1.5, ladder::foreground_alpha(0.28));
        }
        if let Some(corners) = drawn.as_ref().filter(|corners| corners.len() > 1) {
            shape = shape.stroke(closed(corners), 1.5, ladder::accent());
        }
        shape
    })
    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));

    let side = rpx(LIMIT_BOX);
    let mut square = el()
        .key(format!("rig/laser-limit-{id}"))
        .size(side, side)
        .radius(rpx(luma_ui::radius::ROW))
        .fill(luma_ui::glass::ink(0.06))
        .clip_rounded(rpx(luma_ui::radius::ROW))
        .child(picture);
    for (index, [x, y]) in corners.iter().flatten().copied().enumerate() {
        let (venue_grab, venue_remove) = (venue.clone(), venue.clone());
        let (id_grab, id_remove) = (id.clone(), id.clone());
        let without = corners.clone().map(|mut corners| {
            corners.remove(index);
            corners
        });
        #[allow(clippy::cast_possible_truncation)]
        let (left, top) = ((x as f32 + 1.) / 2., (1. - y as f32) / 2.);
        square = square.child(
            el().key(format!("rig/laser-limit-{id}-{index}"))
                .absolute(
                    left * side - rpx(HANDLE) / 2.,
                    top * side - rpx(HANDLE) / 2.,
                )
                .size(rpx(HANDLE), rpx(HANDLE))
                .radius(rpx(HANDLE) / 2.)
                .fill(ladder::accent())
                .cursor(Cursor::Grab)
                .on_drag(move |s: &mut Luma, drag: &mut Drag, tx| match drag.phase {
                    Phase::Down => {
                        let id = id_grab.clone();
                        toggle(s, &venue_grab, |state| {
                            state.limit_drag = Some((id, index, [x, y]))
                        });
                    }
                    Phase::Up => drop_limit(s, venue_grab.clone()),
                    _ => {
                        drag_limit(s, &venue_grab, [drag.dx, drag.dy]);
                        let _ = tx;
                    }
                })
                .on_secondary_press(move |s: &mut Luma, _, _| {
                    let Some(without) = without.clone().filter(|corners| corners.len() >= 3) else {
                        return;
                    };
                    set_limit(s, venue_remove.clone(), id_remove.clone(), Some(without));
                })
                .agent_node(
                    Role::Button,
                    format!("{name} limit corner {} at {x:.2}, {y:.2}", index + 1),
                ),
        );
    }

    let act = |label: &'static str, limit: Option<Vec<[f64; 2]>>| {
        let (venue, id) = (venue.clone(), id.clone());
        action(label, &format!("rig/laser-limit-{}-{label}", projector.id))
            .on_press(move |s: &mut Luma| set_limit(s, venue.clone(), id.clone(), limit.clone()))
            .agent_node(Role::Button, format!("{label}: {name}"))
    };
    // Lifting a limit lets light go where it was kept from: asked first.
    let lift = {
        let (venue, id, called) = (venue.clone(), id.clone(), name.clone());
        action(
            "Remove the limit",
            &format!("rig/laser-limit-{}-remove", projector.id),
        )
        .on_press(move |s: &mut Luma| {
            let (venue, id) = (venue.clone(), id.clone());
            s.ask(Confirm {
                title: "Remove the limit?".into(),
                body: format!("{called} may then send light anywhere in its scan."),
                verb: "Remove the limit".into(),
                destructive: true,
                then: Rc::new(move |s, _| set_limit(s, venue.clone(), id.clone(), None)),
            });
        })
        .agent_node(Role::Button, format!("Remove the limit: {name}"))
    };
    let (saying, acts): (&str, Vec<El>) = match &corners {
        None => (
            "No limit: it may send light anywhere in its scan.",
            vec![act("Add a limit", Some(FIRST_LIMIT.to_vec()))],
        ),
        Some(corners) => {
            let longest = (0..corners.len())
                .max_by(|a, b| {
                    let side = |i: usize| {
                        let (from, to) = (corners[i], corners[(i + 1) % corners.len()]);
                        (to[0] - from[0]).hypot(to[1] - from[1])
                    };
                    side(*a).total_cmp(&side(*b))
                })
                .unwrap_or(0);
            let (from, to) = (corners[longest], corners[(longest + 1) % corners.len()]);
            let mut with = corners.clone();
            with.insert(
                longest + 1,
                [(from[0] + to[0]) / 2., (from[1] + to[1]) / 2.],
            );
            (
                "Light outside the outline is blanked. Drag a corner; right-click removes one.",
                vec![act("Add a corner", Some(with)), lift],
            )
        }
    };
    group("Limit")
        .w(side)
        .child(square)
        .child(quiet(saying).agent_node(Role::Text, format!("{name}: {saying}")))
        .child(
            row()
                .items_center()
                .gap(rpx(6.0))
                .child(el().w(rpx(14.0)).h(rpx(2.0)).fill(ladder::accent()))
                .child(quiet("Limit"))
                .child(
                    el().ml(rpx(8.0))
                        .w(rpx(14.0))
                        .h(rpx(2.0))
                        .fill(ladder::foreground_alpha(0.28)),
                )
                .child(quiet("The venue's window")),
        )
        .child(quiet("The square is everything this projector can scan."))
        .child(row().flex_wrap().gap(rpx(8.0)).children(acts))
        .agent_node(Role::Card, format!("{name} limit"))
}
