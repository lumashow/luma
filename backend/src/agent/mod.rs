//! # Interface
//!
//! Everything a host knows about the agent is on this page:
//!
//! 1. Build an [`AgentService`] from the shared [`AppServices`].
//! 2. [`AgentService::resolve_thread`] for the conversation the app opens on.
//!    It follows the person across the app: each turn's [`TurnContext`] says
//!    what that turn is about.
//! 3. [`AgentService::turn`] for a [`TurnStream`] — an ordered, typed stream of
//!    [`TurnEvent`]s. **Dropping the stream cancels the turn**, including any
//!    Python cell in flight; there is no `cancel` a caller could forget.
//! 4. [`transcript::apply`] to fold each event into a [`Transcript`]. Both
//!    hosts call that one reducer; neither writes another.
//!
//! Turn deltas deliberately do **not** go through [`crate::events::Events`].
//! That bus is a string-keyed, fire-and-forget, app-wide broadcast of
//! `serde_json::Value`; turn deltas are per-turn, ordered, high-rate and typed.
//!
//! # Implementation
//!
//! The loop lives here, next to the data it protects, rather than in a UI
//! crate: the turn ordering (`persist(user)` → prompt → `prepare_turn` →
//! `persist(assistant)` → `finalize_turn`) is a durability protocol enforced by
//! a database trigger, and it has to run headless — batch lighting runs and CI
//! have no window.

pub mod attachment;
pub(crate) mod context;
pub mod engine;
pub mod figures;
mod hand_edits;
pub mod model;
pub mod skills;
pub mod subagent;
pub mod tools;
pub mod transcript;
mod turn;

pub use attachment::Attachment;
pub use context::labels as turn_context_labels;
pub use context::of_message as turn_context_of;
pub use context::page_moved;
pub use context::said;
pub use context::{
    BarBeat, ClipSpan, Comment, CursorSpan, EditorClip, EditorCursor, EditorState, HandEdit,
    PerformView, TimePoint,
};
pub use transcript::{
    apply, to_model_messages, AgentChatMessage, AgentChatPart, Applied, RequestUsage, Role,
    ToolPart, ToolState, Transcript,
};

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures_util::future::BoxFuture;
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::dispatch::{AppServices, SharedServices};
use crate::models::agent_threads::{
    AgentThread, AgentThreadDetail, AgentThreadMessage, CreateAgentThreadInput,
};
use model::{ModelClient, ModelError, StopReason, Usage};

pub use crate::agent_execution::AgentKind;

/// One cacheable prompt for every conversation, independent of its context.
#[must_use]
pub fn system_prompt() -> &'static str {
    static PROMPT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PROMPT.get_or_init(|| {
        let prose = include_str!("prompts/luma.md");
        match skills::bundled().listing() {
            "" => prose.to_string(),
            listing => format!("{prose}\n\n{listing}"),
        }
    })
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SubjectKind {
    Track,
    Venue,
}

impl SubjectKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SubjectKind::Track => "track",
            SubjectKind::Venue => "venue",
        }
    }
}

/// Threads are almost never titled, so a row is named by what was said in it —
/// the first thing the reader asked and the last thing the agent answered,
/// each flattened to one line. Both come from the same read that fills the
/// list; a picker that pulled transcripts per row to name them would be N+1
/// against a list that exists to be typed at.
#[derive(Clone, Debug)]
pub struct ThreadEntry {
    pub thread: AgentThread,
    pub opening: Option<String>,
    pub latest: Option<String>,
}

