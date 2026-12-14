use luma_core::Luma;
use luma_core::keymap::{self, Action, Contexts};
use rune::{KeyEvent, Tx};

struct At<'a> {
    luma: &'a Luma,
    tx: &'a Tx,
}

impl Contexts for At<'_> {
    fn within(&self, context: &str) -> bool {
        let shell = &self.luma.shell;
        match context {
            keymap::context::ROOT => true,
            keymap::context::SETTINGS => shell.settings_open,
            keymap::context::VISUALIZER_FULLSCREEN => luma_stage::fullscreen_presented(self.luma),
            _ if shell
                .overlay
                .as_ref()
                .is_some_and(|o| o.context() == context) =>
            {
                true
            }
            _ => self.tx.focus_within(context),
        }
    }

    fn typing(&self) -> bool {
        self.tx.text_focused()
    }
}

pub fn capture(s: &mut Luma, event: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(listen) = s.shell.key_capture
        && listen(s, event, tx)
    {
        return true;
    }
    let overrides = s.shell.shortcuts.value();
    match keymap::resolve(event, &At { luma: s, tx }, overrides) {
        Some(action) => s.act(action, tx),
        // A menu item handing over a key the table binds, where its row is
        // not live: nothing. Otherwise Window › Close would close the window over the
        // fullscreen room.
        None => tx.key_fallback().is_some() && bound(event, overrides),
    }
}

fn bound(event: &KeyEvent, overrides: &keymap::Overrides) -> bool {
    keymap::SHORTCUTS.iter().any(|row| {
        row.keys(overrides)
            .into_iter()
            .any(|key| keymap::chord(key).is_some_and(|(chord, _)| chord.matches(event)))
    })
}

pub fn pick(s: &mut Luma, action: Action, tx: &mut Tx) {
    let live =
        keymap::Shortcut::of(action).is_none_or(|row| row.scope.live(&At { luma: s, tx }, false));
    if live {
        s.act(action, tx);
    }
}
