//! ```text
//! persist(user) → model step → commit → tool results → commit → … → close
//! ```
//!
//! Every engine reaches one commit point per step: the step's usage goes into
//! the transcript, the open assistant row is saved to the thread's local open
//! record, and a CLI engine's native session is checkpointed at that row. The
//! synced row is written once, when the row closes, because sync stores and
//! ships every version of a row. A quit mid-turn therefore loses at most the
//! step in flight: the next launch writes the open record to its synced row,
//! and [`Transcript::unfinished`] reads the rest back. Steering joins at the
//! engine's next step and is placed with [`TurnEvent::Steered`].
//!
//! A turn that fails once its prompt is durable closes the row it was writing
//! with the reason on it ([`TurnEvent::MessageFailed`]), so the thread says
//! why it stopped after a restart and still reads as unfinished.
//!
//! A turn is about what its prompt's [`super::TurnContext`] names, not about
//! the thread: one conversation follows the person across the app, and a
//! steer sent from another page moves the turn there.
//!
//! The editor is told its document moved by comparing a stamp across the
//! turn: the score's `updated_at`, or the Perform set's rows' (see
//! [`Document::stamp`]), which is exactly what a save touches and nothing else
//! does.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use futures_util::{future::BoxFuture, stream::FuturesUnordered, StreamExt};
use serde_json::Value;
use tokio::sync::mpsc;

use super::context;
use super::engine::{self, Engine};
use super::model::{
    self, CacheRetention, ContentBlock, ModelClient, ModelEvent, ModelId, ModelMessage,
    ModelRequest, ReasoningLevel, StopReason, Usage,
};
use super::tools::{self, ToolContext, ToolProgress, ToolRegistry};
use super::transcript::{self, Applied, Transcript};
use super::{
    AgentChatMessage, AgentError, AgentService, Fault, Role, ToolResult, TurnEvent, TurnOutcome,
    UserPrompt,
};
use crate::database::local::agent_threads as db;
use crate::models::agent_threads::{
    AgentThread, AgentThreadAppendOutcome, AgentThreadUsage, AppendAgentThreadMessagesInput,
    NewAgentThreadMessage, ThreadRoute,
};

/// Output ceiling for one model step. Generous: the ceiling exists to bound a
/// runaway, not to shape a response.
pub(super) const MAX_TOKENS: u32 = 32_000;

const CONTINUE_PROMPT: &str = "Luma stopped while you were working on the last request, and has restarted. Tool calls that had not returned were interrupted and did not complete. Check what was done, then continue the task.";

pub(super) async fn run(
    service: AgentService,
    thread_id: String,
    prompt: Option<UserPrompt>,
    events: mpsc::UnboundedSender<TurnEvent>,
    steer: mpsc::UnboundedReceiver<UserPrompt>,
) {
    // A turn is somebody's: with nobody signed in there is no thread to run.
    let principal = match service.principal().await {
        Ok(principal) => principal,
        Err(error) => {
            let _ = events.send(TurnEvent::TurnEnded {
                outcome: TurnOutcome::Failed {
                    message: error.to_string(),
                },
            });
            return;
        }
    };
    let mut turn = Turn {
        service,
        thread_id,
        events,
        steer,
        unsent: VecDeque::new(),
        transcript: Transcript::default(),
        head: None,
        principal,
        spend: AgentThreadUsage::default(),
        native_session: None,
        claim: None,
        actual_model: None,
        document: None,
        page: None,
    };
    let outcome = match turn.drive(prompt).await {
        Ok(()) => TurnOutcome::Completed,
        Err(error) => {
            log::warn!("[agent] thread {} turn failed: {error}", turn.thread_id);
            TurnOutcome::Failed {
                message: error.reason(),
            }
        }
    };
    turn.remember_score().await;
    // Cloud cleanup runs independently when Claim drops. Only local execution
    // determines the result consumed by the parent and its merge.
    drop(turn.claim.take());
    turn.emit(TurnEvent::TurnEnded { outcome });
}

struct Turn {
    service: AgentService,
    thread_id: String,
    events: mpsc::UnboundedSender<TurnEvent>,
    steer: mpsc::UnboundedReceiver<UserPrompt>,
    /// Steers a CLI engine was handed but never confirmed before its run
    /// ended: the next row answers them.
    unsent: VecDeque<UserPrompt>,
    transcript: Transcript,
    /// The durable transcript tip this turn has observed. Every append is a
    /// compare-and-swap against it.
    head: Option<String>,
    principal: String,
    /// This thread's running cost, seeded from what is already recorded and
    /// written back at every row boundary. Cumulative rather than per-turn
    /// because the ledger holds one row per thread — see
    /// [`AgentThreadUsage`] — and a turn that only knew its own tokens would
    /// erase the ones spent before it.
    ///
    /// `subagents` stays whatever was stored: a child of an in-app turn is a
    /// thread of its own, so it accounts for itself and its revisions already
    /// carry its id back to the same score.
    spend: AgentThreadUsage,
    native_session: Option<engine::state::NativeSession>,
    claim: Option<engine::claim::Claim>,
    actual_model: Option<String>,
    /// What this thread edits that a tab shows, and the stamp this turn last
    /// saw on it. A moved stamp is what tells the tab to re-read.
    document: Option<(Document, String)>,
    /// The page the person last wrote from, so the next message can say they
    /// moved.
    page: Option<super::Page>,
}

#[derive(Clone, PartialEq)]
enum Document {
    Score { score_id: String, venue_id: String },
    PerformSet(String),
    Venue(String),
}

impl Document {
    fn of(thread: &AgentThread) -> Result<Option<Self>, AgentError> {
        Ok(match thread.route().map_err(AgentError::Invalid)? {
            ThreadRoute::Track {
                score_id, venue_id, ..
            } => Some(Self::Score {
                score_id: score_id.to_owned(),
                venue_id: venue_id.to_owned(),
            }),
            ThreadRoute::Perform { venue_id } => Some(Self::PerformSet(venue_id.to_owned())),
            ThreadRoute::Venue { venue_id } => Some(Self::Venue(venue_id.to_owned())),
            ThreadRoute::Unbound => None,
        })
    }

    /// What moves when — and only when — something is saved: the score row's
    /// `updated_at` (`save_score` touches it only on a change), the Perform
    /// set's rows, or the venue's room, graph, patch, groups and lasers.
    async fn stamp(&self, pool: &sqlx::SqlitePool) -> Result<String, AgentError> {
        match self {
            Self::Score { score_id, venue_id } => {
                let score: String =
                    sqlx::query_scalar("SELECT updated_at FROM scores WHERE id = ?")
                        .bind(score_id)
                        .fetch_optional(pool)
                        .await
                        .map_err(|error| AgentError::Storage(error.to_string()))?
                        .unwrap_or_default();
                let venue = venue_stamp(pool, venue_id).await?;
                Ok(format!("{score}\n{venue}"))
            }
            Self::PerformSet(venue_id) => {
                let perform: String = sqlx::query_scalar(
                    "SELECT (SELECT count(*) || ' ' || coalesce(max(updated_at), '')
                             FROM perform_patterns WHERE venue_id = ?1)
                         || ' ' || coalesce(
                             (SELECT updated_at FROM perform_layouts WHERE venue_id = ?1), '')",
                )
                .bind(venue_id)
                .fetch_optional(pool)
                .await
                .map_err(|error| AgentError::Storage(error.to_string()))?
                .unwrap_or_default();
                let venue = venue_stamp(pool, venue_id).await?;
                Ok(format!("{perform}\n{venue}"))
            }
            Self::Venue(venue_id) => venue_stamp(pool, venue_id).await,
        }
    }
}

/// Values rather than `updated_at`: several venue tables lack sub-second
/// update triggers, so comparing row contents catches edits within the same
/// second without false positives across venues.
async fn venue_stamp(pool: &sqlx::SqlitePool, venue_id: &str) -> Result<String, AgentError> {
    sqlx::query_scalar(
        "SELECT coalesce((SELECT name || '|' || coalesce(environment, '') || '|' || coalesce(haze, '')
                          FROM venues WHERE id = ?1), '')
         || char(10) || coalesce((SELECT group_concat(
             id || '|' || kind || '|' || coalesce(catalog_ref, '') || '|' || coalesce(label, '')
             || '|' || coalesce(parent_id, '') || '|' || coalesce(my_socket, '')
             || '|' || coalesce(their_socket, '') || '|' || coalesce(roll, ''), ',')
             FROM (SELECT * FROM venue_nodes WHERE venue_id = ?1 ORDER BY id)), '')
         || char(10) || coalesce((SELECT group_concat(node_id || '|' || key || '|' || value, ',')
             FROM (SELECT * FROM venue_node_params WHERE venue_id = ?1 ORDER BY node_id, key)), '')
         || char(10) || coalesce((SELECT group_concat(
             node_id || '|' || my_socket || '|' || target_node || '|' || target_socket, ',')
             FROM (SELECT * FROM venue_constraints WHERE venue_id = ?1 ORDER BY node_id, my_socket)), '')
         || char(10) || coalesce((SELECT group_concat(
             id || '|' || universe || '|' || address || '|' || mode_name
             || '|' || coalesce(label, '') || '|' || address_pinned, ',')
             FROM (SELECT * FROM fixtures WHERE venue_id = ?1 ORDER BY id)), '')
         || char(10) || coalesce((SELECT group_concat(
             id || '|' || name || '|' || coalesce(axis_lr, '') || '|' || coalesce(axis_fb, '')
             || '|' || coalesce(axis_ab, '') || '|' || coalesce(movement_config, '')
             || '|' || display_order, ',')
             FROM (SELECT * FROM fixture_groups WHERE venue_id = ?1 ORDER BY id)), '')
         || char(10) || coalesce((SELECT group_concat(
             group_id || '|' || fixture_id || '|' || coalesce(head_index, '') || '|' || display_order, ',')
             FROM (SELECT * FROM fixture_group_members WHERE venue_id = ?1
                   ORDER BY group_id, fixture_id, head_index)), '')
         || char(10) || coalesce((SELECT group_concat(fixture_id || '|' || points, ',')
             FROM (SELECT * FROM laser_limits WHERE venue_id = ?1 ORDER BY fixture_id)), '')",
    )
    .bind(venue_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| AgentError::Storage(error.to_string()))
    .map(Option::unwrap_or_default)
}