impl ThreadEntry {
    #[must_use]
    pub fn headline(&self) -> String {
        self.opening
            .clone()
            .or_else(|| {
                self.thread
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|title| !title.is_empty())
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| "New chat".to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryHit {
    pub entry: usize,
    pub excerpt: String,
    /// Byte range of the match within `excerpt`.
    pub span: std::ops::Range<usize>,
}

/// The transcripts are held here rather than handed to the picker because the
/// picker needs two views of them — a one-line summary per row, and a grep —
/// and neither wants the parts JSON. One read fills both; the search is a pure
/// function over what was read, so typing never waits on the database.
#[derive(Clone, Debug, Default)]
pub struct History {
    entries: Vec<ThreadEntry>,
    /// Every spoken line of every entry, in `(entry, seq)` order.
    lines: Vec<(usize, String)>,
}

impl History {
    /// How many hits one conversation may contribute to a search. A thread
    /// that says the word on every turn would otherwise crowd every other
    /// thread off the list; six is enough to show it is *that* thread.
    pub const HITS_PER_ENTRY: usize = 6;

    /// The longest a summary or excerpt gets, in characters. Past this the row
    /// is truncated visually anyway, and a picker should not carry essays.
    const LINE_CHARS: usize = 200;

    fn build(threads: Vec<AgentThread>, messages: Vec<AgentThreadMessage>) -> Self {
        let mut entries: Vec<ThreadEntry> = threads
            .into_iter()
            .map(|thread| ThreadEntry {
                thread,
                opening: None,
                latest: None,
            })
            .collect();
        let index: std::collections::HashMap<String, usize> = entries
            .iter()
            .enumerate()
            .map(|(at, entry)| (entry.thread.id.clone(), at))
            .collect();
        let mut lines = Vec::new();
        for message in &messages {
            let Some(&at) = index.get(&message.thread_id) else {
                continue;
            };
            let Some(role) = Role::parse(&message.role) else {
                continue;
            };
            let Ok(parts) = AgentChatMessage::parse_parts(&message.parts) else {
                continue;
            };
            let text = context::words_of(&AgentChatMessage {
                id: message.id.clone(),
                role,
                parts,
            });
            let entry = &mut entries[at];
            match role {
                Role::User if entry.opening.is_none() => entry.opening = one_line(&text),
                Role::Assistant => {
                    if let Some(latest) = one_line(&text) {
                        entry.latest = Some(latest);
                    }
                }
                Role::User => {}
                // A session marker says nothing about the thread; the
                // summary is what was said in it.
                Role::Session => {}
            }
            lines.extend(
                text.lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(|line| (at, line.to_string())),
            );
        }
        Self { entries, lines }
    }

    #[must_use]
    pub fn entries(&self) -> &[ThreadEntry] {
        &self.entries
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Matching is per character, each folded to its first lowercase form, so
    /// the span lands on the original text rather than on a lowercased copy
    /// whose byte offsets need not line up.
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<HistoryHit> {
        let needle: Vec<char> = query.trim().chars().map(fold).collect();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        let mut counts = vec![0usize; self.entries.len()];
        for (entry, line) in &self.lines {
            if counts[*entry] >= Self::HITS_PER_ENTRY {
                continue;
            }
            let chars: Vec<char> = line.chars().collect();
            let Some(start) = chars
                .windows(needle.len())
                .position(|window| window.iter().map(|&c| fold(c)).eq(needle.iter().copied()))
            else {
                continue;
            };
            counts[*entry] += 1;
            hits.push(excerpt(*entry, &chars, start..start + needle.len()));
        }
        hits.sort_by_key(|hit| hit.entry);
        hits
    }
}

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn one_line(text: &str) -> Option<String> {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.is_empty() {
        return None;
    }
    let mut out: String = joined.chars().take(History::LINE_CHARS).collect();
    if out.chars().count() < joined.chars().count() {
        out.push('…');
    }
    Some(out)
}

/// Window `line` around `matched` (char indices) so a hit on a long line still
/// shows its match, and translate the span to byte offsets in the window.
fn excerpt(entry: usize, line: &[char], matched: std::ops::Range<usize>) -> HistoryHit {
    const LEAD: usize = 40;
    let from = if line.len() <= History::LINE_CHARS {
        0
    } else {
        matched.start.saturating_sub(LEAD)
    };
    let to = line.len().min(from + History::LINE_CHARS);
    let mut text = String::new();
    if from > 0 {
        text.push('…');
    }
    let byte_at = |index: usize| -> usize {
        text.len()
            + line[from..index]
                .iter()
                .map(|c| c.len_utf8())
                .sum::<usize>()
    };
    let start = byte_at(matched.start);
    let end = byte_at(matched.end.min(to));
    text.extend(&line[from..to]);
    if to < line.len() {
        text.push('…');
    }
    HistoryHit {
        entry,
        excerpt: text,
        span: start..end,
    }
}

/// What a turn is about: the page it was sent from, carried by its
/// [`TurnContext`]. A conversation has no scope of its own — only a thread
/// pinned to one subject (an MCP session's, a subagent's) has a route, and
/// its turns fall back to that.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadScope {
    pub agent_kind: AgentKind,
    pub subject_kind: SubjectKind,
    pub subject_id: String,
    pub venue_id: Option<String>,
    pub score_id: Option<String>,
}

impl TryFrom<&AgentThread> for ThreadScope {
    type Error = AgentError;

    fn try_from(thread: &AgentThread) -> Result<Self, Self::Error> {
        use crate::models::agent_threads::ThreadRoute;
        match thread.route().map_err(AgentError::Invalid)? {
            ThreadRoute::Unbound => Err(AgentError::Invalid("no editor context is open".into())),
            ThreadRoute::Venue { venue_id } => Ok(Self::venue(venue_id)),
            ThreadRoute::Perform { venue_id } => Ok(Self::perform(venue_id)),
            ThreadRoute::Track {
                track_id,
                venue_id,
                score_id,
            } => Ok(Self::track(track_id, venue_id, score_id)),
        }
    }
}

impl ThreadScope {
    #[must_use]
    pub fn track(
        subject_id: impl Into<String>,
        venue_id: impl Into<String>,
        score_id: impl Into<String>,
    ) -> Self {
        Self {
            agent_kind: AgentKind::TrackCopilot,
            subject_kind: SubjectKind::Track,
            subject_id: subject_id.into(),
            venue_id: Some(venue_id.into()),
            score_id: Some(score_id.into()),
        }
    }

    /// `venue_id` repeats the subject, so every scope names its venue in the
    /// same field.
    #[must_use]
    pub fn venue(venue_id: impl Into<String>) -> Self {
        let venue_id = venue_id.into();
        Self {
            agent_kind: AgentKind::VenueRig,
            subject_kind: SubjectKind::Venue,
            subject_id: venue_id.clone(),
            venue_id: Some(venue_id),
            score_id: None,
        }
    }

    /// The venue's Perform set: the same subject as the room, a different
    /// document.
    #[must_use]
    pub fn perform(venue_id: impl Into<String>) -> Self {
        Self {
            agent_kind: AgentKind::PerformSet,
            ..Self::venue(venue_id)
        }
    }
}

/// A page of the app: where the person was when they wrote, and what
/// `luma.views` shows them.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Page {
    /// Arrange's track list. Stored in turn contexts as `{"kind": "songs"}`,
    /// so the name stays.
    Songs,
    /// One track's score, in its tab on Arrange.
    #[serde(rename_all = "camelCase")]
    Score {
        track_id: String,
        score_id: String,
    },
    Rig,
    Live,
}

impl Page {
    /// The page as the context block names it.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Songs => "Arrange, the track list".into(),
            Self::Score { score_id, .. } => format!("Arrange, score {score_id}"),
            Self::Rig => "Rig".into(),
            Self::Live => "Live".into(),
        }
    }
}

