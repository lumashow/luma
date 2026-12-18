use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;
use std::rc::Rc;

use rune::{AppHandle, Tx};

pub mod agent_links;
pub mod events;
pub mod history;
pub mod keymap;
pub mod library;
pub mod live_links;
pub mod preview;
pub mod runtime;
pub mod session;
pub mod shell;
pub mod stage_links;
pub mod tasks;
pub mod tracks;
pub mod workspace;

pub use events::Event;
pub use keymap::Action;
pub use library::{Account, Library, LibraryError};

pub struct Luma {
    pub library: Library,
    pub shell: shell::Shell,
    /// Area bodies are keyed by the `Target`s here.
    pub workspace: workspace::Modes<()>,
    pub venues: workspace::Venues<()>,
    pub tracks: tracks::Tracks,
    pub agent: agent_links::AgentLinks,
    pub live: live_links::LiveLinks,
    pub stage: stage_links::StageLinks,
    /// Session items changed but not yet written, by key: what a quit writes
    /// before the debounce would have.
    unsaved_session: std::collections::BTreeMap<String, String>,
    areas: HashMap<TypeId, Box<dyn Any>>,
    hooks: Rc<[Area]>,
    app: AppHandle<Luma>,
}

#[derive(Clone, Copy)]
pub struct Area {
    pub name: &'static str,
    pub install: fn(&mut Luma),
    /// True when the area did the action.
    pub on_action: fn(&mut Luma, Action, &mut Tx) -> bool,
    pub on_event: fn(&mut Luma, &Event, &mut Tx),
    /// Runs at the start of every frame, before the view: state a view reads
    /// but must derive from others' (the stage from the open venue and score).
    /// True when it changed something.
    pub on_frame: fn(&mut Luma, f64, &mut Tx) -> bool,
}

impl Area {
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            install: |_| {},
            on_action: |_, _, _| false,
            on_event: |_, _, _| {},
            on_frame: |_, _, _| false,
        }
    }

    pub const fn install(mut self, f: fn(&mut Luma)) -> Self {
        self.install = f;
        self
    }

    pub const fn on_action(mut self, f: fn(&mut Luma, Action, &mut Tx) -> bool) -> Self {
        self.on_action = f;
        self
    }

    pub const fn on_event(mut self, f: fn(&mut Luma, &Event, &mut Tx)) -> Self {
        self.on_event = f;
        self
    }

    pub const fn on_frame(mut self, f: fn(&mut Luma, f64, &mut Tx) -> bool) -> Self {
        self.on_frame = f;
        self
    }
}

impl Luma {
    pub fn new(library: Library, app: AppHandle<Luma>, areas: &[Area]) -> Self {
        // Building a Tokio timer or I/O future outside a runtime context panics
        // ("no reactor running"), and handlers build them on the UI thread to
        // hand to `spawn`. This thread stays inside the library's runtime for
        // the life of the app, so the guard is never dropped.
        std::mem::forget(library.tokio().enter());
        let mut luma = Self {
            library,
            shell: shell::Shell::default(),
            workspace: workspace::Modes::default(),
            venues: workspace::Venues::default(),
            tracks: tracks::Tracks::new(app.clone()),
            agent: agent_links::AgentLinks::default(),
            live: live_links::LiveLinks::default(),
            stage: stage_links::StageLinks::default(),
            unsaved_session: Default::default(),
            areas: HashMap::new(),
            hooks: areas.into(),
            app,
        };
        for area in areas {
            (area.install)(&mut luma);
        }
        luma
    }

    pub fn insert_area<T: 'static>(&mut self, state: T) {
        self.areas.insert(TypeId::of::<T>(), Box::new(state));
    }

    /// Panics when the binary did not install that area, which
    /// is a wiring bug in `luma-app`, not a state a user can reach.
    pub fn area<T: 'static>(&self) -> &T {
        self.areas
            .get(&TypeId::of::<T>())
            .and_then(|state| state.downcast_ref())
            .unwrap_or_else(|| panic!("{} was never installed", type_name::<T>()))
    }

    pub fn area_mut<T: 'static>(&mut self) -> &mut T {
        self.areas
            .get_mut(&TypeId::of::<T>())
            .and_then(|state| state.downcast_mut())
            .unwrap_or_else(|| panic!("{} was never installed", type_name::<T>()))
    }

    pub fn act(&mut self, action: Action, tx: &mut Tx) -> bool {
        let hooks = self.hooks.clone();
        let taken = hooks.iter().any(|area| (area.on_action)(self, action, tx));
        if taken {
            self.library
                .usage(luma_lib::usage::Event::action_used(action.name()));
        }
        taken
    }

    pub fn emit(&mut self, event: Event, tx: &mut Tx) {
        let hooks = self.hooks.clone();
        for area in hooks.iter() {
            (area.on_event)(self, &event, tx);
        }
    }

    /// The leak rule ([`workspace::Venues::retain`]) applied: every open
    /// subject `keep` refuses closes, here and in every venue parked, and its
    /// owner hears `Closed`.
    pub fn close_where(&mut self, keep: impl Fn(&workspace::Target) -> bool, tx: &mut Tx) {
        let dropped = self.venues.retain(&mut self.workspace, keep);
        for slot in dropped {
            self.emit(Event::Closed(slot.target), tx);
        }
    }

    pub fn frame(&mut self, now: f64, tx: &mut Tx) -> bool {
        let hooks = self.hooks.clone();
        let mut changed = false;
        for area in hooks.iter() {
            changed |= (area.on_frame)(self, now, tx);
        }
        changed
    }

    pub fn handle(&self) -> &AppHandle<Luma> {
        &self.app
    }
}
