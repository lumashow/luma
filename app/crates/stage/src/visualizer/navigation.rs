use super::*;

const ZOOM_SPEED: f32 = 0.5;
const ZOOM_BASE: f32 = 0.95;

pub(crate) const ZOOM_IN: f32 = 0.8;
pub(crate) const ZOOM_OUT: f32 = 1.25;

const PIVOT_DOT: Duration = Duration::from_millis(600);
pub(super) const PIVOT_DOT_SIZE: f32 = 7.;

/// A fly's look turns half a turn per pane height: half the orbit's rate,
/// because the whole room swings past a look and only the rig past an orbit.
const LOOK_RATE: f32 = std::f32::consts::PI;
const FLY_SPEED_MULTIPLE: (f32, f32) = (0.05, 20.0);

/// Named states rather than a button plus a flag: the three are exclusive and
/// each consumes the pointer delta differently, so a call site holding "this
/// button, but panning" could say something the camera has no answer for.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Drag {
    Orbit { pivot: Vec3 },
    Pan { depth: f32 },
    Fly,
}

pub(super) struct Fly {
    keys: FlyKeys,
    last: Instant,
    /// How long the keys have been held, in seconds.
    held: f32,
    moved: bool,
    /// A locked pointer is hidden and held where it was pressed, and the look
    /// reads its relative motion once per frame; where the platform cannot
    /// lock, the look follows the pointer's moves, which a visible cursor then
    /// shows.
    lock_asked: bool,
    /// True once the host has actually granted a pointer grab for this fly.
    /// Dropping back to `PointerGrab::None` afterwards means the host broke
    /// the grab (focus loss), so the fly must end instead of staying stuck.
    grabbed: bool,
}

impl Drag {
    /// The drag a button other than the left starts: the middle pans and the
    /// right flies, as in Unity and Unreal. The left orbits, through
    /// [`EditorDrag::ClickOrbit`], because a left click also selects.
    pub(super) fn of(button: rune::PointerButton) -> Option<Self> {
        match button {
            rune::PointerButton::Middle => Some(Self::Pan { depth: 0.0 }),
            rune::PointerButton::Secondary => Some(Self::Fly),
            _ => None,
        }
    }
}

impl Visualizer {
    /// Only chrome that *spans* an edge earns an inset, because that is what an
    /// inset claims — this band of the frame is covered. The toolbar's row runs
    /// the full width and is centred on exactly where a fitted rig's floor
    /// lands, so it does when it contains controls. An empty toolbar earns no
    /// inset. The frame-stats readout is a box in the top-left
    /// corner and does not: reserving the whole top band for it cost 19% of the
    /// pane's height in the 943×220 viewport the pixel suite opens, which with
    /// the toolbar's own band left the fit 55% of the frame to work in and drew
    /// the rig at half size. Chrome that floats in a corner frames as
    /// background.
    ///
    /// Before the first layout there is no shape to read, so a landscape
    /// default stands in and [`Visualizer::owes_opening_pose`] re-fits once
    /// there is one.
    pub(super) fn view_finder(&self) -> Viewfinder {
        let lens = self.render_controls.look.optics.fov_y_deg();
        let (w, h) = (self.size.x, self.size.y);
        if w <= 0.0 || h <= 0.0 {
            return Viewfinder::new(lens, DEFAULT_ASPECT);
        }
        let toolbar = if self.bottom_bar_visible {
            (TOOLBAR_OVERLAY_BOTTOM + OVERLAY_BAND) / h
        } else {
            0.
        };
        Viewfinder::new(lens, w / h).inset(Insets::vertical(0.0, toolbar))
    }

    /// Frame the selection, or the whole rig when [`Self::selection_to_frame`]
    /// has none. The bearing is kept, so a view that got lost comes back facing
    /// the way it was.
    pub(crate) fn frame_view(&mut self) {
        if self.dragging_pose() {
            return;
        }
        self.camera = self
            .selection_to_frame()
            .unwrap_or_else(|| self.view_of(&self.framing));
    }

