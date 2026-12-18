//! An agent on the inspect socket finds a control by its role and label.
//! Rune's element tree (`tree`, `--tree`) carries them as the element's
//! `testId` and `label`.

use std::cell::Cell;

use rune::El;

/// A closed vocabulary on purpose: a driver
/// filters on `role` and every new variant is a new thing scripts must learn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Button,
    Toggle,
    Checkbox,
    Input,
    Select,
    Slider,
    Row,
    Card,
    Text,
    /// Not a button (it
    /// is not pressable at rest), not text (it carries state), not a row.
    Chip,
}

impl Role {
    pub const ALL: &'static [Self] = &[
        Self::Button,
        Self::Toggle,
        Self::Checkbox,
        Self::Input,
        Self::Select,
        Self::Slider,
        Self::Row,
        Self::Card,
        Self::Text,
        Self::Chip,
    ];

    /// The wire spelling, and the one scripts match against.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Button => "button",
            Self::Toggle => "toggle",
            Self::Checkbox => "checkbox",
            Self::Input => "input",
            Self::Select => "select",
            Self::Slider => "slider",
            Self::Row => "row",
            Self::Card => "card",
            Self::Text => "text",
            Self::Chip => "chip",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|role| role.as_str() == name)
    }
}

/// Rune's element tree has no
/// field for either flag, so both ride the test id: `"<role>[ focused][ disabled]"`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NodeFlags {
    pub disabled: bool,
    /// Where keystrokes land when the keyboard does not show it: a selected
    /// card on a canvas.
    pub focused: bool,
}

impl NodeFlags {
    pub fn disabled(disabled: bool) -> Self {
        Self {
            disabled,
            focused: false,
        }
    }

    pub fn focused(focused: bool) -> Self {
        Self {
            disabled: false,
            focused,
        }
    }

    pub fn and_disabled(self, disabled: bool) -> Self {
        Self { disabled, ..self }
    }

    pub fn and_focused(self, focused: bool) -> Self {
        Self { focused, ..self }
    }

    fn test_id(self, role: Role) -> String {
        let mut id = role.as_str().to_owned();
        if self.focused {
            id.push_str(" focused");
        }
        if self.disabled {
            id.push_str(" disabled");
        }
        id
    }
}

/// What a control is called. Text written in the code is `Fixed`: it is the
/// same on every machine, so a click may be counted under it. Text built at
/// run time may be somebody's venue, track or message, and is only ever shown.
/// A borrowed `&str` that is not `'static` does not convert: say which it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Label {
    Fixed(&'static str),
    Built(String),
}

impl Label {
    /// The words, for drawing them.
    pub fn text(&self) -> &str {
        match self {
            Self::Fixed(text) => text,
            Self::Built(text) => text,
        }
    }
}

impl From<&'static str> for Label {
    fn from(text: &'static str) -> Self {
        Self::Fixed(text)
    }
}

impl From<String> for Label {
    fn from(text: String) -> Self {
        Self::Built(text)
    }
}

impl From<&String> for Label {
    fn from(text: &String) -> Self {
        Self::Built(text.clone())
    }
}

impl From<Label> for String {
    fn from(label: Label) -> Self {
        match label {
            Label::Fixed(text) => text.to_owned(),
            Label::Built(text) => text,
        }
    }
}

/// What a labelled element is, readable from a hit test (`Picked::data`):
/// its role, and its label only when the code wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tag {
    pub role: Role,
    pub label: Option<&'static str>,
}

thread_local! {
    /// The role and flags of the element the last `agent_node` call named, so
    /// the chained `agent_disabled` / `agent_focused` can rewrite its test
    /// id: Rune cannot read a test id back. Right only when they follow that
    /// call directly; [`AgentNode::agent_node_with`] has no such condition.
    static LAST: Cell<Option<(Role, NodeFlags)>> = const { Cell::new(None) };
}

