//! The venue's environment: a sky over it or none, and one line for each of its
//! light, floor, walls, haze and crowd, saying what it is now. One line is
//! open at a time, so the panel stays short, and the stage shows what is open:
//! the venue's own light, the crowd's areas.

use luma_scene::audience::{
    size_m2, DressCode, DRESS_PARAM, MOST_PEOPLE, PEOPLE_PARAM, PHONES_PARAM,
};
use luma_scene::environment::{CloudCover, Floor, VenueHaze};
use luma_ui::float;
use luma_ui::icons::IconName;
use luma_ui::node::NodeFlags;
use luma_ui::slider::{luma_fader, Axis};
use luma_ui::Borders as _;
use rune::{Cursor, ScrollSpec};

use super::settings::{set_view_value, set_visualizer_environment};
use super::*;

pub(crate) const ENVIRONMENT_PANEL_WIDTH: f32 = 260.;

/// Where the sun starts when a venue is given a sky: mid-morning.
const DEFAULT_SUN_DEG: f32 = 40.;

/// A part of the panel that opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Section {
    Light,
    Floor,
    Walls,
    /// `fine` shows the dials few people need.
    Haze {
        fine: bool,
    },
    Crowd,
}

impl Section {
    /// Whether they are one section, whatever is unfolded inside it.
    pub(crate) fn same(self, other: Self) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }
}

/// The room's settings are venue truth, saved on the venue, so they live with
/// the venue and not with the render settings, which are about the picture.
pub(crate) fn environment_panel(s: &Luma, state: &Visualizer) -> El {
    // A selected piece takes the column: its placement is what is being
    // edited. An area of the crowd is edited where the rest of the crowd is.
    let selection = state
        .build
        .as_ref()
        .filter(|build| build.selected_area().is_none())
        .and_then(|build| crate::stage::selection_controls(s, build));
    if let Some((title, controls)) = selection {
        return column(
            title,
            col()
                .key("scene-object-controls")
                .grow(1.)
                .min_h(0.)
                .scroll(ScrollSpec::default())
                .px(12.)
                .pb(12.)
                .child(controls),
        )
        .agent_node(Role::Card, "Selected object");
    }
    // The builder's catalog holds the rig back for about 120 ms; the default
    // room shown in its place read as the venue's own on a reopen.
    if matches!(state.status, Status::Loading) && !state.environment_edited {
        return column("Environment", el().grow(1.));
    }
    let environment = state.venue_environment();
    let mut rows = col()
        .key("venue-environment-scroll")
        .grow(1.)
        .min_h(0.)
        .scroll(ScrollSpec::default())
        .pb(12.)
        .child(col().px(12.).pt(4.).pb(12.).child(sky_tiles(state)));
    let haze = match state.section {
        Some(Section::Haze { fine }) => Section::Haze { fine },
        _ => Section::Haze { fine: false },
    };
    for (section, title, now, body) in [
        (
            Section::Light,
            "Light",
            Some(light_words(environment)),
            (|_, state| Some(light_rows(state.venue_environment())))
                as fn(&Luma, &Visualizer) -> Option<El>,
        ),
        (
            Section::Floor,
            "Floor",
            Some(environment.floor().label().to_owned()),
            |_, state| Some(floor_tiles(state.venue_environment())),
        ),
        (Section::Walls, "Walls", wall_words(state), |_, state| {
            wall_rows(state)
        }),
        (
            haze,
            "Haze",
            Some(haze_word(state.render_controls.haze).to_owned()),
            |_, state| Some(haze_rows(state)),
        ),
        (
            Section::Crowd,
            "Crowd",
            Some(people_words(state.people())),
            crowd_rows,
        ),
    ] {
        let Some(now) = now else { continue };
        let open = state.section.is_some_and(|open| open.same(section));
        rows = rows.child(
            col()
                .key(format!("environment-{title}"))
                .child(float::divider())
                .child(section_line(section, title, now, open))
                .children(
                    open.then(|| body(s, state))
                        .flatten()
                        .map(|body| col().key("body").px(12.).pt(4.).pb(16.).child(body)),
                ),
        );
    }
    column("Environment", rows).agent_node(Role::Card, "Venue environment")
}