    /// Look down on the floor before the stage, from the crowd's side: where an
    /// audience area is drawn.
    pub(crate) fn look_over_floor(&mut self) {
        /// How far out from the rig a crowd reaches, metres.
        const CROWD_M: f32 = 14.0;
        /// Steep enough to read as a plan, with the stage still upright in it.
        const POLAR: f32 = 0.65;
        let (stage, reach) = (self.framing.target(), self.framing.radius().max(8.0));
        let mut low = Vec2::new(stage.x - reach, stage.y);
        let mut high = Vec2::new(stage.x + reach, stage.y + reach + CROWD_M);
        if let Some([width, depth, _]) = self.build.as_ref().and_then(|build| build.room().1) {
            let wall = Vec2::new(width as f32, depth as f32) / 2.0;
            (low, high) = (low.max(-wall), high.min(wall));
        }
        let floor = self.framing.floor_z();
        let patch = Aabb::from_points([low.extend(floor), high.extend(floor)]);
        self.camera.azimuth = std::f32::consts::FRAC_PI_2;
        self.camera.polar = POLAR;
        self.camera = self.view_of(&Framing::of([], [patch]));
    }

    /// The view of the selection, unless there is none or it already fills the
    /// view: asking twice steps back out.
    pub(super) fn selection_to_frame(&self) -> Option<Camera> {
        let near = |a: Vec3, b: Vec3| a.distance(b) <= self.camera.radius * 1e-2;
        self.selection_view().filter(|view| {
            !near(view.target, self.camera.target) || !near(view.position(), self.camera.position())
        })
    }

    fn view_of(&self, subject: &Framing) -> Camera {
        self.camera
            .framed(subject, self.framing.floor_z(), &self.view_finder())
    }

    fn selection_view(&self) -> Option<Camera> {
        let mut bounds = Aabb::EMPTY;
        {
            let stage = self.stage.borrow();
            for object in self.selection.selected() {
                let (EditorObject::Fixture(id) | EditorObject::StagePiece(id)) = object;
                if let Some(object_bounds) = stage
                    .displayed_pick
                    .as_ref()
                    .and_then(|pick| pick.geometry.bounds.get(object).copied())
                    .or_else(|| self.build.as_ref().and_then(|build| build.room_bounds(id)))
                {
                    bounds.union(&object_bounds);
                }
            }
        }
        (!bounds.is_empty()).then(|| self.view_of(&Framing::of([], [bounds])))
    }

    pub(crate) fn zoom(&mut self, factor: f32, at: Option<Vec2>) {
        if self.dragging_pose() {
            return;
        }
        let viewport = self.viewport_size();
        let at = at.map_or(viewport / 2.0, |point| self.viewport_point(point));
        let hit = self.surface_under(at).map(|hit| hit.point);
        let ray = self.pointer_ray(at);
        let limits = self.zoom_limits();
        let pivot = self.camera.zoom_toward(factor, ray, hit, &limits);
        self.pivot_dot = Some((pivot, Instant::now()));
    }

    fn zoom_limits(&self) -> ZoomLimits {
        self.framing
            .zoom_limits(opening_camera(&self.framing, &self.view_finder()).radius)
    }

    /// Before the pane has a size — the headless path — every point is the
    /// centre's ray.
    fn pointer_ray(&self, at: Vec2) -> luma_scene::Ray {
        let viewport = self.viewport_size();
        if viewport.min_element() <= 1.0 {
            return self.camera.ray(Vec2::ZERO, DEFAULT_ASPECT);
        }
        self.camera.pixel_ray(at, viewport)
    }

    /// Cast against the displayed frame's pick geometry, which is world space,
    /// through the *live* camera, which may have moved since that frame.
    /// Fixtures and pieces are the rig; a deck and the ground plane the
    /// renderer draws at `z = 0` are floor.
    fn surface_under(&self, at: Vec2) -> Option<SurfaceHit> {
        if self.viewport_size().min_element() <= 1.0 {
            return None;
        }
        let stage = self.stage.borrow();
        let pick = stage.displayed_pick.as_ref();
        let is_floor = |id: &str| {
            stage.scene.as_ref().is_some_and(|scene| {
                scene
                    .pieces
                    .iter()
                    .any(|piece| piece.id == id && piece.is_floor())
            })
        };
        let rays = navigate::pick_offsets().map(|offset| self.pointer_ray(at + offset));
        navigate::area_pick(rays, |ray| {
            let mesh = pick.and_then(|pick| {
                let hit = pick
                    .geometry
                    .graph
                    .raycast(ray, Default::default(), pick)
                    .into_iter()
                    .next()?;
                let surface = match pick.geometry.topology.objects.get(hit.node.0 as usize)? {
                    Some(EditorObject::StagePiece(id)) if is_floor(id) => Surface::Floor,
                    _ => Surface::Rig,
                };
                Some(SurfaceHit {
                    point: hit.point,
                    distance: hit.t,
                    surface,
                })
            });
            [mesh, navigate::ground_hit(ray, 0.0)]
                .into_iter()
                .flatten()
                .min_by(|a, b| a.distance.total_cmp(&b.distance))
        })
    }

