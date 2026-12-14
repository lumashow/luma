//! A bridge is paired once, by pressing its round button and then Pair
//! here.
//!
//! Hue output is off at every launch: the lamps are the room's own, and they
//! follow Luma only while it is on.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::time::Duration;

use luma_core::library::Hue;
use luma_core::shell::Confirm;
use luma_core::{LibraryError, Luma};
use luma_lib::models::fixtures::{Drive, PatchedFixture};
use luma_lib::models::hue::{AREA_LAMPS, HueBridge, HueLight, HueLink, HueOutput, HueRoute};
use luma_ui::Borders as _;
use luma_ui::float::{self, Dismiss, RowState};
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{ladder, rpx};
use rune::{Color, Cursor, El, ScrollSpec, col, el, row};

use crate::lasers::{action, card, head, quiet, status};
use crate::output_status::{self, OutputTab};
use crate::page::{self, Patch, plural};
use crate::{page_mut, rig};

const PAD: f32 = 16.0;
const POLL: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(crate) struct State {
    /// `None` until a search has come back.
    found: Option<Vec<HueBridge>>,
    lights: HashMap<String, Vec<HueLight>>,
    searching: bool,
    /// The bridge being paired with or having its lamps added.
    busy: Option<String>,
    /// The light whose lamp list is open.
    binding: Option<String>,
    said: Option<String>,
    polling: bool,
}

impl Patch {
    pub(crate) fn hue_data(&self) -> Option<&Hue> {
        self.data.as_ref().map(|data| &data.hue)
    }

    pub(crate) fn hue_lights(&self) -> impl Iterator<Item = &PatchedFixture> {
        let definitions = self.data.as_ref().map(|data| &data.definitions);
        self.rows().iter().filter(move |row| {
            definitions
                .and_then(|definitions| definitions.get(&row.fixture_path))
                .is_some_and(|definition| definition.drive() == Drive::Hue)
        })
    }

    /// A bridge streams to [`AREA_LAMPS`] lamps at once, and the rest are left
    /// out.
    fn hue_played(&self) -> HashSet<&str> {
        let venue: HashSet<&str> = self.hue_lights().map(|row| row.id.as_str()).collect();
        self.hue_data().map_or_else(Default::default, |hue| {
            luma_lib::models::hue::streamed(&hue.routes, |id| venue.contains(id))
                .into_iter()
                // Only a paired bridge plays anything.
                .filter(|route| hue.bridges.iter().any(|b| b.id == route.bridge_id))
                .map(|route| route.fixture_id.as_str())
                .collect()
        })
    }

    fn hue_bridges(&self) -> Vec<HueBridge> {
        match &self.hue.found {
            Some(found) => found.clone(),
            None => self
                .hue_data()
                .map_or_else(Vec::new, |hue| hue.bridges.clone()),
        }
    }
}

fn light_name(row: &PatchedFixture) -> String {
    row.label.clone().unwrap_or_else(|| row.model.clone())
}

fn hue_mut<'a>(s: &'a mut Luma, venue: &str) -> Option<&'a mut State> {
    page_mut(s, venue).map(|page| &mut page.hue)
}

fn search(s: &mut Luma, venue: String) {
    let Some(hue) = hue_mut(s, &venue) else {
        return;
    };
    if hue.searching {
        return;
    }
    hue.searching = true;
    let pending = s.library.hue_bridges();
    s.spawn(pending, move |s, result, _| {
        let Some(hue) = hue_mut(s, &venue) else {
            return;
        };
        hue.searching = false;
        match result {
            Ok((bridges, lights)) => {
                hue.found = Some(bridges);
                hue.lights = lights;
            }
            Err(error) => s.report_failure("Could not look for Hue bridges", error),
        }
    });
}