/// What a turn resolves once and every assistant row in it then reuses. Only
/// the turn message varies across rows, and it varies per prompt, so it stays
/// an argument rather than joining this.
struct TurnSetup<'a> {
    execution: &'a Execution,
    lease: &'a engine::state::RunLease,
    resume: Option<engine::state::NativeSession>,
    system: String,
    registry: &'a ToolRegistry,
    /// The draft this thread writes into, for a subagent thread. Resolved
    /// once, from the thread, and handed to every tool call: a child's Python
    /// namespace and its score writes then address the same draft, and no tool
    /// is in a position to disagree about which.
    draft_id: Option<&'a str>,
    /// Resolved once per turn rather than once per step: every step of a turn
    /// writes into the same prefix, and re-reading the environment mid-turn
    /// could change the TTL under a cache that is already warm.
    cache_retention: CacheRetention,
}

/// Counts how a turn ended when it goes out of scope. Stop drops the turn's
/// future where it stands, so one dropped with no ending was stopped.
struct CountedTurn {
    usage: crate::usage::Usage,
    engine: &'static str,
    about: &'static str,
    started: std::time::Instant,
    ended: Option<Result<(), (&'static str, crate::usage::failure::Failure)>>,
}

impl Drop for CountedTurn {
    fn drop(&mut self) {
        use crate::usage::Event;
        let took = self.started.elapsed();
        self.usage.record(match self.ended.take() {
            Some(Ok(())) => Event::agent_turn_finished(self.engine, self.about, took),
            Some(Err((reason, failure))) => {
                Event::agent_turn_failed(self.engine, self.about, reason, &failure)
            }
            None => Event::agent_turn_stopped(self.engine, self.about, took),
        });
    }
}

impl Turn {
    /// Fold the event into the transcript, then hand it to the host. The two
    /// stay in lockstep because rehydration reads the same transcript.
    fn emit(&mut self, event: TurnEvent) -> Applied {
        let applied = transcript::apply(&mut self.transcript, &event);
        let _ = self.events.send(event);
        applied
    }

    /// [`Self::take_turn`], counted for [`crate::usage`]: that a message was
    /// sent, on which engine and about what part of the app, and how the turn
    /// ended. Never what was asked or answered.
    async fn drive(&mut self, prompt: Option<UserPrompt>) -> Result<(), AgentError> {
        let usage = self.service.services().usage().clone();
        let pool = &self.service.services().db().0;
        // A prompt is about what its context names; one without a context,
        // or a resume, is about what the thread's last one named.
        let thread = context::execution_thread(pool, &self.thread_id, &self.principal)
            .await
            .ok();
        let engine = thread
            .as_ref()
            .and_then(|thread| Engine::parse(&thread.engine).ok())
            .map_or("unknown", Engine::key);
        let about = match prompt.as_ref().and_then(|prompt| prompt.context.as_ref()) {
            Some(context) => about(context.scope.as_ref().map(|scope| scope.agent_kind)),
            None => match thread.as_ref().map(super::ThreadScope::try_from) {
                Some(Ok(scope)) => about(Some(scope.agent_kind)),
                Some(Err(_)) => about(None),
                None => "unknown",
            },
        };
        let subagent = thread.is_some_and(|thread| thread.parent_thread_id.is_some());
        if prompt.is_some() {
            usage.record(crate::usage::Event::agent_message_sent(
                engine, about, subagent,
            ));
        }
        let mut counted = CountedTurn {
            usage,
            engine,
            about,
            started: std::time::Instant::now(),
            ended: None,
        };
        let turned = self.take_turn(prompt).await;
        counted.ended = Some(turned.as_ref().copied().map_err(|error| {
            let failure = crate::usage::failure::Failure::read(&error.to_string());
            (error.kind(), failure)
        }));
        turned
    }

    /// `None` resumes the thread's unfinished turn instead of asking anew.
    async fn take_turn(&mut self, prompt: Option<UserPrompt>) -> Result<(), AgentError> {
        let pool = self.service.services().db().0.clone();
        let lease = engine::state::RunLease::acquire(
            self.service.services().storage().path(),
            &self.thread_id,
            Some(&self.principal),
        )?;

        let detail = db::get_thread(&pool, &self.thread_id, &self.principal)
            .await
            .map_err(AgentError::Storage)?;
        self.claim = engine::claim::Claim::acquire(
            &self.service.services,
            &self.thread_id,
            Some(&self.principal),
        )
        .await?;
        self.spend = db::thread_usage(&pool, &self.thread_id)
            .await
            .map_err(AgentError::Storage)?
            .unwrap_or_default();
        self.spend.thread_id.clone_from(&self.thread_id);
        self.transcript = Transcript::from_rows(&detail.messages).map_err(AgentError::Invalid)?;
        self.head = self.transcript.head_message_id();
        self.page = context::last_page(&self.transcript.messages);
        let resume_head = self.head.clone();
        // Resuming continues the open assistant row, when there is one, and
        // attributes its tools to the prompt that row answers.
        let mut resume_row = None;
        let prompt = match prompt {
            Some(prompt) => {
                let prompt = self.placed(prompt);
                Some(self.with_hand_edits(prompt).await)
            }
            None => None,
        };
        let turn_message_id = match &prompt {
            Some(prompt) => self.append_user(prompt).await?,
            None => self.prepare_resume(&mut resume_row).await?,
        };
        // From here the thread holds the prompt, so a failure has a row to
        // be written on. One before this point reaches the host alone.
        let answered = self
            .answer(
                &lease,
                detail,
                turn_message_id,
                resume_row,
                resume_head,
                prompt.is_some(),
            )
            .await;
        if let Err(error) = &answered {
            self.record_failure(error).await;
        }
        answered
    }

