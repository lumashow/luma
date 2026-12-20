//! Clean stacked Output modal overview: routes, discovered local devices,
//! and machine-wide DMX output settings — no wide table, no horizontal clip.

use luma_core::Luma;
use luma_lib::models::hue::HueLink;
use luma_lib::models::lasers::LaserLink;
use luma_lib::models::patch::{Arriving, DeviceKind, DmxRoute, OutputDevice, OutputPort};
use luma_lib::settings::MAX_DIMMER_RANGE;
use luma_ui::Borders as _;
use luma_ui::float::{self, Dismiss, RowState};
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::select;
use luma_ui::{fonts, glass, ladder, rpx};
use rune::{Color, El, ScrollSpec, col, el, row, text};

use crate::output_status::{self, OutputStatus, OutputTab};
use crate::page::{self, Patch, plural};

fn words(said: impl Into<String>, size: f32, colour: Color) -> El {
    text(said.into())
        .truncate()
        .font(fonts::sans(rpx(size), fonts::REGULAR))
        .color(colour)
}

fn semibold(said: impl Into<String>, size: f32, colour: Color) -> El {
    text(said.into())
        .truncate()
        .font(fonts::sans(rpx(size), fonts::SEMIBOLD))
        .color(colour)
}

fn quiet(said: impl Into<String>) -> El {
    words(said, 12.0, glass::ink(glass::TEXT_TERTIARY))
}

fn card() -> El {
    col()
        .w_full()
        .radius(rpx(10.0))
        .fill(glass::wash(0.03))
        .border_all(1.0, glass::hairline(0.10))
}

fn section_head(title: &str, trailing: Option<El>) -> El {
    let mut header = row().w_full().items_center().px(rpx(2.0)).pb(rpx(6.0)).child(
        semibold(title, 11.5, glass::ink(glass::TEXT_TERTIARY))
            .grow(1.0)
            .min_w(0.0),
    );
    if let Some(right) = trailing {
        header = header.child(right);
    }
    header
}

pub(crate) fn outputs(page: &Patch, view: &OutputStatus, _s: &Luma) -> El {
    col()
        .key("rig/venue-outputs")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .scroll(ScrollSpec::default())
        .child(
            col()
                .w_full()
                .padding(rpx(16.0))
                .gap(rpx(16.0))
                .child(routes_section(page, view))
                .child(devices_section(page, view))
                .child(settings_section(view)),
        )
        .agent_node(Role::Card, "Output")
}

fn routes_section(page: &Patch, view: &OutputStatus) -> El {
    let mut items: Vec<El> = Vec::new();
    if let Some(data) = page.data.as_ref() {
        for universe in &data.universes {
            items.push(universe_row(page, view, i64::from(*universe)));
        }
        if page.hue_lights().next().is_some() {
            items.push(hue_row(page, view));
        }
        if page.has_lasers() {
            items.push(lasers_row(page));
        }
    }

    let body = if items.is_empty() {
        card().child(
            el().px(rpx(14.0))
                .py(rpx(16.0))
                .child(quiet("Nothing patched in this venue yet.")),
        )
    } else {
        let mut box_el = card();
        let total = items.len();
        for (idx, item) in items.into_iter().enumerate() {
            box_el = box_el.child(if idx + 1 < total {
                item.border_edges([0.0, 0.0, 1.0, 0.0], glass::hairline(0.08))
            } else {
                item
            });
        }
        box_el
    };

    col()
        .w_full()
        .child(section_head("Routes", None))
        .child(body)
}

fn status_badge(color: Option<Color>, label: String) -> El {
    let dot = match color {
        Some(c) => el().size(rpx(7.0), rpx(7.0)).radius(rpx(3.5)).fill(c),
        None => el()
            .size(rpx(7.0), rpx(7.0))
            .radius(rpx(3.5))
            .border_all(1.0, glass::ink(glass::TEXT_TERTIARY)),
    };
    let text_color = match color {
        Some(c) if c == ladder::status_warn() || c == ladder::danger() => c,
        Some(_) => ladder::foreground(),
        None => glass::ink(glass::TEXT_TERTIARY),
    };
    row()
        .items_center()
        .gap(rpx(6.0))
        .child(dot)
        .child(words(label.clone(), 12.0, text_color))
        .agent_node(Role::Text, label)
}

