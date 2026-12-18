//! The body is a type parameter: the shell instantiates [`Modes`] over the
//! enum of real editor states, and the tests here instantiate it over a
//! `&str`, which lets every rule be a plain unit test.
//!
//! Switching mode or venue tears down nothing: a loop region stays armed, a
//! turn keeps running. Only the track stops, when its Arrange page is left.

use std::collections::HashMap;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    Rig,
    #[default]
    Arrange,
    Live,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Rig, Mode::Arrange, Mode::Live];

    pub fn label(self) -> &'static str {
        match self {
            Mode::Rig => "Rig",
            Mode::Arrange => "Arrange",
            Mode::Live => "Live",
        }
    }
}

/// Closed on purpose: persistence, the agent's targeted opens and the status
/// dots all enumerate this, and a variant missing from one of them would be a
/// body that opens nothing.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Target {
    Score {
        venue: String,
        track: String,
        score: String,
    },
    Venue {
        venue: String,
    },
    Perform {
        venue: String,
    },
}

impl Target {
    pub fn venue(&self) -> &str {
        match self {
            Self::Score { venue, .. } | Self::Venue { venue } | Self::Perform { venue } => venue,
        }
    }

    pub fn mode(&self) -> Mode {
        match self {
            Self::Score { .. } => Mode::Arrange,
            Self::Venue { .. } => Mode::Rig,
            Self::Perform { .. } => Mode::Live,
        }
    }

    pub fn key_context(&self) -> &'static str {
        match self {
            Self::Score { .. } => crate::keymap::context::TRACK_EDITOR,
            Self::Venue { .. } => crate::keymap::context::PATCH,
            Self::Perform { .. } => crate::keymap::context::PERFORM,
        }
    }
}

#[derive(Debug)]
pub struct Slot<B> {
    pub target: Target,
    pub body: B,
}

/// An Arrange tab: an open track, or the track list, a track picked from which
/// takes the tab that listed it, as a browser's new tab becomes the page.
#[derive(Debug)]
enum Tab<B> {
    Tracks,
    Track(Slot<B>),
}

impl<B> Tab<B> {
    fn slot(&self) -> Option<&Slot<B>> {
        match self {
            Tab::Track(slot) => Some(slot),
            Tab::Tracks => None,
        }
    }

    fn slot_mut(&mut self) -> Option<&mut Slot<B>> {
        match self {
            Tab::Track(slot) => Some(slot),
            Tab::Tracks => None,
        }
    }

    fn into_slot(self) -> Option<Slot<B>> {
        match self {
            Tab::Track(slot) => Some(slot),
            Tab::Tracks => None,
        }
    }

    fn target(&self) -> Option<&Target> {
        self.slot().map(|slot| &slot.target)
    }
}

#[derive(Debug)]
pub struct Modes<B> {
    mode: Mode,
    rig: Option<Slot<B>>,
    /// Arrange's tabs in the order they are shown: never none, a track in at
    /// most one, the track list in at most one.
    tabs: Vec<Tab<B>>,
    /// The tab on screen, an index into `tabs`.
    front: usize,
    live: Option<Slot<B>>,
}

impl<B> Default for Modes<B> {
    fn default() -> Self {
        Self {
            mode: Mode::default(),
            rig: None,
            tabs: vec![Tab::Tracks],
            front: 0,
            live: None,
        }
    }
}

/// A track has one tab: its scores take turns in it.
fn same_track(a: &Target, b: &Target) -> bool {
    match (a, b) {
        (
            Target::Score { venue, track, .. },
            Target::Score {
                venue: other_venue,
                track: other_track,
                ..
            },
        ) => venue == other_venue && track == other_track,
        _ => false,
    }
}

impl<B> Modes<B> {
    fn slot(&self, mode: Mode) -> Option<&Slot<B>> {
        match mode {
            Mode::Rig => self.rig.as_ref(),
            Mode::Arrange => self.tabs[self.front].slot(),
            Mode::Live => self.live.as_ref(),
        }
    }