fn pair(s: &mut Luma, venue: String, bridge: &HueBridge) {
    let Some(hue) = hue_mut(s, &venue) else {
        return;
    };
    hue.busy = Some(bridge.id.clone());
    hue.said = None;
    let pending = s.library.pair_hue_bridge(&bridge.address);
    s.spawn(pending, move |s, result, _| {
        if let Some(hue) = hue_mut(s, &venue) {
            hue.busy = None;
        }
        match result {
            Ok(paired) => {
                if let Some(hue) = hue_mut(s, &venue) {
                    hue.said = Some(format!("Paired with {}.", paired.name));
                }
                page::reload(s, venue.clone());
                search(s, venue);
            }
            // Not pressed in time is the person's to fix, here.
            Err(error) => match page::refusal(&error) {
                Some(why) => {
                    if let Some(hue) = hue_mut(s, &venue) {
                        hue.said = Some(why);
                    }
                }
                None => s.report_failure("The Hue bridge did not pair", error),
            },
        }
    });
}

fn forget(s: &mut Luma, venue: String, bridge: String) {
    let pending = s.library.forget_hue_bridge(&bridge);
    s.spawn(pending, move |s, result, _| {
        if let Err(error) = result {
            s.report_failure("The Hue bridge was not forgotten", error);
        }
        page::reload(s, venue.clone());
        search(s, venue);
    });
}

fn add_lights(s: &mut Luma, venue: String, bridge: String) {
    let Some(hue) = hue_mut(s, &venue) else {
        return;
    };
    hue.busy = Some(bridge.clone());
    hue.said = None;
    let pending = s.library.add_hue_lights(&venue, &bridge);
    s.spawn(pending, move |s, result, _| {
        if let Some(hue) = hue_mut(s, &venue) {
            hue.busy = None;
        }
        match result {
            Ok(added) => {
                if let Some(hue) = hue_mut(s, &venue) {
                    hue.said = Some(match added {
                        0 => "Every lamp of that bridge is a light here already.".into(),
                        added => format!(
                            "Added {}. Move them to where they are on the Stage view.",
                            plural(added, "light")
                        ),
                    });
                }
            }
            Err(error) => s.report_failure("The lights were not added", error),
        }
        page::reload(s, venue);
    });
}

type Write = Pin<Box<dyn Future<Output = Result<(), LibraryError>> + Send>>;

fn bind(s: &mut Luma, venue: String, fixture: String, to: Option<(String, HueLight)>) {
    if let Some(hue) = hue_mut(s, &venue) {
        hue.binding = None;
    }
    let pending: Write = match &to {
        Some((bridge, light)) => Box::pin(s.library.bind_hue(&fixture, bridge, light)),
        None => Box::pin(s.library.unbind_hue(&fixture)),
    };
    s.spawn(pending, move |s, result, _| {
        if let Err(error) = result {
            s.report_failure("The light's lamp did not change", error);
        }
        page::reload(s, venue);
    });
}

fn set_played(s: &mut Luma, venue: String, fixture: String, played: bool) {
    if let Some(hue) = hue_mut(s, &venue) {
        hue.said = None;
    }
    let pending = s.library.set_hue_played(&fixture, played);
    s.spawn(pending, move |s, result, _| {
        if let Err(error) = result {
            // A bridge already playing all it can is the person's to fix,
            // here.
            match page::refusal(&error) {
                Some(why) => {
                    if let Some(hue) = hue_mut(s, &venue) {
                        hue.said = Some(why);
                    }
                }
                None => s.report_failure("The lamp did not change", error),
            }
        }
        page::reload(s, venue);
    });
}

fn toggle_lamps(s: &mut Luma, venue: &str, fixture: &str) {
    if let Some(hue) = hue_mut(s, venue) {
        hue.binding = (hue.binding.as_deref() != Some(fixture)).then(|| fixture.to_string());
    }
}

