use super::*;
use luma_lib::settings::key;
use luma_scene::audience::{DRESS_PARAM, DressCode, PHONES_PARAM};
use luma_ui::Borders as _;
use luma_ui::float;
use luma_ui::node::NodeFlags;
use rune::{Align, Cursor, Effect, ScrollSpec, Side, SpringPair, Transition};

/// The dock's popover and the light dial's hover, which outlive a view pass.
#[derive(Default)]
pub(crate) struct Dock {
    card: Popover,
    knob_hovered: bool,
    light_dragging: bool,
}

impl Dock {
    pub(crate) fn is_open(&self) -> bool {
        self.card.is_open()
    }

    pub(crate) fn close(&mut self) {
        self.card.close();
    }

    fn toggle(&mut self) {
        self.card.toggle();
    }
}

pub(super) fn trigger(state: &Visualizer) -> El {
    let open = state.settings.is_open();
    if open {
        let content = float::popover_card()
            .w(268.)
            .padding(14.)
            .gap(12.)
            .child(page_tabs(state.settings_page))
            .child(match state.settings_page {
                Page::Camera => super::camera_page(state),
                Page::View => super::view_page(state),
                Page::Debug => debug_rows(state),
            })
            .agent_node(Role::Card, "Render settings");
        // A press on the camera lands outside the card, so the dismissal
        // takes it and the toggle never runs: one press, closed.
        float::mount(float::anchored_left(
            "view-settings-card",
            DOCK_KEY,
            float::Dismiss::on_press_out(|s: &mut Luma, _: &mut Tx| {
                if let Some(state) = crate::visualizer_mut(s) {
                    state.settings.close();
                }
            }),
            content,
        ));
    }
    let camera = luma_ui::icon_toggle(luma_ui::icons::IconName::Camera, open)
        .key("visualizer-settings")
        .on_press(|s: &mut Luma| {
            if let Some(state) = crate::visualizer_mut(s) {
                state.settings.toggle();
            }
        })
        .agent_node_with(Role::Toggle, "Render settings", NodeFlags::focused(open));
    let dock = float::popover_card()
        .w(DOCK_WIDTH)
        .padding(6.)
        .items_center()
        .gap(10.)
        .child(camera)
        .child(light_slider(state));
    el().key(DOCK_KEY)
        .pin(None, None, Some(16.), Some(TOOLBAR_OVERLAY_BOTTOM))
        .child(
            // The dock occludes: a press, drag or other button on its
            // padding must not reach the camera under it.
            float::frosted_card(dock).hit().on_press(|_: &mut Luma| {}),
        )
}

const DOCK_KEY: &str = "visualizer-dock";

/// One page shows at a time, so the card stays short enough to take in.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) enum Page {
    #[default]
    Camera,
    View,
    Debug,
}

fn page_tabs(open: Page) -> El {
    let mut tabs = float::segmented().w_full();
    for (name, page) in [
        ("Camera", Page::Camera),
        ("View", Page::View),
        ("Debug", Page::Debug),
    ] {
        tabs = tabs.child(
            float::segment(name, open == page, format!("settings-page-{name}"))
                .on_press(move |s: &mut Luma| {
                    if let Some(state) = crate::visualizer_mut(s) {
                        state.settings_page = page;
                    }
                })
                .agent_node(Role::Toggle, name),
        );
    }
    tabs.agent_node(Role::Card, "Settings page")
}

const DOCK_WIDTH: f32 = 40.;

pub(crate) const ENVIRONMENT_PANEL_WIDTH: f32 = 260.;