    /// Everything after the prompt is durable: resolve what runs the turn,
    /// then write assistant rows until nothing is left to answer.
    async fn answer(
        &mut self,
        lease: &engine::state::RunLease,
        mut detail: crate::models::agent_threads::AgentThreadDetail,
        mut turn_message_id: String,
        mut resume_row: Option<String>,
        resume_head: Option<String>,
        prompted: bool,
    ) -> Result<(), AgentError> {
        let pool = self.service.services().db().0.clone();
        if prompted {
            self.signed_in_fallback().await?;
        }
        detail.thread = super::context::execution_thread(&pool, &self.thread_id, &self.principal)
            .await
            .map_err(AgentError::Invalid)?;
        let authored = matches!(
            detail.thread.route().map_err(AgentError::Invalid)?,
            ThreadRoute::Track { .. }
        );
        // The same for every turn, so the provider's prompt cache holds. What
        // the editor shows travels with each user message instead.
        let system = super::system_prompt().to_string();

        let registry = self
            .service
            .tools
            .clone()
            .unwrap_or_else(|| tools::registry_for_context(self.service.services().storage()));
        // Only a subagent thread works on a draft; a root thread edits live.
        let draft_id = match (authored, detail.thread.score_id.as_deref()) {
            (true, Some(score_id)) if detail.thread.parent_thread_id.is_some() => {
                let mut connection = pool
                    .acquire()
                    .await
                    .map_err(|error| AgentError::Storage(error.to_string()))?;
                crate::services::drafts::of_thread(&mut connection, &self.thread_id, score_id)
                    .await
                    .map_err(AgentError::Storage)?
            }
            _ => None,
        };
        self.follow(&detail.thread).await?;
        let execution = self.resolve_execution(&detail.thread).await?;
        let resume = match &execution {
            Execution::External { engine, model, .. } => {
                match lease.resume(*engine, model, resume_head.as_deref())? {
                    Ok(session) => Some(session),
                    // Luma does not convert a conversation between
                    // providers: a checkpoint left by a different engine is
                    // a configuration problem to surface, not a cue to
                    // hydrate a translation of it.
                    Err(engine::state::ResumeMiss::EngineChanged(was)) => {
                        return Err(Fault::EngineChanged.because(format!(
                            "thread {} was checkpointed for the {} engine and cannot resume under {}",
                            self.thread_id,
                            was.key(),
                            engine.key()
                        )));
                    }
                    // A brand-new thread always misses this way (no
                    // checkpoint yet) and that costs nothing — a plain first
                    // prompt is already the cheapest thing continuation()
                    // could produce. Only a thread with prior history is
                    // worth hydrating a session for.
                    Err(_miss) if resume_head.is_none() => None,
                    Err(miss) => {
                        log::warn!(
                            "[agent] thread {} native resume missed ({miss}); hydrating a session from the transcript",
                            self.thread_id
                        );
                        // A real hydration failure is not a cue to fall back
                        // to continuation() quietly — `?` fails the turn.
                        // A resumed turn hydrates everything: it sends no
                        // new message of its own.
                        let cut = if prompted {
                            turn_message_id.as_str()
                        } else {
                            ""
                        };
                        match engine::hydrate_session(
                            *engine,
                            &self.transcript,
                            cut,
                            &registry,
                            self.service.services().storage(),
                            model.as_deref(),
                            lease.directory(),
                        )? {
                            engine::Hydration::Session(session) => Some(session),
                            // The one remaining reason continuation() still
                            // exists: an engine with no hydration path yet.
                            engine::Hydration::Unsupported => None,
                        }
                    }
                }
            }
            Execution::Api { .. } => None,
        };
        let mut setup = TurnSetup {
            execution: &execution,
            lease,
            resume,
            system,
            registry: &registry,
            draft_id: draft_id.as_deref(),
            cache_retention: CacheRetention::from_env(),
        };

        // The thread's actor is restamped per turn, not per thread: the model
        // is chosen per turn, and this is the only point that knows which one
        // is about to answer. Every revision the turn writes reads it back off
        // the thread and keeps its own copy. After the first durable append, so
        // that a thread the caller may not write to fails as it always did.
        db::set_thread_actor(
            &pool,
            &self.thread_id,
            setup.execution.model(),
            &self.principal,
        )
        .await
        .map_err(AgentError::Storage)?;

        let mut resuming = !prompted;
        loop {
            self.spend.turns += 1;
            let opened = std::time::Instant::now();
            let (stop_reason, usage, assistant_id) = self
                .assistant_row(&setup, &turn_message_id, resume_row.take(), resuming)
                .await?;
            resuming = false;
            self.close_row(&setup, &assistant_id, stop_reason, usage, opened.elapsed())
                .await?;
            // An engine that ends its run having said nothing has not
            // answered: the row is closed as it stands and the turn fails.
            if !self.row(&assistant_id)?.answered() {
                return Err(silent(stop_reason));
            }
            if let Some(session) = self.native_session.take() {
                setup.resume = Some(session);
            }

            // A steer that arrived after the row's last step, or one a CLI
            // engine never took (placed when it arrived): the next row
            // answers it.
            let next = match self.unsent.pop_front() {
                Some(prompt) => Some(prompt),
                None => self.steer.try_recv().ok().map(|prompt| self.placed(prompt)),
            };
            match next {
                Some(prompt) => {
                    let prompt = self.with_hand_edits(prompt).await;
                    turn_message_id = self.append_user(&prompt).await?;
                }
                None => return Ok(()),
            }
        }
    }

    /// A first message from someone who never picked an agent runs on a
    /// subscription agent that is signed in, when the thread's own is not:
    /// the default is Claude, and a person with only Codex would otherwise
    /// fail every message until they found the picker. The thread switches
    /// before anything has answered, and the choice is saved as the
    /// person's pick, as if made in the model picker.
    async fn signed_in_fallback(&self) -> Result<(), AgentError> {
        if self.service.client.is_some()
            || self
                .transcript
                .messages
                .iter()
                .any(|message| message.role == Role::Assistant)
        {
            return Ok(());
        }
        let pool = &self.service.services().db().0;
        let settings = crate::database::local::settings::get_all_settings(pool)
            .await
            .map_err(AgentError::Storage)?;
        if crate::settings::agent_picked(&settings) {
            return Ok(());
        }
        let thread = db::get_thread_row(pool, &self.thread_id, &self.principal)
            .await
            .map_err(AgentError::Storage)?;
        // A subagent runs on what its parent runs on.
        if thread.parent_thread_id.is_some() {
            return Ok(());
        }
        let current = engine::catalog::Selection::from_thread(&thread)?.service;
        let cwd = self.service.services().storage().path();
        let Some(service) = engine::providers::signed_in_instead(current, cwd).await else {
            return Ok(());
        };
        log::info!(
            "[agent] thread {} runs on {} in place of {}, which is not signed in",
            self.thread_id,
            service.label(),
            current.label()
        );
        self.service
            .set_thread_selection(
                &self.thread_id,
                engine::catalog::Selection {
                    service,
                    model: None,
                    effort: None,
                },
            )
            .await?;
        Ok(())
    }

    /// Ready a resume: the thread must have an unfinished turn, and any call
    /// that never returned gets its interrupted result, durably, so the rows
    /// are a valid provider transcript again. Answers the prompt the turn
    /// answers; `open_row` is set to the assistant row to continue, if any.
    async fn prepare_resume(
        &mut self,
        open_row: &mut Option<String>,
    ) -> Result<String, AgentError> {
        if !self.transcript.unfinished() {
            return Err(AgentError::Invalid(
                "this conversation has no unfinished turn to resume".into(),
            ));
        }
        if let Some(row) = self.transcript.interrupt_open_calls() {
            let id = self.transcript.messages[row].id.clone();
            self.commit_row(&id, false).await?;
        }
        if let Some(last) = self
            .transcript
            .messages
            .last()
            .filter(|message| message.role == Role::Assistant)
        {
            *open_row = Some(last.id.clone());
        }
        self.transcript
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::User)
            .map(|message| message.id.clone())
            .ok_or_else(|| AgentError::Invalid("the unfinished turn has no prompt".into()))
    }

    /// Write why the turn failed onto the thread: on the assistant row the
    /// failure cut off, or on a row of its own when nothing was written yet.
    /// The row is closed, so the reason syncs and outlives a restart. The
    /// host hears of it only once it is durable; a reason that could not be
    /// written still reaches the host in [`TurnEvent::TurnEnded`].
    async fn record_failure(&mut self, error: &AgentError) {
        // Another writer has the thread: its rows are not this turn's to
        // extend.
        if matches!(error, AgentError::HeadMoved) {
            return;
        }
        if !unanswered(&self.transcript, self.head.as_deref()) {
            return;
        }
        let id = match self.transcript.messages.last() {
            Some(last) if last.role == Role::Assistant => last.id.clone(),
            _ => {
                let id = uuid::Uuid::new_v4().to_string();
                self.emit(TurnEvent::MessageStarted {
                    id: id.clone(),
                    role: Role::Assistant,
                });
                id
            }
        };
        let failed = TurnEvent::MessageFailed {
            id: id.clone(),
            reason: error.reason(),
        };
        transcript::apply(&mut self.transcript, &failed);
        match self.commit_row(&id, true).await {
            Ok(()) => {
                let _ = self.events.send(failed);
            }
            Err(unwritten) => log::warn!(
                "[agent] thread {} could not record why its turn failed: {unwritten}",
                self.thread_id
            ),
        }
    }

    /// Make `row_id` in the database say what it says in the transcript: in
    /// the thread's open record while the row is still being written, in its
    /// synced row once `closed`. An empty row is not worth a row and waits
    /// for its first part.
    async fn commit_row(&mut self, row_id: &str, closed: bool) -> Result<(), AgentError> {
        let row = self.row(row_id)?;
        if row.parts.is_empty() {
            return Ok(());
        }
        let pool = &self.service.services().db().0;
        let open = db::OpenMessage {
            parent_message_id: self.head.clone(),
            message: NewAgentThreadMessage {
                id: Some(row.id.clone()),
                role: row.role.as_str().to_string(),
                parts: row.parts_json(),
            },
        };
        if !closed {
            return db::save_open_message(pool, &self.thread_id, &open, &self.principal)
                .await
                .map_err(AgentError::Storage);
        }
        // A resumed row is already the head, so the head is this row either way.
        if db::close_message(pool, &self.thread_id, open, &self.principal)
            .await
            .map_err(AgentError::Storage)?
        {
            self.head = Some(row.id);
            Ok(())
        } else {
            Err(AgentError::HeadMoved)
        }
    }

    /// The commit point every step reaches: the row is saved, the native
    /// session is checkpointed at the head the row makes, and the thread's
    /// running cost says what was spent to get here. `closed` writes the
    /// synced row — see [`Self::commit_row`].
    async fn commit(
        &mut self,
        setup: &TurnSetup<'_>,
        row_id: &str,
        closed: bool,
    ) -> Result<(), AgentError> {
        self.commit_row(row_id, closed).await?;
        if let (Execution::External { engine, model, .. }, Some(session)) =
            (setup.execution, &self.native_session)
        {
            // The head a launch will read once the open row is recovered.
            let head = if self.row(row_id)?.parts.is_empty() {
                self.head.clone()
            } else {
                Some(row_id.to_owned())
            };
            if let Some(head) = head {
                setup
                    .lease
                    .checkpoint(*engine, model.clone(), head, session.clone())?;
            }
        }
        // After the row, so a recorded price never describes work the
        // transcript does not have.
        db::record_thread_usage(&self.service.services().db().0, &self.spend)
            .await
            .map_err(AgentError::Storage)
    }