fn route_row(
    title: &str,
    summary: String,
    status: El,
    action: El,
    reading: String,
) -> El {
    row()
        .w_full()
        .min_h(rpx(52.0))
        .px(rpx(14.0))
        .py(rpx(10.0))
        .items_center()
        .gap(rpx(14.0))
        .child(
            col()
                .w(rpx(168.0))
                .gap(rpx(2.0))
                .child(semibold(title, 13.0, ladder::foreground()))
                .child(quiet(summary)),
        )
        .child(el().grow(1.0).min_w(0.0).child(status))
        .child(action)
        .agent_node(Role::Row, reading)
}

fn universe_row(page: &Patch, view: &OutputStatus, universe: i64) -> El {
    let routes: Vec<&DmxRoute> = page
        .data
        .as_ref()
        .map(|data| {
            data.routes
                .iter()
                .filter(|r| r.universe == universe)
                .collect()
        })
        .unwrap_or_default();
    let labels: Vec<String> = routes
        .iter()
        .map(|route| route_label(route, &view.devices))
        .collect();
    let reading = if labels.is_empty() {
        format!("Universe {universe} → Not bound")
    } else {
        format!("Universe {universe} → {}", labels.join(", "))
    };
    let menu_open = page.bind_menu == Some(universe);

    let fixtures = page
        .rows()
        .iter()
        .filter(|row| {
            let mut blocks = row.patch.blocks().iter();
            blocks.any(|(_, at)| i64::from(at.universe()) == universe)
        })
        .count();
    let used = u16::try_from(universe)
        .ok()
        .and_then(|u| page.data.as_ref()?.occupancy.get(&u))
        .map_or(0, |cells| {
            cells.iter().filter(|cell| cell.fixture_id.is_some()).count()
        });
    let summary = format!("{} · {used}/512 ch", plural(fixtures, "fixture"));

    let arriving = view
        .health
        .as_ref()
        .and_then(|h| h.universes.iter().find(|u| u.universe == universe))
        .map(|u| &u.arriving);
    let status = if routes.is_empty() {
        status_badge(Some(ladder::status_warn()), "Not routed".into())
    } else {
        let dest = labels.join(", ");
        match arriving {
            Some(Arriving::Yes) => status_badge(Some(ladder::status_ok()), dest),
            Some(Arriving::Missing { .. }) => {
                status_badge(Some(ladder::danger()), format!("{dest} · offline"))
            }
            _ => status_badge(None, dest),
        }
    };

    let key = format!("rig/output-bind-{universe}");
    if menu_open {
        let mut rows: Vec<El> = routes
            .iter()
            .zip(labels)
            .map(|(route, label)| destination_item(page, route, label))
            .collect();
        if !rows.is_empty() {
            rows.push(float::divider());
        }
        rows.extend(device_list(page, view, universe));
        let venue = page.venue_id.clone();
        luma_ui::float::mount(float::anchored_below_end(
            format!("rig/output-bind-menu-{universe}"),
            &key,
            Dismiss::on_press_out(move |s: &mut Luma, _| page::close_menus(s, &venue)),
            float::popover_card()
                .min_w(rpx(240.0))
                .max_w(rpx(340.0))
                .children(rows),
        ));
    }

    let venue = page.venue_id.clone();
    let btn_label = if routes.is_empty() {
        "Choose device"
    } else {
        "Change"
    };
    let action = float::chip()
        .key(key)
        .child(float::chip_label(btn_label))
        .child(select::chevron(ladder::foreground_alpha(0.55)))
        .on_press(move |s: &mut Luma| page::toggle_bind_menu(s, &venue, universe))
        .agent_node(
            Role::Button,
            format!("Change where universe {universe} goes"),
        );

    route_row(
        &format!("Universe {universe}"),
        summary,
        status,
        action,
        reading,
    )
}

fn lasers_row(page: &Patch) -> El {
    let lasers = page.laser_data();
    let projectors = lasers.map_or(0, |l| l.rig.projectors.len());
    let routes = lasers.map(|l| l.routes.as_slice()).unwrap_or_default();
    let output = lasers.and_then(|l| l.output.as_ref());

    let status = if routes.is_empty() {
        status_badge(Some(ladder::status_warn()), "No DAC".into())
    } else {
        let names = routes
            .iter()
            .map(|r| r.device_name.clone().unwrap_or_else(|| r.device_id.clone()))
            .collect::<Vec<_>>()
            .join(", ");
        match output {
            Some(output) if output.on => {
                let fault = output.links.values().find_map(|link| match link {
                    LaserLink::Fault(why) => Some(why.clone()),
                    LaserLink::Searching => Some("Searching".into()),
                    _ => None,
                });
                match fault {
                    Some(why) => status_badge(Some(ladder::status_warn()), format!("{names} · {why}")),
                    None => status_badge(Some(ladder::status_ok()), names),
                }
            }
            _ => status_badge(None, format!("{names} · disarmed")),
        }
    };

    let action = float::btn("Configure", "rig/output-lasers")
        .h(rpx(28.0))
        .px(rpx(10.0))
        .on_press(|s: &mut Luma| output_status::show_tab(s, OutputTab::Lasers))
        .agent_node(Role::Button, "Configure lasers");

    route_row(
        "Lasers",
        plural(projectors, "projector"),
        status,
        action,
        format!("Lasers · {}", plural(routes.len(), "DAC")),
    )
}