pub trait AgentNode: Sized {
    fn agent_node(self, role: Role, label: impl Into<Label>) -> Self {
        self.agent_node_with(role, label, NodeFlags::default())
    }

    fn agent_node_with(self, role: Role, label: impl Into<Label>, flags: NodeFlags) -> Self;

    /// Must directly follow
    /// [`AgentNode::agent_node`] in the chain.
    fn agent_disabled(self, disabled: bool) -> Self;

    /// Must directly
    /// follow [`AgentNode::agent_node`] in the chain.
    fn agent_focused(self, focused: bool) -> Self;
}

impl AgentNode for El {
    fn agent_node_with(self, role: Role, label: impl Into<Label>, flags: NodeFlags) -> Self {
        LAST.set(Some((role, flags)));
        let label = label.into();
        let named = Tag {
            role,
            label: match &label {
                Label::Fixed(text) => Some(text),
                Label::Built(_) => None,
            },
        };
        let el = self
            .test_id(flags.test_id(role))
            .label(String::from(label))
            .data(named);
        if flags.disabled {
            el.disabled(true)
        } else {
            el
        }
    }

    fn agent_disabled(self, disabled: bool) -> Self {
        let el = reflag(self, |flags| flags.and_disabled(disabled));
        if disabled { el.disabled(true) } else { el }
    }

    fn agent_focused(self, focused: bool) -> Self {
        reflag(self, |flags| flags.and_focused(focused))
    }
}

fn reflag(el: El, change: impl FnOnce(NodeFlags) -> NodeFlags) -> El {
    let Some((role, flags)) = LAST.get() else {
        return el;
    };
    let flags = change(flags);
    LAST.set(Some((role, flags)));
    el.test_id(flags.test_id(role))
}

impl AgentNode for crate::Control {
    fn agent_node_with(self, role: Role, label: impl Into<Label>, flags: NodeFlags) -> Self {
        let flags = flags.and_disabled(flags.disabled || self.enabled() == crate::Enabled::No);
        self.map(|el| el.agent_node_with(role, label, flags))
    }

    fn agent_disabled(self, disabled: bool) -> Self {
        self.map(|el| el.agent_disabled(disabled))
    }

    fn agent_focused(self, focused: bool) -> Self {
        self.map(|el| el.agent_focused(focused))
    }
}

/// `rect` is `[x, y, w, h]` in the canvas element's points. Mount it in the canvas element, after the
/// painted shape. With no handler of its own it takes no presses; the canvas
/// under it does.
pub fn paint_node(role: Role, label: impl Into<Label>, rect: [f32; 4], flags: NodeFlags) -> El {
    rune::el()
        .absolute(rect[0], rect[1])
        .size(rect[2], rect[3])
        .agent_node_with(role, label, flags)
}

#[cfg(test)]
mod tests {
    use rune::{Env, Runtime, col, el};

    use super::*;

    /// What a press at the middle of a 100 by 40 control labelled `label`
    /// would be counted as.
    fn pressed(label: impl Into<Label>) -> Tag {
        let mut runtime = Runtime::new(
            label.into(),
            |label: &Label, _| {
                col().size(100.0, 40.0).child(
                    el().size(100.0, 40.0)
                        .agent_node(Role::Button, label.clone()),
                )
            },
            (100.0, 40.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        *runtime
            .element_at(50.0, 20.0)
            .expect("the control is under the point")
            .data::<Tag>()
            .expect("a labelled control is tagged")
    }

    #[test]
    fn a_label_written_in_the_code_is_counted_by_name() {
        let tag = pressed("Add fixture");
        assert_eq!(tag.role, Role::Button);
        assert_eq!(tag.label, Some("Add fixture"));
    }

    #[test]
    fn a_label_built_at_run_time_is_counted_by_role_alone() {
        let venue = String::from("Halcyon Hall");
        assert_eq!(pressed(venue.clone()).label, None);
        assert_eq!(pressed(format!("Open {venue}")).label, None);
        assert_eq!(pressed(venue).role, Role::Button);
    }
}