    fn slot_mut(&mut self, mode: Mode) -> Option<&mut Slot<B>> {
        match mode {
            Mode::Rig => self.rig.as_mut(),
            Mode::Arrange => self.tabs[self.front].slot_mut(),
            Mode::Live => self.live.as_mut(),
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
    }

    /// `build` is a closure because a body is an editor, and constructing one
    /// to throw it away would re-read a document for nothing.
    pub fn open(&mut self, target: Target, build: impl FnOnce() -> B) -> Option<Slot<B>> {
        self.mode = target.mode();
        let slot = match self.mode {
            Mode::Rig => &mut self.rig,
            Mode::Live => &mut self.live,
            Mode::Arrange => return self.open_track(target, build),
        };
        if slot.as_ref().is_some_and(|open| open.target == target) {
            return None;
        }
        let body = build();
        slot.replace(Slot { target, body })
    }

    /// A score comes to the front in its track's tab, handing back another
    /// score of the track that was there. A track not open takes the track list's
    /// tab when that is on screen, else a new tab after the others; one open
    /// already is gone to, and the track list it was picked from closes.
    fn open_track(&mut self, target: Target, build: impl FnOnce() -> B) -> Option<Slot<B>> {
        let picked = matches!(self.tabs[self.front], Tab::Tracks);
        let open = self
            .tabs
            .iter()
            .position(|tab| tab.target().is_some_and(|open| same_track(open, &target)));
        let Some(mut at) = open else {
            let tab = Tab::Track(Slot {
                target,
                body: build(),
            });
            if picked {
                self.tabs[self.front] = tab;
            } else {
                self.tabs.push(tab);
                self.front = self.tabs.len() - 1;
            }
            return None;
        };
        if picked {
            self.tabs.remove(self.front);
            if self.front < at {
                at -= 1;
            }
        }
        self.front = at;
        if self.tabs[at].target() == Some(&target) {
            return None;
        }
        let body = build();
        std::mem::replace(&mut self.tabs[at], Tab::Track(Slot { target, body })).into_slot()
    }

    /// Arrange's tabs in the order they are shown; `None` is the track list's.
    pub fn tabs(&self) -> impl Iterator<Item = Option<&Target>> {
        self.tabs.iter().map(Tab::target)
    }

    /// Where the tab on screen is among [`Self::tabs`].
    pub fn front(&self) -> usize {
        self.front
    }

    /// Arrange shows the track list, in its tab if one is open, else in a new
    /// tab after the others. The tracks' tabs stay open.
    pub fn show_tracks(&mut self) {
        self.front = match self.tabs.iter().position(|tab| matches!(tab, Tab::Tracks)) {
            Some(at) => at,
            None => {
                self.tabs.push(Tab::Tracks);
                self.tabs.len() - 1
            }
        };
    }

    /// Closes the tab at `at`, handing back its track. The front tab's place
    /// goes to the tab after it, else the one before; closing the last tab
    /// leaves the track list.
    pub fn close(&mut self, at: usize) -> Option<Slot<B>> {
        if at >= self.tabs.len() {
            return None;
        }
        let closed = self.tabs.remove(at);
        if self.tabs.is_empty() {
            self.tabs.push(Tab::Tracks);
        }
        if self.front > at {
            self.front -= 1;
        } else if self.front == at {
            self.front = at.min(self.tabs.len() - 1);
        }
        closed.into_slot()
    }

    /// The front stays the same tab wherever it lands.
    pub fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.front = if self.front == from {
            to
        } else if from < self.front && self.front <= to {
            self.front - 1
        } else if to <= self.front && self.front < from {
            self.front + 1
        } else {
            self.front
        };
    }