fn hue_row(page: &Patch, view: &OutputStatus) -> El {
    let count = page.hue_lights().count();
    let hue = page.hue_data();
    let bridges: Vec<_> = hue
        .map(|h| h.bridges.iter().filter(|b| b.paired).collect())
        .unwrap_or_default();
    let output = hue.and_then(|h| h.output.as_ref());

    let fault = output.and_then(|o| {
        o.links.values().find_map(|link| match link {
            HueLink::Fault(why) => Some(why.clone()),
            _ => None,
        })
    });
    let status = if bridges.is_empty() {
        status_badge(Some(ladder::status_warn()), "Not paired".into())
    } else {
        let names = bridges
            .iter()
            .map(|b| b.name.clone())
            .collect::<Vec<_>>()
            .join(", ");
        match fault {
            _ if !view.hue_on => status_badge(None, names),
            Some(why) => status_badge(Some(ladder::status_warn()), format!("{names} · {why}")),
            None => status_badge(Some(ladder::status_ok()), names),
        }
    };

    let action = float::btn("Configure", "rig/output-hue")
        .h(rpx(28.0))
        .px(rpx(10.0))
        .on_press(|s: &mut Luma| output_status::show_tab(s, OutputTab::Hue))
        .agent_node(Role::Button, "Configure Hue");

    route_row(
        "Philips Hue",
        plural(count, "light"),
        status,
        action,
        format!("Hue · {}", plural(bridges.len(), "bridge")),
    )
}

fn devices_section(page: &Patch, view: &OutputStatus) -> El {
    let mut rows: Vec<El> = Vec::new();
    for notice in view.health.iter().flat_map(|health| &health.notices) {
        rows.push(
            col()
                .w_full()
                .px(rpx(14.0))
                .py(rpx(12.0))
                .child(luma_ui::notice::line(notice.clone())),
        );
    }
    for device in view.devices.iter().filter(|d| !d.any_port) {
        rows.extend(found_device_rows(page, device));
    }
    if let Some(hue) = page.hue_data() {
        for bridge in hue.bridges.iter().filter(|b| b.paired || b.found) {
            let status = if bridge.paired { "paired" } else { "unpaired" };
            rows.push(
                device_row(
                    &bridge.name,
                    format!("{} · {status}", bridge.address),
                    false,
                    Some(
                        float::btn(
                            if bridge.paired { "Manage" } else { "Pair" },
                            &format!("rig/output-hue-bridge-{}", bridge.id),
                        )
                        .h(rpx(26.0))
                        .px(rpx(10.0))
                        .on_press(|s: &mut Luma| output_status::show_tab(s, OutputTab::Hue)),
                    ),
                )
                .agent_node(Role::Row, format!("Device {}", bridge.name)),
            );
        }
    }
    if page.hue_data().is_none_or(|h| h.bridges.is_empty()) {
        rows.push(device_row(
            "Philips Hue",
            "No bridge paired on this computer".into(),
            false,
            Some(
                float::btn("Pair bridge", "rig/output-pair-hue")
                    .h(rpx(26.0))
                    .px(rpx(10.0))
                    .on_press(|s: &mut Luma| output_status::show_tab(s, OutputTab::Hue))
                    .agent_node(Role::Button, "Pair a Hue bridge"),
            ),
        ));
    }
    if let Some(lasers) = page.laser_data() {
        for dac in &lasers.devices {
            let used = lasers.routes.iter().any(|r| r.device_id == dac.id);
            rows.push(
                device_row(
                    &dac.name,
                    format!("{} · {}", dac.address, if used { "in use" } else { "free" }),
                    false,
                    None,
                )
                .agent_node(Role::Row, format!("Device {}", dac.name)),
            );
        }
    }
    if let Some(note) = absent(view) {
        rows.push(
            el().px(rpx(14.0))
                .py(rpx(12.0))
                .child(quiet(note.clone()))
                .agent_node(Role::Text, note),
        );
    }

    let mut box_el = card();
    let total = rows.len();
    for (idx, item) in rows.into_iter().enumerate() {
        box_el = box_el.child(if idx + 1 < total {
            item.border_edges([0.0, 0.0, 1.0, 0.0], glass::hairline(0.08))
        } else {
            item
        });
    }

    col()
        .w_full()
        .child(section_head(
            "Devices",
            Some(
                float::btn("Rescan", "rig/output-rescan")
                    .h(rpx(24.0))
                    .px(rpx(8.0))
                    .on_press(output_status::rescan)
                    .agent_node(Role::Button, "Rescan"),
            ),
        ))
        .child(box_el)
}