fn set_output(s: &mut Luma, venue: String, on: bool) {
    let epoch = {
        let out = &mut rig(s).output;
        out.hue_epoch = out.hue_epoch.wrapping_add(1);
        out.hue_on = on;
        out.hue_epoch
    };
    if let Some(hue_out) = page_mut(s, &venue)
        .and_then(|p| p.data.as_mut())
        .and_then(|d| d.hue.output.as_mut())
    {
        hue_out.on = on;
    }
    let pending = s.library.set_hue_output(on);
    s.spawn(pending, move |s, result, _| {
        if crate::rig_ref(s).output.hue_epoch != epoch {
            return;
        }
        match result {
            Ok(output) => output_landed(s, &venue, output),
            Err(error) => {
                rig(s).output.hue_on = !on;
                if let Some(hue_out) = page_mut(s, &venue)
                    .and_then(|p| p.data.as_mut())
                    .and_then(|d| d.hue.output.as_mut())
                {
                    hue_out.on = !on;
                }
                s.report_failure("Hue output did not change", error);
            }
        }
    });
}

/// Every way of selecting one light ends here.
pub(crate) fn point_out(s: &mut Luma, venue: &str, node: &str) {
    let is_hue = page_mut(s, venue).is_some_and(|page| page.hue_lights().any(|row| row.id == node));
    if !is_hue {
        return;
    }
    // A host with no Hue output has no lamp to blink.
    let pending = s.library.blink_hue_light(node);
    s.spawn_if(pending, |_, _, _| false);
}

fn output_landed(s: &mut Luma, venue: &str, output: HueOutput) {
    rig(s).output.hue_on = output.on;
    if let Some(hue) = page_mut(s, venue)
        .and_then(|page| page.data.as_mut())
        .map(|data| &mut data.hue)
    {
        hue.output = Some(output);
    }
}

/// Polled: a stream comes and goes on its own, and nothing else would say so.
pub(crate) fn watch(s: &mut Luma, venue: String) {
    search(s, venue.clone());
    let Some(hue) = hue_mut(s, &venue) else {
        return;
    };
    if hue.polling {
        return;
    }
    hue.polling = true;
    s.after(POLL, move |s, _| poll(s, venue));
}

fn poll(s: &mut Luma, venue: String) {
    let shown = output_status::showing_tab(s, OutputTab::Hue);
    if !shown {
        if let Some(hue) = hue_mut(s, &venue) {
            hue.polling = false;
        }
        return;
    }
    let epoch = crate::rig_ref(s).output.hue_epoch;
    let pending = s.library.hue_output();
    s.spawn(pending, move |s, output, _| {
        if let Some(output) = output
            && crate::rig_ref(s).output.hue_epoch == epoch
        {
            output_landed(s, &venue, output);
        }
        s.after(POLL, move |s, _| poll(s, venue));
    });
}

pub(crate) fn hue(page: &Patch) -> El {
    let Some(hue) = page.hue_data() else {
        return el().grow(1.0);
    };
    col()
        .key("rig/venue-hue")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .scroll(ScrollSpec::default())
        .child(
            col()
                .w_full()
                .padding(rpx(PAD))
                .gap(rpx(14.0))
                .child(output(page, hue))
                .child(bridges(page, hue))
                .child(lights(page, hue)),
        )
        .agent_node(Role::Card, "Hue")
}

fn line() -> El {
    row()
        .min_h(rpx(40.0))
        .px(rpx(PAD))
        .items_center()
        .gap(rpx(10.0))
        .border_edges([1.0, 0.0, 0.0, 0.0], luma_ui::glass::hairline(0.08))
}

fn name(said: impl Into<String>) -> El {
    el().w(rpx(200.0)).child(
        rune::text(said.into())
            .truncate()
            .font(luma_ui::fonts::sans(rpx(12.5), luma_ui::fonts::REGULAR))
            .color(ladder::foreground()),
    )
}

fn output(page: &Patch, hue: &Hue) -> El {
    let Some(output) = &hue.output else {
        let saying = "Hue output is not running on this machine.";
        return card()
            .child(head("Hue output").child(quiet(saying).agent_node(Role::Text, saying)));
    };
    let on = output.on;
    let bound = page.hue_played().len();
    let saying = if on {
        format!("On · {}", plural(bound, "lamp"))
    } else {
        "Off".into()
    };
    let venue = page.venue_id.clone();
    card().child(
        head("Hue output")
            .child(
                quiet(saying.clone())
                    .grow(1.0)
                    .agent_node(Role::Text, saying),
            )
            .child(
                el().key("rig/hue-output")
                    .cursor(Cursor::Pointer)
                    .child(float::switch(if on { 1.0 } else { 0.0 }))
                    .on_press(move |s: &mut Luma| set_output(s, venue.clone(), !on))
                    .agent_node(Role::Toggle, "Hue output")
                    .agent_focused(on),
            ),
    )
}

