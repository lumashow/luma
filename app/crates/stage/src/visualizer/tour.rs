use super::*;

pub(crate) const KEY: &str = "camera-tour";

/// How far up the house lights are held while the walkthrough is up, in a
/// room saved darker than that: the reader is learning to look around a room
/// and has to be able to see it.
const HOUSE: f32 = 0.3;

const TICKED: Duration = Duration::from_millis(700);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Move {
    Orbit,
    Zoom,
    Pan,
    Fly,
    Lights,
}

impl Move {
    const ALL: [Move; 5] = [Move::Orbit, Move::Zoom, Move::Pan, Move::Fly, Move::Lights];

    /// `indoor` is whether the room's dial is its house lights, or the sun.
    fn says(self, indoor: bool) -> &'static str {
        match self {
            Move::Orbit => "Drag to look around",
            Move::Zoom => "Scroll to zoom",
            Move::Pan => "Drag with the middle button to slide",
            Move::Fly => "Hold the right button and press W A S D to fly",
            Move::Lights if indoor => "Turn the house lights down on the dial at the right",
            Move::Lights => "Set the time of day on the dial at the right",
        }
    }

    fn icon(self) -> luma_ui::icons::IconName {
        use luma_ui::icons::IconName;
        match self {
            Move::Orbit | Move::Pan => IconName::Mouse,
            Move::Zoom => IconName::MouseScroll,
            Move::Fly => IconName::KeyboardMouse,
            Move::Lights => IconName::Camera,
        }
    }
}

#[derive(Default)]
pub(crate) struct Tour {
    /// The move being asked for, as an index into [`Move::ALL`]; past the end
    /// once the walk is over.
    step: usize,
    made: Option<Instant>,
    dialled: bool,
}

impl Tour {
    fn asking(&self) -> Option<Move> {
        Move::ALL.get(self.step).copied()
    }

    pub(crate) fn over(&self) -> bool {
        self.asking().is_none()
    }

    fn skip(&mut self) {
        self.step = Move::ALL.len();
    }

    fn made(&mut self, made: Move, now: Instant) {
        if self.asking() == Some(made) && self.made.is_none() {
            self.made = Some(now);
        }
    }

    fn advance(&mut self, now: Instant, held: bool) -> bool {
        if !held
            && self
                .made
                .is_some_and(|made| now.saturating_duration_since(made) >= TICKED)
        {
            self.step += 1;
            self.made = None;
            return true;
        }
        false
    }
}

impl Visualizer {
    pub(super) fn toured(&mut self, made: Move) {
        if let Some(tour) = self.tour.as_mut() {
            tour.made(made, Instant::now());
        }
    }

    pub(super) fn tour_lit(&self, room: VenueEnvironment) -> VenueEnvironment {
        let dark = matches!(room, VenueEnvironment::Indoor { .. }) && room.house_level() < HOUSE;
        if self.tour.as_ref().is_some_and(|tour| !tour.dialled) && dark {
            room.lit_at(HOUSE)
        } else {
            room
        }
    }

    /// Called before the change is applied, so the room is re-lit without the
    /// walkthrough's hold and what is saved is what is shown.
    pub(super) fn tour_dialled(&mut self) {
        if let Some(tour) = self.tour.as_mut() {
            tour.dialled = true;
        }
    }

    fn set_tour(&mut self, tour: Option<Tour>) {
        self.tour = tour;
        self.render_controls.set_environment(self.environment());
    }

    pub(super) fn tour_tick(&mut self, now: Instant) -> bool {
        let held = self.drag.is_some() || self.fly.is_some();
        self.tour
            .as_mut()
            .is_some_and(|tour| tour.advance(now, held))
    }
}

/// Called each frame, after the stage is pointed at what is open — see
/// [`super::subject::sync_visualizer`].
pub(crate) fn sync_camera_tour(s: &mut Luma) -> bool {
    let stage = crate::area_mut(s);
    let seen = *stage.camera_tour.value() || !stage.camera_tour_read;
    let Some(state) = stage.visualizer.as_mut() else {
        return false;
    };
    let score = state.subject.is_some() && !state.rigging;
    match &state.tour {
        Some(tour) if tour.over() => {
            state.set_tour(None);
            s.store_session(|s| &mut crate::area_mut(s).camera_tour, true);
            true
        }
        Some(_) if seen || !score => {
            state.set_tour(None);
            true
        }
        None if !seen && score => {
            state.set_tour(Some(Tour::default()));
            true
        }
        _ => false,
    }
}