    pub(super) fn pivot_at(&mut self, at: Vec2) -> Vec3 {
        let pivot = self
            .camera
            .pivot(self.pointer_ray(at), self.surface_under(at), &self.framing);
        self.pivot_dot = Some((pivot, Instant::now()));
        pivot
    }

    fn pan_depth(&mut self, at: Vec2) -> f32 {
        let grabbed = self.pivot_at(at);
        (grabbed - self.camera.position())
            .dot(self.camera.forward())
            .max(self.zoom_limits().near)
    }

    pub(super) fn pivot_dot_at(&self, now: Instant) -> Option<(Vec2, f32)> {
        let (pivot, since) = self.pivot_dot?;
        let age = now.saturating_duration_since(since).as_secs_f32() / PIVOT_DOT.as_secs_f32();
        let viewport = self.viewport_size();
        if age >= 1.0 || viewport.min_element() <= 1.0 {
            return None;
        }
        let ndc = self.camera.project(pivot, viewport.x / viewport.y);
        if !(0.0..=1.0).contains(&ndc.z) {
            return None;
        }
        let at = Vec2::new(
            (ndc.x + 1.0) * 0.5 * viewport.x,
            (1.0 - ndc.y) * 0.5 * viewport.y,
        );
        Some((at, 1.0 - age * age))
    }

    pub(super) fn begin_drag(&mut self, drag: Drag, at: Vec2) {
        let drag = match drag {
            Drag::Pan { .. } => Drag::Pan {
                depth: self.pan_depth(self.viewport_point(at)),
            },
            drag => drag,
        };
        if drag == Drag::Fly {
            self.fly = Some(Fly {
                keys: FlyKeys::default(),
                last: Instant::now(),
                held: 0.0,
                moved: false,
                lock_asked: false,
                grabbed: false,
            });
        }
        self.drag = Some((drag, at));
    }

    pub(super) fn end_drag(&mut self) {
        self.drag = None;
        let Some(fly) = self.fly.take() else { return };
        if !fly.moved {
            return;
        }
        let eye = self.camera.position();
        let limits = self.zoom_limits();
        let distance = self
            .surface_under(self.viewport_size() / 2.0)
            .map_or(self.camera.radius, |hit| hit.point.distance(eye));
        self.camera.refocus(distance.clamp(limits.near, limits.far));
    }

    /// Not during a fly. The fly redraws every display frame anyway (the
    /// stage asks for the next frame on every render), and each frame reads
    /// the look and the keys. A rebuild between frames is worse than useless:
    /// with a mouse look dirtying the window at pointer rate, an extra draw
    /// ran before every key repeat of a held A or W — a whole stage
    /// frame built and submitted, and the fly stepped, at the key event's
    /// moment rather than the display's. That was the stutter of looking
    /// while strafing.
    pub(super) fn input_redraws(&self) -> bool {
        self.fly.is_none()
    }

    pub(crate) fn fly_key(&mut self, key: &str, down: bool) -> bool {
        self.fly
            .as_mut()
            .is_some_and(|fly| fly.keys.set(&key.to_ascii_lowercase(), down))
    }

    pub(super) fn fly_tick(&mut self, now: Instant, fast: bool) {
        let Some(fly) = self.fly.as_mut() else { return };
        // Capped, so a frame that stalled does not throw the eye across the room.
        let dt = now
            .saturating_duration_since(fly.last)
            .as_secs_f32()
            .min(0.1);
        fly.last = now;
        let keys = FlyKeys { fast, ..fly.keys };
        if !keys.moving() {
            fly.held = 0.0;
            return;
        }
        fly.moved = true;
        let speed = navigate::fly_speed(fly.held) * self.fly_speed;
        fly.held += dt;
        self.toured(tour::Move::Fly);
        self.camera.fly(keys, speed, dt, self.framing.floor_z());
    }

