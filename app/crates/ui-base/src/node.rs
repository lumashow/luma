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

thread_local! {
    /// The role and flags of the element the last `agent_node` call named, so
    /// the chained `agent_disabled` / `agent_focused` can rewrite its test
    /// id: Rune cannot read a test id back. Right only when they follow that
    /// call directly; [`AgentNode::agent_node_with`] has no such condition.
    static LAST: Cell<Option<(Role, NodeFlags)>> = const { Cell::new(None) };
}

pub trait AgentNode: Sized {
    fn agent_node(self, role: Role, label: impl Into<String>) -> Self {
        self.agent_node_with(role, label, NodeFlags::default())
    }

    fn agent_node_with(self, role: Role, label: impl Into<String>, flags: NodeFlags) -> Self;

    /// Must directly follow
    /// [`AgentNode::agent_node`] in the chain.
    fn agent_disabled(self, disabled: bool) -> Self;

    /// Must directly
    /// follow [`AgentNode::agent_node`] in the chain.
    fn agent_focused(self, focused: bool) -> Self;
}

impl AgentNode for El {
    fn agent_node_with(self, role: Role, label: impl Into<String>, flags: NodeFlags) -> Self {
        LAST.set(Some((role, flags)));
        let el = self.test_id(flags.test_id(role)).label(label);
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
    fn agent_node_with(self, role: Role, label: impl Into<String>, flags: NodeFlags) -> Self {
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
pub fn paint_node(role: Role, label: impl Into<String>, rect: [f32; 4], flags: NodeFlags) -> El {
    rune::el()
        .absolute(rect[0], rect[1])
        .size(rect[2], rect[3])
        .agent_node_with(role, label, flags)
}