/// The room's settings are venue truth, saved on the venue row, so they live
/// with the venue and not with the render settings, which are about the
/// picture.
pub(crate) fn environment_panel(s: &Luma, state: &Visualizer) -> El {
    // A selected piece takes the column: its placement is what is being
    // edited, and the room is what is edited when nothing in it is.
    let selection = state
        .build
        .as_ref()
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
        .gap(12.)
        .px(12.)
        .pb(12.)
        .child(environment_card(environment));
    // Sun, clouds and room come and go with the kind of venue, so every
    // section and its divider carries its own key.
    let part = |rows: El, title: &'static str, body: El| {
        rows.child(float::divider().key(format!("{title}-divider")))
            .child(section(title, body).key(title))
    };
    if let Some(sun) = sun_rows(environment) {
        rows = part(rows, "Sun", sun);
    }
    if let Some(clouds) = cloud_rows(environment) {
        rows = part(rows, "Clouds", clouds);
    }
    if let Some(room) = room_rows(state, environment) {
        rows = part(rows, "Room", room);
    }
    let rows = part(rows, "Floor", floor_rows(environment));
    let mut rows = part(rows, "Haze", super::haze_rows(state, environment));
    if let Some(build) = state.build.as_ref() {
        let root = build.room().0;
        let node = root.to_owned();
        rows = part(
            rows,
            "Crowd",
            col()
                .gap(8.)
                .child(super::scrub_row(
                    "Phones (%)",
                    (build.phones(root) * 100.0) as f32,
                    0.0..=100.0,
                    5.0,
                    1.0,
                    move |s: &mut Luma, percent: f32, tx: &mut Tx| {
                        let share = f64::from(percent) / 100.0;
                        crate::stage::set_people(s, &node, PHONES_PARAM, share, tx);
                    },
                ))
                .child(float::label("Dress code"))
                .child(dress_rows(root, build.dress(root), "Auto")),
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

fn debug_rows(state: &Visualizer) -> El {
    let bounce = state.render_controls.bounce;
    // What the renderer is handed, read back from the settings it is sent.
    let sent = state.render_settings().bounce;
    col()
        .gap(8.)
        .child(super::view_toggle(
            "Bounced light",
            bounce.enabled,
            ViewToggle::BouncedLight,
        ))
        .child(el().size(0., 0.).agent_node(
            Role::Text,
            format!(
                "Renderer bounce = {}",
                if sent.enabled { "on" } else { "off" }
            ),
        ))
        .child(export_camera())
}

/// The same action as the stage's Ctrl+Shift+E (Cmd on macOS).
fn export_camera() -> El {
    luma_ui::button("Export camera", luma_ui::Enabled::Yes)
        .key("export-camera")
        .on_press(|s: &mut Luma| {
            if let Some(state) = crate::visualizer_mut(s) {
                state.export_camera();
            }
        })
        .el()
        .agent_node(Role::Button, "Export camera")
}

/// The room's light dial: the venue's own light, saved with it — or, on the
/// Rig page, the work light the room is built under, which is not.
fn light_slider(state: &Visualizer) -> El {
    let environment = state.environment();
    let indoor = matches!(environment, VenueEnvironment::Indoor { .. });
    let fraction = if indoor {
        environment.house_level()
    } else {
        (environment.sun_elevation_deg() + 90.) / 180.
    };
    let label = if indoor {
        "House lights"
    } else {
        "Time of day"
    };
    let value = if indoor {
        format!("{:.0}%", fraction * 100.)
    } else {
        // Elevation describes the rising half of a solar cycle: midnight,
        // horizon at 06:00, and zenith at noon. No location/calendar is stored.
        let minutes = (fraction * 720.).round() as u32;
        format!("{:02}:{:02}", minutes / 60, minutes % 60)
    };
    if state.settings.knob_hovered || state.settings.light_dragging {
        float::mount(light_tooltip(&value));
    }
    el().key("visualizer-light-slider")
        .w(28.)
        .h(112.)
        .mb(4.)
        .cursor(Cursor::ResizeNs)
        .child(
            el().absolute(12., 6.)
                .w(4.)
                .h(100.)
                .radius(2.)
                .fill(luma_ui::glass::wash(0.15)),
        )
        .child(
            el().absolute(12., 6. + 100. * (1. - fraction))
                .w(4.)
                .h(100. * fraction)
                .radius(2.)
                .fill(ladder::foreground_alpha(0.6)),
        )
        .child(
            el().key("light-knob")
                .absolute(7., 100. * (1. - fraction))
                .size(14., 14.)
                .radius(7.)
                .fill(ladder::foreground())
                .on_hover_change(|s: &mut Luma, hovered: bool, _: &mut Tx| {
                    if let Some(state) = crate::visualizer_mut(s) {
                        state.settings.knob_hovered = hovered;
                    }
                }),
        )
        .on_drag(|s: &mut Luma, drag: &mut rune::Drag, _: &mut Tx| {
            let dragging = !matches!(drag.phase, rune::Phase::Up);
            if let Some(state) = crate::visualizer_mut(s) {
                state.settings.light_dragging = dragging;
            }
            if matches!(drag.phase, rune::Phase::Move) {
                dial_light(s, (1. - (drag.y - 6.) / 100.).clamp(0., 1.));
            }
        })
        .child(
            el().size(0., 0.)
                .agent_node(Role::Text, format!("{label} = {value}")),
        )
        .agent_node(Role::Slider, label)
}

/// The dial's reading beside its knob, mounted at the window root so the
/// stage's clip does not cut it.
fn light_tooltip(value: &str) -> El {
    let bubble = float::popover_card().px(8.).py(4.).child(
        text(value)
            .font(luma_ui::fonts::mono(11., luma_ui::fonts::REGULAR))
            .color(ladder::foreground_alpha(0.85))
            .nowrap(),
    );
    let drift = Effect {
        opacity: 0.,
        offset: rune::Vec2::new(3., 0.),
        ..Effect::IDENTITY
    };
    float::frosted_card(bubble)
        .key("light-tooltip")
        .anchored("light-knob", Side::Left, Align::Start, 10.)
        .offset(0., -5.)
        .instant_changes()
        .transition(Transition {
            insertion: drift,
            removal: drift,
            springs: SpringPair::new(luma_ui::motion::QUICK, luma_ui::motion::SNAP),
            ..Transition::identity()
        })
}

fn dial_light(s: &mut Luma, fraction: f32) {
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    if state.rigging {
        state.set_work_light(fraction);
        return;
    }
    state.toured(tour::Move::Lights);
    let environment = state.environment();
    let chosen = if matches!(environment, VenueEnvironment::Indoor { .. }) {
        VenueEnvironment::indoor(fraction)
    } else {
        // The dial moves the sun up and down, not round.
        VenueEnvironment::outdoor(fraction * 180. - 90.)
            .with_sun_azimuth(environment.sun_azimuth_deg())
            .with_clouds(environment.clouds())
    };
    set_visualizer_environment(s, chosen.with_floor(environment.floor()));
}

/// The panels' writes, kept by the stage's area rather than by a stage: a
/// value queued behind a write in flight still lands after navigation drops
/// the stage that queued it.
#[derive(Default)]
pub(crate) struct Saves {
    environment: Queue<String, VenueEnvironment>,
    haze: Queue<String, luma_scene::environment::VenueHaze>,
    view: Queue<&'static str, String>,
}

impl Saves {
    /// A room opened while its last edit is still being written shows that
    /// edit: the row it reads is older.
    pub(crate) fn unsettled_room(
        &self,
        venue: &str,
    ) -> (
        Option<VenueEnvironment>,
        Option<luma_scene::environment::VenueHaze>,
    ) {
        (
            self.environment.unsettled(venue).copied(),
            self.haze.unsettled(venue).copied(),
        )
    }
}

/// One write in flight per queue. Scrubbing emits a value per pointer move,
/// so only the newest value per key waits behind it, and an older write
/// cannot land after a newer one.
struct Queue<K, V> {
    /// The newest value per key until its write lands, and whether that
    /// write has been sent.
    values: std::collections::BTreeMap<K, (V, bool)>,
    saving: bool,
}

impl<K, V> Default for Queue<K, V> {
    fn default() -> Self {
        Self {
            values: Default::default(),
            saving: false,
        }
    }
}

impl<K: Ord + Clone, V: Clone> Queue<K, V> {
    fn push(&mut self, key: K, value: V) -> bool {
        self.values.insert(key, (value, false));
        !std::mem::replace(&mut self.saving, true)
    }

    fn next(&mut self) -> Option<(K, V)> {
        let next =
            self.values
                .iter_mut()
                .find(|(_, (_, sent))| !*sent)
                .map(|(key, (value, sent))| {
                    *sent = true;
                    (key.clone(), value.clone())
                });
        self.saving = next.is_some();
        next
    }

    fn landed(&mut self, key: &K) -> bool {
        let newest = self.values.get(key).is_some_and(|(_, sent)| *sent);
        if newest {
            self.values.remove(key);
        }
        newest
    }

    fn unsettled<Q>(&self, key: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.values.get(key).map(|(value, _)| value)
    }
}

fn drain<K, V, W>(
    s: &mut Luma,
    queue: fn(&mut Saves) -> &mut Queue<K, V>,
    write: fn(&Luma, &K, V) -> W,
    failure: &'static str,
) where
    K: Ord + Clone + std::fmt::Display + Send + 'static,
    V: Clone + 'static,
    W: std::future::Future<Output = Result<(), luma_core::library::LibraryError>> + Send + 'static,
{
    let Some((key, value)) = queue(&mut crate::area_mut(s).saves).next() else {
        return;
    };
    let pending = write(s, &key, value);
    s.spawn(pending, move |s, result, _| {
        let newest = queue(&mut crate::area_mut(s).saves).landed(&key);
        // An error under a newer value is overwritten by that value's write.
        if let (true, Err(error)) = (newest, result) {
            s.report_failure(failure, format!("{key}: {error}"));
        }
        drain(s, queue, write, failure);
    });
}

pub(crate) fn set_visualizer_environment(s: &mut Luma, environment: VenueEnvironment) {
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    state.tour_dialled();
    state.set_venue_environment(environment);
    state.environment_edited = true;
    let venue = state.venue_id.clone();
    if crate::area_mut(s)
        .saves
        .environment
        .push(venue, environment)
    {
        drain(
            s,
            |saves| &mut saves.environment,
            |s, venue, value| s.library.set_venue_environment(venue, value),
            "The room settings were not saved",
        );
    }
}

/// The three tiers of the panel meet here. Haze is **venue truth** and goes
/// on the venue row; grid and gizmos are **local device settings** and follow
/// the operator between rooms; the probe switches are session dials and
/// outlive nothing.
pub(super) fn toggle_view_control(s: &mut Luma, control: ViewToggle) {
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    state.render_controls.toggle(control);
    let (grid, gizmos) = (
        state.render_controls.grid_enabled,
        state.render_controls.gizmos_enabled,
    );
    match control {
        ViewToggle::Haze => save_venue_haze(s),
        // Straight through `set_setting`: it is already FIFO-ordered, and a
        // toggle cannot emit faster than a hand can click, so the
        // coalescing the scrubs need would buy nothing here.
        ViewToggle::Grid => write_view_setting(s, key::STAGE_GRID, grid.to_string()),
        ViewToggle::Gizmos => write_view_setting(s, key::STAGE_GIZMOS, gizmos.to_string()),
        ViewToggle::Footage => save_look(s),
        ViewToggle::BouncedLight => {}
    }
}

pub(super) fn set_view_value(s: &mut Luma, control: ViewValue, value: f32) {
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    state.render_controls.set(control, value);
    match control {
        ViewValue::RenderScale => {
            let percent = state.render_controls.render_scale_percent;
            save_view_setting(s, key::RENDER_SCALE, percent.to_string());
        }
        ViewValue::Crowd => {
            let people = state.render_controls.crowd;
            save_view_setting(s, key::STAGE_CROWD, people.to_string());
        }
        control if control.is_look() => save_look(s),
        _ => save_venue_haze(s),
    }
}

pub(crate) fn set_crowd(s: &mut Luma, people: f64) {
    set_view_value(s, ViewValue::Crowd, people as f32);
}

pub(super) fn set_view_tone(s: &mut Luma, tone: scene_desc::ToneCurve) {
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    state.render_controls.look.tone = tone;
    save_look(s);
}

pub(super) fn set_view_lens(s: &mut Luma, lens: scene_desc::Lens) {
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    state.render_controls.look.glare = Some(lens);
    save_look(s);
}

pub(super) fn toggle_view_menu(s: &mut Luma) {
    if let Some(state) = crate::visualizer_mut(s) {
        state.view_menu_open = !state.view_menu_open;
    }
}

pub(super) fn set_debug_view(s: &mut Luma, view: scene_desc::DebugView) {
    if let Some(state) = crate::visualizer_mut(s) {
        state.render_controls.debug_view = view;
        state.view_menu_open = false;
    }
}

pub(super) fn set_view_metering(s: &mut Luma, metering: scene_desc::Metering) {
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    let metered = state.stage.borrow().exposure_ev;
    state.render_controls.set_metering(metering, metered);
    save_look(s);
}

fn save_look(s: &mut Luma) {
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    match serde_json::to_string(&state.render_controls.look) {
        Ok(json) => save_view_setting(s, key::STAGE_LOOK, json),
        Err(error) => s.report_failure("The stage look was not saved", error),
    }
}

pub(super) fn set_view_quality(s: &mut Luma, quality: scene_desc::Quality) {
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    if state.render_controls.quality == quality {
        return;
    }
    state.render_controls.quality = quality;
    state.stage.borrow_mut().dynamic = DynamicBudget::default();
    write_view_setting(s, key::STAGE_QUALITY, quality.as_str().to_string());
}

/// Deliberately not the settings page's write: that one re-reads the whole
/// settings record afterwards to repaint the Settings screen, which is a
/// screen this panel is not. The stage already holds the new value, so the
/// only thing left to report is a write that did not land.
fn write_view_setting(s: &mut Luma, key: &'static str, value: String) {
    if crate::area(s).visualizer.is_none() {
        return;
    }
    let pending = s.library.set_setting(key, &value);
    s.spawn(pending, move |s, result, _| {
        if let Err(error) = result {
            s.report_failure("This view setting was not saved", format!("{key}: {error}"));
        }
    });
}

/// The render controls are the authority — [`RenderControls::toggle`] and
/// [`RenderControls::set`] have already sanitized the haze — so this takes no
/// value.
fn save_venue_haze(s: &mut Luma) {
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    let haze = state.render_controls.haze;
    state.haze_edited = true;
    let venue = state.venue_id.clone();
    if crate::area_mut(s).saves.haze.push(venue, haze) {
        drain(
            s,
            |saves| &mut saves.haze,
            |s, venue, value| s.library.set_venue_haze(venue, value),
            "Haze was not saved",
        );
    }
}

/// The render percent and the camera look are device settings, but they are
/// scrubbed like the haze, and `Library::set_setting` keeps writes in order
/// without bounding how many queue behind it.
fn save_view_setting(s: &mut Luma, key: &'static str, value: String) {
    if crate::area_mut(s).saves.view.push(key, value) {
        drain(
            s,
            |saves| &mut saves.view,
            |s, key, value| s.library.set_setting(key, &value),
            "This view setting was not saved",
        );
    }
}

fn environment_card(environment: VenueEnvironment) -> El {
    let mut track = float::segmented().w_full();
    for (name, indoor) in [("Indoor", true), ("Outdoor", false)] {
        track = track.child(
            float::segment(
                name,
                matches!(environment, VenueEnvironment::Indoor { .. }) == indoor,
                format!("environment-{name}"),
            )
            .on_press(move |s: &mut Luma| {
                // Switching modes keeps neither scalar: the other mode's
                // dial is a different quantity, and a house level read as
                // an elevation is a sunset at one degree. Each mode opens
                // at its own default — house at full, sun at mid-morning.
                let chosen = if indoor {
                    VenueEnvironment::default()
                } else {
                    VenueEnvironment::outdoor(ENVIRONMENT_DEFAULT_SUN_DEG)
                };
                set_visualizer_environment(s, chosen);
            })
            .agent_node(Role::Toggle, name),
        );
    }
    track.agent_node(Role::Card, "Environment")
}
const ENVIRONMENT_DEFAULT_SUN_DEG: f32 = 40.;

/// A segmented track laid out as a column: five labels do not fit across the
/// panel, and a clipped "Fair weather" reads as a different word.
fn column_track(segments: Vec<El>) -> El {
    float::segmented().w_full().h_fit().items_stretch().child(
        col().grow(1.).gap(luma_ui::rpx(2.)).children(
            segments
                .into_iter()
                .map(|segment| segment.grow(0.).h(luma_ui::CONTROL_HEIGHT - 4.)),
        ),
    )
}

/// `None` indoors, where there is no sky.
fn cloud_rows(environment: VenueEnvironment) -> Option<El> {
    if !matches!(environment, VenueEnvironment::Outdoor { .. }) {
        return None;
    }
    let chosen = environment.clouds();
    let segments = luma_scene::environment::CloudCover::ALL
        .into_iter()
        .map(|clouds| {
            let label = clouds.label();
            float::segment(label, clouds == chosen, format!("clouds-{label}"))
                .on_press(move |s: &mut Luma| {
                    let Some(now) = crate::visualizer_mut(s).map(|s| s.venue_environment()) else {
                        return;
                    };
                    set_visualizer_environment(s, now.with_clouds(clouds));
                })
                .agent_node(Role::Toggle, label)
        })
        .collect();
    Some(
        col().child(column_track(segments)).child(
            el().size(0., 0.)
                .agent_node(Role::Text, format!("Clouds = {}", chosen.label())),
        ),
    )
}

fn floor_rows(environment: VenueEnvironment) -> El {
    let chosen = environment.floor();
    let indoor = matches!(environment, VenueEnvironment::Indoor { .. });
    let segments = luma_scene::environment::Floor::options(indoor)
        .iter()
        .map(|&floor| {
            let label = floor.label();
            float::segment(label, floor == chosen, format!("floor-{label}"))
                .on_press(move |s: &mut Luma| {
                    let Some(now) = crate::visualizer_mut(s).map(|s| s.venue_environment()) else {
                        return;
                    };
                    set_visualizer_environment(s, now.with_floor(floor));
                })
                .agent_node(Role::Toggle, label)
        })
        .collect();
    col().child(column_track(segments)).child(
        el().size(0., 0.)
            .agent_node(Role::Text, format!("Floor = {}", chosen.label())),
    )
}

/// What the people on a node dress for: an area, or for the venue's root all
/// the areas, until one is given its own. `usual` is what to call having
/// none.
pub(crate) fn dress_rows(node: &str, chosen: Option<DressCode>, usual: &'static str) -> El {
    let segments = std::iter::once(None)
        .chain(DressCode::ALL.map(Some))
        .map(|dress| {
            let label = dress.map_or(usual, DressCode::label);
            let node = node.to_owned();
            float::segment(label, dress == chosen, format!("dress-{label}"))
                .on_press_tx(move |s: &mut Luma, tx: &mut Tx| {
                    // Nought is no code: it leaves an area to the venue, and
                    // a venue to where it is.
                    let value = dress.map_or(0.0, DressCode::param);
                    crate::stage::set_people(s, &node, DRESS_PARAM, value, tx);
                })
                .agent_node(Role::Toggle, label)
        })
        .collect();
    col()
        .child(column_track(segments))
        .child(el().size(0., 0.).agent_node(
            Role::Text,
            format!("Dress code = {}", chosen.map_or(usual, DressCode::label)),
        ))
}

fn section(title: &'static str, rows: El) -> El {
    col().gap(8.).child(float::label(title)).child(rows)
}

const NEW_ROOM_M: [f64; 3] = [20.0, 14.0, 7.0];

fn room_rows(state: &Visualizer, environment: VenueEnvironment) -> Option<El> {
    if !matches!(environment, VenueEnvironment::Indoor { .. }) {
        return None;
    }
    let (root, size, shade) = state.build.as_ref()?.room();
    let (label, to) = match size {
        Some(_) => ("Remove walls", None),
        None => ("Add walls and ceiling", Some(NEW_ROOM_M)),
    };
    let mut rows = col().gap(8.);
    for (i, (title, key)) in [
        ("Width (m)", "width"),
        ("Depth (m)", "depth"),
        ("Height (m)", "height"),
    ]
    .into_iter()
    .enumerate()
    {
        let Some(size) = size else { break };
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
    if size.is_some() {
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
    }
    Some(
        rows.child(
            float::btn(label, "room-walls")
                .on_press(move |s: &mut Luma| crate::stage::set_room(s, to))
                .agent_node(Role::Button, label),
        ),
    )
}

fn sun_rows(environment: VenueEnvironment) -> Option<El> {
    if !matches!(environment, VenueEnvironment::Outdoor { .. }) {
        return None;
    }
    Some(
        col()
            .gap(8.)
            .child(super::scrub_row(
                "Sun elevation (°)",
                environment.sun_elevation_deg(),
                -90.0..=90.0,
                1.0,
                1.0,
                |s: &mut Luma, deg: f32, _: &mut Tx| {
                    let Some(now) = crate::visualizer_mut(s).map(|s| s.venue_environment()) else {
                        return;
                    };
                    set_visualizer_environment(
                        s,
                        VenueEnvironment::outdoor(deg)
                            .with_sun_azimuth(now.sun_azimuth_deg())
                            .with_clouds(now.clouds())
                            .with_floor(now.floor()),
                    );
                },
            ))
            .child(super::scrub_row(
                "Sun azimuth (°)",
                environment.sun_azimuth_deg(),
                0.0..=360.0,
                1.0,
                1.0,
                |s: &mut Luma, deg: f32, _: &mut Tx| {
                    let Some(now) = crate::visualizer_mut(s).map(|s| s.venue_environment()) else {
                        return;
                    };
                    set_visualizer_environment(s, now.with_sun_azimuth(deg));
                },
            )),
    )
}
