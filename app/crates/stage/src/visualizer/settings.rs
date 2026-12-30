use super::*;
use luma_lib::settings::key;
use luma_ui::float;
use luma_ui::node::NodeFlags;
use rune::{Align, Cursor, Effect, Side, SpringPair, Transition};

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
        .child(super::debug_view_row(state))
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
    let house = environment.has_house();
    let fraction = if house {
        environment.house_level()
    } else {
        (environment.sun_elevation_deg() + 90.) / 180.
    };
    let label = if house { "House lights" } else { "Time of day" };
    let value = if house {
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
    if state.work_lit() {
        state.set_work_light(fraction);
        return;
    }
    state.toured(tour::Move::Lights);
    let chosen = state.environment().lit_at(fraction);
    set_visualizer_environment(s, chosen);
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
    if matches!(control, ViewValue::FocalLength) {
        // Zoomed where it stands, as a lens is.
        state.camera.fov_y_deg = state.render_controls.look.optics.fov_y_deg();
    }
    match control {
        ViewValue::RenderScale => {
            let percent = state.render_controls.render_scale_percent;
            save_view_setting(s, key::RENDER_SCALE, percent.to_string());
        }
        control if control.is_look() => save_look(s),
        _ => save_venue_haze(s),
    }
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

pub(super) fn set_view_focus(s: &mut Luma, focus: scene_desc::Focus) {
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    let optics = &mut state.render_controls.look.optics;
    if focus == scene_desc::Focus::Manual && optics.focus != focus {
        // It starts on what the view turns about.
        optics.focus_m = state.camera.radius;
    }
    optics.focus = focus;
    *optics = optics.sanitized();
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
    state.draw_at(quality);
    state.stage.borrow_mut().lowering = Lowering::Off;
    write_view_setting(s, key::STAGE_QUALITY, quality.as_str().to_string());
}

impl Visualizer {
    fn draw_at(&mut self, quality: scene_desc::Quality) {
        self.render_controls.quality = quality;
        self.stage.borrow_mut().dynamic = DynamicBudget::default();
    }

    /// One level down, if this one proved too much for the machine. Not saved:
    /// what slowed it may be this venue or other work on the GPU, so the next
    /// stage opened starts at the person's own level again.
    pub(super) fn lower_quality(&mut self) -> bool {
        if self.stage.borrow().lowering != Lowering::Due {
            return false;
        }
        self.stage.borrow_mut().lowering = Lowering::Allowed;
        let (quality, name) = match self.render_controls.quality {
            scene_desc::Quality::High => (scene_desc::Quality::Medium, "Medium"),
            scene_desc::Quality::Medium => (scene_desc::Quality::Low, "Low"),
            scene_desc::Quality::Low => return false,
        };
        log::info!("the stage lowered its quality to {name}");
        self.draw_at(quality);
        let notice = format!("Quality lowered to {name} to keep up");
        self.stage.borrow_mut().exports.show(notice);
        true
    }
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