    /// A front tab dropped leaves Arrange on the track list, in its place
    /// unless the track list has a tab already.
    pub fn retain(&mut self, keep: impl Fn(&Target) -> bool) -> Vec<Slot<B>> {
        let mut dropped = Vec::new();
        for slot in [&mut self.rig, &mut self.live] {
            if slot.as_ref().is_some_and(|open| !keep(&open.target)) {
                dropped.extend(slot.take());
            }
        }
        let mut front = None;
        let mut gone_front = None;
        for (at, tab) in std::mem::take(&mut self.tabs).into_iter().enumerate() {
            let on_screen = at == self.front;
            match tab {
                Tab::Track(slot) if !keep(&slot.target) => {
                    if on_screen {
                        gone_front = Some(self.tabs.len());
                    }
                    dropped.push(slot);
                }
                tab => {
                    if on_screen {
                        front = Some(self.tabs.len());
                    }
                    self.tabs.push(tab);
                }
            }
        }
        self.front = match front {
            Some(at) => at,
            None => match self.tabs.iter().position(|tab| matches!(tab, Tab::Tracks)) {
                Some(at) => at,
                None => {
                    let at = gone_front.unwrap_or(0).min(self.tabs.len());
                    self.tabs.insert(at, Tab::Tracks);
                    at
                }
            },
        };
        dropped
    }

    pub fn active(&self) -> Option<&Target> {
        self.slot(self.mode).map(|slot| &slot.target)
    }

    pub fn active_body(&self) -> Option<&B> {
        self.slot(self.mode).map(|slot| &slot.body)
    }

    pub fn active_body_mut(&mut self) -> Option<&mut B> {
        self.slot_mut(self.mode).map(|slot| &mut slot.body)
    }

    pub fn of_mode(&self, mode: Mode) -> Option<&Slot<B>> {
        self.slot(mode)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Slot<B>> {
        self.rig
            .iter()
            .chain(self.tabs.iter().filter_map(Tab::slot))
            .chain(&self.live)
    }

    pub fn is_empty(&self) -> bool {
        self.iter().next().is_none()
    }

    pub fn body(&self, target: &Target) -> Option<&B> {
        self.iter()
            .find(|slot| slot.target == *target)
            .map(|slot| &slot.body)
    }

    pub fn body_mut(&mut self, target: &Target) -> Option<&mut B> {
        match target.mode() {
            Mode::Rig => self.rig.as_mut(),
            Mode::Arrange => self
                .tabs
                .iter_mut()
                .filter_map(Tab::slot_mut)
                .find(|slot| slot.target == *target),
            Mode::Live => self.live.as_mut(),
        }
        .filter(|slot| slot.target == *target)
        .map(|slot| &mut slot.body)
    }
}

/// The live venue's state stays a plain `Modes<B>` on the shell, so every call
/// site that asks the workspace something needs no venue: by the time it runs,
/// the live state is already the right one.
///
/// Parked is not closed: switching venue tears nothing down, and a turn
/// running in a parked body's chat keeps running.
pub struct Venues<B> {
    parked: HashMap<String, Modes<B>>,
    current: Option<String>,
    /// As each venue was last opened; the shell records them on `OpenVenue`.
    names: HashMap<String, String>,
}

impl<B> Default for Venues<B> {
    fn default() -> Self {
        Self {
            parked: HashMap::new(),
            current: None,
            names: HashMap::new(),
        }
    }
}

impl<B> Venues<B> {
    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    pub fn current_name(&self) -> Option<&str> {
        self.names.get(self.current.as_deref()?).map(String::as_str)
    }

    pub fn name(&mut self, venue: &str, name: &str) {
        self.names.insert(venue.to_owned(), name.to_owned());
    }

    /// Document replies and the agent's turns still belong to their body while
    /// it is parked.
    pub fn body<'a>(&'a self, live: &'a Modes<B>, target: &Target) -> Option<&'a B> {
        if self.current.as_deref() == Some(target.venue()) {
            return live.body(target);
        }
        self.parked.get(target.venue())?.body(target)
    }

