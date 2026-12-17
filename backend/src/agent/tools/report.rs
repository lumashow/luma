//! Drafts a problem report for the person to send.
//!
//! A tool and not a verb of the Python API, because Python not starting is one
//! of the things worth reporting. It opens a dialog and can do no more: the
//! command that sends a report is not one an agent reaches.

use std::borrow::Cow;

use async_trait::async_trait;
use serde_json::{json, Value};

use super::{Tool, ToolContext, ToolOutcome};
use crate::events::Event;

pub const REPORT_TOOL_DESCRIPTION: &str = include_str!("../prompts/report-tool.md");

/// In characters: what a person reads through before they press Send.
const NOTE_MAX: usize = 2000;

pub struct ReportTool;

#[async_trait]
impl Tool for ReportTool {
    fn name(&self) -> &'static str {
        "report_problem"
    }

    fn description(&self) -> Cow<'static, str> {
        Cow::Borrowed(REPORT_TOOL_DESCRIPTION.trim_end())
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "note": {
                    "type": "string",
                    "description": "What the user was doing, what happened with the exact error text, and what they expected. Plain sentences in the user's voice and language.",
                },
            },
            "required": ["note"],
        })
    }

    async fn call(&self, ctx: &ToolContext<'_>, args: Value) -> Result<Value, String> {
        let note = args
            .get("note")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if note.is_empty() {
            return Err("`note` is empty: say what went wrong".into());
        }
        if note.chars().count() > NOTE_MAX {
            return Err(format!(
                "`note` is over {NOTE_MAX} characters: the user has to read it, and the log goes with it"
            ));
        }
        ctx.services()
            .events
            .emit(Event::ProblemDrafted(note.to_owned()));
        Ok(json!({ "drafted": true }))
    }

    fn stored_output(&self, _: &Value) -> ToolOutcome {
        ToolOutcome::Text(
            "The dialog opens with your text. Nothing is sent until the user presses Send, \
             and you will not hear whether they did."
                .into(),
        )
    }
}