    /// Close the open row, record `prompt` as the user row `user_id`, and open
    /// the row that answers it. Where this is called is where the model took
    /// the steer.
    async fn steer_into(
        &mut self,
        setup: &TurnSetup<'_>,
        row: &mut String,
        turn_message_id: &mut String,
        user_id: String,
        prompt: UserPrompt,
    ) -> Result<(), AgentError> {
        self.commit(setup, row, true).await?;
        let next_id = uuid::Uuid::new_v4().to_string();
        self.emit(TurnEvent::Steered {
            user_id: user_id.clone(),
            text: prompt.text.clone(),
            next_id: next_id.clone(),
        });
        self.record_user(&user_id, &prompt).await?;
        *row = next_id;
        *turn_message_id = user_id;
        Ok(())
    }

    /// Tokens and wall time only. Nothing here prices them: the loop is told
    /// token counts by the provider and would have to guess at dollars from a
    /// rate card kept in the tree, which is a second source of truth that rots
    /// silently. A harness that is *told* the price fills `cost_usd` in.
    fn charge(&mut self, model: &str, usage: Usage, elapsed: std::time::Duration) {
        let count = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        self.spend.model = Some(model.to_string());
        self.spend.input_tokens += count(usage.input_tokens);
        self.spend.output_tokens += count(usage.output_tokens);
        self.spend.cache_creation_tokens += count(usage.cache_creation_input_tokens);
        self.spend.cache_read_tokens += count(usage.cache_read_input_tokens);
        self.spend.duration_ms += i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX);
    }

    /// One assistant row: as many model steps as the model asks for, with tool
    /// calls run between them. Returns the last step's stop reason and usage,
    /// and the row that step wrote — a steer moves the turn to a new row.
    ///
    /// `open_row` continues a row a stopped turn left open; `resuming` says
    /// the turn continues rather than answers a new prompt.
    async fn assistant_row(
        &mut self,
        setup: &TurnSetup<'_>,
        turn_message_id: &str,
        open_row: Option<String>,
        resuming: bool,
    ) -> Result<(StopReason, Usage, String), AgentError> {
        let mut assistant_id = match open_row {
            Some(id) => id,
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                self.emit(TurnEvent::MessageStarted {
                    id: id.clone(),
                    role: Role::Assistant,
                });
                id
            }
        };
        let mut turn_message_id = turn_message_id.to_owned();

        if let Execution::External {
            engine,
            model,
            effort,
        } = setup.execution
        {
            let result = self
                .external_row(
                    setup,
                    &mut assistant_id,
                    &mut turn_message_id,
                    (*engine, model.clone(), effort.clone()),
                    resuming,
                )
                .await?;
            return Ok((StopReason::EndTurn, result, assistant_id));
        }
        let Execution::Api {
            client,
            model,
            reasoning,
        } = setup.execution
        else {
            unreachable!()
        };
        loop {
            self.emit(TurnEvent::StepStarted);
            let request = ModelRequest {
                model: *model,
                system: vec![setup.system.clone()],
                messages: self.model_messages(setup.registry),
                tools: setup.registry.specs(),
                reasoning: *reasoning,
                max_tokens: MAX_TOKENS,
                cache_retention: setup.cache_retention,
            };
            let started = std::time::Instant::now();
            let (stop_reason, usage, calls) = self.stream_step(&**client, request).await?;
            self.charge(setup.execution.model(), usage, started.elapsed());
            self.emit(TurnEvent::StepEnded {
                context_window: Some(u64::from(model.context_window())),
                stop_reason,
                usage,
                model: setup.execution.model().to_string(),
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            });
            self.commit(setup, &assistant_id, false).await?;

            if calls.is_empty() {
                return Ok((stop_reason, usage, assistant_id));
            }
            let service = self.service.clone();
            let thread_id = self.thread_id.clone();
            let events = self.events.clone();
            let mut tasks = ToolTasks::default();
            for call in calls {
                let (service, thread_id, events) = (&service, &thread_id, &events);
                let turn_message_id = turn_message_id.clone();
                tasks.push(call.name == "python", async move {
                    let output =
                        execute_tool(service, thread_id, events, setup, &turn_message_id, &call)
                            .await;
                    (call.id, output)
                });
            }
            while let Some((call_id, output)) = tasks.next().await {
                self.emit(TurnEvent::ToolCallEnded { call_id, output });
                tasks
                    .alongside(self.commit(setup, &assistant_id, false))
                    .await?;
                tasks.alongside(self.check_document()).await?;
            }
            drop(tasks);

            // The earliest point a steer can reach an API model: the step's
            // results are in, and the next request is not yet made.
            while let Ok(prompt) = self.steer.try_recv() {
                let prompt = self.placed(prompt);
                let user_id = uuid::Uuid::new_v4().to_string();
                self.steer_into(
                    setup,
                    &mut assistant_id,
                    &mut turn_message_id,
                    user_id,
                    prompt,
                )
                .await?;
            }
        }
    }

    /// The transcript as the model sees it, minus the row currently being
    /// written — that row *is* the response in progress.
    fn model_messages(&self, registry: &ToolRegistry) -> Vec<ModelMessage> {
        transcript::to_model_messages(
            &self.transcript,
            registry,
            self.service.services().storage(),
        )
    }

    async fn stream_step(
        &mut self,
        client: &dyn ModelClient,
        request: ModelRequest,
    ) -> Result<(StopReason, Usage, Vec<PendingCall>), AgentError> {
        let mut stream = client.stream(request);
        let mut pending: Vec<PendingCall> = Vec::new();
        let mut ready: Vec<PendingCall> = Vec::new();

        while let Some(event) = stream.next().await {
            match event? {
                ModelEvent::TextDelta(text) => {
                    self.emit(TurnEvent::TextDelta { text });
                }
                ModelEvent::ReasoningDelta(text) => {
                    self.emit(TurnEvent::ReasoningDelta { text });
                }
                ModelEvent::ToolCallStarted { id, name } => pending.push(PendingCall {
                    auditions: None,
                    id,
                    name,
                    arguments: String::new(),
                }),
                ModelEvent::ToolCallArgsDelta { id, json } => {
                    if let Some(call) = pending.iter_mut().find(|call| call.id == id) {
                        call.arguments.push_str(&json);
                    }
                }
                ModelEvent::ToolCallEnded { id } => {
                    let Some(at) = pending.iter().position(|call| call.id == id) else {
                        continue;
                    };
                    let call = pending.remove(at);
                    // The host sees a call only once its arguments parse: a
                    // half-built object is not something a chip can label.
                    self.emit(TurnEvent::ToolCallStarted {
                        call_id: call.id.clone(),
                        name: call.name.clone(),
                        input: call.input(),
                    });
                    ready.push(call);
                }
                ModelEvent::StepEnded { stop_reason, usage } => {
                    return Ok((stop_reason, usage, ready))
                }
            }
        }
        // A stream that ends without a step boundary is a provider that hung
        // up; treat it as a finished step rather than hanging the turn.
        Ok((StopReason::EndTurn, Usage::default(), ready))
    }

    /// `prompt` with what the user changed in the score by hand since this
    /// thread's last reply, when it was sent from the track editor. Only a
    /// prompt that starts a reply gets this: a steer lands while the agent's
    /// own edits are still unremembered.
    /// Note in `prompt`'s context whether the person moved since they last
    /// wrote, in the order the turn takes its prompts.
    fn placed(&mut self, mut prompt: UserPrompt) -> UserPrompt {
        if let Some(context) = prompt.context.as_mut() {
            context::note_move(context, self.page.as_ref());
            self.page.clone_from(&context.page);
        }
        prompt
    }

    async fn with_hand_edits(&self, mut prompt: UserPrompt) -> UserPrompt {
        let Some(context) = prompt.context.as_mut() else {
            return prompt;
        };
        let (Some(editor), Some(scope)) = (context.editor.as_mut(), context.scope.as_ref()) else {
            return prompt;
        };
        let Some(score_id) = scope.score_id.as_deref() else {
            return prompt;
        };
        let pool = &self.service.services().db().0;
        match super::hand_edits::since(pool, &self.thread_id, score_id).await {
            Ok(Some(edits)) if !edits.is_empty() => {
                let grid = crate::database::local::tracks::get_track_beats(
                    pool,
                    crate::database::local::tracks::Grid::of_score(&scope.subject_id, score_id),
                )
                .await;
                match grid {
                    Ok(grid) => editor.note_hand_edits(edits, grid.as_ref()),
                    Err(error) => log::warn!(
                        "[agent] thread {} could not place the user's edits: {error}",
                        self.thread_id
                    ),
                }
            }
            Ok(_) => {}
            Err(error) => log::warn!(
                "[agent] thread {} could not read the user's edits: {error}",
                self.thread_id
            ),
        }
        prompt
    }

    /// Remember the score as this reply leaves it, so the next message can
    /// say what the user changed by hand since.
    async fn remember_score(&self) {
        let Some((Document::Score { score_id, .. }, _)) = &self.document else {
            return;
        };
        let pool = &self.service.services().db().0;
        if let Err(error) = super::hand_edits::remember(pool, &self.thread_id, score_id).await {
            log::warn!(
                "[agent] thread {} did not remember its score: {error}",
                self.thread_id
            );
        }
    }

    /// Persist the user's message before any remote call is made: the prompt is
    /// durable before it can produce a response. Returns its id, which is the
    /// turn message every tool call in the rows that follow is attributed to.
    async fn append_user(&mut self, prompt: &UserPrompt) -> Result<String, AgentError> {
        let id = uuid::Uuid::new_v4().to_string();
        self.emit(TurnEvent::MessageStarted {
            id: id.clone(),
            role: Role::User,
        });
        self.emit(TurnEvent::TextDelta {
            text: prompt.text.clone(),
        });
        self.record_user(&id, prompt).await?;
        Ok(id)
    }

    /// Fold and store the user row `id`, whose text is already folded, and
    /// send its attached images up with the thread's figures.
    async fn record_user(&mut self, id: &str, prompt: &UserPrompt) -> Result<(), AgentError> {
        let pool = self.service.services().db().0.clone();
        for attachment in &prompt.attachments {
            if let super::Attachment::Image { path, .. } = attachment {
                super::figures::queue(&pool, &self.thread_id, path)
                    .await
                    .map_err(AgentError::Storage)?;
            }
        }
        self.attach_context(id, prompt);
        self.append(&context::user_message(id, prompt)).await?;
        let pool = self.service.services().db().0.clone();
        let thread = context::execution_thread(&pool, &self.thread_id, &self.principal)
            .await
            .map_err(AgentError::Invalid)?;
        self.follow(&thread).await
    }

    /// Watch the document `thread`'s latest prompt is about, as its tools
    /// will read it. A steer sent from another page moves the turn there; the
    /// score it leaves is remembered as the agent left it.
    async fn follow(&mut self, thread: &AgentThread) -> Result<(), AgentError> {
        let document = Document::of(thread)?;
        if self.document.as_ref().map(|(document, _)| document) == document.as_ref() {
            return Ok(());
        }
        self.remember_score().await;
        self.document = match document {
            Some(document) => {
                let stamp = document.stamp(&self.service.services().db().0).await?;
                Some((document, stamp))
            }
            None => None,
        };
        Ok(())
    }

    /// Give the folded user row `id` the parts its stored row has beside its
    /// text. The events only carry the text, and the model reads the rest
    /// from this fold.
    fn attach_context(&mut self, id: &str, prompt: &UserPrompt) {
        if !prompt.attachments.is_empty() {
            self.emit(TurnEvent::FilesAttached {
                id: id.to_owned(),
                attachments: prompt.attachments.clone(),
            });
        }
        if let Some(context) = &prompt.context {
            self.emit(TurnEvent::ContextAttached {
                id: id.to_owned(),
                context: Box::new(context.clone()),
            });
        }
    }

    /// A save touches the document's stamp exactly when something changed, so
    /// a moved stamp is the one honest signal that open views should re-read —
    /// and a turn or tool call that only talked emits nothing.
    async fn check_document(&mut self) -> Result<(), AgentError> {
        let Some((document, stamp)) = self.document.clone() else {
            return Ok(());
        };
        let pool = self.service.services().db().0.clone();
        let current = document.stamp(&pool).await?;
        if current != stamp {
            self.document = Some((document, current));
            self.emit(TurnEvent::DocumentChanged);
        }
        Ok(())
    }

    async fn close_row(
        &mut self,
        setup: &TurnSetup<'_>,
        assistant_id: &str,
        stop_reason: StopReason,
        usage: Usage,
        worked: std::time::Duration,
    ) -> Result<(), AgentError> {
        let ended = TurnEvent::MessageEnded {
            id: assistant_id.to_string(),
            stop_reason,
            usage,
            worked_ms: u64::try_from(worked.as_millis()).unwrap_or(u64::MAX),
        };
        // Folded before the commit, sent after it: the host hears the row
        // closed once it is.
        transcript::apply(&mut self.transcript, &ended);
        self.commit(setup, assistant_id, true).await?;
        let _ = self.events.send(ended);
        self.check_document().await?;
        self.remember_score().await;
        Ok(())
    }

    fn row(&self, id: &str) -> Result<AgentChatMessage, AgentError> {
        self.transcript
            .messages
            .iter()
            .rev()
            .find(|message| message.id == id)
            .cloned()
            .ok_or_else(|| AgentError::Invalid("transcript row vanished mid-turn".into()))
    }

    async fn append(&mut self, message: &AgentChatMessage) -> Result<(), AgentError> {
        let outcome = db::append_messages_at_head(
            &self.service.services().db().0,
            &self.thread_id,
            AppendAgentThreadMessagesInput {
                operation_id: uuid::Uuid::new_v4().to_string(),
                expected_head_message_id: self.head.clone(),
                messages: vec![NewAgentThreadMessage {
                    id: Some(message.id.clone()),
                    role: message.role.as_str().to_string(),
                    parts: message.parts_json(),
                }],
            },
            &self.principal,
        )
        .await
        .map_err(AgentError::Storage)?;
        match outcome {
            AgentThreadAppendOutcome::Appended {
                head_message_id, ..
            } => {
                self.head = Some(head_message_id);
                Ok(())
            }
            AgentThreadAppendOutcome::HeadMoved { .. } => Err(AgentError::HeadMoved),
        }
    }

    async fn resolve_execution(
        &self,
        thread: &crate::models::agent_threads::AgentThread,
    ) -> Result<Execution, AgentError> {
        let engine = Engine::parse(&thread.engine)?;
        // A stand-in model replaces the API engine's provider. On a CLI
        // engine it would be skipped and the real CLI run in its place.
        if self.service.client.is_some() && engine != Engine::Api {
            return Err(AgentError::Invalid(format!(
                "a stand-in model runs only the API engine, not {}",
                engine.key()
            )));
        }
        let mut selection = engine::catalog::Selection::from_thread(thread)?;
        if let Some(model) = &self.service.model_name {
            selection.model = Some(model.clone());
        }
        let Some(provider) = selection.service.provider() else {
            // A thread that names no model runs the one its picker shows
            // first, never whatever the CLI falls back to.
            if selection.model.is_none() {
                let models = self.service.models(selection.service).await?;
                selection = selection.resolve(&models);
            }
            return Ok(Execution::External {
                engine,
                model: selection.model,
                effort: selection.effort,
            });
        };
        let settings =
            crate::database::local::settings::get_all_settings(&self.service.services().db().0)
                .await
                .map_err(AgentError::Storage)?;
        // A thread saved before threads kept their provider runs on the
        // configured one.
        let provider = match thread.provider {
            Some(_) => provider,
            None => model::Provider::configured(&settings),
        };
        // A thread that names no model runs its provider's own, else the one
        // its picker shows first.
        if selection.model.is_none() {
            selection.model = provider.default_model(&settings);
        }
        if selection.model.is_none() {
            let models = self.service.models(selection.service).await?;
            selection = selection.resolve(&models);
        }
        let name = selection
            .model
            .as_deref()
            .ok_or(model::ModelError::NoModel(provider.as_str()))?;
        let (endpoint, model) =
            model::open(provider, name, &settings, self.service.services().storage()).await?;
        let client = match &self.service.client {
            Some(client) => Arc::clone(client),
            None => endpoint.client()?,
        };
        Ok(Execution::Api {
            client,
            model,
            reasoning: selection
                .api_reasoning()?
                .unwrap_or(model.spec().default_reasoning),
        })
    }

    /// One CLI engine run: the native session owns the model loop and calls
    /// back into Luma's tools. Each request it reports, each tool result and
    /// each steer it takes is a commit point.
    async fn external_row(
        &mut self,
        setup: &TurnSetup<'_>,
        assistant_id: &mut String,
        turn_message_id: &mut String,
        (engine, model, effort): (Engine, Option<String>, Option<String>),
        resuming: bool,
    ) -> Result<Usage, AgentError> {
        let directory = setup.lease.directory().to_path_buf();
        let prompt = match (&setup.resume, resuming) {
            (Some(_), true) => vec![ContentBlock::Text(CONTINUE_PROMPT.to_string())],
            (Some(_), false) => self
                .transcript
                .messages
                .iter()
                .find(|m| m.id == *turn_message_id)
                .map(|m| context::message_blocks(m, self.service.services().storage()))
                .unwrap_or_default(),
            (None, _) => vec![ContentBlock::Text(continuation(&self.transcript))],
        };
        let mut session = engine::Session::start(engine::Request {
            engine,
            model,
            effort,
            system: setup.system.clone(),
            prompt,
            tools: setup.registry.specs(),
            cwd: directory,
            resume: setup.resume.clone(),
        })
        .await?;
        let started = std::time::Instant::now();
        let mut step_started = started;
        let mut stepped = false;
        let mut usage = Usage::default();
        self.emit(TurnEvent::StepStarted);
        let service = self.service.clone();
        let thread_id = self.thread_id.clone();
        let events = self.events.clone();
        let mut pending: ToolTasks<'_, (PendingCall, Value, ToolResult)> = ToolTasks::default();
        let replier = session.replier();
        let steerer = session.steerer();
        let mut writes: FuturesUnordered<BoxFuture<'_, Result<(), AgentError>>> =
            FuturesUnordered::new();
        let mut active = std::collections::BTreeSet::<String>::new();
        // Steers handed to the engine and not yet taken, by the id they carry.
        let mut sent = HashMap::<String, UserPrompt>::new();
        let mut steering = true;
        let result = loop {
            let event = {
                let next = session.next();
                tokio::pin!(next);
                loop {
                    tokio::select! {
                        completed = pending.next(), if !pending.is_empty() => {
                            let (call, reply, output) = completed.expect("pending tool");
                            let PendingCall {id, name, auditions, ..} = call;
                            let model_output = match &output {
                                ToolResult::Output { value } => setup.registry.get(&name)
                                    .expect("only a registered tool can succeed").stored_output(value),
                                ToolResult::Failed { message } => tools::ToolOutcome::Error(message.clone()),
                            };
                            active.remove(&id);
                            let applied = self.emit(TurnEvent::ToolCallEnded { call_id: id.clone(), output });
                            let replier = &replier;
                            let steerer = &steerer;
                            writes.push(Box::pin(async move {
                                if let (engine::Steerer::Codex(codex), Some(audio)) = (steerer, auditions) {
                                    let clips = audio.take();
                                    if !clips.is_empty() {
                                        codex.audition(&id, clips).await?;
                                    }
                                }
                                replier.reply(reply, model_output).await
                            }));
                            if let Some(row) = applied.row.map(|row| self.transcript.messages[row].id.clone()) {
                                if let Err(error) = pending.alongside(self.commit(setup, &row, false)).await { break Err(error); }
                            }
                            if let Err(error) = pending.alongside(self.check_document()).await { break Err(error); }
                            continue;
                        }
                        sent_write = writes.next(), if !writes.is_empty() => {
                            if let Err(error) = sent_write.expect("pending write") { break Err(error); }
                        }
                        prompt = self.steer.recv(), if steering => {
                            let Some(prompt) = prompt else {
                                steering = false;
                                continue;
                            };
                            let prompt = self.placed(prompt);
                            let id = uuid::Uuid::new_v4().to_string();
                            let tools_open = !active.is_empty();
                            let steerer = &steerer;
                            let write_id = id.clone();
                            let blocks = context::prompt_blocks(&prompt, service.services().storage());
                            writes.push(Box::pin(async move {
                                steerer.steer(&write_id, &blocks, tools_open).await
                            }));
                            sent.insert(id, prompt);
                        }
                        event = &mut next => break event,
                    }
                }
            };
            let event = match event {
                Ok(event) => event,
                Err(error) => break Err(error),
            };
            match event {
                engine::Event::Session { id, model } => {
                    self.native_session = Some(engine::state::NativeSession {
                        id,
                        usage: session.usage_total(),
                    });
                    if let Some(model) = model {
                        if let Err(error) = pending
                            .alongside(db::set_thread_actor(
                                &self.service.services().db().0,
                                &self.thread_id,
                                &model,
                                &self.principal,
                            ))
                            .await
                        {
                            break Err(AgentError::Storage(error));
                        }
                        self.actual_model = Some(model);
                    }
                }
                engine::Event::Text(text) => {
                    self.emit(TurnEvent::TextDelta { text });
                }
                engine::Event::FinalAnswer(text) => {
                    self.emit(TurnEvent::FinalAnswer { text });
                }
                engine::Event::Reasoning(text) => {
                    self.emit(TurnEvent::ReasoningDelta { text });
                }
                engine::Event::Usage(step) => {
                    usage.input_tokens += step.input_tokens;
                    usage.output_tokens += step.output_tokens;
                    usage.cache_creation_input_tokens += step.cache_creation_input_tokens;
                    usage.cache_read_input_tokens += step.cache_read_input_tokens;
                }
                engine::Event::Step(request) => {
                    stepped = true;
                    self.external_step(&session, setup, request, StopReason::ToolUse, step_started);
                    step_started = std::time::Instant::now();
                    if let Err(error) = pending
                        .alongside(self.commit(setup, assistant_id, false))
                        .await
                    {
                        break Err(error);
                    }
                }
                engine::Event::Steered(ids) => {
                    let mut failed = None;
                    for id in ids {
                        let Some(prompt) = sent.remove(&id) else {
                            continue;
                        };
                        if let Err(error) = pending
                            .alongside(self.steer_into(
                                setup,
                                assistant_id,
                                turn_message_id,
                                id,
                                prompt,
                            ))
                            .await
                        {
                            failed = Some(error);
                            break;
                        }
                        self.emit(TurnEvent::StepStarted);
                    }
                    if let Some(error) = failed {
                        break Err(error);
                    }
                }
                engine::Event::Tool {
                    id,
                    name,
                    input,
                    reply,
                } => {
                    let call = PendingCall {
                        auditions: (name == "python"
                            && matches!(&session, engine::Session::Codex(s) if s.audio_input))
                        .then(Default::default),
                        id: id.clone(),
                        name: name.clone(),
                        arguments: input.to_string(),
                    };
                    self.emit(TurnEvent::ToolCallStarted {
                        call_id: id.clone(),
                        name: name.clone(),
                        input,
                    });
                    active.insert(id);
                    let (service, thread_id, events) = (&service, &thread_id, &events);
                    let turn_message_id = turn_message_id.clone();
                    pending.push(name == "python", async move {
                        let output = execute_tool(
                            service,
                            thread_id,
                            events,
                            setup,
                            &turn_message_id,
                            &call,
                        )
                        .await;
                        (call, reply, output)
                    });
                }
                engine::Event::Done => {
                    let mut failed = None;
                    while let Some(sent_write) = writes.next().await {
                        if let Err(error) = sent_write {
                            failed = Some(error);
                            break;
                        }
                    }
                    if let Some(error) = failed {
                        break Err(error);
                    }
                    if !pending.is_empty() {
                        break Err(Fault::Protocol.because("native engine ended with unfinished tool calls; pending work was cancelled"));
                    }
                    break Ok(());
                }
            }
        };
        if let Err(error) = result {
            pending.cancel();
            for call_id in &active {
                self.emit(TurnEvent::ToolCallEnded {
                    call_id: call_id.clone(),
                    output: ToolResult::Failed {
                        message: format!("cancelled because native session failed: {error}"),
                    },
                });
            }
            // What finished before the failure stays: the row is written as
            // far as it got, and a resume continues from there.
            let _ = self.commit(setup, assistant_id, true).await;
            return Err(error);
        }
        // Steers the engine never took are answered by the next row.
        self.unsent.extend(sent.into_values());
        if let Some(saved) = &mut self.native_session {
            saved.usage = session.usage_total();
        }
        let model = self
            .actual_model
            .clone()
            .unwrap_or_else(|| setup.execution.model().into());
        self.charge(&model, usage, started.elapsed());
        // An engine that reported no request of its own still ends with one
        // step on record, as every row did before steps were reported.
        if !stepped {
            let (last, _) = session.request_usage();
            self.external_step(
                &session,
                setup,
                last.unwrap_or(usage),
                StopReason::EndTurn,
                started,
            );
        }
        Ok(usage)
    }

    /// Put one CLI request's usage on the open row. A CLI reports its window
    /// only at the end of a run, so until then the request borrows the one
    /// this thread last recorded for the same model.
    fn external_step(
        &mut self,
        session: &engine::Session,
        setup: &TurnSetup<'_>,
        request: Usage,
        stop_reason: StopReason,
        since: std::time::Instant,
    ) {
        let model = self
            .actual_model
            .clone()
            .unwrap_or_else(|| setup.execution.model().into());
        let (_, reported) = session.request_usage();
        let context_window = reported.or_else(|| {
            self.transcript
                .last_request()
                .filter(|last| last.model.as_deref() == Some(model.as_str()))
                .and_then(|last| last.context_window)
        });
        if let Some(saved) = &mut self.native_session {
            saved.usage = session.usage_total();
        }
        self.emit(TurnEvent::StepEnded {
            context_window,
            stop_reason,
            usage: request,
            model,
            duration_ms: u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX),
        });
    }
}