fn column(title: &'static str, body: El) -> El {
    col()
        .w(ENVIRONMENT_PANEL_WIDTH)
        .h_full()
        .clip_rounded(0.)
        .border_l(1., ladder::trim())
        .child(
            row().px(12.).py(8.).child(
                text(title)
                    .font(luma_ui::fonts::sans(12.5, luma_ui::fonts::REGULAR))
                    .color(ladder::foreground()),
            ),
        )
        .child(body)
}

/// What a section is and how it is set now; a press opens or shuts it.
fn section_line(section: Section, title: &'static str, now: String, open: bool) -> El {
    let chevron = if open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    row()
        .key(format!("environment-section-{title}"))
        .h(38.)
        .px(12.)
        .gap(8.)
        .items_center()
        .cursor(Cursor::Pointer)
        .hover_fill(luma_ui::glass::wash(luma_ui::glass::WASH_SUBTLE))
        .child(words(title, 1.))
        .child(
            row().grow(1.).min_w(0.).justify_end().child(
                words(now.clone(), luma_ui::glass::TEXT_SECONDARY)
                    .truncate()
                    .agent_node(Role::Text, format!("{title}: {now}")),
            ),
        )
        .child(chevron.el(12.).color(ladder::foreground_alpha(0.5)))
        .on_press_tx(move |s: &mut Luma, tx: &mut Tx| {
            if let Some(state) = crate::visualizer_mut(s) {
                state.toggle_section(section);
                tx.scroll_into_view(format!("environment-{title}"));
            }
        })
        .agent_node_with(Role::Toggle, title, NodeFlags::focused(open))
}

fn words(words: impl Into<String>, alpha: f32) -> El {
    text(words.into())
        .font(luma_ui::fonts::sans(12., luma_ui::fonts::REGULAR))
        .color(ladder::foreground_alpha(alpha))
}

/// A slider the width of the panel, with its value in words.
fn level(
    label: &'static str,
    now: impl Into<String>,
    fraction: f32,
    on_change: impl Fn(&mut Luma, f32, &mut Tx) + 'static,
) -> El {
    col()
        .key(format!("level-{label}"))
        .gap(4.)
        .child(
            row()
                .justify_between()
                .gap(12.)
                .child(words(label, 1.))
                .child(words(now, luma_ui::glass::TEXT_SECONDARY)),
        )
        .child(
            luma_fader(label, fraction, Axis::Horizontal, on_change)
                .w_full()
                .h(22.)
                .agent_node(Role::Slider, label),
        )
}

/// Change the venue's environment from what it is at the press.
fn change(s: &mut Luma, to: impl FnOnce(VenueEnvironment) -> VenueEnvironment) {
    if let Some(now) = crate::visualizer_mut(s).map(|state| state.venue_environment()) {
        set_visualizer_environment(s, to(now));
    }
}

fn sky_tiles(state: &Visualizer) -> El {
    let environment = state.venue_environment();
    let walled = state
        .build
        .as_ref()
        .is_some_and(|build| build.room().1.is_some());
    tile::grid([("No sky", false), ("Sky", true)].map(|(label, sky)| {
        let chosen = environment.has_sky() == sky;
        let key = format!("environment-{label}");
        tile::tile(label, tile::place(sky), chosen, key).on_press(move |s: &mut Luma| {
            if chosen {
                return;
            }
            change(s, |now| {
                let floor = Floor::default_under(sky);
                let now = if now.floor() == Floor::default_under(!sky) {
                    now.with_floor(floor)
                } else {
                    now
                };
                if !sky {
                    // Nothing else would light it.
                    let level = now.has_house().then(|| now.house_level());
                    return now.without_sky().with_house(Some(level.unwrap_or(1.0)));
                }
                // Lamps with no walls under them would hang in the open air.
                now.with_sun(DEFAULT_SUN_DEG)
                    .with_house(walled.then(|| now.house_level()))
            });
        })
    }))
    .agent_node(Role::Card, "Sky")
}

fn light_words(environment: VenueEnvironment) -> String {
    let house = format!("{:.0}%", environment.house_level() * 100.);
    if !environment.has_sky() {
        return house;
    }
    let sun = sun_word(environment.sun_elevation_deg());
    if environment.has_house() {
        format!("{sun} · House {house}")
    } else {
        format!("{sun} · {}", environment.clouds().label())
    }
}

fn sun_word(elevation_deg: f32) -> &'static str {
    match elevation_deg {
        // Civil twilight ends six degrees under.
        ..-6. => "Night",
        ..0. => "Twilight",
        ..12. => "Low sun",
        ..55. => "Day",
        _ => "High sun",
    }
}