    /// A wheel with no vertical travel — a sideways trackpad swipe, a gesture's
    /// end — is not a zoom: even a unit step re-aims the target at the
    /// pointer's depth and flashes the pivot.
    ///
    /// Turning the wheel away from you zooms in. `wheel` is how far content
    /// moves, which natural scrolling, the default on macOS alone, turns round.
    pub(super) fn wheel(&mut self, wheel: f32, at: Vec2) {
        if wheel == 0.0 {
            return;
        }
        let factor = zoom_scale(if cfg!(target_os = "macos") {
            -wheel
        } else {
            wheel
        });
        if self.fly.is_some() {
            let (lo, hi) = FLY_SPEED_MULTIPLE;
            self.fly_speed = (self.fly_speed / factor).clamp(lo, hi);
        } else if !self.dragging_pose() {
            self.zoom(factor, Some(at));
            self.toured(tour::Move::Zoom);
        }
    }

    /// The motion is in logical pixels.
    fn look(&mut self, dx: f32, dy: f32) {
        let turn = LOOK_RATE / self.size.y.max(1.0);
        let eye = self.camera.position();
        self.camera
            .orbit_about(eye, -turn * dx, -turn * dy, &self.framing);
        if let Some(fly) = self.fly.as_mut() {
            fly.moved = true;
        }
    }

    /// Whether a `Phase::Up` from the viewport's drag handler should end a
    /// non-primary drag. When Rune enters programmatic `Locked` diversion
    /// (including X11's `Confined` fallback), it cancels the in-flight element
    /// drag with `cancelled = true, escaped = false` while handing pointer
    /// events over to the raw stream — ending the fly there killed right-click
    /// + WASD one frame after press.
    pub(super) fn should_end_drag_on_up(
        &self,
        cancelled: bool,
        escaped: bool,
        grab: rune::PointerGrab,
    ) -> bool {
        !(cancelled && !escaped && self.fly.is_some() && grab != rune::PointerGrab::None)
    }

    /// Called from the press listener, which is where the lock should begin, and
    /// once per frame, which is where the look is read and where a fly that
    /// ended some other way lets go.
    ///
    /// A locked pointer sends no moves at all, so every one of the mouse's
    /// thousand-a-second counts lands here as one summed turn per frame,
    /// and the compositor never has to draw a moving cursor.
    ///
    /// A locked pointer's buttons go to this stream and not to the stage's
    /// drag, so the right button's release that ends the fly is read here.
    pub(super) fn sync_pointer_lock(&mut self, tx: &mut Tx) {
        match self.fly.as_mut() {
            Some(fly) if !fly.lock_asked => {
                fly.lock_asked = true;
                tx.set_pointer_mode(rune::PointerMode::locked());
                self.pointer_locked = true;
            }
            None if self.pointer_locked => {
                tx.set_pointer_mode(rune::PointerMode::FREE);
                self.pointer_locked = false;
            }
            _ => {}
        }
        let [dx, dy] = tx.take_raw_pointer_motion();
        let buttons = tx.take_raw_pointer_buttons();
        // When `PointerMode::locked()` is requested, Rune diverts pointer input
        // for any granted grab (`Locked` on Wayland/macOS/Windows, or X11's
        // `Confined` fallback); only `PointerGrab::None` keeps using the drag.
        let grabbed = tx.pointer_mode().grab != rune::PointerGrab::None;
        if !self.pointer_locked || !grabbed {
            if self.fly.as_ref().is_some_and(|fly| fly.grabbed) {
                self.end_drag();
                tx.set_pointer_mode(rune::PointerMode::FREE);
                self.pointer_locked = false;
            }
            return;
        }
        if let Some(fly) = self.fly.as_mut() {
            fly.grabbed = true;
        }
        if dx != 0.0 || dy != 0.0 {
            self.look(dx, dy);
        }
        let released = buttons
            .iter()
            .any(|event| event.button == rune::PointerButton::Secondary && !event.pressed);
        if released {
            self.end_drag();
            tx.set_pointer_mode(rune::PointerMode::FREE);
            self.pointer_locked = false;
        }
    }