fn bridge_reading(page: &Patch, hue: &Hue, bridge: &HueBridge) -> (String, Color) {
    let idle = ladder::foreground_alpha(0.3);
    let (ok, warn) = (ladder::status_ok(), ladder::status_warn());
    if !bridge.paired {
        return (
            format!(
                "Found at {}. Press its round button, then Pair.",
                bridge.address
            ),
            idle,
        );
    }
    let link = hue
        .output
        .as_ref()
        .and_then(|output| output.links.get(&bridge.id));
    match link {
        Some(HueLink::Streaming) => ("Streaming".into(), ok),
        Some(HueLink::Connecting) => ("Taking the lamps over…".into(), idle),
        // Why is a sentence, and gets a line of its own under the row.
        Some(HueLink::Fault(_)) => ("Not streaming".into(), warn),
        // Only a search that has come back can say a bridge was not found.
        None if page.hue.found.is_some() && !bridge.found => (
            format!(
                "Paired. Not found on the network; last at {}.",
                bridge.address
            ),
            warn,
        ),
        None => (format!("Paired · {}", bridge.address), ok),
    }
}

fn bridges(page: &Patch, hue: &Hue) -> El {
    let listed = page.hue_bridges();
    let searching = page.hue.searching;
    let venue = page.venue_id.clone();
    let mut again = action("Search again", "rig/hue-search")
        .on_press(move |s: &mut Luma| search(s, venue.clone()))
        .agent_node(Role::Button, "Search for Hue bridges")
        .agent_disabled(searching);
    if searching {
        again = again.opacity(0.35);
    }
    let saying = if searching {
        "Looking for bridges on the network…".to_string()
    } else {
        page.hue.said.clone().unwrap_or_default()
    };
    let said = if saying.is_empty() {
        el().grow(1.0)
    } else {
        quiet(saying.clone())
            .grow(1.0)
            .agent_node(Role::Text, saying)
    };
    let mut body = card().child(head("Bridges").child(said).child(again));
    if listed.is_empty() && !searching {
        let none = "No Hue bridge found. It must be on the same network as this machine.";
        body = body.child(line().child(quiet(none).agent_node(Role::Text, none)));
    }
    for bridge in listed {
        let (reading, dot) = bridge_reading(page, hue, &bridge);
        let busy = page.hue.busy.as_deref() == Some(bridge.id.as_str());
        let mut row_el = line().child(name(bridge.name.clone())).child(
            status(reading.clone(), dot)
                .grow(1.0)
                .agent_node(Role::Text, format!("{}: {reading}", bridge.name)),
        );
        if bridge.paired {
            let (venue, id) = (page.venue_id.clone(), bridge.id.clone());
            let mut add = action("Add its lights", &format!("rig/hue-add-{}", bridge.id))
                .on_press(move |s: &mut Luma| add_lights(s, venue.clone(), id.clone()))
                .agent_node(Role::Button, format!("Add the lights of {}", bridge.name))
                .agent_disabled(busy);
            if busy {
                add = add.opacity(0.35);
            }
            row_el = row_el.child(add);
            let (venue, id, called) = (
                page.venue_id.clone(),
                bridge.id.clone(),
                bridge.name.clone(),
            );
            row_el = row_el.child(
                action("Forget", &format!("rig/hue-forget-{}", bridge.id))
                    .on_press(move |s: &mut Luma| {
                        let (venue, id) = (venue.clone(), id.clone());
                        s.ask(Confirm {
                            title: "Forget this bridge?".into(),
                            body: format!(
                                "Luma stops streaming to {called}, and every light that was one \
                                 of its lamps has none. Pairing again needs its button pressed."
                            ),
                            verb: "Forget the bridge".into(),
                            destructive: true,
                            then: Rc::new(move |s, _| forget(s, venue.clone(), id.clone())),
                        });
                    })
                    .agent_node(Role::Button, format!("Forget {}", bridge.name)),
            );
        } else {
            let (venue, chosen) = (page.venue_id.clone(), bridge.clone());
            let mut pair_button = action("Pair", &format!("rig/hue-pair-{}", bridge.id))
                .on_press(move |s: &mut Luma| pair(s, venue.clone(), &chosen))
                .agent_node(Role::Button, format!("Pair with {}", bridge.name))
                .agent_disabled(busy);
            if busy {
                pair_button = pair_button.opacity(0.35);
            }
            row_el = row_el.child(pair_button);
        }
        body = body.child(row_el.agent_node(Role::Row, format!("Bridge {}", bridge.name)));
        let fault = hue
            .output
            .as_ref()
            .and_then(|output| output.links.get(&bridge.id))
            .and_then(|link| match link {
                HueLink::Fault(why) => Some(why.clone()),
                _ => None,
            });
        if let Some(why) = fault {
            body = body.child(
                line().py(rpx(8.0)).child(
                    quiet(why.clone())
                        .grow(1.0)
                        .color(ladder::status_warn())
                        .agent_node(Role::Text, format!("{}: {why}", bridge.name)),
                ),
            );
        }
    }
    body
}