/// `None` explicitly means nothing is open.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TurnContext {
    pub scope: Option<ThreadScope>,
    /// The page the message was sent from. Absent from rows written before
    /// messages carried it.
    #[serde(default)]
    pub page: Option<Page>,
    /// Absent from rows written before
    /// messages carried it.
    #[serde(default)]
    pub editor: Option<EditorState>,
    #[serde(default)]
    pub perform: Option<PerformView>,
    #[serde(default)]
    pub comments: Vec<Comment>,
    /// Arrange's tabs on the venue in scope, in the order they are shown:
    /// [`Page::Songs`] for the track list's, a score for a track's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tabs: Vec<Page>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct UserPrompt {
    pub text: String,
    #[serde(default)]
    pub context: Option<TurnContext>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
}

impl From<String> for UserPrompt {
    fn from(text: String) -> Self {
        Self {
            text,
            context: None,
            attachments: Vec::new(),
        }
    }
}

impl From<&str> for UserPrompt {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum ToolResult {
    /// The value the tool persisted. Not necessarily what the model sees — see
    /// [`tools::Tool::stored_output`].
    Output {
        value: Value,
    },
    Failed {
        message: String,
    },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum TurnOutcome {
    Completed,
    /// The stream was dropped. Emitted only on the durable side — a dropped
    /// stream by definition has no reader left.
    Cancelled,
    Failed {
        message: String,
    },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
#[non_exhaustive]
pub enum TurnEvent {
    MessageStarted {
        id: String,
        role: Role,
    },
    StepStarted,
    TextDelta {
        text: String,
    },
    ReasoningDelta {
        text: String,
    },
    /// Provider-confirmed final answer, retained separately from streamed progress.
    FinalAnswer {
        text: String,
    },
    /// Emitted once the call's arguments are complete, not when the provider
    /// opened the block — a half-parsed argument object is of no use to a host.
    ToolCallStarted {
        call_id: String,
        name: String,
        input: Value,
    },
    ToolCallEnded {
        call_id: String,
        output: ToolResult,
    },
    /// The three facts a context-usage readout needs about the request that
    /// just returned, carried together because they are only true together: a
    /// token count means nothing without the window it was spent against, and
    /// the window comes from the model this particular step used.
    StepEnded {
        stop_reason: StopReason,
        usage: Usage,
        /// The actual provider model ID, including dynamically discovered models.
        model: String,
        #[serde(default)]
        context_window: Option<u64>,
        /// Wall time from request to last frame. The provider does not report
        /// it; the loop measures it.
        duration_ms: u64,
    },
    /// Live subagent state — one [`subagent::SubagentSnapshot`], as JSON. Never
    /// persisted: a
    /// milestone is UI state, not transcript.
    Subagent {
        snapshot: Value,
    },
    /// One event of a subagent's turn, forwarded as it happens so a host can
    /// show the child's thread live. Never persisted: the child writes its own
    /// rows, and the parent's reducer drops this on sight.
    Child {
        thread_id: String,
        event: Box<TurnEvent>,
    },
    /// A running `python` call started (`waiting`) or stopped waiting for
    /// Python: the host's setup, which takes minutes on a first launch, or its
    /// kernel starting. Never persisted: like a subagent milestone it is live
    /// state, and the reducer drops it on sight.
    PythonSetupWait {
        call_id: String,
        waiting: bool,
    },
    /// The score moved; the editor should re-read it.
    DocumentChanged,
    /// Ephemeral editor state the host may honour or ignore.
    PreviewSelection {
        expression: Option<String>,
    },
    /// A steering message reached the model: the open assistant row closes,
    /// `text` becomes the user row `user_id`, and `next_id` opens as the
    /// assistant row that answers it. Emitted at the point the engine took
    /// the message, so the transcript shows it where the model saw it.
    Steered {
        user_id: String,
        text: String,
        next_id: String,
    },
    /// What the editor showed when the user row `id` was sent, as its stored
    /// row carries it: the model reads it from the fold, and a host shows
    /// what was attached.
    ContextAttached {
        id: String,
        context: Box<TurnContext>,
    },
    /// The files the person added to the user row `id`, as its stored row
    /// carries them.
    FilesAttached {
        id: String,
        attachments: Vec<Attachment>,
    },
    /// The assistant row is closed and durable.
    MessageEnded {
        id: String,
        stop_reason: StopReason,
        usage: Usage,
        /// Wall time from the row opening to its closing, tool runs included.
        /// Stamped onto the row (`workedMs`) so a reopened thread can say how
        /// long the turn worked.
        #[serde(default)]
        worked_ms: u64,
    },
    /// The turn failed, and the assistant row `id` now ends with `reason`,
    /// durably: a thread reopened later still says why it stopped. Sent just
    /// before a failed [`TurnEvent::TurnEnded`], and only when the reason
    /// could be written to the thread.
    MessageFailed {
        id: String,
        reason: String,
    },
    TurnEnded {
        outcome: TurnOutcome,
    },
}

/// The ways an agent's turn fails that its message alone would say. Each has
/// a fixed name ([`Fault::name`]), which is what usage data holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    SignedOut,
    NotInstalled,
    /// The installed CLI is too old for what Luma asks of it.
    Outdated,
    /// The CLI is there, and the system would not start it.
    NotStarted,
    /// The CLI ended before it answered.
    Exited,
    TimedOut,
    /// The plan's limit is used up.
    UsageLimit,
    /// The account has no way to pay.
    Billing,
    ContextFull,
    Overloaded,
    /// The provider refused for a reason with no name of its own here.
    Provider,
    /// The CLI said something Luma does not understand.
    Protocol,
    /// The thread was begun on another engine.
    EngineChanged,
    /// Another turn of this thread is running.
    Busy,
    OutputLimit,
    Declined,
    EmptyReply,
}

impl Fault {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::SignedOut => "signed_out",
            Self::NotInstalled => "not_installed",
            Self::Outdated => "outdated",
            Self::NotStarted => "not_started",
            Self::Exited => "exited",
            Self::TimedOut => "timed_out",
            Self::UsageLimit => "usage_limit",
            Self::Billing => "billing",
            Self::ContextFull => "context_full",
            Self::Overloaded => "overloaded",
            Self::Provider => "provider",
            Self::Protocol => "protocol",
            Self::EngineChanged => "engine_changed",
            Self::Busy => "busy",
            Self::OutputLimit => "output_limit",
            Self::Declined => "declined",
            Self::EmptyReply => "empty_reply",
        }
    }