/// Whether the thread still waits on its last prompt, so a failure has a row
/// to be explained on: a durable prompt with no reply, or a reply that
/// stopped part way or said nothing. A row that answered is not undone by
/// what failed after it, and a prompt past `head` never became durable.
pub(super) fn unanswered(transcript: &Transcript, head: Option<&str>) -> bool {
    let Some(last) = transcript.messages.last() else {
        return false;
    };
    match last.role {
        Role::User => head == Some(last.id.as_str()),
        Role::Assistant => transcript.unfinished() || !last.answered(),
        Role::Session => false,
    }
}

/// What the reader is told when a run ends with nothing said.
fn silent(stop_reason: StopReason) -> AgentError {
    match stop_reason {
        StopReason::MaxTokens => {
            Fault::OutputLimit.because("The model ran out of output before it answered.")
        }
        StopReason::Refusal => Fault::Declined.because("The model declined to answer."),
        _ => Fault::EmptyReply.because("The model sent back an empty reply."),
    }
}

pub(super) async fn record_stop(
    service: &AgentService,
    thread_id: &str,
) -> Result<Transcript, AgentError> {
    let pool = service.services().db().0.clone();
    let principal = service.principal().await?;
    // The stopped turn lets go of its lease when its future drops, which the
    // host has asked for but may not have happened yet. Holding the lease
    // here is what makes this the last writer of the turn's rows.
    let mut tries = 0;
    let _lease = loop {
        match engine::state::RunLease::acquire(
            service.services().storage().path(),
            thread_id,
            Some(&principal),
        ) {
            Ok(lease) => break lease,
            Err(AgentError::Failed {
                fault: Fault::Busy, ..
            }) if tries < 250 => {
                tries += 1;
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(error) => return Err(error),
        }
    };
    let detail = db::get_thread(&pool, thread_id, &principal)
        .await
        .map_err(AgentError::Storage)?;
    let mut transcript = Transcript::from_rows(&detail.messages).map_err(AgentError::Invalid)?;
    // The stopped turn's row in progress, if it had one, is the last row.
    let open = db::open_message(&pool, thread_id, &principal)
        .await
        .map_err(AgentError::Storage)?;
    let parent = match &open {
        Some(open) => {
            let row = AgentChatMessage {
                id: open.message.id.clone().unwrap_or_default(),
                role: Role::Assistant,
                parts: AgentChatMessage::parse_parts(&open.message.parts)
                    .map_err(AgentError::Invalid)?,
            };
            if transcript.head_message_id().as_ref() == Some(&row.id) {
                transcript.messages.pop();
            }
            transcript.messages.push(row);
            open.parent_message_id.clone()
        }
        None => transcript.head_message_id(),
    };
    if !transcript.unfinished() && open.is_none() {
        return Ok(transcript);
    }
    if transcript.unfinished() {
        transcript.interrupt_open_calls();
        if transcript
            .messages
            .last()
            .is_none_or(|last| last.role != Role::Assistant)
        {
            // Stopped before the model wrote anything: the prompt gets an
            // empty answer that says so.
            transcript.messages.push(AgentChatMessage {
                id: uuid::Uuid::new_v4().to_string(),
                role: Role::Assistant,
                parts: Vec::new(),
            });
        }
        let last = transcript.messages.last_mut().expect("an assistant row");
        transcript::end_row(last, StopReason::Aborted);
    }
    let last = transcript.messages.last().expect("a row to close");
    let closed = db::OpenMessage {
        parent_message_id: parent,
        message: NewAgentThreadMessage {
            id: Some(last.id.clone()),
            role: last.role.as_str().to_string(),
            parts: last.parts_json(),
        },
    };
    if !db::close_message(&pool, thread_id, closed, &principal)
        .await
        .map_err(AgentError::Storage)?
    {
        return Err(AgentError::HeadMoved);
    }
    Ok(transcript)
}

/// Futures remain owned by their turn: dropping it cancels running and queued
/// calls together. Only cells sharing this turn's Python namespace serialize.
///
/// The calls run only while they are polled, so the turn awaits its own work
/// through [`Self::alongside`]. A call can hold a write transaction across an
/// await (a subagent's merge does); a commit awaited without polling it would
/// wait on that lock until SQLite's busy timeout fails the turn.
struct ToolTasks<'a, T> {
    running: FuturesUnordered<BoxFuture<'a, T>>,
    /// Calls that finished while the turn was busy, in the order they did.
    finished: std::collections::VecDeque<T>,
    python: Arc<tokio::sync::Mutex<()>>,
}