    /// The step is in logical pixels.
    pub(super) fn dragged(&mut self, delta: Vec2) {
        let Some((drag, _)) = self.drag else { return };
        // Every one of three's rates is per element height, so a drag across a
        // tall panel turns the camera as far as the same drag across a short one.
        let height = self.size.y.max(1.0);
        let (dx, dy) = (delta.x, delta.y);
        match drag {
            // `rotateLeft(2π·dx/H)` and `rotateUp(2π·dy/H)`, both of which
            // *subtract* from the spherical angle, turned about the picked
            // pivot rather than the target. The polar keeps the orbit clamp,
            // so the eye stays above the floor and can still look up.
            Drag::Orbit { pivot } => {
                let turn = std::f32::consts::TAU / height;
                self.camera
                    .orbit_about(pivot, -turn * dx, -turn * dy, &self.framing);
                self.toured(tour::Move::Orbit);
            }
            Drag::Fly => self.look(dx, dy),
            // three's perspective pan, at the grabbed depth rather than the
            // target's: one screen height of drag moves the view by the full
            // visible extent there, so the grabbed point stays under the
            // cursor. The target's depth was too fast whenever the target lay
            // beyond what the pointer held.
            Drag::Pan { depth } => {
                self.camera
                    .pan(delta / height, depth, self.framing.floor_z());
                self.toured(tour::Move::Pan);
            }
        }
    }

    pub(super) fn viewport_point(&self, point: Vec2) -> Vec2 {
        point - self.viewport_origin
    }

    pub(super) fn viewport_size(&self) -> Vec2 {
        self.size
    }

    /// How many people stand on the floor: the venue's own number, or this
    /// device's where the venue has none.
    pub(crate) fn people(&self) -> u32 {
        self.build
            .as_ref()
            .and_then(crate::stage::Build::people)
            .unwrap_or(self.render_controls.crowd)
    }

    /// The eye the room is being drawn through — and therefore the one the
    /// builder projects sockets with, so a mark and a pointer are talking
    /// about the same pixel.
    pub(crate) fn camera(&self) -> Camera {
        self.camera
    }
}

pub(super) fn opening_camera(framing: &Framing, view: &Viewfinder) -> Camera {
    Camera::for_view(View::Front, framing, None, view)
}

