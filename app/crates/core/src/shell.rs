use std::fmt::Display;
use std::rc::Rc;
use std::time::Duration;

use rune::{Cx, El, Tx};

use crate::Luma;
use crate::keymap::{OVERRIDES_KEY, Overrides, Shortcut};
use crate::session::Stored;

pub struct Shell {
    pub gate: Option<Gate>,
    pub settings_open: bool,
    pub agent_hidden: bool,
    pub visualizer_hidden: bool,
    pub overlay: Option<Overlay>,
    pub failure: Failure,
    pub shortcuts: Stored<Overrides>,
    pub signing_out: bool,
    /// True consumes the key.
    pub key_capture: Option<fn(&mut Luma, &rune::KeyEvent, &mut Tx) -> bool>,
    /// Told when `shortcuts` changes: the binary rebuilds the menu bar, whose
    /// items show the keys.
    pub on_shortcuts: Option<fn(&Luma)>,
    pub exporting_show: bool,
}

impl Default for Shell {
    fn default() -> Self {
        Self {
            gate: None,
            settings_open: false,
            agent_hidden: false,
            visualizer_hidden: false,
            overlay: None,
            failure: Failure::default(),
            shortcuts: Stored::new(OVERRIDES_KEY),
            signing_out: false,
            key_capture: None,
            on_shortcuts: None,
            exporting_show: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    Splash(&'static str),
    RefreshError,
    SignIn { expired: bool },
    UpdateRequired,
    Terms,
    PickAgent,
    AboutYou,
}

pub enum Overlay {
    Confirm(Confirm),
    Area(AreaOverlay),
}

#[derive(Clone, Copy)]
pub struct AreaOverlay {
    pub context: &'static str,
    pub view: fn(&Luma, &mut Cx<Luma>) -> El,
    /// `None` for a dialog that cannot be dismissed (the first-venue picker).
    pub dismiss: Option<fn(&mut Luma, &mut Tx)>,
}

impl Overlay {
    pub fn context(&self) -> &'static str {
        match self {
            Overlay::Confirm(_) => crate::keymap::context::CONFIRM,
            Overlay::Area(area) => area.context,
        }
    }
}

/// The prose is fixed when it is raised: a count it quotes is what the person
/// saw when they acted.
#[derive(Clone)]
pub struct Confirm {
    pub title: String,
    pub body: String,
    /// The verb on the confirming button ("Delete score"), never "OK".
    pub verb: String,
    pub destructive: bool,
    pub then: Rc<dyn Fn(&mut Luma, &mut Tx)>,
}

const FAILURE_SHOWN_FOR: Duration = Duration::from_secs(8);

#[derive(Default)]
pub struct Failure {
    pub text: Option<String>,
    /// Which report is up, so an older report's timer cannot clear a newer one.
    generation: u64,
}

impl Luma {
    /// Defaults keep no entry, so a later change of a default reaches this
    /// machine.
    pub fn rebind_shortcut(&mut self, row: &'static Shortcut, keys: Option<Vec<String>>) {
        let mut overrides = self.shell.shortcuts.value().clone();
        match keys {
            Some(keys) if keys.iter().map(String::as_str).ne(row.keys.iter().copied()) => {
                overrides.insert(row.id.to_owned(), keys);
            }
            _ => {
                overrides.remove(row.id);
            }
        }
        self.store_session(|s| &mut s.shell.shortcuts, overrides);
        self.shortcuts_changed();
    }

    pub fn reset_shortcuts(&mut self) {
        self.store_session(|s| &mut s.shell.shortcuts, Overrides::new());
        self.shortcuts_changed();
    }

    pub fn load_shortcuts(&mut self) {
        let read = self.library.get_session_item(OVERRIDES_KEY);
        self.spawn(read, |s, stored, _| match stored {
            Ok(stored) => {
                s.shell.shortcuts = Stored::read(OVERRIDES_KEY, stored.as_deref());
                s.shortcuts_changed();
            }
            Err(error) => log::warn!("[shortcuts] could not read the rebound shortcuts: {error}"),
        });
    }

    fn shortcuts_changed(&self) {
        if let Some(changed) = self.shell.on_shortcuts {
            changed(self);
        }
    }

    pub fn ask(&mut self, confirm: Confirm) {
        self.shell.overlay = Some(Overlay::Confirm(confirm));
    }

    /// Closes the dialog before acting, so the act runs with nothing over the
    /// shell.
    pub fn confirmed(&mut self, tx: &mut Tx) {
        let Some(Overlay::Confirm(confirm)) = self.shell.overlay.take() else {
            return;
        };
        (confirm.then)(self, tx);
    }

    pub fn open_overlay(&mut self, overlay: AreaOverlay) {
        self.shell.overlay = Some(Overlay::Area(overlay));
    }

    pub fn dismiss_overlay(&mut self, tx: &mut Tx) -> bool {
        match &self.shell.overlay {
            None => false,
            Some(Overlay::Confirm(_)) => {
                self.shell.overlay = None;
                true
            }
            Some(Overlay::Area(area)) => match area.dismiss {
                Some(dismiss) => {
                    dismiss(self, tx);
                    true
                }
                None => false,
            },
        }
    }

    /// Logged as the caller's line, which is the one that says what failed.
    #[track_caller]
    pub fn report_failure(&mut self, what: impl Into<String>, cause: impl Display) {
        let what = what.into();
        let caller = std::panic::Location::caller();
        log::logger().log(
            &log::Record::builder()
                .level(log::Level::Warn)
                .target(luma_lib::usage::log::SHOWN)
                .file(Some(caller.file()))
                .line(Some(caller.line()))
                .args(format_args!("{what}: {cause}"))
                .build(),
        );
        self.report(what);
    }

    pub fn report(&mut self, what: impl Into<String>) {
        self.shell.failure.generation += 1;
        self.shell.failure.text = Some(what.into());
        let generation = self.shell.failure.generation;
        self.after(FAILURE_SHOWN_FOR, move |luma, _| {
            if luma.shell.failure.generation == generation {
                luma.shell.failure.text = None;
            }
        });
    }
}