/// Where the sun stands, to somebody who knows the stage. Azimuth turns
/// counter-clockwise from stage right, by way of the crowd.
fn sun_from(azimuth_deg: f32) -> &'static str {
    const FROM: [&str; 8] = [
        "Stage right",
        "Crowd, stage right",
        "Behind the crowd",
        "Crowd, stage left",
        "Stage left",
        "Upstage left",
        "Behind the stage",
        "Upstage right",
    ];
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let eighth = (azimuth_deg.rem_euclid(360.) / 45.).round() as usize;
    FROM[eighth % FROM.len()]
}

fn light_rows(environment: VenueEnvironment) -> El {
    let house = environment.house_level();
    let house = environment.has_house().then(|| {
        level(
            "House lights",
            format!("{:.0}%", house * 100.),
            house,
            |s: &mut Luma, at: f32, _: &mut Tx| change(s, |now| now.with_house(Some(at))),
        )
    });
    if !environment.has_sky() {
        return col().children(house);
    }
    let (elevation, azimuth) = (
        environment.sun_elevation_deg(),
        environment.sun_azimuth_deg(),
    );
    let chosen = environment.clouds();
    col()
        .gap(12.)
        .child(level(
            "Time of day",
            sun_word(elevation),
            (elevation + 90.) / 180.,
            |s: &mut Luma, at: f32, _: &mut Tx| change(s, |now| now.with_sun(at * 180. - 90.)),
        ))
        .child(level(
            "Sun from",
            sun_from(azimuth),
            azimuth / 360.,
            |s: &mut Luma, at: f32, _: &mut Tx| change(s, |now| now.with_sun_azimuth(at * 360.)),
        ))
        .child(tile::grid(CloudCover::ALL.map(|clouds| {
            let label = clouds.label();
            let key = format!("clouds-{label}");
            tile::tile(label, tile::sky(clouds), clouds == chosen, key)
                .on_press(move |s: &mut Luma| change(s, |now| now.with_clouds(clouds)))
        })))
        .child(super::view_panel::toggle(
            "House lights",
            house.is_some(),
            |s: &mut Luma| {
                change(s, |now| {
                    let on = (!now.has_house()).then_some(luma_scene::environment::WORK_LIGHT);
                    now.with_house(on)
                });
            },
        ))
        .children(house)
}

fn floor_tiles(environment: VenueEnvironment) -> El {
    let chosen = environment.floor();
    let sky = environment.has_sky();
    tile::grid(Floor::all(sky).map(|floor| {
        let label = floor.label();
        let key = format!("floor-{label}");
        tile::tile(label, tile::floor(floor, sky), floor == chosen, key)
            .on_press(move |s: &mut Luma| change(s, |now| now.with_floor(floor)))
    }))
}

/// `None` in a venue without them. A room is a model the agent makes, so
/// walls are only here to change or remove where a venue has them.
fn wall_words(state: &Visualizer) -> Option<String> {
    if !state.venue_environment().has_house() {
        return None;
    }
    let (_, size, _) = state.build.as_ref()?.room();
    let [width, depth, height] = size?;
    Some(format!("{width} × {depth} × {height} m"))
}

fn wall_rows(state: &Visualizer) -> Option<El> {
    let (root, size, shade) = state.build.as_ref()?.room();
    let size = size?;
    let mut rows = col().gap(8.);
    for (i, (title, key)) in [
        ("Width (m)", "width"),
        ("Depth (m)", "depth"),
        ("Height (m)", "height"),
    ]
    .into_iter()
    .enumerate()
    {
        let root = root.to_string();
        rows = rows.child(super::scrub_row(
            title,
            size[i] as f32,
            2.0..=100.0,
            0.5,
            1.0,
            move |s: &mut Luma, metres: f32, tx: &mut Tx| {
                crate::stage::set_param(s, &root, key, f64::from(metres), tx);
            },
        ));
    }
    let root = root.to_string();
    let shades = luma_scene::venue::WALL_SHADES;
    rows = rows.child(super::scrub_row(
        "Wall brightness (%)",
        shade * 100.0,
        shades.start() * 100.0..=shades.end() * 100.0,
        1.0,
        1.0,
        move |s: &mut Luma, percent: f32, tx: &mut Tx| {
            let shade = f64::from(percent) / 100.0;
            crate::stage::set_param(s, &root, luma_scene::venue::WALL_SHADE_PARAM, shade, tx);
        },
    ));
    let label = "Remove walls";
    Some(
        rows.child(
            float::btn(label, "room-walls")
                .on_press(move |s: &mut Luma| crate::stage::remove_walls(s))
                .agent_node(Role::Button, label),
        ),
    )
}

