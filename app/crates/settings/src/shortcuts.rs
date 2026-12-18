//! Settings → Shortcuts: recording a key for a row, refusing one another
//! command holds, and this machine's rebinds.

use luma_core::Luma;
use luma_core::keymap::{self, Contexts, Overrides, SHORTCUTS, Shortcut, context};
use rune::{Key, KeyEvent, Tx};

use crate::page::page_mut;

pub(crate) fn recorder_key(row: &Shortcut) -> String {
    format!("settings/shortcut-{}", row.id)
}

/// Listen for `row`'s next keystroke. Every key goes to the recorder while it
/// listens: ⌘P records as ⌘P rather than opening the track list.
pub(crate) fn record(s: &mut Luma, row: &'static Shortcut, tx: &mut Tx) {
    let page = page_mut(s);
    page.recording = Some(row.id);
    page.refused = None;
    s.shell.key_capture = Some(heard);
    tx.focus(recorder_key(row), false);
}

pub(crate) fn stop_recording(s: &mut Luma) {
    if page_mut(s).recording.take().is_some() {
        s.shell.key_capture = None;
    }
}

/// One keystroke while recording: Escape stops, a key no other command holds
/// becomes the row's, one another holds is refused by name. `false` when
/// nothing is recording, so the key goes on as usual.
fn heard(s: &mut Luma, event: &KeyEvent, _tx: &mut Tx) -> bool {
    let Some(row) = crate::me(s).page.recording.and_then(Shortcut::by_id) else {
        return false;
    };
    if matches!(event.key, Key::Modifier { .. } | Key::CapsLock) {
        return true;
    }
    let plain = !(event.mods.shift || event.mods.cmd || event.mods.alt || event.mods.ctrl);
    if event.key == Key::Escape && plain {
        stop_recording(s);
        return true;
    }
    let Some(spelled) = spelling(event) else {
        return true;
    };
    match holder(row, event, &spelled, s.shell.shortcuts.value()) {
        Some(holder) => {
            let shown = key_text(&spelled).unwrap_or_else(|| spelled.clone());
            stop_recording(s);
            page_mut(s).refused = Some((row.id, format!("{shown} is already {holder}")));
        }
        None => {
            stop_recording(s);
            rebind(s, row, Some(vec![spelled]));
        }
    }
    true
}

pub(crate) fn reset(s: &mut Luma, row: &'static Shortcut) {
    page_mut(s).refused = None;
    rebind(s, row, None);
}

pub(crate) fn reset_all(s: &mut Luma) {
    page_mut(s).refused = None;
    stop_recording(s);
    s.reset_shortcuts();
}

fn rebind(s: &mut Luma, row: &'static Shortcut, keys: Option<Vec<String>>) {
    s.rebind_shortcut(row, keys);
}

/// A row's keys as its caps show them, each written once: on Linux
/// `secondary-z` and `ctrl-z` are both Ctrl+Z.
pub(crate) fn shown_keys(row: &Shortcut, overrides: &Overrides) -> Vec<String> {
    let mut shown: Vec<String> = Vec::new();
    for key in row.keys(overrides) {
        let Some(text) = key_text(key).filter(|_| keymap::chord(key).is_some()) else {
            continue;
        };
        if !shown.contains(&text) {
            shown.push(text);
        }
    }
    shown
}

fn key_text(key: &str) -> Option<String> {
    let stroke = luma_ui::shortcut::Keystroke::parse(key)?;
    Some(luma_ui::shortcut::binding_text(&[stroke]))
}

fn spelling(event: &KeyEvent) -> Option<String> {
    let name = match &event.key {
        Key::Text(text) if text == " " => "space".to_string(),
        Key::Text(text) => {
            let mut chars = text.chars();
            let first = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            first.to_lowercase().to_string()
        }
        Key::Command(' ') => "space".to_string(),
        Key::Command(c) => c.to_lowercase().to_string(),
        Key::Enter => "enter".into(),
        Key::Backspace => "backspace".into(),
        Key::Delete => "delete".into(),
        Key::Left => "left".into(),
        Key::Right => "right".into(),
        Key::Up => "up".into(),
        Key::Down => "down".into(),
        Key::Home => "home".into(),
        Key::End => "end".into(),
        Key::PageUp => "pageup".into(),
        Key::PageDown => "pagedown".into(),
        Key::Escape => "escape".into(),
        Key::Tab => "tab".into(),
        Key::Insert => "insert".into(),
        Key::Function(n) => format!("f{n}"),
        _ => return None,
    };
    let mods = event.mods;
    let mac = cfg!(target_os = "macos");
    let mut out = String::new();
    // Off macOS Rune sets `cmd` with Ctrl, so Ctrl is written once.
    if mods.ctrl && (mac || !mods.cmd) || (!mac && mods.cmd) {
        out.push_str("ctrl-");
    }
    if mods.alt {
        out.push_str("alt-");
    }
    if mods.shift {
        out.push_str("shift-");
    }
    if mac && mods.cmd {
        out.push_str("cmd-");
    }
    out.push_str(&name);
    Some(out)
}