pub(crate) fn load(s: &mut Luma) {
    let stored = s.library.get_session_item(&s.account_key(KEY));
    crate::area_mut(s).camera_tour_read = false;
    s.spawn(stored, |s, stored, _| {
        let stage = crate::area_mut(s);
        stage.camera_tour =
            luma_core::session::Stored::read(KEY, stored.ok().flatten().as_deref()).per_account();
        stage.camera_tour_read = true;
    });
}

pub(super) fn card(state: &Visualizer) -> Option<El> {
    let tour = state.tour.as_ref().filter(|_| !state.presentation)?;
    let asking = tour.asking()?;
    let made = tour.made.is_some();
    let says = asking.says(matches!(
        state.venue_environment,
        VenueEnvironment::Indoor { .. }
    ));
    // Clear of the toolbar when it is up.
    let lift = if state.bottom_bar_visible { 48. } else { 0. };
    let icon = if made {
        luma_ui::icons::icon(luma_ui::icons::IconName::Check, 18.).color(ladder::primary())
    } else {
        luma_ui::icons::icon(asking.icon(), 18.).color(luma_ui::glass::ink(0.95))
    };
    let card = row()
        .key("camera-tour")
        .items_center()
        .gap(10.)
        .pl(12.)
        .pr(6.)
        .py(6.)
        .child(icon)
        .child(
            text(says)
                .font(luma_ui::fonts::sans(13., luma_ui::fonts::REGULAR))
                .color(ladder::foreground())
                .agent_node(Role::Text, says),
        )
        .child(
            text(format!("{} of {}", tour.step + 1, Move::ALL.len()))
                .font(luma_ui::fonts::sans(12., luma_ui::fonts::REGULAR))
                .color(luma_ui::glass::ink(luma_ui::glass::TEXT_TERTIARY)),
        )
        .child(
            luma_ui::button("Skip", luma_ui::Enabled::Yes)
                .map(|button| button.key("camera-tour-skip"))
                .on_press(|s: &mut Luma| {
                    if let Some(tour) =
                        crate::visualizer_mut(s).and_then(|state| state.tour.as_mut())
                    {
                        tour.skip();
                    }
                })
                .el()
                .agent_node(Role::Button, "Skip camera walkthrough"),
        );
    Some(
        row()
            .key("stage/camera-tour")
            .pin(
                Some(0.),
                None,
                Some(0.),
                Some(TOOLBAR_OVERLAY_BOTTOM + lift),
            )
            .justify_center()
            .child(luma_ui::float::frosted_card(card))
            .agent_node(Role::Card, "Camera walkthrough"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_walk_asks_for_each_move_in_turn_and_only_counts_the_one_asked_for() {
        let start = Instant::now();
        let later = start + TICKED;
        let mut tour = Tour::default();
        for (ix, asked) in Move::ALL.into_iter().enumerate() {
            assert_eq!(tour.asking(), Some(asked));
            let other = Move::ALL[(ix + 1) % Move::ALL.len()];
            tour.made(other, start);
            tour.advance(later, false);
            assert_eq!(tour.asking(), Some(asked));

            tour.made(asked, start);
            tour.advance(start, false);
            tour.advance(later, true);
            assert_eq!(tour.asking(), Some(asked));
            tour.advance(later, false);
        }
        assert!(tour.over());
    }

    #[test]
    fn a_dark_room_is_lit_for_the_walk_until_the_reader_turns_the_dial() {
        let camera = opening_camera(
            &Framing::default(),
            &Viewfinder::new(FOV_Y_DEG, DEFAULT_ASPECT),
        );
        let mut view = test_support::visualizer(None, test_support::empty_pick(camera));
        let dark = VenueEnvironment::indoor(0.0);
        let bright = VenueEnvironment::indoor(0.8);
        view.set_venue_environment(dark);
        assert_eq!(view.environment().house_level(), 0.0);

        view.set_tour(Some(Tour::default()));
        assert!(view.environment().house_level() > 0.0);
        view.set_venue_environment(bright);
        assert_eq!(view.environment().house_level(), bright.house_level());

        view.tour_dialled();
        view.set_venue_environment(dark);
        assert_eq!(view.environment().house_level(), 0.0);
    }

    #[test]
    fn skipping_ends_the_walk() {
        let mut tour = Tour::default();
        assert!(!tour.over());
        tour.skip();
        assert!(tour.over());
    }
}