fn haze_word(haze: VenueHaze) -> &'static str {
    match haze.density {
        _ if !haze.enabled => "None",
        ..=0. => "None",
        ..0.1 => "Light",
        ..0.3 => "Medium",
        _ => "Thick",
    }
}

/// Indoors the haze is simulated, and the shapes its clouds take and their
/// drift are the air's, so only outdoors are those set by hand.
fn haze_rows(state: &Visualizer) -> El {
    let haze = state.render_controls.haze;
    let air = haze.appearance;
    let amount = if haze.enabled {
        // Small amounts get more of the travel: they are what is told apart.
        (haze.density / VenueHaze::MAX_DENSITY).sqrt()
    } else {
        0.
    };
    let fine = matches!(state.section, Some(Section::Haze { fine: true }));
    let mut rows = col()
        .gap(12.)
        .child(level(
            "Amount",
            haze_word(haze),
            amount,
            |s: &mut Luma, at: f32, _: &mut Tx| {
                set_view_value(s, ViewValue::HazeDensity, at * at * VenueHaze::MAX_DENSITY);
            },
        ))
        .child(level(
            "Air",
            match air.turbulence {
                ..0.1 => "Still",
                ..0.5 => "Drifting",
                _ => "Stirred up",
            },
            air.turbulence,
            |s: &mut Luma, at: f32, _: &mut Tx| set_view_value(s, ViewValue::Turbulence, at),
        ))
        .child(
            row().child(
                luma_ui::button(
                    if fine { "Less" } else { "Fine-tune" },
                    luma_ui::Enabled::Yes,
                )
                .key("haze-fine")
                .on_press(move |s: &mut Luma| {
                    if let Some(state) = crate::visualizer_mut(s) {
                        state.open_section(Section::Haze { fine: !fine });
                    }
                })
                .el()
                .agent_node(Role::Button, "Fine-tune haze"),
            ),
        );
    if !fine {
        return rows;
    }
    let dials: &[(&'static str, f32, f32, f32, ViewValue)] = if !state.venue_environment().has_sky()
    {
        &[
            (
                "Hazer output (×)",
                air.hazer_output,
                0.,
                3.,
                ViewValue::HazerOutput,
            ),
            (
                "Heat from lamps (×)",
                air.heat_lift,
                0.,
                3.,
                ViewValue::HeatLift,
            ),
            (
                "Hangs for (s)",
                air.haze_life,
                20.,
                600.,
                ViewValue::HazeLife,
            ),
        ]
    } else {
        &[
            ("Patchiness", air.cloudiness, 0., 1., ViewValue::Cloudiness),
            (
                "Patch size (m)",
                air.cloud_size,
                0.5,
                20.,
                ViewValue::CloudSize,
            ),
            (
                "Wind speed (m/s)",
                air.wind_speed,
                0.,
                10.,
                ViewValue::WindSpeed,
            ),
            (
                "Wind direction (°)",
                air.wind_direction,
                0.,
                360.,
                ViewValue::WindDirection,
            ),
        ]
    };
    let mut fine_rows = col().key("haze-dials").gap(8.);
    for &(label, value, min, max, control) in dials {
        fine_rows = fine_rows.child(view_value(label, value, min, max, control));
    }
    rows = rows.child(fine_rows);
    rows
}

fn people_words(people: u32) -> String {
    match people {
        0 => "Empty".to_owned(),
        1 => "1 person".to_owned(),
        _ => format!("{people} people"),
    }
}

/// Everybody, or one of the areas they stand in: a list to choose from when
/// there are areas, and the settings of the one chosen.
fn crowd_rows(s: &Luma, state: &Visualizer) -> Option<El> {
    let build = state.build.as_ref()?;
    let chosen = build.selected_area();
    let areas = build.areas();
    let mut rows = col().gap(12.);
    if !areas.is_empty() {
        let mut list = col().key("crowd-areas").gap(2.).child(who_line(
            "Everyone".to_owned(),
            people_words(state.people()),
            chosen.is_none(),
            None,
        ));
        for placed in areas {
            list = list.child(who_line(
                placed.label.clone().unwrap_or_else(|| "Area".to_owned()),
                format!("{:.0} m²", size_m2(&placed.area.outline)),
                chosen == Some(&placed.node),
                Some(placed.node),
            ));
        }
        rows = rows.child(list);
    }
    let settings = match chosen {
        Some(_) => crate::stage::selection_controls(s, build).map(|(_, controls)| controls),
        None => Some(everyone_rows(state, build)),
    };
    rows = rows.children(settings.map(|settings| settings.key("crowd-settings")));
    Some(
        rows.child(
            row().child(
                luma_ui::button("Add area", luma_ui::Enabled::Yes)
                    .key("crowd-add-area")
                    .on_press_tx(|s: &mut Luma, tx: &mut Tx| crate::stage::draw_area(s, tx))
                    .el()
                    .agent_node(Role::Button, "Add crowd area"),
            ),
        ),
    )
}

fn who_line(name: String, detail: String, chosen: bool, node: Option<String>) -> El {
    let key = format!("crowd-who-{}", node.as_deref().unwrap_or("everyone"));
    let state = float::RowState::of(chosen, false);
    float::menu_row(state, key)
        .child(words(name.clone(), 1.).truncate())
        .child(el().grow(1.))
        .child(words(detail, luma_ui::glass::TEXT_SECONDARY).nowrap())
        .on_press(move |s: &mut Luma| {
            if let Some(state) = crate::visualizer_mut(s) {
                state.choose_area(node.clone());
            }
        })
        .agent_node_with(Role::Row, name, NodeFlags::focused(chosen))
}

fn everyone_rows(state: &Visualizer, build: &crate::stage::Build) -> El {
    let root = build.room().0;
    let set = |key: &'static str, value: fn(f32) -> f64| {
        let node = root.to_owned();
        move |s: &mut Luma, at: f32, tx: &mut Tx| {
            crate::stage::set_people(s, &node, key, value(at), tx);
        }
    };
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let (people, phones) = (
        // Tens of people matter in a club and not at a festival.
        (state.people() as f32 / MOST_PEOPLE as f32).sqrt(),
        build.phones(root) as f32,
    );
    col()
        .gap(12.)
        .child(level(
            "People",
            state.people().to_string(),
            people,
            set(PEOPLE_PARAM, |at| {
                (f64::from(at * at) * f64::from(MOST_PEOPLE) / 10.).round() * 10.
            }),
        ))
        .child(level(
            "Phones out",
            format!("{:.0}%", phones * 100.),
            phones,
            set(PHONES_PARAM, |at| (f64::from(at) * 20.).round() / 20.),
        ))
        .child(
            col()
                .gap(6.)
                .child(words("Dressed for", 1.))
                .child(dress_rows(root, build.dress(root), "Auto")),
        )
}

/// What the people on a node dress for: an area, or for the venue's root all
/// the areas, until one is given its own. `usual` is what to call having
/// none.
pub(crate) fn dress_rows(node: &str, chosen: Option<DressCode>, usual: &'static str) -> El {
    let mut cells = std::iter::once(None)
        .chain(DressCode::ALL.map(Some))
        .map(|dress| {
            let label = dress.map_or(usual, DressCode::label);
            let node = node.to_owned();
            float::segment(label, dress == chosen, format!("dress-{label}"))
                .w(1.)
                .on_press_tx(move |s: &mut Luma, tx: &mut Tx| {
                    // Nought is no code: it leaves an area to the venue, and
                    // a venue to where it is.
                    let value = dress.map_or(0.0, DressCode::param);
                    crate::stage::set_people(s, &node, DRESS_PARAM, value, tx);
                })
                .agent_node(Role::Toggle, label)
        });
    let mut lines = col().grow(1.).gap(2.);
    while let Some(first) = cells.next() {
        lines = lines.child(
            row()
                .h(luma_ui::CONTROL_HEIGHT - 4.)
                .gap(2.)
                .child(first)
                .children(cells.next()),
        );
    }
    float::segmented()
        .w_full()
        .h_fit()
        .items_stretch()
        .child(lines)
        .agent_node(
            Role::Card,
            format!("Dress code = {}", chosen.map_or(usual, DressCode::label)),
        )
}