fn lamp_name(route: &HueRoute) -> String {
    route
        .light_name
        .clone()
        .unwrap_or_else(|| "A lamp".to_owned())
}

/// A bridge plays [`AREA_LAMPS`] at once: with that many on, the rest wait
/// for one to be turned off. A lamp that is off keeps its light and its place
/// in the venue.
fn lights(page: &Patch, hue: &Hue) -> El {
    let rows: Vec<&PatchedFixture> = page.hue_lights().collect();
    let played = page.hue_played();
    let on_of = |bridge: &str| {
        hue.routes
            .iter()
            .filter(|route| route.bridge_id == bridge && played.contains(route.fixture_id.as_str()))
            .count()
    };
    let counted = match hue.bridges.as_slice() {
        [only] => format!("{} of {AREA_LAMPS} on", on_of(&only.id)),
        _ => format!("{} on", played.len()),
    };
    let mut body =
        card().child(head("Lamps").child(quiet(counted.clone()).agent_node(Role::Text, counted)));
    if rows.is_empty() {
        let none = "No Hue lights in this venue.";
        body = body.child(line().child(quiet(none).agent_node(Role::Text, none)));
    }
    for fixture in rows {
        let called = light_name(fixture);
        let route = hue
            .routes
            .iter()
            .find(|route| route.fixture_id == fixture.id);
        let paired = route.is_some_and(|route| hue.bridges.iter().any(|b| b.id == route.bridge_id));
        let (venue, id) = (page.venue_id.clone(), fixture.id.clone());
        let title = name(called.clone())
            .key(format!("rig/hue-blink-{}", fixture.id))
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut Luma| point_out(s, &venue, &id))
            .agent_node(Role::Button, format!("Blink {called}"));
        let note: Option<(String, bool)> = match route {
            None => Some(("No lamp".into(), true)),
            Some(_) if !paired => Some(("Its bridge is not paired with this machine".into(), true)),
            Some(route) => {
                let lamp = lamp_name(route);
                (lamp.trim().to_lowercase() != called.trim().to_lowercase())
                    .then(|| (format!("Lamp: {}", lamp.trim()), false))
            }
        };
        let said = match note {
            Some((said, warn)) => {
                let mut line = quiet(said.clone()).grow(1.0);
                if warn {
                    line = line.color(ladder::status_warn());
                }
                line.agent_node(Role::Text, format!("{called}: {said}"))
            }
            None => el().grow(1.0),
        };
        let control = match route {
            // A light with no lamp is given one before it can be played.
            None => lamp(page, hue, fixture, route),
            Some(route) => {
                let on = paired && played.contains(fixture.id.as_str());
                let full = !on && on_of(&route.bridge_id) >= AREA_LAMPS;
                let blocked = !paired || full;
                let (venue, id) = (page.venue_id.clone(), fixture.id.clone());
                let mut switch = el()
                    .key(format!("rig/hue-play-{}", fixture.id))
                    .child(float::switch(if on { 1.0 } else { 0.0 }));
                if blocked {
                    switch = switch.opacity(0.35);
                } else {
                    switch = switch
                        .cursor(Cursor::Pointer)
                        .on_press(move |s: &mut Luma| {
                            set_played(s, venue.clone(), id.clone(), !on)
                        });
                }
                switch
                    .agent_node(Role::Toggle, format!("Play {called}"))
                    .agent_focused(on)
                    .agent_disabled(blocked)
            }
        };
        body = body.child(
            line()
                .child(title)
                .child(said)
                .child(control)
                .agent_node(Role::Row, format!("Hue light {called}")),
        );
    }
    body
}