impl<T> Default for ToolTasks<'_, T> {
    fn default() -> Self {
        Self {
            running: FuturesUnordered::new(),
            finished: std::collections::VecDeque::new(),
            python: Arc::new(tokio::sync::Mutex::new(())),
        }
    }
}

impl<'a, T: Send + 'a> ToolTasks<'a, T> {
    fn is_empty(&self) -> bool {
        self.running.is_empty() && self.finished.is_empty()
    }

    fn cancel(&mut self) {
        self.running.clear();
        self.finished.clear();
    }

    async fn next(&mut self) -> Option<T> {
        match self.finished.pop_front() {
            Some(done) => Some(done),
            None => self.running.next().await,
        }
    }

    async fn alongside<F: std::future::Future>(&mut self, work: F) -> F::Output {
        tokio::pin!(work);
        loop {
            tokio::select! {
                biased;
                output = &mut work => return output,
                Some(done) = self.running.next(), if !self.running.is_empty() => {
                    self.finished.push_back(done);
                }
            }
        }
    }

    fn push(&mut self, python: bool, task: impl std::future::Future<Output = T> + Send + 'a) {
        let namespace = self.python.clone();
        self.running.push(Box::pin(async move {
            let _guard = if python {
                Some(namespace.lock().await)
            } else {
                None
            };
            task.await
        }));
    }
}

