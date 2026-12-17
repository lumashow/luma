//! API inference remains in `model`; CLI engines own their
//! tool loop and return calls to the same Luma tool registry.

mod antigravity;
pub mod auth;
pub mod catalog;
pub(crate) mod claim;
mod claude;
mod claude_session;
mod codex;
pub mod install;
mod mcp_http;
pub mod plan_usage;
mod process;
pub mod providers;
pub(crate) mod state;

use super::{
    model::{ContentBlock, ToolSpec, Usage},
    tools::{ToolOutcome, ToolRegistry},
    transcript::Transcript,
    AgentError, Fault,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

pub(crate) fn known_window(model: &str) -> Option<u64> {
    claude::window(model).map(u64::from)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    Api,
    Codex,
    /// What a new thread runs on until someone picks: an API engine with no
    /// key would fail every first message, and a missing CLI says how to get
    /// it.
    #[default]
    Claude,
    Antigravity,
}

impl Engine {
    pub const CHOICES: &'static [(&'static str, &'static str)] = &[
        ("api", "API"),
        ("codex", "Codex subscription"),
        ("claude", "Claude Code subscription"),
        ("antigravity", "Antigravity subscription"),
    ];

    pub fn parse(value: &str) -> Result<Self, AgentError> {
        match value {
            "api" => Ok(Self::Api),
            "codex" => Ok(Self::Codex),
            "claude" => Ok(Self::Claude),
            "antigravity" => Ok(Self::Antigravity),
            _ => Err(AgentError::Invalid(format!(
                "unknown agent engine '{value}'"
            ))),
        }
    }

    pub fn configured(settings: &HashMap<String, String>) -> Result<Self, AgentError> {
        Self::parse(
            settings
                .get(crate::settings::key::AGENT_ENGINE)
                .map_or(Self::default().key(), String::as_str),
        )
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Api => "api",
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
        }
    }
}

#[derive(Clone)]
pub(super) struct Request {
    pub engine: Engine,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub system: String,
    /// The user message as [`context::message_blocks`] lowers it: what was
    /// typed, the attached files, then the `<editor-context>` block. Only
    /// text and image blocks occur. Kept apart so the typed text stays one
    /// block.
    ///
    /// [`context::message_blocks`]: crate::agent::context::message_blocks
    pub prompt: Vec<ContentBlock>,
    pub tools: Vec<ToolSpec>,
    pub cwd: std::path::PathBuf,
    pub resume: Option<state::NativeSession>,
}

pub(super) enum Event {
    Session {
        id: String,
        model: Option<String>,
    },
    Text(String),
    FinalAnswer(String),
    Reasoning(String),
    Tool {
        id: String,
        name: String,
        input: Value,
        reply: Value,
    },
    Usage(Usage),
    /// One model request finished, and this is what it read and wrote — the
    /// step the context gauge reads.
    Step(Usage),
    /// The engine fed these steering messages, by the ids the turn gave
    /// them, to its model. Earlier ones first.
    Steered(Vec<String>),
    Done,
}

pub(super) enum Session {
    Codex(codex::Session),
    Claude(claude::Session),
    Antigravity(antigravity::Session),
}

impl Session {
    pub async fn start(request: Request) -> Result<Self, AgentError> {
        if let Some(effort) = &request.effort {
            let service = match request.engine {
                Engine::Claude => catalog::Service::Claude,
                Engine::Codex => catalog::Service::Codex,
                Engine::Antigravity => catalog::Service::Antigravity,
                Engine::Api => {
                    return Err(AgentError::Invalid("API engine has no subprocess".into()))
                }
            };
            let models = catalog::cli_models(service, &request.cwd).await?;
            if !models
                .iter()
                .any(|model| model.matches(&request.model) && model.effort_levels.contains(effort))
            {
                return Err(AgentError::Invalid(format!(
                    "Effort {effort} is not supported by the selected model"
                )));
            }
        }
        match request.engine {
            Engine::Codex => codex::Session::start(request).await.map(Self::Codex),
            Engine::Claude => claude::Session::start(request).await.map(Self::Claude),
            Engine::Antigravity => antigravity::Session::start(request)
                .await
                .map(Self::Antigravity),
            Engine::Api => Err(AgentError::Invalid("API engine has no subprocess".into())),
        }
    }

    pub async fn next(&mut self) -> Result<Event, AgentError> {
        match self {
            Self::Codex(s) => s.next().await,
            Self::Claude(s) => s.next().await,
            Self::Antigravity(s) => s.next().await,
        }
    }

    pub fn request_usage(&self) -> (Option<Usage>, Option<u64>) {
        match self {
            Self::Codex(session) => (session.last_usage, session.context_window),
            Self::Claude(session) => (session.last_usage, session.context_window),
            Self::Antigravity(session) => (session.last_usage, session.context_window),
        }
    }

