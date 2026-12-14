//! A hint never spells its key itself. Its caller asks the keymap (core's
//! `keymap`) which keys an action answers to now, so a rebind in Settings →
//! Shortcuts reaches every legend at once and a hint cannot promise a key the
//! keymap does not hold. With no binding there is no cap: a legend that names
//! no key is better than one that names the wrong one.
//!
//! Glyphs are the platform's: `⌘⇧P` on macOS, `Ctrl+Shift+P` elsewhere, in the
//! order each platform's own menus use.

use rune::El;

use crate::float;
use luma_ui_base::node::{AgentNode as _, Role};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub function: bool,
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    /// ⌘ on macOS, the Super key elsewhere.
    pub platform: bool,
}

/// One stroke of a binding, in the keymap's own spelling:
/// `secondary-shift-p`, `cmd-enter`, `f5`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keystroke {
    pub modifiers: Modifiers,
    pub key: String,
}

impl Keystroke {
    #[must_use]
    pub fn parse(source: &str) -> Option<Self> {
        let (mods, key) = match source.strip_suffix("--") {
            Some(head) => (head, "-"),
            None if source == "-" => ("", "-"),
            None => match source.rsplit_once('-') {
                Some((mods, key)) => (mods, key),
                None => ("", source),
            },
        };
        if key.is_empty() {
            return None;
        }
        let mut modifiers = Modifiers::default();
        for part in mods.split('-').filter(|part| !part.is_empty()) {
            match part {
                "ctrl" | "control" => modifiers.control = true,
                "alt" | "option" => modifiers.alt = true,
                "shift" => modifiers.shift = true,
                "cmd" | "super" | "win" | "platform" => modifiers.platform = true,
                "fn" => modifiers.function = true,
                "secondary" if cfg!(target_os = "macos") => modifiers.platform = true,
                "secondary" => modifiers.control = true,
                _ => return None,
            }
        }
        Some(Self {
            modifiers,
            key: key.to_string(),
        })
    }
}

pub fn binding_text(strokes: &[Keystroke]) -> String {
    strokes
        .iter()
        .map(|stroke| keystroke_text(&stroke.modifiers, &stroke.key))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn keystroke_text(modifiers: &Modifiers, key: &str) -> String {
    let mac = cfg!(target_os = "macos");
    let mut out = String::new();
    // Apple's order (⌃⌥⇧⌘), and the words-joined-by-plus everyone else's
    // menus use.
    let parts: [(bool, &str, &str); 5] = [
        (modifiers.function, "fn", "Fn"),
        (modifiers.control, "⌃", "Ctrl"),
        (modifiers.alt, "⌥", "Alt"),
        (modifiers.shift, "⇧", "Shift"),
        (modifiers.platform, "⌘", "Super"),
    ];
    for (held, glyph, word) in parts {
        if held {
            if mac {
                out.push_str(glyph);
            } else {
                out.push_str(word);
                out.push('+');
            }
        }
    }
    out.push_str(&key_text(key, mac));
    out
}

fn key_text(key: &str, mac: bool) -> String {
    let named = match key {
        "enter" => Some(if mac { "↵" } else { "Enter" }),
        "space" => Some("Space"),
        "backspace" => Some(if mac { "⌫" } else { "Backspace" }),
        "delete" => Some(if mac { "⌦" } else { "Delete" }),
        "escape" => Some("Esc"),
        "tab" => Some(if mac { "⇥" } else { "Tab" }),
        "up" => Some("↑"),
        "down" => Some("↓"),
        "left" => Some("←"),
        "right" => Some("→"),
        "home" => Some("Home"),
        "end" => Some("End"),
        "pageup" => Some("PgUp"),
        "pagedown" => Some("PgDn"),
        _ => None,
    };
    match named {
        Some(name) => name.to_string(),
        None if key.chars().count() == 1 => key.to_uppercase(),
        None => {
            let mut chars = key.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
    }
}

pub fn cap_of(keys: impl Into<String>) -> El {
    let keys = keys.into();
    float::key_cap()
        .child(float::cap_text(keys.clone()))
        .agent_node(Role::Text, keys)
}

pub fn hint_of(keys: impl Into<String>, label: &'static str) -> El {
    float::hint_row()
        .child(cap_of(keys))
        .child(float::key_hint_label(label))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(source: &str) -> String {
        let stroke = Keystroke::parse(source).unwrap();
        keystroke_text(&stroke.modifiers, &stroke.key)
    }

    #[test]
    fn the_platform_key_reads_as_the_platform_writes_it() {
        if cfg!(target_os = "macos") {
            assert_eq!(shown("secondary-shift-p"), "⇧⌘P");
            assert_eq!(shown("cmd-enter"), "⌘↵");
            assert_eq!(shown("ctrl-z"), "⌃Z");
        } else {
            assert_eq!(shown("secondary-shift-p"), "Ctrl+Shift+P");
            assert_eq!(shown("ctrl-enter"), "Ctrl+Enter");
        }
        assert_eq!(shown("space"), "Space");
        assert_eq!(shown("f"), "F");
        assert_eq!(shown("f5"), "F5");
    }
}