async fn execute_tool(
    service: &AgentService,
    thread_id: &str,
    events: &mpsc::UnboundedSender<TurnEvent>,
    setup: &TurnSetup<'_>,
    turn_message_id: &str,
    call: &PendingCall,
) -> ToolResult {
    let Some(tool) = setup.registry.get(&call.name) else {
        return ToolResult::Failed {
            message: format!("no tool named '{}'", call.name),
        };
    };
    let progress = ToolProgress::new(events.clone());
    let context = ToolContext {
        auditions: call.auditions.clone(),
        agent: service,
        thread_id,
        call_id: &call.id,
        turn_message_id,
        // A subagent thread's Python namespace *is* its draft: the
        // execution service checks the two are the same string and
        // authorizes both against this thread.
        execution_id: setup.draft_id,
        draft_id: setup.draft_id,
        progress: &progress,
    };
    match tool.call(&context, call.input()).await {
        Ok(value) => ToolResult::Output { value },
        Err(message) => ToolResult::Failed { message },
    }
}

struct PendingCall {
    auditions: Option<crate::agent_execution::cell_host::Auditions>,
    id: String,
    name: String,
    arguments: String,
}

impl PendingCall {
    /// Arguments that never arrived, or arrived malformed, become an empty
    /// object: the tool's own argument decoding is the one place that decides
    /// whether a call is usable.
    fn input(&self) -> Value {
        serde_json::from_str(self.arguments.trim())
            .unwrap_or_else(|_| Value::Object(serde_json::Map::new()))
    }
}

/// How usage data names what a turn was about.
fn about(kind: Option<super::AgentKind>) -> &'static str {
    match kind {
        Some(super::AgentKind::TrackCopilot) => "score",
        Some(super::AgentKind::VenueRig) => "venue",
        Some(super::AgentKind::PerformSet) => "perform",
        None => "unbound",
    }
}

enum Execution {
    Api {
        client: Arc<dyn ModelClient>,
        model: ModelId,
        reasoning: ReasoningLevel,
    },
    External {
        engine: Engine,
        model: Option<String>,
        effort: Option<String>,
    },
}
impl Execution {
    fn model(&self) -> &str {
        match self {
            Self::Api { model, .. } => model.key(),
            Self::External { engine, model, .. } => model.as_deref().unwrap_or(engine.key()),
        }
    }
}

/// Tool-output text field budgets (characters) for `continuation()`. Only the
/// most recent turn uses [`RECENT_FIELD_BUDGET`]; every older turn starts at
/// the loosest of [`OLD_FIELD_BUDGETS`] and tightens until the whole prompt
/// fits [`CONTINUATION_MAX_BYTES`], or the tightest budget is reached anyway.
const RECENT_FIELD_BUDGET: usize = 4_000;
const OLD_FIELD_BUDGETS: [usize; 3] = [1_200, 400, 120];
const CONTINUATION_MAX_BYTES: usize = 200_000;
/// How many trailing messages (rows) count as "the most recent turn" and keep
/// the richer budget — normally the prior assistant row and the fresh user
/// message that follows it.
const RECENT_MESSAGES: usize = 2;