    pub fn usage_total(&self) -> Usage {
        match self {
            Self::Codex(s) => s.usage_total(),
            Self::Claude(_) | Self::Antigravity(_) => Usage::default(),
        }
    }

    pub fn steerer(&self) -> Steerer {
        match self {
            Self::Codex(session) => Steerer::Codex(session.steerer()),
            Self::Claude(session) => Steerer::Claude(session.steerer()),
            Self::Antigravity(session) => Steerer::Antigravity(session.steerer()),
        }
    }

    pub fn replier(&self) -> Replier {
        Replier(match self {
            Self::Codex(session) => Reply::Codex(session.input()),
            Self::Claude(session) => Reply::Claude(session.input()),
            Self::Antigravity(session) => Reply::Antigravity(session.replies()),
        })
    }
}

/// A writer of its
/// own, like [`Replier`], so a steer never waits on the session's read.
pub(super) enum Steerer {
    Codex(codex::Steerer),
    Claude(claude::Steerer),
    Antigravity(antigravity::Steerer),
}

impl Steerer {
    /// `tools_open`: whether one of the session's tool calls is still running.
    /// The session answers with [`Event::Steered`] naming `id` once its model
    /// has the message.
    /// `blocks` are the message's blocks, as [`Request::prompt`].
    pub async fn steer(
        &self,
        id: &str,
        blocks: &[ContentBlock],
        tools_open: bool,
    ) -> Result<(), AgentError> {
        match self {
            Self::Codex(steerer) => steerer.steer(id, blocks).await,
            Self::Claude(steerer) => steerer.steer(id, blocks, tools_open).await,
            Self::Antigravity(steerer) => {
                steerer.steer(id, blocks);
                Ok(())
            }
        }
    }
}

pub(super) struct Replier(Reply);

enum Reply {
    Codex(process::Input),
    Claude(process::Input),
    Antigravity(mcp_http::Replies),
}

impl Replier {
    pub async fn reply(&self, id: Value, outcome: ToolOutcome) -> Result<(), AgentError> {
        match &self.0 {
            Reply::Codex(input) => input.send(codex::reply_frame(id, outcome)).await,
            Reply::Claude(input) => input.send(claude::reply_frame(id, outcome)).await,
            Reply::Antigravity(replies) => replies.reply(&id, outcome),
        }
    }
}

/// What hydrating a fresh native session from the transcript produced, for an
/// engine whose checkpoint could not be literally resumed (a crash, a head
/// mismatch, a model change, or the first native run for this thread on this
/// machine — never an engine change: see [`state::ResumeMiss::EngineChanged`],
/// which the caller must refuse rather than route here).
pub(super) enum Hydration {
    Session(state::NativeSession),
    /// This engine has no hydration path — only Claude does, see
    /// `claude_session`. The caller falls back to `continuation()`, the one
    /// remaining reason it still exists.
    Unsupported,
}

/// `Err` means hydration was attempted and failed — a real problem (the
/// session file could not be built or written), not a missing capability.
/// The caller must fail the turn rather than silently fall back: a bad
/// hydration is a bug to see and fix, not a cost to eat quietly.
pub(super) fn hydrate_session(
    engine: Engine,
    transcript: &Transcript,
    turn_message_id: &str,
    registry: &ToolRegistry,
    storage: &crate::storage::StorageRoot,
    model: Option<&str>,
    cwd: &Path,
) -> Result<Hydration, AgentError> {
    match engine {
        Engine::Claude => {
            claude_session::hydrate(transcript, turn_message_id, registry, storage, model, cwd)
                .map(Hydration::Session)
        }
        Engine::Codex | Engine::Antigravity => Ok(Hydration::Unsupported),
        Engine::Api => unreachable!("API execution has no native session"),
    }
}

/// Every tool is marked read-only because the Claude CLI runs a call
/// alongside others only when it carries `readOnlyHint`. Luma already orders
/// what must not overlap: Python cells queue per thread, and subagents write
/// into their own drafts and merge only the clips they changed.
fn tool_definitions(tools: &[ToolSpec]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            serde_json::json!({
                "name":tool.name,
                "description":tool.description,
                "inputSchema":tool.schema,
                "annotations":{"readOnlyHint":true},
            })
        })
        .collect()
}

fn content(outcome: ToolOutcome) -> (Vec<ContentBlock>, bool) {
    match outcome {
        ToolOutcome::Text(s) => (vec![ContentBlock::Text(s)], false),
        ToolOutcome::Error(s) => (vec![ContentBlock::Text(s)], true),
        ToolOutcome::Content(blocks) => (blocks, false),
    }
}

