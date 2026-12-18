use std::collections::HashMap;

use luma_lib::agent::{EditorState, PerformView};

use crate::Luma;
use crate::workspace::Target;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatStatus {
    Working,
    Finished,
}

impl ChatStatus {
    pub fn max(self, other: Self) -> Self {
        if self == Self::Working || other == Self::Working {
            Self::Working
        } else {
            Self::Finished
        }
    }
}

#[derive(Default)]
pub struct AgentLinks {
    pub editor: Option<fn(&Luma, &Target) -> Option<EditorState>>,
    pub perform: Option<fn(&Luma, &Target) -> Option<PerformView>>,
    /// The conversation's status, on the page its latest turn was sent from.
    pub statuses: HashMap<Target, ChatStatus>,
}

impl Luma {
    pub fn chat_status(&self, target: &Target) -> Option<ChatStatus> {
        self.agent.statuses.get(target).copied()
    }

    pub fn venue_chat_status(&self, venue: &str) -> Option<ChatStatus> {
        self.agent
            .statuses
            .iter()
            .filter(|(target, _)| target.venue() == venue)
            .map(|(_, status)| *status)
            .reduce(ChatStatus::max)
    }
}