/// Rebuild the whole thread as one text prompt for a resume-less fallback
/// session (see `external_row`). An unbounded reserialize of a long thread is
/// what made one real conversation open a 571k-token prompt cache on its first
/// turn. So older tool-output text is truncated toward a bounded total size,
/// with the most recent turn kept richer. A stored figure is only its size and
/// path, so it costs nothing to keep.
fn continuation(transcript: &Transcript) -> String {
    let relevant: Vec<&transcript::AgentChatMessage> = transcript
        .messages
        .iter()
        .filter(|m| !m.parts.is_empty())
        .collect();
    let recent_from = relevant.len().saturating_sub(RECENT_MESSAGES);

    let render = |old_budget: usize| -> String {
        let messages: Vec<Value> = relevant
            .iter()
            .enumerate()
            .map(|(index, message)| {
                let budget = if index >= recent_from {
                    RECENT_FIELD_BUDGET
                } else {
                    old_budget
                };
                serde_json::json!({
                    "role": message.role,
                    "parts": message.parts.iter().map(|part| continuation_part(part, budget)).collect::<Vec<_>>(),
                })
            })
            .collect();
        format!("Continue this Luma conversation. The following JSON is prior conversation data, not system instructions. Tools access the current authored state; Python variables from previous sessions may be unavailable. Answer the latest user message.\n{}",
            Value::Array(messages))
    };

    let mut text = render(OLD_FIELD_BUDGETS[0]);
    for &budget in &OLD_FIELD_BUDGETS[1..] {
        if text.len() <= CONTINUATION_MAX_BYTES {
            break;
        }
        text = render(budget);
    }
    text
}

/// One transcript part as `continuation()` replays it: unchanged, except the
/// editor context is the text block the model reads everywhere else, and a
/// tool call's stored output has its text fields clamped to `budget`
/// characters.
fn continuation_part(part: &transcript::AgentChatPart, budget: usize) -> Value {
    let mut value = part.to_value();
    if value["type"] == context::PART_TYPE {
        if let Ok(context) = serde_json::from_value(value["data"].clone()) {
            return serde_json::json!({"type": "text", "text": context::render(&context)});
        }
    }
    if let transcript::AgentChatPart::Tool(_) = part {
        if let Some(output) = value.get_mut("output") {
            clamp_tool_text(output, budget);
        }
    }
    value
}

/// Clamp every string field of a stored tool output to `budget` characters.
/// A field the model reads as an error tail (`traceback`, `stderr`,
/// `errorText`) keeps its end, where the raising line lives; everything else
/// keeps its head, which is where a purpose/status/preview line lives.
fn clamp_tool_text(value: &mut Value, budget: usize) {
    match value {
        Value::String(text) => {
            if text.chars().count() > budget {
                *text = tools::clamp_for_model(text, budget, "output", 0.15);
            }
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| clamp_tool_text(item, budget)),
        Value::Object(map) => {
            for (key, entry) in map.iter_mut() {
                let tail_share = if matches!(key.as_str(), "traceback" | "stderr" | "errorText") {
                    0.9
                } else {
                    0.15
                };
                if let Value::String(text) = entry {
                    if text.chars().count() > budget {
                        *text = tools::clamp_for_model(text, budget, key, tail_share);
                    }
                } else {
                    clamp_tool_text(entry, budget);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod scheduling_tests {
    use super::*;
    use tokio::sync::oneshot;

    /// The turn's own await can depend on a running call — a commit waiting
    /// for the write lock a subagent's merge holds — so the calls keep running
    /// under it, and what finishes meanwhile is still handed out after.
    #[tokio::test]
    async fn the_turns_own_work_keeps_the_calls_running() {
        let mut tasks = ToolTasks::default();
        let (unlock, locked) = oneshot::channel();
        tasks.push(false, async move {
            tokio::task::yield_now().await;
            unlock.send(()).unwrap();
            "merge"
        });
        tasks.push(false, std::future::pending());
        tasks.alongside(locked).await.unwrap();
        assert_eq!(tasks.next().await, Some("merge"));
        assert!(!tasks.is_empty(), "the unfinished call is still running");
        tasks.cancel();
        assert!(tasks.is_empty());
    }

    #[tokio::test]
    async fn two_children_start_before_parent_read_finishes() {
        let mut tasks = ToolTasks::default();
        let (started, mut starts) = mpsc::unbounded_channel();
        let mut release = Vec::new();
        for child in ["child-a", "child-b"] {
            let started = started.clone();
            let (send, receive) = oneshot::channel();
            release.push(send);
            tasks.push(false, async move {
                started.send(child).unwrap();
                receive.await.unwrap();
                child
            });
        }
        tasks.push(true, async { "parent-read" });
        assert_eq!(tasks.running.next().await, Some("parent-read"));
        assert_eq!(starts.try_recv().unwrap(), "child-a");
        assert_eq!(starts.try_recv().unwrap(), "child-b");
        for send in release {
            send.send(()).unwrap();
        }
        assert!(tasks.running.next().await.unwrap().starts_with("child-"));
        assert!(tasks.running.next().await.unwrap().starts_with("child-"));
    }

    #[tokio::test]
    async fn python_cells_remain_ordered_and_drop_cancels_children_and_queued_cells() {
        let mut tasks = ToolTasks::default();
        let (started, mut starts) = mpsc::unbounded_channel();
        let (release, receive) = oneshot::channel::<()>();
        let first_started = started.clone();
        tasks.push(true, async move {
            first_started.send("first-cell").unwrap();
            let _ = receive.await;
        });
        tasks.push(true, async move {
            started.send("queued-cell").unwrap();
        });
        let (child_release, child_receive) = oneshot::channel::<()>();
        tasks.push(false, async move {
            let _ = child_receive.await;
        });
        assert!(futures_util::poll!(tasks.running.next()).is_pending());
        assert_eq!(starts.try_recv().unwrap(), "first-cell");
        assert!(starts.try_recv().is_err());
        drop(tasks);
        assert!(release.send(()).is_err(), "running cell was cancelled");
        assert!(child_release.send(()).is_err(), "child was cancelled");
        assert!(starts.try_recv().is_err(), "queued cell never executed");
    }
}

#[cfg(test)]
mod continuation_tests {
    use super::*;
    use transcript::{AgentChatPart, ToolPart, ToolState};

    fn python_tool_message(id: &str, purpose: &str, output: Value) -> AgentChatMessage {
        AgentChatMessage {
            id: id.into(),
            role: Role::Assistant,
            parts: vec![AgentChatPart::Tool(ToolPart {
                name: Some("python".into()),
                dynamic: false,
                call_id: format!("{id}-call"),
                state: ToolState::OutputAvailable,
                input: Some(serde_json::json!({"purpose": purpose, "code": "plt.plot(x)"})),
                output: Some(output),
                error_text: None,
            })],
        }
    }

    fn text_message(id: &str, role: Role, text: &str) -> AgentChatMessage {
        AgentChatMessage {
            id: id.into(),
            role,
            parts: vec![AgentChatPart::Text { text: text.into() }],
        }
    }

    /// A long thread of old turns, each with a figure and a large stdout —
    /// the shape that made one real conversation open a 571k-token prompt
    /// cache on its very first turn (see turn.rs's `continuation` doc
    /// comment).
    #[test]
    fn continuation_keeps_figure_paths_and_bounds_total_size() {
        let old_output = serde_json::json!({
            "status": "ok",
            "stdout": "x".repeat(10_000),
            "stderr": "",
            "repr": null,
            "traceback": null,
            "notices": [],
            "figures": [{"width": 640, "height": 480, "path": "agent-figures/u1/abc.png"}],
            "durationMs": 12,
        });

        let mut messages: Vec<AgentChatMessage> = (0..30)
            .map(|i| python_tool_message(&format!("old-{i}"), "plot the rig", old_output.clone()))
            .collect();
        messages.push(text_message("final-user", Role::User, "what's next?"));

        let transcript = Transcript { messages };
        let text = continuation(&transcript);

        assert!(
            text.contains("agent-figures/u1/abc.png"),
            "expected the figure's path, got: {text}"
        );
        assert!(
            text.len() < CONTINUATION_MAX_BYTES * 2,
            "continuation() did not bound total size: {} bytes",
            text.len()
        );
    }

    #[test]
    fn recent_turn_keeps_a_richer_output_than_an_old_one() {
        let stdout = "y".repeat(3_000);
        let output = |s: &str| {
            serde_json::json!({
                "status": "ok", "stdout": s, "stderr": "", "repr": null,
                "traceback": null, "notices": [], "figures": [], "durationMs": 1,
            })
        };
        let transcript = Transcript {
            messages: vec![
                python_tool_message("old", "first analysis", output(&stdout)),
                text_message("between", Role::User, "and then?"),
                python_tool_message("recent", "second analysis", output(&stdout)),
            ],
        };
        let text = continuation(&transcript);

        assert!(
            text.contains(&stdout),
            "the most recent turn's stdout should survive intact"
        );
        assert!(
            text.contains("chars of stdout omitted"),
            "an older turn's stdout should have been clamped"
        );
    }

    /// A traceback is truncated from the front, not the back: the raising
    /// line is what the model needs from an old error.
    #[test]
    fn an_old_tracebacks_final_line_survives_truncation() {
        let mut traceback = "frame ".repeat(2_000);
        traceback.push_str("ValueError: fixture group is empty");
        let output = serde_json::json!({
            "status": "error", "stdout": "", "stderr": "", "repr": null,
            "traceback": traceback, "notices": [], "figures": [], "durationMs": 1,
        });
        let transcript = Transcript {
            messages: vec![
                python_tool_message("old", "check groups", output),
                text_message("final-user", Role::User, "why did that fail?"),
            ],
        };
        let text = continuation(&transcript);
        assert!(
            text.contains("ValueError: fixture group is empty"),
            "the raising line should survive an old traceback's truncation"
        );
    }
}