/// The command that already answers `event` wherever `row` would, by its
/// title. Every other row of the table counts, with this machine's rebinds.
fn holder(
    row: &Shortcut,
    event: &KeyEvent,
    spelled: &str,
    overrides: &Overrides,
) -> Option<String> {
    let (_, types) = keymap::chord(spelled)?;
    let row_held = SHORTCUTS
        .iter()
        .filter(|other| other.action != row.action)
        .find(|other| {
            other.keys(overrides).into_iter().any(|key| {
                let Some((chord, other_types)) = keymap::chord(key) else {
                    return false;
                };
                chord.matches(event) && overlap(row, types, other, other_types)
            })
        })
        .map(|other| other.title.to_string());
    row_held.or_else(|| {
        let at = situations();
        let action = at
            .iter()
            .filter(|at| row.scope.live(*at, types))
            .flat_map(|at| keymap::fixed_live(at))
            .find(|(key, action)| {
                *action != row.action
                    && keymap::chord(key).is_some_and(|(chord, _)| chord.matches(event))
            })?
            .1;
        Some(match Shortcut::of(action) {
            Some(owner) => owner.title.to_string(),
            None => humanize(action.name()),
        })
    })
}

/// `luma::DismissOverlay` as a person would say it: "Dismiss overlay".
fn humanize(name: &str) -> String {
    let verb = name.rsplit("::").next().unwrap_or(name);
    let mut out = String::new();
    for (index, ch) in verb.chars().enumerate() {
        if ch.is_uppercase() && index > 0 {
            out.push(' ');
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn overlap(a: &Shortcut, a_types: bool, b: &Shortcut, b_types: bool) -> bool {
    situations()
        .iter()
        .any(|at| a.scope.live(at, a_types) && b.scope.live(at, b_types))
}

struct At {
    within: Vec<&'static str>,
    typing: bool,
}

impl Contexts for At {
    fn within(&self, context: &str) -> bool {
        self.within.contains(&context)
    }

    fn typing(&self) -> bool {
        self.typing
    }
}

/// The places the keyboard can be, each with and without a field taking
/// text. The conflict check's one piece of hand-kept knowledge: a new region
/// that nests its contexts differently belongs here.
fn situations() -> Vec<At> {
    use context::*;
    let rig: &[&'static str] = &[STAGE, PATCH, VISUALIZER];
    let mut places: Vec<Vec<&'static str>> = vec![
        vec![WORKSPACE, TRACK_EDITOR],
        vec![WORKSPACE, CLIP_GRAPH],
        vec![WORKSPACE, PATCH],
        vec![WORKSPACE, PERFORM],
        [&[WORKSPACE][..], rig].concat(),
        vec![WORKSPACE, VISUALIZER],
        vec![THREAD],
        vec![TRACKS],
        vec![VISUALIZER_FULLSCREEN, VISUALIZER],
        [&[VISUALIZER_FULLSCREEN][..], rig].concat(),
    ];
    places.extend(DIALOGS.iter().map(|dialog| vec![*dialog]));
    places
        .into_iter()
        .flat_map(|mut within| {
            within.insert(0, ROOT);
            [
                At {
                    within: within.clone(),
                    typing: false,
                },
                At {
                    within,
                    typing: true,
                },
            ]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_of(row: &Shortcut, key: &str) -> (rune::Chord, bool) {
        assert!(row.keys.contains(&key), "{} has no {key}", row.id);
        keymap::chord(key).unwrap()
    }

    /// The table's promise: no key means two commands anywhere a person can
    /// be. A row holding a key in two places is one command, not a clash.
    #[test]
    fn no_default_key_is_held_twice_where_both_are_live() {
        let rows: Vec<(&Shortcut, &str)> = SHORTCUTS
            .iter()
            .flat_map(|row| row.keys.iter().map(move |key| (row, *key)))
            .collect();
        for (i, (a, x)) in rows.iter().enumerate() {
            for (b, y) in &rows[i + 1..] {
                let (cx, tx) = keymap::chord(x).unwrap();
                let (cy, ty) = keymap::chord(y).unwrap();
                if a.id != b.id && cx.to_string() == cy.to_string() {
                    assert!(
                        !overlap(a, tx, b, ty),
                        "{} and {} both answer {x} somewhere",
                        a.id,
                        b.id
                    );
                }
            }
        }
    }

    /// The check above is not vacuous: one key in two rows is kept apart
    /// only by where the rows live.
    #[test]
    fn a_shared_key_collides_only_where_both_rows_live() {
        let row = |id: &str| Shortcut::by_id(id).unwrap();
        let follow = row("arrange.follow");
        let frame = row("room.frame");
        let (_, types) = key_of(follow, "f");
        assert!(!overlap(follow, types, frame, types));
        assert!(overlap(follow, types, row("arrange.play"), types));
        assert!(overlap(frame, types, row("view.fullscreen"), types));
    }
}