/// three's `getZoomScale`: exponential in the scroll distance, so ten small
/// notches and one big flick land in the same place. Below one zooms in.
fn zoom_scale(distance: f32) -> f32 {
    ZOOM_BASE.powf(ZOOM_SPEED * distance * 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::visualizer::test_support::{empty_pick, visualizer};

    #[test]
    fn framing_steps_from_the_selection_out_to_the_rig() {
        let light = EditorObject::Fixture("light".into());
        let body = Aabb::new(Vec3::new(3., 0., 4.), Vec3::new(3.4, 0.4, 4.5));
        let lost = Camera::looking_from(
            Vec3::new(400., 90., 60.),
            Vec3::new(900., 90., 70.),
            FOV_Y_DEG,
        );
        let mut pick = empty_pick(lost);
        Arc::get_mut(&mut pick.geometry)
            .unwrap()
            .bounds
            .insert(light.clone(), body);
        let mut state = visualizer(None, pick);
        state.framing = Framing::of(
            [],
            [
                body,
                Aabb::new(Vec3::new(-5., -2., 0.), Vec3::new(5., 2., 1.)),
            ],
        );
        let fits = |state: &Visualizer, subject: &Framing| {
            let aspect = state.size.x / state.size.y;
            subject.points().all(|point| {
                let ndc = state.camera.project(point, aspect);
                ndc.x.abs() <= 1. && ndc.y.abs() <= 1. && ndc.z > 0.
            })
        };
        let rig = state.framing.clone();

        state.frame_view();
        assert!(fits(&state, &rig), "nothing selected frames the rig");

        state.select_object(light);
        assert!(state.selection_to_frame().is_some());
        state.frame_view();
        assert!(fits(&state, &Framing::of([], [body])));
        assert!(!fits(&state, &rig), "the light does not fill the view");

        assert!(state.selection_to_frame().is_none());
        state.frame_view();
        assert!(fits(&state, &rig), "asking again did not step out");
        assert!(state.selection_to_frame().is_some());
    }

    #[test]
    fn a_pan_holds_the_floor_with_the_view_zoomed_in_on_a_lamp() {
        let lamp = Vec3::new(1., -3., 4.8);
        let near = Camera::looking_from(lamp + Vec3::new(0., -1., 0.3), lamp, FOV_Y_DEG);
        let mut state = visualizer(None, empty_pick(near));
        state.camera = near;
        state.size = Vec2::new(1200., 800.);
        state.framing = Framing::of(
            [],
            [Aabb::new(Vec3::new(-6., -3., 0.), Vec3::new(6., 3., 5.))],
        );
        let (from, to) = (Vec2::new(600., 700.), Vec2::new(680., 600.));
        let floor = navigate::ground_hit(near.pixel_ray(from, state.size), 0.)
            .unwrap()
            .point;
        assert!(floor.distance(near.position()) > 4. * near.radius);

        state.begin_drag(Drag::Pan { depth: 0. }, from);
        state.dragged(to - from);

        let ndc = state.camera.project(floor, state.size.x / state.size.y);
        let now = Vec2::new(ndc.x + 1., 1. - ndc.y) / 2. * state.size;
        // The pick is the nearest floor in an area about the pointer.
        assert!(
            now.distance(to) < navigate::PICK_RADIUS_PX,
            "the floor went to {now}, the pointer to {to}"
        );
    }

    #[test]
    fn a_fly_takes_look_and_keys_without_invalidating_the_window() {
        let mut state = visualizer(None, empty_pick(Camera::default()));
        state.size = Vec2::new(800., 600.);
        assert!(state.input_redraws());
        state.begin_drag(Drag::Fly, Vec2::new(400., 300.));
        assert!(state.fly_key("d", true));
        let start = state.camera;
        let t0 = Instant::now();
        for frame in 1..=10u32 {
            state.dragged(Vec2::new(3., 0.));
            assert!(!state.input_redraws(), "a look invalidated the window");
            state.fly_tick(t0 + Duration::from_millis(16 * u64::from(frame)), false);
        }
        assert!(
            state.camera.azimuth != start.azimuth,
            "the look did not turn"
        );
        assert!(
            state.camera.position().distance(start.position()) > 0.0,
            "the strafe did not move"
        );
        state.end_drag();
        assert!(state.input_redraws());
    }

    #[test]
    fn a_fly_speeds_up_while_the_keys_are_held() {
        let mut state = visualizer(None, empty_pick(Camera::default()));
        state.begin_drag(Drag::Fly, Vec2::new(400., 300.));
        let mut now = Instant::now();
        state.fly_tick(now, false);
        let mut step = |state: &mut Visualizer| {
            let from = state.camera.position();
            now += Duration::from_millis(16);
            state.fly_tick(now, false);
            state.camera.position().distance(from)
        };
        assert!(state.fly_key("w", true));
        let first = step(&mut state);
        for _ in 0..60 {
            step(&mut state);
        }
        let later = step(&mut state);
        assert!(first > 0.0 && later > first, "{first} then {later}");

        assert!(state.fly_key("w", false));
        step(&mut state);
        assert!(state.fly_key("w", true));
        let again = step(&mut state);
        assert!((again - first).abs() < first * 1e-3, "{first} then {again}");
    }

    #[test]
    fn a_still_wheel_leaves_the_camera_alone() {
        let mut state = visualizer(None, empty_pick(Camera::default()));
        state.size = Vec2::new(800., 600.);
        let start = state.camera;
        state.wheel(0.0, Vec2::new(200., 150.));
        assert_eq!(state.camera, start);
        assert!(state.pivot_dot.is_none(), "a still wheel flashed the pivot");
        state.wheel(-40.0, Vec2::new(200., 150.));
        assert!(state.camera != start, "a travelling wheel did not zoom");
    }

    /// macOS turns the wheel round: there the same turn has the other sign.
    #[test]
    #[cfg(not(target_os = "macos"))]
    fn a_wheel_turned_away_zooms_in_and_back_zooms_out() {
        let mut state = visualizer(None, empty_pick(Camera::default()));
        state.size = Vec2::new(800., 600.);
        let depth = |state: &Visualizer| state.camera.radius;
        let start = depth(&state);
        state.wheel(40.0, Vec2::new(400., 300.));
        let near = depth(&state);
        assert!(near < start, "{start} then {near}");
        state.wheel(-40.0, Vec2::new(400., 300.));
        assert!(depth(&state) > near, "turning it back did not zoom out");
    }

    #[test]
    fn a_locked_pointer_handoff_cancel_keeps_fly_alive() {
        let mut state = visualizer(None, empty_pick(Camera::default()));
        state.begin_drag(Drag::Fly, Vec2::new(400., 300.));

        assert!(
            !state.should_end_drag_on_up(true, false, rune::PointerGrab::Locked),
            "entering Locked diversion must not end the fly"
        );
        assert!(
            !state.should_end_drag_on_up(true, false, rune::PointerGrab::Confined),
            "X11 Confined fallback also diverts input and must not end the fly"
        );
        assert!(
            state.should_end_drag_on_up(true, false, rune::PointerGrab::None),
            "a cancel without any active grab must end the fly"
        );
        assert!(
            state.should_end_drag_on_up(true, true, rune::PointerGrab::Locked),
            "Escape must still end the fly"
        );
        assert!(
            state.should_end_drag_on_up(false, false, rune::PointerGrab::Locked),
            "a real release must end the fly"
        );
    }

    #[test]
    fn right_click_and_wasd_moves_camera_through_rune() {
        struct S {
            vis: Visualizer,
            clock: Instant,
        }
        let mut vis = visualizer(None, empty_pick(Camera::default()));
        vis.size = Vec2::new(800., 600.);
        let start = vis.camera;

        let mut rt = rune::Runtime::new(
            S {
                vis,
                clock: Instant::now(),
            },
            |_s: &S, _cx: &mut rune::Cx<S>| {
                el().key("stage/pane")
                    .size(800.0, 600.0)
                    .child(
                        rune::effect(crate::SLOT)
                            .key("stage/viewport")
                            .w_full()
                            .h_full()
                            .focusable(true)
                            .pointer_buttons([
                                rune::PointerButton::Primary,
                                rune::PointerButton::Secondary,
                                rune::PointerButton::Middle,
                            ])
                            .on_drag(|s: &mut S, drag: &mut rune::Drag, tx: &mut Tx| {
                                let button = tx.button();
                                match drag.phase {
                                    rune::Phase::Down => {
                                        tx.focus("stage/viewport", false);
                                        if let Some(g) = Drag::of(button) {
                                            s.vis.begin_drag(g, Vec2::new(drag.x, drag.y));
                                            s.vis.sync_pointer_lock(tx);
                                        }
                                    }
                                    rune::Phase::Move => {}
                                    rune::Phase::Up => {
                                        if s.vis.should_end_drag_on_up(
                                            drag.cancelled(),
                                            drag.escaped(),
                                            tx.pointer_mode().grab,
                                        ) {
                                            s.vis.end_drag();
                                            s.vis.sync_pointer_lock(tx);
                                        }
                                    }
                                }
                            })
                            .on_key(|s: &mut S, key: &rune::KeyEvent, _tx: &mut Tx| {
                                let rune::Key::Text(name) = &key.key else {
                                    return false;
                                };
                                s.vis.fly_key(name, true)
                            })
                            .on_key_up(|s: &mut S, key: &rune::KeyEvent, _tx: &mut Tx| {
                                let rune::Key::Text(name) = &key.key else {
                                    return false;
                                };
                                s.vis.fly_key(name, false)
                            }),
                    )
                    .child(el().key("stage/build-layer").pin(
                        Some(0.0),
                        Some(0.0),
                        Some(0.0),
                        Some(0.0),
                    ))
            },
            (800.0, 600.0),
            rune::Env::new(true, 1.0),
        );
        rt.poll = Some(|s: &mut S, _clock: f64, tx: &mut Tx| {
            s.vis.sync_pointer_lock(tx);
            s.clock += Duration::from_millis(16);
            s.vis.fly_tick(s.clock, tx.mods().shift);
            false
        });
        rt.frame(0.0);
        rt.secondary_down(400.0, 300.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.vis.fly.is_some());
        rt.key(rune::KeyEvent {
            key: rune::Key::Text("w".into()),
            mods: rune::Mods::default(),
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.state.vis.camera.position().distance(start.position()) > 0.0,
            "holding right-click and pressing W did not fly the camera"
        );
        rt.secondary_up(400.0, 300.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.vis.fly.is_none());
    }
}