fn protocol(message: impl Into<String>) -> AgentError {
    Fault::Protocol.because(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn emitted_subagent_definition_has_provider_compatible_object_schema() {
        use crate::agent::tools::{subagent::SubagentTool, ToolRegistry};
        let registry = ToolRegistry::new(vec![std::sync::Arc::new(SubagentTool)]);
        let definitions = tool_definitions(&registry.specs());
        let schema = &definitions[0]["inputSchema"];
        assert_eq!(definitions[0]["name"], "subagent");
        assert_eq!(
            definitions[0]["annotations"]["readOnlyHint"], true,
            "the Claude CLI runs parallel subagents only for read-only tools"
        );
        assert_eq!(
            schema["type"], "object",
            "actual MCP/native definition must have an object root: {schema}"
        );
        assert!(schema.get("anyOf").is_none() && schema.get("oneOf").is_none());
        assert_eq!(schema["additionalProperties"], false);
        for field in [
            "action",
            "description",
            "task",
            "childThreadId",
            "path",
            "offset",
        ] {
            assert!(
                schema["properties"][field].is_object(),
                "missing advertised field {field}"
            );
        }
    }

    #[test]
    fn hydrate_session_dispatches_claude_and_reports_codex_unsupported() {
        use crate::agent::tools::ToolRegistry;
        use crate::agent::transcript::{AgentChatMessage, Transcript};

        let _env = super::claude_session::tests::CLAUDE_CONFIG_DIR_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let scratch = tempfile::tempdir().unwrap();
        std::env::set_var("CLAUDE_CONFIG_DIR", scratch.path());
        let cwd = tempfile::tempdir().unwrap();
        let transcript = Transcript {
            messages: vec![
                AgentChatMessage::user("u1", "hello"),
                AgentChatMessage::user("u2", "and then?"),
            ],
        };
        let registry = ToolRegistry::new(vec![]);

        let claude = hydrate_session(
            Engine::Claude,
            &transcript,
            "u2",
            &registry,
            &crate::storage::StorageRoot::from_path(cwd.path().to_path_buf()),
            None,
            cwd.path(),
        )
        .expect("claude hydration should succeed");
        assert!(matches!(claude, Hydration::Session(_)));

        let codex = hydrate_session(
            Engine::Codex,
            &transcript,
            "u2",
            &registry,
            &crate::storage::StorageRoot::from_path(cwd.path().to_path_buf()),
            None,
            cwd.path(),
        )
        .expect("Codex being unsupported is not an error");
        assert!(matches!(codex, Hydration::Unsupported));

        std::env::remove_var("CLAUDE_CONFIG_DIR");
    }

    pub(super) fn request(engine: Engine, cwd: &std::path::Path) -> Request {
        Request {
            engine,
            model: None,
            effort: None,
            system: "Use the echo tool.".into(),
            prompt: vec!["Echo hi.".into()],
            tools: vec![ToolSpec {
                name: "echo".into(),
                description: "Echo input".into(),
                schema: serde_json::json!({"type":"object"}),
            }],
            cwd: cwd.into(),
            resume: None,
        }
    }
    #[tokio::test]
    #[ignore = "uses the selected locally authenticated CLI and subscription quota"]
    async fn live_cli_tool_round_trip() {
        let engine =
            Engine::parse(&std::env::var("LUMA_LIVE_ENGINE").unwrap_or_else(|_| "codex".into()))
                .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let mut request = request(engine, directory.path());
        request.prompt = vec!["Call echo with value hi, then reply DONE. Do nothing else.".into()];
        request.tools[0].schema = serde_json::json!({"type":"object","properties":{"value":{"type":"string"}},"required":["value"],"additionalProperties":false});
        let work = async {
            let mut resume = None;
            for turn_index in 0..2 {
                request.resume = resume.take();
                let mut session = Session::start(request.clone()).await.unwrap();
                let mut called = false;
                let mut text = String::new();
                loop {
                    match session.next().await.unwrap() {
                        Event::Tool {
                            name, input, reply, ..
                        } => {
                            assert_eq!(name, "echo");
                            assert_eq!(input["value"], "hi");
                            called = true;
                            session
                                .replier()
                                .reply(reply, ToolOutcome::Text("hi".into()))
                                .await
                                .unwrap();
                        }
                        Event::Session { id, .. } => {
                            resume = Some(state::NativeSession {
                                id,
                                usage: Usage::default(),
                            })
                        }
                        Event::Text(delta) => text.push_str(&delta),
                        Event::Done => {
                            resume.as_mut().expect("native session").usage = session.usage_total();
                            break;
                        }
                        _ => {}
                    }
                }
                assert!(
                    called,
                    "turn {turn_index}: CLI did not call the scoped tool; response: {text}"
                );
                assert!(text.contains("DONE"), "{text}");
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(90), work)
            .await
            .expect("CLI smoke timed out");
    }
}