fn device_row(name: &str, detail: String, warn: bool, action: Option<El>) -> El {
    let mut r = row()
        .w_full()
        .min_h(rpx(48.0))
        .px(rpx(14.0))
        .py(rpx(8.0))
        .items_center()
        .gap(rpx(12.0))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(rpx(2.0))
                .child(words(name, 13.0, ladder::foreground()))
                .child(words(
                    detail,
                    11.5,
                    if warn {
                        ladder::status_warn()
                    } else {
                        glass::ink(glass::TEXT_TERTIARY)
                    },
                )),
        );
    if let Some(btn) = action {
        r = r.child(btn);
    }
    r
}

fn found_device_rows(page: &Patch, device: &OutputDevice) -> Vec<El> {
    let routes = page
        .data
        .as_ref()
        .map(|data| data.routes.as_slice())
        .unwrap_or_default();
    if let Some(problem) = &device.problem {
        return vec![
            device_row(&device.name, problem.clone(), true, None)
                .agent_node(Role::Row, format!("Device {}", device.name)),
        ];
    }
    let universes: Vec<i64> = {
        let mut set: std::collections::BTreeSet<i64> = page
            .data
            .as_ref()
            .map(|d| d.universes.iter().map(|u| i64::from(*u)).collect())
            .unwrap_or_default();
        if set.is_empty() {
            set.insert(1);
        }
        // Always offer the next universe too so multi-port nodes can be wired ahead of patching.
        if let Some(&max) = set.iter().next_back() {
            set.insert(max + 1);
        }
        set.into_iter().collect()
    };

    let multi_port = device.ports.len() > 1;
    let ports: Vec<OutputPort> = if device.ports.is_empty() {
        vec![OutputPort {
            port: 0,
            label: "Port 1".into(),
        }]
    } else {
        device.ports.clone()
    };

    ports
        .into_iter()
        .map(|port| {
            let matching: Vec<DmxRoute> = routes
                .iter()
                .filter(|r| {
                    r.device_kind == device.kind
                        && r.device_id == device.id
                        && r.port == port.port
                })
                .cloned()
                .collect();
            let assigned = matching.first().map(|r| r.universe);
            let title = if multi_port {
                format!("{} · {}", device.name, port.label)
            } else {
                device.name.clone()
            };
            let trigger_key = format!("rig/dev-uni-{}-{}", device.id, port.port);
            let menu_open = page
                .device_menu
                .as_ref()
                .is_some_and(|(id, p)| id == &device.id && *p == port.port);
            if menu_open {
                let mut items: Vec<El> = Vec::new();
                let off_venue = page.venue_id.clone();
                let off_dev = device.clone();
                let off_port = port.clone();
                let off_existing = matching.clone();
                items.push(
                    float::menu_row(
                        if assigned.is_none() {
                            RowState::Selected
                        } else {
                            RowState::Rest
                        },
                        &format!("{trigger_key}-off"),
                    )
                    .child(float::check(assigned.is_none()))
                    .child(float::row_label("Unassigned"))
                    .on_press(move |s: &mut Luma| {
                        page::set_port_universe(
                            s,
                            off_venue.clone(),
                            &off_dev,
                            &off_port,
                            None,
                            off_existing.clone(),
                        );
                    }),
                );
                for &u in &universes {
                    let chosen = assigned == Some(u);
                    let venue = page.venue_id.clone();
                    let dev = device.clone();
                    let p = port.clone();
                    let existing = matching.clone();
                    items.push(
                        float::menu_row(
                            if chosen {
                                RowState::Selected
                            } else {
                                RowState::Rest
                            },
                            &format!("{trigger_key}-u{u}"),
                        )
                        .child(float::check(chosen))
                        .child(float::row_label(&format!("Universe {u}")))
                        .on_press(move |s: &mut Luma| {
                            page::set_port_universe(
                                s,
                                venue.clone(),
                                &dev,
                                &p,
                                Some(u),
                                existing.clone(),
                            );
                        }),
                    );
                }
                let close_venue = page.venue_id.clone();
                luma_ui::float::mount(float::anchored_below_end(
                    format!("{trigger_key}-menu"),
                    &trigger_key,
                    Dismiss::on_press_out(move |s: &mut Luma, _| page::close_menus(s, &close_venue)),
                    float::popover_card().min_w(rpx(180.0)).children(items),
                ));
            }
            let chip_label = assigned.map_or_else(
                || "Unassigned".to_string(),
                |u| format!("Universe {u}"),
            );
            let venue = page.venue_id.clone();
            let dev_id = device.id.clone();
            let port_num = port.port;
            let picker = float::chip()
                .key(trigger_key)
                .child(float::chip_label(chip_label))
                .child(select::chevron(ladder::foreground_alpha(0.55)))
                .on_press(move |s: &mut Luma| {
                    page::toggle_device_menu(s, &venue, dev_id.clone(), port_num);
                })
                .agent_node(Role::Button, format!("Assign universe for {title}"));
            device_row(&title, device.address.clone(), false, Some(picker))
                .agent_node(Role::Row, format!("Device {title}"))
        })
        .collect()
}