    /// The error this fault is, said as `message`.
    pub(crate) fn because(self, message: impl Into<String>) -> AgentError {
        AgentError::Failed {
            fault: self,
            message: message.into(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AgentError {
    /// What was asked for cannot be done as asked.
    #[error("{0}")]
    Invalid(String),
    /// The agent or its engine did not do its part. `message` is for the
    /// person; `fault` is the fixed name of what happened.
    #[error("{message}")]
    Failed { fault: Fault, message: String },
    #[error("{0}")]
    Storage(String),
    #[error(transparent)]
    Model(#[from] ModelError),
    /// The transcript moved under us: another writer appended while this turn
    /// was running. Never rebased implicitly.
    #[error("transcript head moved; reload before continuing")]
    HeadMoved,
}

impl AgentError {
    /// The failure by a fixed name, for [`crate::usage`]: the kind of thing
    /// that went wrong, with none of its text.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            AgentError::Invalid(_) => "invalid",
            AgentError::Failed { fault, .. } => fault.name(),
            AgentError::Storage(_) => "storage",
            AgentError::HeadMoved => "head_moved",
            AgentError::Model(ModelError::NotConfigured(..)) => "no_api_key",
            AgentError::Model(ModelError::NoAddress(_)) => "no_endpoint_address",
            AgentError::Model(ModelError::NoModel(_)) => "no_model",
            AgentError::Model(ModelError::Unknown(_)) => "unknown_model",
            AgentError::Model(ModelError::Unroutable(_)) => "unroutable_model",
            AgentError::Model(ModelError::BatchOnly(_)) => "batch_only_model",
            AgentError::Model(ModelError::Transport { .. }) => "transport",
            AgentError::Model(ModelError::Protocol { .. }) => "malformed_stream",
            AgentError::Model(ModelError::Status { status, .. }) => match status {
                401 | 403 => "provider_auth",
                429 => "provider_rate_limit",
                400..=499 => "provider_rejected",
                _ => "provider_error",
            },
        }
    }

    /// The one line a reader is told when a turn fails. A provider's failure
    /// is reworded from its status and body ([`ModelError::reason`]); the
    /// other variants are sentences already, kept to one line.
    #[must_use]
    pub fn reason(&self) -> String {
        match self {
            AgentError::Model(error) => error.reason(),
            other => model::one_line(&other.to_string()),
        }
    }
}

impl From<AgentError> for crate::error::CommandError {
    fn from(error: AgentError) -> Self {
        match error {
            AgentError::Invalid(message) | AgentError::Failed { message, .. } => {
                crate::error::CommandError::Invalid(message)
            }
            other => crate::error::CommandError::Internal(other.to_string()),
        }
    }
}

/// Cheap to clone, and `'static`: a turn outlives the call that started it, so
/// it cannot borrow the caller's `&AppServices`.
#[derive(Clone)]
pub struct AgentService {
    services: SharedServices,
    model_name: Option<String>,
    /// Overrides provider selection. Set by tests and by a host that wants a
    /// scripted model; `None` uses the thread's selection and resolves the key
    /// from the environment or the settings table.
    client: Option<Arc<dyn ModelClient>>,
    /// Overrides the tool set. `None` builds it from the thread's agent kind,
    /// which is also how a subagent gets a surface identical to its parent's.
    tools: Option<tools::ToolRegistry>,
}

impl AgentService {
    #[must_use]
    pub fn new(services: SharedServices) -> Self {
        Self {
            services,
            model_name: None,
            client: None,
            tools: None,
        }
    }

    #[must_use]
    pub fn with_model(mut self, client: Arc<dyn ModelClient>) -> Self {
        self.client = Some(client);
        self
    }

    /// The one seam a
    /// subagent (and a test) needs; the surface is still built once, so a
    /// child's tool names cannot drift from its parent's.
    #[must_use]
    pub fn with_tools(mut self, tools: tools::ToolRegistry) -> Self {
        self.tools = Some(tools);
        self
    }

    /// Override the model for this host without changing saved preferences.
    #[must_use]
    pub fn with_model_name(mut self, model: String) -> Self {
        self.model_name = Some(model);
        self
    }

    pub(crate) fn services(&self) -> &AppServices {
        &self.services
    }

    pub async fn set_thread_engine(
        &self,
        thread_id: &str,
        engine: engine::Engine,
    ) -> Result<AgentThread, AgentError> {
        let mut settings =
            crate::database::local::settings::get_all_settings(&self.services.db().0)
                .await
                .map_err(AgentError::Storage)?;
        settings.remove(crate::settings::key::AGENT_SELECTION);
        settings.insert(
            crate::settings::key::AGENT_ENGINE.into(),
            engine.key().into(),
        );
        self.set_thread_selection(
            thread_id,
            engine::catalog::Selection::configured(&settings)?,
        )
        .await
    }

    pub async fn preferred_selection(
        &self,
    ) -> Result<Option<engine::catalog::Selection>, AgentError> {
        let settings = crate::database::local::settings::get_all_settings(&self.services.db().0)
            .await
            .map_err(AgentError::Storage)?;
        if settings.contains_key(crate::settings::key::AGENT_SELECTION) {
            engine::catalog::Selection::configured(&settings).map(Some)
        } else {
            Ok(None)
        }
    }

    /// `service`'s models. A provider's list is read fresh every call — the
    /// picker asks each time it opens — and saved for [`Self::cached_models`].
    pub async fn models(
        &self,
        service: engine::catalog::Service,
    ) -> Result<Vec<engine::catalog::ModelChoice>, AgentError> {
        if let Some(provider) = service.provider() {
            let settings = self.settings().await?;
            let Some((endpoint, cache)) = self.listed(provider, &settings)? else {
                return Ok(Vec::new());
            };
            let models = engine::catalog::refresh_listed(&endpoint, &cache).await?;
            return Ok(engine::catalog::with_default(
                provider,
                models,
                provider.default_model(&settings),
            ));
        }
        let read = engine::catalog::cli_models(service, self.services.storage().path()).await;
        let Some(cache) = self.cli_cache(service) else {
            return read;
        };
        match read {
            Ok(models) => {
                // A copy that cannot be saved costs the next launch its
                // instant rows, not this read its list.
                if let Err(error) = engine::catalog::save_choices(&cache, &models).await {
                    log::warn!(
                        "[models] could not save the {} list: {error}",
                        service.label()
                    );
                }
                Ok(models)
            }
            // A CLI that is slow or broken today still ran these yesterday. A
            // missing login or CLI is not papered over: its models cannot run.
            Err(error)
                if !engine::auth::signed_out(&error.to_string())
                    && !engine::install::not_installed(&error.to_string()) =>
            {
                engine::catalog::saved_choices(&cache).await.ok_or(error)
            }
            Err(error) => Err(error),
        }
    }

    /// Where a CLI service's model list is saved between launches, so the
    /// picker has rows before the CLI has started.
    fn cli_cache(&self, service: engine::catalog::Service) -> Option<std::path::PathBuf> {
        let name = match service {
            engine::catalog::Service::Claude => "claude-cli",
            engine::catalog::Service::Codex => "codex-cli",
            engine::catalog::Service::Antigravity => "antigravity-cli",
            engine::catalog::Service::OpenRouter
            | engine::catalog::Service::Vercel
            | engine::catalog::Service::Custom => return None,
        };
        Some(self.services.storage().model_catalog_path(name))
    }

    pub async fn install(&self, service: engine::catalog::Service) -> Result<(), AgentError> {
        engine::install::install(service, self.services.storage().path()).await
    }

    /// Why a message to `service` could not be answered, to say before it is
    /// sent ([`engine::providers::unready`]). Nothing, for a person who never
    /// picked an agent and has another signed in: their first message runs on
    /// that one.
    pub async fn unready(&self, service: engine::catalog::Service) -> Option<AgentError> {
        let cwd = self.services.storage().path();
        let unready = engine::providers::unready(service, cwd).await?;
        let picked = self
            .settings()
            .await
            .is_ok_and(|settings| crate::settings::agent_picked(&settings));
        (picked
            || engine::providers::signed_in_instead(service, cwd)
                .await
                .is_none())
        .then_some(unready)
    }

    /// Run `service`'s own sign-in, for a turn that failed because its CLI
    /// has no login ([`engine::auth::signed_out`]). The CLI opens the browser;
    /// this returns once the login is saved.
    pub async fn sign_in(&self, service: engine::catalog::Service) -> Result<(), AgentError> {
        engine::auth::sign_in(service, self.services.storage().path()).await
    }

    pub async fn providers(&self) -> Vec<engine::providers::Provider> {
        let cwd = self.services.storage().path();
        futures_util::future::join_all(
            engine::providers::services().map(|service| engine::providers::read(service, cwd)),
        )
        .await
    }

    pub async fn plan_usage(
        &self,
        service: engine::catalog::Service,
    ) -> Result<Option<engine::plan_usage::PlanUsage>, AgentError> {
        engine::plan_usage::read(service, self.services.storage().path()).await
    }

    pub async fn cached_models(
        &self,
        service: engine::catalog::Service,
    ) -> Option<Vec<engine::catalog::ModelChoice>> {
        if let Some(cache) = self.cli_cache(service) {
            return engine::catalog::saved_choices(&cache).await;
        }
        let provider = service.provider()?;
        let settings = self.settings().await.ok()?;
        let (_, cache) = self.listed(provider, &settings).ok()??;
        let models = engine::catalog::cached_listed(provider, &cache).await?;
        Some(engine::catalog::with_default(
            provider,
            models,
            provider.default_model(&settings),
        ))
    }

    /// Where `provider` answers and where its list is saved; `None` for an
    /// endpoint nobody has given an address, which lists nothing.
    fn listed(
        &self,
        provider: model::Provider,
        settings: &HashMap<String, String>,
    ) -> Result<Option<(model::Endpoint, std::path::PathBuf)>, AgentError> {
        match model::Endpoint::configured(provider, settings) {
            Ok(endpoint) => {
                let cache = self
                    .services
                    .storage()
                    .model_catalog_path(&endpoint.catalog_name());
                Ok(Some((endpoint, cache)))
            }
            Err(ModelError::NoAddress(_)) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn settings(&self) -> Result<HashMap<String, String>, AgentError> {
        crate::database::local::settings::get_all_settings(&self.services.db().0)
            .await
            .map_err(AgentError::Storage)
    }

    /// Test the API service new conversations use, as saved: its address,
    /// key and model. A list it returns is saved, so the picker shows the
    /// same models.
    pub async fn test_connection(&self) -> model::connection::Report {
        let settings = match self.settings().await {
            Ok(settings) => settings,
            Err(error) => {
                return model::connection::Report::Failed {
                    reason: error.reason(),
                }
            }
        };
        let provider = model::Provider::configured(&settings);
        let (endpoint, cache) = match self.listed(provider, &settings) {
            Ok(Some(listed)) => listed,
            Ok(None) => {
                return model::connection::Report::Failed {
                    reason: ModelError::NoAddress(provider.as_str()).reason(),
                }
            }
            Err(error) => {
                return model::connection::Report::Failed {
                    reason: error.reason(),
                }
            }
        };
        let model = provider.default_model(&settings);
        let report = model::connection::probe(&endpoint, model.as_deref()).await;
        if let model::connection::Report::Ready {
            models: Some(models),
            ..
        } = &report
        {
            if let Err(error) = model::remote::write_cache(&cache, models).await {
                log::warn!(
                    "[models] could not save {}'s list: {error}",
                    provider.label()
                );
            }
        }
        report
    }

    pub async fn set_thread_selection(
        &self,
        thread_id: &str,
        selection: engine::catalog::Selection,
    ) -> Result<AgentThread, AgentError> {
        let value = crate::dispatch::dispatch(
            &self.services,
            "agent_thread_set_model",
            &serde_json::json!({"threadId":thread_id,"selection":selection}),
        )
        .await
        .map_err(|error| AgentError::Storage(error.to_string()))?;
        serde_json::from_value(value).map_err(|error| AgentError::Storage(error.to_string()))
    }

    /// Every conversation the person has had, newest first. There is one
    /// conversation at a time across the whole app, so the picker lists them
    /// all, whatever page each was begun on.
    pub async fn history(&self) -> Result<History, AgentError> {
        let pool = &self.services.db().0;
        let principal = self.principal().await?;
        let threads = self.list_threads(&principal).await?;
        let messages =
            crate::database::local::agent_threads::list_history_messages(pool, &principal)
                .await
                .map_err(AgentError::Storage)?;
        Ok(History::build(threads, messages))
    }

    /// The history picker's open path, and the reason it exists: [`Self::resolve_thread`]
    /// answers "the newest conversation", so routing a picked row through it
    /// would land the reader in whichever conversation happens to be newest —
    /// not the one they clicked. An id is the only unambiguous name a
    /// conversation has.
    pub async fn open_thread(&self, thread_id: &str) -> Result<AgentThreadDetail, AgentError> {
        let principal = self.principal().await?;
        crate::database::local::agent_threads::get_thread(
            &self.services.db().0,
            thread_id,
            &principal,
        )
        .await
        .map_err(AgentError::Storage)
    }

    /// A conversation about nothing in particular: each turn says what it is
    /// about in its [`TurnContext`]. Distinct from [`Self::resolve_thread`]
    /// for the same reason [`Self::open_thread`] is: "start a new chat" is a
    /// statement, not a lookup, and a resolve would hand back the existing
    /// one whenever there was one — which is precisely the button not working.
    pub async fn new_thread(&self) -> Result<AgentThreadDetail, AgentError> {
        let principal = self.principal().await?;
        let created = crate::database::local::agent_threads::create_thread(
            &self.services.db().0,
            CreateAgentThreadInput {
                request_id: uuid::Uuid::new_v4().to_string(),
                agent_kind: "unbound".into(),
                ..Default::default()
            },
            &principal,
        )
        .await
        .map_err(AgentError::Storage)?;
        Ok(AgentThreadDetail {
            thread: created,
            messages: Vec::new(),
        })
    }

    /// The conversation the app opens on: the last one used, or a new one.
    pub async fn resolve_thread(&self) -> Result<AgentThreadDetail, AgentError> {
        let principal = self.principal().await?;
        match self.list_threads(&principal).await?.first() {
            Some(thread) => self.open_thread(&thread.id).await,
            None => self.new_thread().await,
        }
    }

    /// Top-level conversations only: a subagent's thread is reached from its
    /// parent's transcript.
    async fn list_threads(&self, principal: &str) -> Result<Vec<AgentThread>, AgentError> {
        crate::database::local::agent_threads::list_threads(
            &self.services.db().0,
            None,
            None,
            None,
            principal,
        )
        .await
        .map_err(AgentError::Storage)
    }

    /// Run one turn. The returned stream *is* the turn: nothing happens until
    /// it is polled, and dropping it cancels everything in flight.
    #[must_use]
    pub fn turn(&self, thread_id: &str, prompt: UserPrompt) -> TurnStream {
        self.run(thread_id, Some(prompt))
    }

    /// Continue the thread's unfinished turn (see [`Transcript::unfinished`])
    /// from what it persisted. Only ever on the reader's request: it spends
    /// money. An API engine asks the model again with the saved rows; a CLI
    /// engine resumes its native session with a short continuation prompt.
    #[must_use]
    pub fn resume(&self, thread_id: &str) -> TurnStream {
        self.run(thread_id, None)
    }

    fn run(&self, thread_id: &str, prompt: Option<UserPrompt>) -> TurnStream {
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let (steer_tx, steer_rx) = mpsc::unbounded_channel();
        let run = turn::run(
            self.clone(),
            thread_id.to_string(),
            prompt,
            events_tx,
            steer_rx,
        );
        TurnStream {
            events: events_rx,
            run: Some(Box::pin(run)),
            steer: steer_tx,
        }
    }

    /// Record that the reader stopped the thread's turn, so the chat does not
    /// offer to resume it. Call after dropping the turn's stream: this waits
    /// for the turn to let go of the thread, then closes its last row as
    /// aborted and gives any call without a result an interrupted error.
    /// Answers the transcript as it now stands.
    pub async fn record_stop(&self, thread_id: &str) -> Result<Transcript, AgentError> {
        turn::record_stop(self, thread_id).await
    }

    /// Read, bound and keep one attachment for a message not yet sent. Its
    /// bytes are kept on this machine only until its message is sent; then an
    /// image's PNG syncs with the chat, and the file it came from does not
    /// ([`attachment`]).
    pub async fn attach(&self, source: attachment::Source) -> Result<Attachment, AgentError> {
        let prepared = tokio::task::spawn_blocking(move || source.prepare())
            .await
            .map_err(|error| AgentError::Storage(error.to_string()))?
            .map_err(AgentError::Invalid)?;
        let owner = self.principal().await?;
        let storage = self.services.storage().clone();
        tokio::task::spawn_blocking(move || {
            Ok(match prepared {
                attachment::Prepared::Text { name, text } => Attachment::Text { name, text },
                attachment::Prepared::Document { name, pdf } => Attachment::Document {
                    name,
                    sha: attachment::keep(&storage, &pdf)?,
                    bytes: pdf.len() as u64,
                },
                attachment::Prepared::Image {
                    name,
                    png,
                    width,
                    height,
                    original,
                } => Attachment::Image {
                    name,
                    path: figures::path(&owner, &figures::cache(&storage, &png)?),
                    width,
                    height,
                    original: original
                        .map(|file| attachment::keep(&storage, &file))
                        .transpose()?,
                },
            })
        })
        .await
        .map_err(|error| AgentError::Storage(error.to_string()))?
        .map_err(AgentError::Storage)
    }

    /// Whether this device has the file behind `attachment`.
    pub async fn has_attached(&self, attachment: Attachment) -> bool {
        let storage = self.services.storage().clone();
        tokio::task::spawn_blocking(move || attachment.file(&storage).is_some())
            .await
            .unwrap_or(false)
    }

    pub async fn figure(&self, path: &str) -> Result<Vec<u8>, AgentError> {
        figures::load(self.services.storage(), self.services.state_pool(), path)
            .await
            .map_err(AgentError::Storage)
    }

    pub(crate) async fn principal(&self) -> Result<String, AgentError> {
        self.services
            .require_session()
            .await
            .map_err(|error| AgentError::Storage(error.to_string()))
    }
}

/// A running turn holds its thread's lease, in whichever process runs it, for
/// as long as it writes the thread's open row. A thread whose lease is held is
/// skipped: its row belongs to a live turn — the app's, while a second process
/// opens the same library — and closing it would fork that turn's transcript.
/// Holding the lease while closing keeps a turn from starting on the row.
pub(crate) async fn recover_open_rows(
    services: &AppServices,
    principal: &str,
) -> Result<(), String> {
    let pool = &services.db().0;
    for thread_id in
        crate::database::local::agent_threads::open_message_threads(pool, principal).await?
    {
        let Ok(_lease) = engine::state::RunLease::acquire(
            services.storage().path(),
            &thread_id,
            Some(principal),
        ) else {
            continue;
        };
        crate::database::local::agent_threads::recover_open_message(pool, &thread_id, principal)
            .await?;
    }
    Ok(())
}

/// Dropping it cancels the turn.
///
/// The turn's work is driven by whoever polls the stream — there is no detached
/// task — so cancellation is Rust's ordinary "drop the future" and needs no
/// abort token, no registry, and no cleanup the caller could skip.
pub struct TurnStream {
    events: mpsc::UnboundedReceiver<TurnEvent>,
    run: Option<BoxFuture<'static, ()>>,
    steer: mpsc::UnboundedSender<UserPrompt>,
}

impl TurnStream {
    /// A handle that can steer this turn from elsewhere — what the seam
    /// adapter keeps once it has moved the stream into a task.
    #[must_use]
    pub fn steering(&self) -> TurnSteer {
        TurnSteer(self.steer.clone())
    }

    /// Redirect the turn in flight. It reaches the model at the engine's next
    /// step — after the running tool results for the API, through the CLI's
    /// own mid-turn input for Claude and Codex — and a
    /// [`TurnEvent::Steered`] marks where.
    pub fn steer(&self, message: impl Into<UserPrompt>) {
        let _ = self.steer.send(message.into());
    }
}

/// Sending to a finished turn is
/// a no-op, not an error: the turn ending first is a race, not a mistake.
#[derive(Clone)]
pub struct TurnSteer(mpsc::UnboundedSender<UserPrompt>);

impl TurnSteer {
    /// A handle, and the end its messages arrive at — for a host that stands
    /// in for a turn, as a test of the host does.
    #[must_use]
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<UserPrompt>) {
        let (steer, steered) = mpsc::unbounded_channel();
        (Self(steer), steered)
    }

    pub fn send(&self, message: impl Into<UserPrompt>) {
        let _ = self.0.send(message.into());
    }
}

impl Stream for TurnStream {
    type Item = TurnEvent;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<TurnEvent>> {
        let this = self.get_mut();
        loop {
            match this.events.poll_recv(cx) {
                Poll::Ready(Some(event)) => return Poll::Ready(Some(event)),
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => {}
            }
            let Some(run) = this.run.as_mut() else {
                return Poll::Pending;
            };
            if run.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            // Dropping the finished future closes the event channel, so the
            // next `poll_recv` drains the tail and then ends the stream.
            this.run = None;
        }
    }
}

#[cfg(test)]
mod tests;
