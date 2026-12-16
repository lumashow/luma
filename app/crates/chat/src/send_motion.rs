//! The prompt shows at once as a row of its own, so the reader sees the panel
//! heard them.

use std::collections::VecDeque;

use luma_lib::agent::UserPrompt;

pub const PEEK: f32 = 48.0;

pub struct Pending {
    pub id: String,
    pub prompt: UserPrompt,
}

impl Pending {
    pub fn said(&self) -> String {
        luma_lib::agent::said(&self.prompt.text, self.prompt.context.as_ref())
    }

    pub fn attached(&self) -> String {
        self.prompt
            .context
            .as_ref()
            .map(|context| luma_lib::agent::turn_context_labels(context).join("  ·  "))
            .unwrap_or_default()
    }
}

#[derive(Default)]
pub struct SendMotion {
    pub pending: VecDeque<Pending>,
    pub anchor: Option<String>,
    sequence: u64,
}

impl SendMotion {
    pub fn start(&mut self, prompt: UserPrompt) {
        self.sequence += 1;
        let id = format!("pending-send-{}", self.sequence);
        self.anchor = Some(id.clone());
        self.pending.push_back(Pending { id, prompt });
    }

    pub fn accept(&mut self, id: &str) {
        let Some(pending) = self.pending.pop_front() else {
            return;
        };
        if self.anchor.as_ref() == Some(&pending.id) {
            self.anchor = Some(id.to_string());
        }
    }

    pub fn clear(&mut self) {
        self.pending.clear();
        self.anchor = None;
    }
}

pub fn room(viewport: f32, turn_height: f32) -> f32 {
    (viewport - PEEK - turn_height).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(text: &str) -> UserPrompt {
        UserPrompt {
            text: text.into(),
            context: None,
            attachments: Vec::new(),
        }
    }

    #[test]
    fn reply_consumes_reserved_room_before_growing_the_scroll_range() {
        assert_eq!(room(800.0, 100.0), 652.0);
        assert_eq!(room(800.0, 500.0), 252.0);
        assert_eq!(room(800.0, 900.0), 0.0);
    }

    #[test]
    fn rapid_sends_keep_the_latest_anchor_when_earlier_prompts_arrive() {
        let mut state = SendMotion::default();
        state.start(prompt("first"));
        state.start(prompt("second"));
        state.accept("first-durable");
        assert_eq!(state.anchor.as_deref(), Some("pending-send-2"));
        state.accept("second-durable");
        assert_eq!(state.anchor.as_deref(), Some("second-durable"));
    }
}