fn settings_section(view: &OutputStatus) -> El {
    let (dimmer_low, dimmer_high) = (
        f64::from(*MAX_DIMMER_RANGE.start()),
        f64::from(*MAX_DIMMER_RANGE.end()),
    );
    let current = view.max_dimmer;
    let limit = row()
        .w_full()
        .min_h(rpx(46.0))
        .px(rpx(14.0))
        .py(rpx(8.0))
        .items_center()
        .gap(rpx(12.0))
        .border_edges([0.0, 0.0, 1.0, 0.0], glass::hairline(0.08))
        .child(
            words("Brightness limit", 13.0, ladder::foreground())
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            float::scrub_in(
                "rig-brightness-limit",
                f64::from(current),
                dimmer_low,
                dimmer_high,
                1.,
                72.,
                "%",
                move |s: &mut Luma, value: f64, _| {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let level = value as u8;
                    if level != current {
                        output_status::set_max_dimmer(s, level);
                    }
                },
            )
            .agent_node(Role::Slider, format!("Brightness limit {current}%")),
        );

    let interface = if view.artnet_interface == "0.0.0.0" || view.artnet_interface.is_empty() {
        "All interfaces".to_string()
    } else {
        view.interfaces
            .iter()
            .find(|i| i.address == view.artnet_interface)
            .map_or_else(
                || view.artnet_interface.clone(),
                |i| format!("{} · {}", i.name, i.address),
            )
    };
    if view.interface_menu {
        let all = std::iter::once(("All interfaces".to_string(), "0.0.0.0".to_string()));
        let mine = view
            .interfaces
            .iter()
            .map(|i| (format!("{} · {}", i.name, i.address), i.address.clone()));
        let rows: Vec<El> = all
            .chain(mine)
            .map(|(label, address)| {
                let chosen = address == view.artnet_interface
                    || (address == "0.0.0.0" && view.artnet_interface.is_empty());
                let key = format!("rig/network-port-{address}");
                float::menu_row(
                    if chosen {
                        RowState::Selected
                    } else {
                        RowState::Rest
                    },
                    &key,
                )
                .child(float::check(chosen))
                .child(float::row_label(&label))
                .on_press(move |s: &mut Luma| output_status::choose_interface(s, address.clone()))
                .agent_node(Role::Button, format!("Network port {label}"))
            })
            .collect();
        luma_ui::float::mount(float::anchored_below_end(
            "rig/network-port-menu",
            "rig/network-port",
            Dismiss::on_press_out(|s: &mut Luma, _| output_status::close_interface_menu(s)),
            float::popover_card().min_w(rpx(220.0)).children(rows),
        ));
    }
    let port = row()
        .w_full()
        .min_h(rpx(46.0))
        .px(rpx(14.0))
        .py(rpx(8.0))
        .items_center()
        .gap(rpx(10.0))
        .child(
            words("Network interface", 13.0, ladder::foreground())
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            float::chip()
                .key("rig/network-port")
                .child(float::chip_label(interface.clone()))
                .child(select::chevron(ladder::foreground_alpha(0.55)))
                .on_press(output_status::toggle_interface_menu)
                .agent_node(Role::Button, format!("Change network port ({interface})")),
        );

    col()
        .w_full()
        .child(section_head("Settings", None))
        .child(card().child(limit).child(port))
}