    pub fn body_mut<'a>(
        &'a mut self,
        live: &'a mut Modes<B>,
        target: &Target,
    ) -> Option<&'a mut B> {
        if self.current.as_deref() == Some(target.venue()) {
            return live.body_mut(target);
        }
        self.parked.get_mut(target.venue())?.body_mut(target)
    }

    pub fn sets<'a>(&'a self, live: &'a Modes<B>) -> impl Iterator<Item = (&'a str, &'a Modes<B>)> {
        self.current
            .as_deref()
            .map(|venue| (venue, live))
            .into_iter()
            .chain(
                self.parked
                    .iter()
                    .map(|(venue, modes)| (venue.as_str(), modes)),
            )
    }

    pub fn slots<'a>(&'a self, live: &'a Modes<B>) -> impl Iterator<Item = &'a Slot<B>> {
        self.sets(live).flat_map(|(_, modes)| modes.iter())
    }

    /// Returns whether anything moved, so a caller deriving the venue every
    /// frame can notify only when it changed. Asking for the venue already on
    /// screen moves nothing — otherwise every frame would park and unpark it.
    pub fn focus(&mut self, venue: Option<String>, live: &mut Modes<B>) -> bool {
        if venue == self.current {
            return false;
        }
        let arriving = venue
            .as_ref()
            .and_then(|venue| self.parked.remove(venue))
            .unwrap_or_default();
        let leaving = std::mem::replace(live, arriving);
        if let Some(previous) = self.current.take() {
            self.parked.insert(previous, leaving);
        }
        self.current = venue;
        true
    }

    /// The leak rule: a body whose subject no longer exists — a deleted score,
    /// a track gone from the catalogue — can never be useful again. The live
    /// state is included, because a subject can vanish while it is on screen.
    pub fn retain(&mut self, live: &mut Modes<B>, keep: impl Fn(&Target) -> bool) -> Vec<Slot<B>> {
        let mut dropped = live.retain(&keep);
        for modes in self.parked.values_mut() {
            dropped.extend(modes.retain(&keep));
        }
        dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(venue: &str, id: &str) -> Target {
        Target::Score {
            venue: venue.to_string(),
            track: format!("{id}-track"),
            score: id.to_string(),
        }
    }

    fn rig(venue: &str) -> Target {
        Target::Venue {
            venue: venue.to_string(),
        }
    }

    fn live(venue: &str) -> Target {
        Target::Perform {
            venue: venue.to_string(),
        }
    }

    fn focus(venues: &mut Venues<&'static str>, live: &mut Modes<&'static str>, venue: &str) {
        venues.focus(Some(venue.to_string()), live);
    }

    #[test]
    fn opening_a_target_puts_its_mode_on_screen() {
        let mut modes: Modes<&str> = Modes::default();
        modes.open(rig("club"), || "rig");
        assert_eq!(modes.mode(), Mode::Rig);
        assert_eq!(modes.active(), Some(&rig("club")));
        modes.open(live("club"), || "live");
        assert_eq!(modes.mode(), Mode::Live);
        assert_eq!(modes.active_body(), Some(&"live"));
    }

    #[test]
    fn reopening_the_open_target_builds_nothing() {
        let mut modes: Modes<&str> = Modes::default();
        modes.open(score("club", "a"), || "a");
        let replaced = modes.open(score("club", "a"), || panic!("an open target was rebuilt"));
        assert!(replaced.is_none());
    }

    fn track_score(venue: &str, track: &str, id: &str) -> Target {
        Target::Score {
            venue: venue.to_string(),
            track: track.to_string(),
            score: id.to_string(),
        }
    }

    /// The open tracks' tabs.
    fn tabs(modes: &Modes<&str>) -> Vec<Target> {
        modes.tabs().flatten().cloned().collect()
    }

    /// Every tab, the track list's as `None`.
    fn strip(modes: &Modes<&str>) -> Vec<Option<Target>> {
        modes.tabs().map(Option::<&Target>::cloned).collect()
    }

    #[test]
    fn another_track_opens_in_a_tab_of_its_own_and_keeps_the_first_open() {
        let mut modes: Modes<&str> = Modes::default();
        modes.open(score("club", "a"), || "a");
        let replaced = modes.open(score("club", "b"), || "b");
        assert!(replaced.is_none());
        assert_eq!(modes.active(), Some(&score("club", "b")));
        assert_eq!(tabs(&modes), vec![score("club", "a"), score("club", "b")]);
        assert_eq!(modes.body(&score("club", "a")), Some(&"a"));
    }

    #[test]
    fn another_score_of_a_track_replaces_it_in_its_tab_and_hands_it_back() {
        let mut modes: Modes<&str> = Modes::default();
        modes.open(track_score("club", "track", "main"), || "main");
        modes.open(score("club", "other"), || "other");
        let replaced = modes.open(track_score("club", "track", "alt"), || "alt");
        assert_eq!(replaced.map(|slot| slot.body), Some("main"));
        assert_eq!(
            tabs(&modes),
            vec![track_score("club", "track", "alt"), score("club", "other")]
        );
        assert_eq!(modes.active(), Some(&track_score("club", "track", "alt")));
    }

    #[test]
    fn reopening_a_tab_behind_brings_it_to_the_front_without_building() {
        let mut modes: Modes<&str> = Modes::default();
        modes.open(score("club", "a"), || "a");
        modes.open(score("club", "b"), || "b");
        let replaced = modes.open(score("club", "a"), || panic!("an open tab was rebuilt"));
        assert!(replaced.is_none());
        assert_eq!(modes.active(), Some(&score("club", "a")));
    }

    #[test]
    fn the_track_list_keeps_the_tabs_open() {
        let mut modes: Modes<&str> = Modes::default();
        modes.open(score("club", "a"), || "a");
        modes.show_tracks();
        assert_eq!(modes.active(), None);
        assert_eq!(tabs(&modes), vec![score("club", "a")]);
    }

    #[test]
    fn closing_the_front_tab_brings_up_the_next_then_the_one_before() {
        let mut modes: Modes<&str> = Modes::default();
        for id in ["a", "b", "c"] {
            modes.open(score("club", id), || "");
        }
        modes.open(score("club", "b"), || "");
        let closed = modes.close(1).map(|slot| slot.target);
        assert_eq!(closed, Some(score("club", "b")));
        assert_eq!(modes.active(), Some(&score("club", "c")));
        modes.close(1);
        assert_eq!(modes.active(), Some(&score("club", "a")));
        modes.close(0);
        assert_eq!(modes.active(), None);
        assert!(modes.is_empty());
    }

    #[test]
    fn closing_a_tab_behind_leaves_the_front_where_it_is() {
        let mut modes: Modes<&str> = Modes::default();
        for id in ["a", "b", "c"] {
            modes.open(score("club", id), || "");
        }
        modes.close(0);
        assert_eq!(modes.active(), Some(&score("club", "c")));
        assert!(modes.close(5).is_none());
    }

    #[test]
    fn a_new_workspace_shows_the_track_list_in_a_tab() {
        let modes: Modes<&str> = Modes::default();
        assert_eq!(strip(&modes), vec![None]);
        assert_eq!(modes.active(), None);
    }

    #[test]
    fn a_track_picked_from_the_track_list_takes_its_tab() {
        let mut modes: Modes<&str> = Modes::default();
        modes.open(score("club", "a"), || "a");
        modes.open(score("club", "b"), || "b");
        modes.show_tracks();
        modes.move_tab(2, 0);
        assert_eq!(modes.front(), 0);
        modes.open(score("club", "c"), || "c");
        assert_eq!(
            strip(&modes),
            vec![
                Some(score("club", "c")),
                Some(score("club", "a")),
                Some(score("club", "b"))
            ]
        );
        assert_eq!(modes.active(), Some(&score("club", "c")));
    }

    #[test]
    fn a_track_open_already_is_gone_to_and_the_track_list_closes() {
        let mut modes: Modes<&str> = Modes::default();
        modes.open(score("club", "a"), || "a");
        modes.open(score("club", "b"), || "b");
        modes.show_tracks();
        modes.move_tab(2, 0);
        let replaced = modes.open(score("club", "b"), || panic!("an open tab was rebuilt"));
        assert!(replaced.is_none());
        assert_eq!(tabs(&modes), vec![score("club", "a"), score("club", "b")]);
        assert_eq!(strip(&modes).len(), 2);
        assert_eq!(modes.active(), Some(&score("club", "b")));
    }

    #[test]
    fn a_track_opened_from_another_track_gets_a_new_tab() {
        let mut modes: Modes<&str> = Modes::default();
        modes.open(score("club", "a"), || "a");
        modes.show_tracks();
        modes.open(score("club", "a"), || "a");
        modes.open(score("club", "b"), || "b");
        assert_eq!(
            strip(&modes),
            vec![Some(score("club", "a")), Some(score("club", "b"))]
        );
    }

    #[test]
    fn the_track_list_has_one_tab() {
        let mut modes: Modes<&str> = Modes::default();
        modes.open(score("club", "a"), || "a");
        modes.show_tracks();
        modes.open(score("club", "a"), || "a");
        modes.show_tracks();
        modes.show_tracks();
        assert_eq!(strip(&modes), vec![Some(score("club", "a")), None]);
        assert_eq!(modes.front(), 1);
    }

    #[test]
    fn closing_the_last_tab_leaves_the_track_list() {
        let mut modes: Modes<&str> = Modes::default();
        modes.open(score("club", "a"), || "a");
        assert_eq!(modes.close(0).map(|slot| slot.body), Some("a"));
        assert_eq!(strip(&modes), vec![None]);
        assert!(modes.close(0).is_none());
        assert_eq!(strip(&modes), vec![None]);
    }

    #[test]
    fn closing_the_track_list_beside_a_track_brings_the_track_up() {
        let mut modes: Modes<&str> = Modes::default();
        modes.open(score("club", "a"), || "a");
        modes.show_tracks();
        assert!(modes.close(1).is_none());
        assert_eq!(strip(&modes), vec![Some(score("club", "a"))]);
        assert_eq!(modes.active(), Some(&score("club", "a")));
    }

    #[test]
    fn moving_a_tab_keeps_the_front_on_the_same_score() {
        let mut modes: Modes<&str> = Modes::default();
        for id in ["a", "b", "c"] {
            modes.open(score("club", id), || "");
        }
        modes.open(score("club", "a"), || "");
        modes.move_tab(0, 2);
        assert_eq!(
            tabs(&modes),
            vec![score("club", "b"), score("club", "c"), score("club", "a")]
        );
        assert_eq!(modes.active(), Some(&score("club", "a")));
        modes.move_tab(5, 0);
        assert_eq!(tabs(&modes).len(), 3);
    }

    #[test]
    fn retain_drops_gone_tabs_and_a_gone_front_shows_the_track_list() {
        let mut modes: Modes<&str> = Modes::default();
        for id in ["a", "gone", "c"] {
            modes.open(score("club", id), || "");
        }
        modes.open(score("club", "c"), || "");
        modes.retain(|target| *target != score("club", "gone"));
        assert_eq!(tabs(&modes), vec![score("club", "a"), score("club", "c")]);
        assert_eq!(modes.active(), Some(&score("club", "c")));
        let dropped = modes.retain(|target| *target != score("club", "c"));
        assert_eq!(dropped.len(), 1);
        assert_eq!(modes.active(), None);
        assert_eq!(strip(&modes), vec![Some(score("club", "a")), None]);
    }

    #[test]
    fn each_mode_keeps_its_own_body_across_a_mode_switch() {
        let mut modes: Modes<&str> = Modes::default();
        modes.open(rig("club"), || "rig");
        modes.open(score("club", "a"), || "a");
        modes.open(live("club"), || "live");
        modes.set_mode(Mode::Arrange);
        assert_eq!(modes.active_body(), Some(&"a"));
        modes.set_mode(Mode::Rig);
        assert_eq!(modes.active_body(), Some(&"rig"));
        assert_eq!(modes.iter().count(), 3);
    }

    #[test]
    fn a_mode_with_nothing_open_shows_nothing() {
        let mut modes: Modes<&str> = Modes::default();
        modes.open(rig("club"), || "rig");
        modes.set_mode(Mode::Arrange);
        assert_eq!(modes.active(), None);
        assert!(!modes.is_empty());
    }

    #[test]
    fn switching_modes_hands_back_nothing_to_tear_down() {
        let mut modes: Modes<&str> = Modes::default();
        modes.open(score("club", "a"), || "transport running");
        modes.set_mode(Mode::Live);
        modes.set_mode(Mode::Arrange);
        assert_eq!(modes.active_body(), Some(&"transport running"));
    }

    #[test]
    fn a_venue_gets_its_own_mode_and_bodies_back() {
        let mut venues = Venues::default();
        let mut on_screen = Modes::default();
        focus(&mut venues, &mut on_screen, "club");
        on_screen.open(score("club", "a"), || "a");
        on_screen.open(live("club"), || "live");

        focus(&mut venues, &mut on_screen, "hall");
        assert!(on_screen.is_empty(), "the hall inherited the club's bodies");
        on_screen.open(rig("hall"), || "rig");

        focus(&mut venues, &mut on_screen, "club");
        assert_eq!(on_screen.mode(), Mode::Live);
        on_screen.set_mode(Mode::Arrange);
        assert_eq!(on_screen.active(), Some(&score("club", "a")));
    }

    #[test]
    fn a_venue_with_nothing_open_still_keeps_its_mode() {
        let mut venues = Venues::default();
        let mut on_screen: Modes<&str> = Modes::default();
        focus(&mut venues, &mut on_screen, "club");
        on_screen.set_mode(Mode::Rig);
        focus(&mut venues, &mut on_screen, "hall");
        focus(&mut venues, &mut on_screen, "club");
        assert_eq!(on_screen.mode(), Mode::Rig);
    }

    #[test]
    fn asking_for_the_current_venue_moves_nothing() {
        let mut venues = Venues::default();
        let mut on_screen = Modes::default();
        assert!(venues.focus(Some("club".into()), &mut on_screen));
        on_screen.open(score("club", "a"), || "a");
        assert!(!venues.focus(Some("club".into()), &mut on_screen));
        assert_eq!(on_screen.active(), Some(&score("club", "a")));
    }

    #[test]
    fn a_parked_body_is_reachable_by_its_target() {
        let mut venues = Venues::default();
        let mut on_screen = Modes::default();
        focus(&mut venues, &mut on_screen, "club");
        on_screen.open(score("club", "a"), || "loading");
        focus(&mut venues, &mut on_screen, "hall");
        on_screen.open(score("hall", "b"), || "b");

        *venues
            .body_mut(&mut on_screen, &score("club", "a"))
            .unwrap() = "loaded";
        assert_eq!(
            venues.body(&on_screen, &score("club", "a")),
            Some(&"loaded")
        );
        assert_eq!(on_screen.active_body(), Some(&"b"));
    }

    #[test]
    fn retain_reaches_every_venue() {
        let mut venues = Venues::default();
        let mut on_screen = Modes::default();
        focus(&mut venues, &mut on_screen, "club");
        on_screen.open(score("club", "gone"), || "doomed");
        on_screen.open(rig("club"), || "rig");
        focus(&mut venues, &mut on_screen, "hall");
        on_screen.open(score("hall", "also-gone"), || "doomed too");

        let gone = |target: &Target| match target {
            Target::Score { score, .. } => score.contains("gone"),
            Target::Venue { .. } | Target::Perform { .. } => false,
        };
        let mut dropped: Vec<&str> = venues
            .retain(&mut on_screen, |target| !gone(target))
            .into_iter()
            .map(|slot| slot.body)
            .collect();
        dropped.sort_unstable();
        assert_eq!(dropped, vec!["doomed", "doomed too"]);
        assert_eq!(venues.slots(&on_screen).count(), 1);
    }

    #[test]
    fn every_target_declares_a_distinct_key_context() {
        let contexts = [
            score("v", "a").key_context(),
            rig("v").key_context(),
            live("v").key_context(),
        ];
        let unique: std::collections::HashSet<&&str> = contexts.iter().collect();
        assert_eq!(unique.len(), contexts.len());
    }
}