fn lamp(page: &Patch, hue: &Hue, fixture: &PatchedFixture, route: Option<&HueRoute>) -> El {
    const NONE: &str = "None";
    let called = light_name(fixture);
    let shown = route.map_or_else(|| NONE.to_owned(), lamp_name);
    let key = format!("rig/hue-lamp-{}", fixture.id);
    let open = page.hue.binding.as_deref() == Some(fixture.id.as_str());
    if open {
        // `to` is the lamp a row binds, `None` for the row that is the one
        // already bound: choosing it changes nothing.
        let choice = |label: String, chosen: bool, to: Option<Option<(String, HueLight)>>| {
            let (venue, id) = (page.venue_id.clone(), fixture.id.clone());
            luma_ui::select::luma_select_item(&label, RowState::of(chosen, false))
                .key(format!("rig/hue-bind-{}-{label}", fixture.id))
                .on_press(move |s: &mut Luma| match to.clone() {
                    Some(lamp) => bind(s, venue.clone(), id.clone(), lamp),
                    None => toggle_lamps(s, &venue, &id),
                })
                .agent_node(Role::Button, format!("{called}: {label}"))
        };
        // A lamp is one light of the venue: the ones its other lights are
        // are not offered.
        let venue_lights: Vec<&str> = page.hue_lights().map(|row| row.id.as_str()).collect();
        let taken = |bridge: &str, light: &str| {
            hue.routes.iter().any(|route| {
                route.bridge_id == bridge
                    && route.light_id == light
                    && venue_lights.contains(&route.fixture_id.as_str())
            })
        };
        let mut rows = vec![choice(NONE.into(), route.is_none(), Some(None))];
        rows.extend(route.map(|route| choice(lamp_name(route), true, None)));
        let before = rows.len();
        for bridge in &hue.bridges {
            for light in page.hue.lights.get(&bridge.id).into_iter().flatten() {
                if !taken(&bridge.id, &light.id) {
                    rows.push(choice(
                        light.name.clone(),
                        false,
                        Some(Some((bridge.id.clone(), light.clone()))),
                    ));
                }
            }
        }
        if rows.len() == before {
            rows.push(float::empty_row(if page.hue.searching {
                "Reading the lamps…"
            } else {
                "No other lamp on a paired bridge."
            }));
        }
        let (venue, id) = (page.venue_id.clone(), fixture.id.clone());
        float::mount(float::anchored_below(
            format!("rig/hue-lamp-menu-{}", fixture.id),
            &key,
            Dismiss::on_press_out(move |s: &mut Luma, _| toggle_lamps(s, &venue, &id)),
            float::popover_card().min_w(rpx(220.)).children(rows),
        ));
    }
    let (venue, id) = (page.venue_id.clone(), fixture.id.clone());
    float::picker_chip(&shown, &[shown.as_str()])
        .key(key)
        .on_press(move |s: &mut Luma| toggle_lamps(s, &venue, &id))
        .agent_node(Role::Button, format!("Choose a lamp for {called}"))
        .agent_focused(open)
}