fn route_label(route: &DmxRoute, devices: &[OutputDevice]) -> String {
    let live = devices
        .iter()
        .find(|d| d.kind == route.device_kind && d.id == route.device_id);
    let name = live
        .map(|d| d.name.clone())
        .or_else(|| route.device_name.clone())
        .unwrap_or_else(|| route.device_id.clone());
    let port = live
        .and_then(|d| d.ports.iter().find(|p| p.port == route.port))
        .map(|p| p.label.clone())
        .unwrap_or_else(|| match route.device_kind {
            DeviceKind::ArtNet if live.is_some_and(|d| d.any_port) => {
                format!("universe {}", route.port)
            }
            DeviceKind::ArtNet => format!(
                "{}.{}.{}",
                route.port >> 8,
                (route.port >> 4) & 0xF,
                route.port & 0xF
            ),
            DeviceKind::Usb => format!("output {}", route.port + 1),
        });
    match live {
        Some(_) => format!("{name} · {port}"),
        None => format!("{name} · {port} · offline"),
    }
}

fn destination_item(page: &Patch, route: &DmxRoute, label: String) -> El {
    let universe = route.universe;
    let key = format!(
        "rig/unbind-{universe}-{}-{}-{}",
        route.device_kind.as_str(),
        route.device_id,
        route.port
    );
    let venue = page.venue_id.clone();
    let chosen = route.clone();
    float::menu_row(RowState::Rest, &key)
        .child(float::check(true))
        .child(float::row_label(&label).grow(1.0).min_w(0.0))
        .child(words("Stop", 12.5, glass::ink(glass::TEXT_TERTIARY)))
        .on_press(move |s: &mut Luma| page::unbind_universe(s, venue.clone(), &chosen))
        .agent_node(
            Role::Button,
            format!("Unbind universe {universe} from {label}"),
        )
}

fn device_list(page: &Patch, view: &OutputStatus, universe: i64) -> Vec<El> {
    let bound = |device: &OutputDevice, port: i64| {
        page.data.as_ref().is_some_and(|data| {
            data.routes.iter().any(|r| {
                r.universe == universe
                    && r.device_kind == device.kind
                    && r.device_id == device.id
                    && r.port == port
            })
        })
    };
    let mut choices: Vec<El> = Vec::new();
    for device in &view.devices {
        if let Some(problem) = &device.problem {
            let message = format!("{}: {problem}", device.name);
            choices.push(
                el().px(rpx(14.0))
                    .py(rpx(12.0))
                    .child(words(message.clone(), 12.5, ladder::status_warn()))
                    .agent_node(Role::Text, message),
            );
            continue;
        }
        let ports = if device.any_port {
            vec![OutputPort {
                port: universe,
                label: format!("universe {universe}"),
            }]
        } else {
            device.ports.clone()
        };
        for port in ports {
            if bound(device, port.port) {
                continue;
            }
            choices.push(choice(page, universe, device, port));
        }
    }
    if choices.is_empty() {
        let message = absent(view).unwrap_or_else(|| "No other device to send it to.".into());
        choices.push(float::empty_row(&message).agent_node(Role::Text, message));
    }
    choices
}

fn choice(page: &Patch, universe: i64, device: &OutputDevice, port: OutputPort) -> El {
    let key = format!(
        "rig/bind-{universe}-{}-{}-{}",
        device.kind.as_str(),
        device.id,
        port.port
    );
    let label = format!("{} · {} · {}", device.name, device.address, port.label);
    let venue = page.venue_id.clone();
    let device = device.clone();
    float::menu_row(RowState::Rest, &key)
        .child(float::check(false))
        .child(float::row_label(&label).grow(1.0).min_w(0.0))
        .on_press(move |s: &mut Luma| {
            page::bind_universe(s, venue.clone(), universe, &device, &port)
        })
        .agent_node(Role::Button, label)
}

fn absent(view: &OutputStatus) -> Option<String> {
    let real = view.devices.iter().filter(|d| !d.any_port).count();
    match (&view.unavailable, real) {
        (Some(error), _) => Some(error.clone()),
        (None, 0) => Some("No Art-Net or USB nodes found yet.".into()),
        (None, _) => None,
    }
}
