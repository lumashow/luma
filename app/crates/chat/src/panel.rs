use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::time::Instant;

use luma_core::Luma;
use luma_lib::agent::engine::catalog::{Selection, Service};
use luma_lib::agent::subagent::SubagentSnapshot;
use luma_lib::agent::{
    Comment, Page, Role, Transcript, TurnContext, TurnEvent, TurnOutcome, UserPrompt,
};
use luma_lib::database::local::feedback::{Feedback, Target as FeedbackTarget, Verdict};
use luma_lib::models::agent_threads::AgentThreadDetail;
use luma_lib::usage::Event;
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role as NodeRole};
use rune::{Cursor, Cx, El, GrowthSpec, ScrollSpec, Tx, col, el, memo, row, text};

use crate::comments::Waiting;
use crate::composer::Composer;
use crate::outbox::{Message, Outbox};
use crate::send_motion::SendMotion;
use crate::theme::{self, Theme};
use crate::transcript::{self, Entry, RowKey, RowKind};
use crate::{Agent, PanelKey, chat, model_picker, panel, panel_mut, working};

/// An empty transcript means two different things, "this conversation has
/// nothing in it" and "the read has not landed yet", and the panel paints the
/// opening over the first. Splitting them is what stops the second being
/// paintable at all: a conversation with history cannot flash the opening on
/// its way in.
enum Conversation {
    Idle,
    /// Answers are matched against the token, so a slow resolve landing after
    /// a newer open is dropped.
    Loading(u64),
    Open(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fix {
    SignIn,
    Install,
}

pub struct Panel {
    pub(crate) key: PanelKey,
    pub(crate) agent: Agent,
    conversation: Conversation,
    reads: u64,
    pub(crate) transcript: Transcript,
    entries: Vec<Entry>,
    /// Each message's rows, so an event re-derives only the message it
    /// touched.
    message_rows: Vec<Vec<RowKey>>,
    rows: Vec<RowKey>,
    row_ids: Vec<String>,
    /// Recorded by the event that touches the message, never derived from "the
    /// last message is an assistant one": between a send and that turn's first
    /// event the derived answer names the *previous* reply.
    live: Option<usize>,
    pub(crate) send_motion: SendMotion,
    /// Kept for the panel's life, not stored.
    drafts: HashMap<String, (String, Vec<luma_lib::agent::Attachment>)>,
    pub(crate) composer: Composer,
    pub(crate) comments: Waiting,
    pub(crate) selection: Option<Selection>,
    pub(crate) model_picker: model_picker::ModelPicker,
    pub(crate) selection_saving: bool,
    queued_selection: Option<Selection>,
    outbox: Outbox,
    pub(crate) usage_open: bool,
    /// Not durable and not derived from the transcript:
    /// [`luma_lib::agent::apply`] drops the event that carries it.
    pub(crate) subagents: Vec<SubagentSnapshot>,
    pub(crate) read_only: bool,
    turn: Option<Instant>,
    pub(crate) error: Option<String>,
    fixing: bool,
    /// A stop the reader asked for is being written; until it lands the
    /// stopped turn reads as unfinished and must not be offered for resume.
    stopping: bool,
    pub(crate) expanded: HashSet<String>,
    open_work: HashSet<String>,
    open_prompts: HashSet<String>,
    verdicts: HashMap<String, Verdict>,
    compact: bool,
    pub(crate) cells: RefCell<crate::python_cell::Cells>,
    /// Bumped by anything a row shows that its content hash does not carry:
    /// a chip opened, a verdict given, a figure loaded.
    pub(crate) ui_version: Cell<u64>,
    adrift: bool,
    /// The transcript shows its end, so nothing of it runs under the composer.
    at_end: bool,
    /// A panel that leaves the screen (a page without the chat shown) comes
    /// back where it was.
    scrolled_to: std::rc::Rc<Cell<Option<f32>>>,
    pub(crate) theme: Theme,
}

impl Panel {
    pub(crate) fn new(key: PanelKey, agent: Agent, read_only: bool, compact: bool) -> Self {
        Self {
            model_picker: model_picker::ModelPicker::new(agent.clone()),
            key,
            agent,
            conversation: Conversation::Idle,
            reads: 0,
            transcript: Transcript::default(),
            entries: Vec::new(),
            message_rows: Vec::new(),
            rows: Vec::new(),
            row_ids: Vec::new(),
            live: None,
            send_motion: SendMotion::default(),
            drafts: HashMap::new(),
            composer: Composer::new(),
            comments: Waiting::default(),
            selection: None,
            selection_saving: false,
            queued_selection: None,
            outbox: Outbox::default(),
            usage_open: false,
            subagents: Vec::new(),
            read_only,
            turn: None,
            error: None,
            fixing: false,
            stopping: false,
            expanded: HashSet::new(),
            open_work: HashSet::new(),
            open_prompts: HashSet::new(),
            verdicts: HashMap::new(),
            compact,
            cells: RefCell::default(),
            ui_version: Cell::new(0),
            adrift: false,
            at_end: false,
            scrolled_to: std::rc::Rc::default(),
            theme: Theme::dark(),
        }
    }

    fn composer_ready(&self) -> bool {
        self.error.is_some()
            || (!matches!(self.conversation, Conversation::Loading(_))
                && self
                    .selection
                    .as_ref()
                    .is_none_or(|selection| self.model_picker.label_settled(selection)))
    }

    fn opening(&self) -> bool {
        !self.is_open() || self.selection_saving
    }

    /// A held message was written for this conversation and no other.
    fn unsend(&mut self) {
        if let Some(message) = self.outbox.take() {
            self.give_back(message);
        }
    }

    /// Back where it was written, ahead of anything written since.
    fn give_back(&mut self, message: Message) {
        if !message.text.is_empty() {
            self.composer.restore(&message.text);
        }
        self.comments.give_back(message.comments);
        self.composer.files.give_back(message.attachments);
    }

    pub fn thread_id(&self) -> Option<&str> {
        match &self.conversation {
            Conversation::Open(id) => Some(id.as_str()),
            Conversation::Idle | Conversation::Loading(_) => None,
        }
    }

    fn is_open(&self) -> bool {
        matches!(self.conversation, Conversation::Open(_))
    }

    pub fn is_streaming(&self) -> bool {
        self.turn.is_some()
    }

    pub(crate) fn bump(&self) {
        self.ui_version.set(self.ui_version.get() + 1);
    }

    fn begin_read(&mut self) -> u64 {
        self.unsend();
        if let Some(thread) = self.thread_id().map(str::to_owned) {
            let draft = self.composer.draft().to_string();
            let files = self.composer.files.take();
            if draft.is_empty() && files.is_empty() {
                self.drafts.remove(&thread);
            } else {
                self.drafts.insert(thread, (draft, files));
            }
            self.composer.clear();
        }
        self.reads += 1;
        self.conversation = Conversation::Loading(self.reads);
        self.selection = None;
        self.model_picker.close();
        self.selection_saving = false;
        self.queued_selection = None;
        self.error = None;
        self.fixing = false;
        self.verdicts.clear();
        self.scrolled_to.set(None);
        self.seat(Transcript::default());
        self.reads
    }

    fn seat(&mut self, transcript: Transcript) {
        self.entries = transcript
            .messages
            .iter()
            .map(|message| {
                let mut entry = Entry::restored();
                entry.sync(message, false);
                entry
            })
            .collect();
        self.transcript = transcript;
        // Live state belongs to the conversation being left: a snapshot names
        // a child of *this* thread.
        self.subagents.clear();
        self.turn = None;
        self.live = None;
        self.send_motion = SendMotion::default();
        self.rebuild_rows();
    }

    fn compact_view(&self) -> transcript::Compact<'_> {
        transcript::Compact {
            on: self.compact,
            open: &self.open_work,
        }
    }

    fn rows_of(&self, ix: usize) -> Vec<RowKey> {
        let mut rows = Vec::new();
        if let (Some(message), Some(entry)) =
            (self.transcript.messages.get(ix), self.entries.get(ix))
        {
            let moved = luma_lib::agent::page_moved(&self.transcript.messages, ix);
            transcript::push_message_rows(
                &mut rows,
                ix,
                message,
                moved.as_ref(),
                entry,
                self.live == Some(ix),
                self.compact_view(),
            );
        }
        rows
    }

    fn row_id(&self, row: &RowKey) -> String {
        let message = self
            .transcript
            .messages
            .get(row.turn)
            .map_or("", |message| message.id.as_str());
        let kind = match row.kind {
            RowKind::Prompt => "p".to_string(),
            RowKind::Session => "s".to_string(),
            RowKind::Block { part, block, .. } => format!("b{part}.{block}"),
            RowKind::Tool { part } => format!("t{part}"),
            RowKind::Work { part, .. } => format!("w{part}"),
            RowKind::Failure { part } => format!("f{part}"),
        };
        format!("{}/{message}/{kind}", self.key.scope())
    }

    fn rebuild_rows(&mut self) {
        self.message_rows = (0..self.transcript.messages.len())
            .map(|ix| self.rows_of(ix))
            .collect();
        self.rows = self.message_rows.iter().flatten().copied().collect();
        self.row_ids = self.rows.iter().map(|row| self.row_id(row)).collect();
    }

    fn restitch(&mut self, ix: usize) {
        while self.message_rows.len() <= ix {
            self.message_rows.push(Vec::new());
        }
        let next = self.rows_of(ix);
        if next == self.message_rows[ix] {
            return;
        }
        let start: usize = self.message_rows[..ix].iter().map(Vec::len).sum();
        let end = start + self.message_rows[ix].len();
        let ids: Vec<String> = next.iter().map(|row| self.row_id(row)).collect();
        self.rows.splice(start..end, next.iter().copied());
        self.row_ids.splice(start..end, ids);
        self.message_rows[ix] = next;
    }

    fn resync(&mut self, ix: usize) {
        let live = self.live == Some(ix);
        if let (Some(entry), Some(message)) =
            (self.entries.get_mut(ix), self.transcript.messages.get(ix))
        {
            entry.sync(message, live);
        }
        self.restitch(ix);
    }

    pub(crate) fn relayout(&mut self, compact: bool) {
        self.compact = compact;
        self.rebuild_rows();
        self.bump();
    }

    fn fix_offer(&self) -> Option<(Service, Fix)> {
        use luma_lib::agent::engine::{auth, install};
        let service = self.selection.as_ref()?.service;
        let error = self.error.as_deref()?;
        if service.provider().is_some() {
            None
        } else if install::not_installed(error) {
            Some((service, Fix::Install))
        } else if auth::signed_out(error) {
            Some((service, Fix::SignIn))
        } else {
            None
        }
    }

    /// The transcript already shows the error, as it does a failed turn's.
    fn error_recorded(&self) -> bool {
        self.error.is_some() && self.transcript.failure() == self.error.as_deref()
    }

    /// What has to be done before a message is worth sending, found by
    /// [`check`]. Not what a turn failed for: only another one can say whether
    /// that still stands.
    fn unready(&self) -> Option<(Service, Fix)> {
        self.fix_offer()
            .filter(|_| !self.is_streaming() && !self.error_recorded())
    }

    fn resumable(&self) -> bool {
        !self.read_only
            && !self.is_streaming()
            && !self.stopping
            && self.is_open()
            && self.transcript.unfinished()
    }

    /// Sending until the model's own row exists: before that, a timer would
    /// be counting the round trip and calling it thought.
    fn trailer(&self) -> Option<working::Trailer> {
        let since = self.turn?;
        let answering = matches!(
            self.transcript.messages.last().map(|message| message.role),
            Some(Role::Assistant)
        );
        Some(working::Trailer {
            state: if answering {
                working::Working::Thinking
            } else {
                working::Working::Sending
            },
            since,
            seed: working::flavour_seed(self.thread_id().unwrap_or_default()),
        })
    }

    /// A verdict names the user message that started the turn, because that is
    /// what the turn's writes are recorded against.
    fn turn_verdict(&self, ix: usize) -> Option<transcript::TurnVerdict> {
        let messages = &self.transcript.messages;
        if self.read_only || !matches!(messages.get(ix)?.role, Role::Assistant) {
            return None;
        }
        let running = match messages.get(ix + 1) {
            Some(next) => matches!(next.role, Role::Assistant),
            // A prompt still on its way in belongs to the next turn.
            None => self.is_streaming() && self.send_motion.pending.is_empty(),
        };
        if running || self.live == Some(ix) {
            return None;
        }
        let asked = messages[..ix]
            .iter()
            .rev()
            .find(|message| !matches!(message.role, Role::Assistant))
            .filter(|message| matches!(message.role, Role::User))?;
        Some(transcript::TurnVerdict {
            verdict: self.verdicts.get(&asked.id).copied(),
            asked: asked.id.clone(),
        })
    }

    /// Keyed by the *call*, which exists from the delegation's first frame;
    /// the child's thread does not. A snapshot this build cannot read is
    /// dropped: the next one is milliseconds away.
    fn fold_subagent(&mut self, snapshot: &serde_json::Value) {
        let Ok(snapshot) = serde_json::from_value::<SubagentSnapshot>(snapshot.clone()) else {
            return;
        };
        match self
            .subagents
            .iter_mut()
            .find(|held| held.call_id == snapshot.call_id)
        {
            Some(held) => *held = snapshot,
            None => self.subagents.push(snapshot),
        }
    }

    /// A turn that ran to completion and one the reader stopped leave the panel
    /// in the same state.
    fn settle(&mut self) {
        self.turn = None;
        if !self.send_motion.pending.is_empty() {
            let (mut texts, mut comments, mut files) = (Vec::new(), Vec::new(), Vec::new());
            for UserPrompt {
                text,
                context,
                attachments,
            } in self.send_motion.pending.drain(..).map(|sent| sent.prompt)
            {
                texts.extend(Some(text).filter(|text| !text.is_empty()));
                comments.extend(context.into_iter().flat_map(|context| context.comments));
                files.extend(attachments);
            }
            if !texts.is_empty() {
                self.composer.restore(&texts.join("\n\n"));
            }
            self.comments.give_back(comments);
            self.composer.files.give_back(files);
            self.send_motion.clear();
        }
        if let Some(ix) = self.live.take() {
            self.resync(ix);
        }
    }

    fn on_event(&mut self, event: &TurnEvent) {
        match event {
            TurnEvent::MessageStarted {
                id,
                role: Role::User,
            }
            | TurnEvent::Steered { user_id: id, .. } => self.send_motion.accept(id),
            _ => {}
        }
        let applied = luma_lib::agent::apply(&mut self.transcript, event);
        // `apply` is the only thing that appends messages, so growing beside
        // it is the whole of keeping the two in step.
        while self.entries.len() < self.transcript.messages.len() {
            self.entries.push(Entry::streaming());
        }
        if let TurnEvent::TurnEnded {
            outcome: TurnOutcome::Failed { message },
        } = event
        {
            self.error = Some(message.clone());
        }
        if let TurnEvent::Subagent { snapshot } = event {
            self.fold_subagent(snapshot);
        }
        let was_live = self.live;
        if let Some(ix) = applied.row {
            if matches!(
                self.transcript.messages.get(ix).map(|m| m.role),
                Some(Role::Assistant)
            ) && self.is_streaming()
            {
                self.live = Some(ix);
            }
        }
        // A liveness flip rebuilds a display parse even when no text moved.
        for ix in applied
            .row
            .into_iter()
            .chain(was_live.filter(|ix| Some(*ix) != self.live))
        {
            self.resync(ix);
        }
    }
}

pub(crate) fn load(s: &mut Luma, key: &PanelKey) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    if p.read_only {
        return;
    }
    let read = p.begin_read();
    let pending = p.agent.resolve_thread();
    let key = key.clone();
    s.spawn(pending, move |s, detail, tx| {
        receive(s, &key, read, detail, tx)
    });
}

/// The screen underneath is untouched, because reading an old conversation is
/// not the same act as going back to what it was about.
pub(crate) fn open_thread(s: &mut Luma, key: &PanelKey, thread: &str) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    let read = p.begin_read();
    let pending = p.agent.open_thread(thread.to_string());
    let key = key.clone();
    s.spawn(pending, move |s, detail, tx| {
        receive(s, &key, read, detail, tx)
    });
}

/// Always creates: "new chat" is a statement, and resolving would hand back the
/// existing one.
pub(crate) fn new_thread(s: &mut Luma, key: &PanelKey) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    if p.read_only {
        return;
    }
    let read = p.begin_read();
    let pending = p.agent.new_thread();
    let key = key.clone();
    s.spawn(pending, move |s, detail, tx| {
        receive(s, &key, read, detail, tx)
    });
}

fn receive(
    s: &mut Luma,
    key: &PanelKey,
    read: u64,
    detail: Result<AgentThreadDetail, String>,
    tx: &mut Tx,
) {
    let Some(p) = panel(s, key) else {
        return;
    };
    if !matches!(p.conversation, Conversation::Loading(current) if current == read) {
        return;
    }
    let detail = match detail {
        Ok(detail) => detail,
        Err(error) => {
            if let Some(p) = panel_mut(s, key) {
                p.unsend();
                p.error = Some(error);
            }
            return;
        }
    };
    let transcript = match Transcript::from_rows(&detail.messages) {
        Ok(transcript) => transcript,
        Err(error) => {
            if let Some(p) = panel_mut(s, key) {
                p.unsend();
                p.error = Some(error);
            }
            return;
        }
    };
    let thread = detail.thread.id.clone();
    // A running thread is attached to, not read: its rows are written at step
    // boundaries, so the read is missing the reply in flight.
    let live = chat(s)
        .running
        .live(&thread)
        .map(|live| (live.since, live.transcript.clone()));
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    p.selection = Selection::from_thread(&detail.thread).ok();
    if let Some((draft, files)) = p.drafts.remove(&thread) {
        p.composer.restore(&draft);
        p.composer.files.give_back(files);
    }
    p.conversation = Conversation::Open(thread.clone());
    match live {
        Some((since, transcript)) => {
            p.seat(transcript);
            p.turn = Some(since);
            // Text already on screen when re-attaching does not fade in again.
            tx.instant();
        }
        None => {
            // A turn a quit cut short: a call that never returned shows as
            // interrupted, as a resume will record it.
            let mut transcript = transcript;
            transcript.interrupt_open_calls();
            p.seat(transcript);
        }
    }
    let read_only = p.read_only;
    let service = p.selection.as_ref().map(|selection| selection.service);
    if !read_only {
        p.selection_saving = true;
        let pending = p.agent.preferred_selection();
        let preferred = key.clone();
        s.spawn(pending, move |s, result, tx| {
            let key = preferred;
            let Some(p) = panel_mut(s, &key) else {
                return;
            };
            if p.reads != read {
                return;
            }
            p.selection_saving = false;
            match result {
                Ok(Some(selection)) if p.selection.as_ref() != Some(&selection) => {
                    select_model(s, &key, selection, tx);
                }
                Err(error) => p.error = Some(error),
                _ => check(s, &key),
            }
            flush(s, &key, tx);
        });
        read_feedback(s, key, thread);
    }
    if let Some(service) = service {
        model_picker::browse(s, key, service);
    }
    crate::sync_statuses(s);
}

fn read_feedback(s: &mut Luma, key: &PanelKey, thread: String) {
    let stored = s.library.thread_feedback(&thread);
    let key = key.clone();
    s.spawn(stored, move |s, result, _| match result {
        Ok(feedback) => set_verdicts(s, &key, &thread, feedback),
        Err(error) => log::warn!("Could not read the chat's feedback: {error}"),
    });
}

fn set_verdicts(s: &mut Luma, key: &PanelKey, thread: &str, feedback: Vec<Feedback>) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    if p.thread_id() != Some(thread) {
        return;
    }
    p.verdicts = feedback
        .into_iter()
        .filter_map(|feedback| match feedback.target {
            FeedbackTarget::Turn { message_id, .. } => Some((message_id, feedback.verdict)),
            FeedbackTarget::Clip { .. } => None,
        })
        .collect();
    p.bump();
}

pub(crate) fn judge(s: &mut Luma, key: &PanelKey, asked: &str, verdict: Verdict) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    let Some(thread_id) = p.thread_id().map(str::to_owned) else {
        return;
    };
    let next = (p.verdicts.get(asked) != Some(&verdict)).then_some(verdict);
    match next {
        Some(verdict) => p.verdicts.insert(asked.to_owned(), verdict),
        None => p.verdicts.remove(asked),
    };
    p.bump();
    let target = FeedbackTarget::Turn {
        thread_id: thread_id.clone(),
        message_id: asked.to_owned(),
    };
    let stored = s.library.set_feedback(target, next);
    let key = key.clone();
    s.spawn(stored, move |s, result, _| {
        if let Err(error) = result {
            s.report_failure("Could not save your feedback", error);
            read_feedback(s, &key, thread_id);
        }
    });
}

pub(crate) fn select_model(s: &mut Luma, key: &PanelKey, selection: Selection, _tx: &mut Tx) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    if p.is_streaming() {
        return;
    }
    if p.selection_saving {
        p.queued_selection = Some(selection);
        return;
    }
    let Some(thread) = p.thread_id().map(str::to_owned) else {
        return;
    };
    p.selection_saving = true;
    let read = p.reads;
    let pending = p.agent.set_selection(thread, selection);
    let key = key.clone();
    s.spawn(pending, move |s, result, tx| {
        let Some(p) = panel_mut(s, &key) else {
            return;
        };
        if p.reads != read {
            return;
        }
        p.selection_saving = false;
        let queued = p.queued_selection.take();
        if queued.is_none() {
            p.model_picker.settle_effort();
        }
        match result {
            Ok(thread) => {
                // What the last agent needed is not this one's.
                if p.fix_offer().is_some() {
                    p.error = None;
                }
                p.selection = Selection::from_thread(&thread).ok();
                if let Some(service) = p.selection.as_ref().map(|selection| selection.service) {
                    model_picker::browse(s, &key, service);
                }
                check(s, &key);
            }
            Err(error) => p.error = Some(error),
        }
        if let Some(selection) = queued {
            select_model(s, &key, selection, tx);
        }
        flush(s, &key, tx);
    });
}

/// Ask whether the conversation's agent can answer, so that what is missing is
/// said before a message is sent and not by its failure.
fn check(s: &mut Luma, key: &PanelKey) {
    let Some(p) = panel(s, key) else {
        return;
    };
    let Some(service) = p.selection.as_ref().map(|selection| selection.service) else {
        return;
    };
    let read = p.reads;
    let pending = p.agent.unready(service);
    let key = key.clone();
    s.spawn(pending, move |s, unready, _| {
        let Some(p) = panel_mut(s, &key).filter(|p| {
            p.reads == read
                && !p.is_streaming()
                && p.selection.as_ref().map(|selection| selection.service) == Some(service)
        }) else {
            return;
        };
        if unready.is_some() || p.fix_offer().is_some() {
            p.error = unready;
        }
    });
}

/// The failed turn is not sent again: the error clears and the reader resumes
/// or sends when they are ready.
fn fix(s: &mut Luma, key: &PanelKey) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    let Some((service, fix)) = p.fix_offer().filter(|_| !p.fixing) else {
        return;
    };
    p.fixing = true;
    let read = p.reads;
    let pending: std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>> =
        match fix {
            Fix::SignIn => Box::pin(p.agent.sign_in(service)),
            Fix::Install => Box::pin(p.agent.install(service)),
        };
    let key = key.clone();
    s.spawn(pending, move |s, result, _| {
        if let Some(p) = panel_mut(s, &key) {
            if p.reads == read {
                p.fixing = false;
                match result {
                    // An agent just installed may still want a sign-in.
                    Ok(()) => check(s, &key),
                    Err(error) => p.error = Some(error),
                }
            }
        }
    });
}

pub(crate) fn escape(s: &mut Luma, key: &PanelKey, tx: &mut Tx) {
    let stops = chat(s).escape_stops_turn;
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    if p.model_picker.is_open() {
        p.model_picker.close();
        return;
    }
    if stops && p.is_streaming() {
        cancel(s, key, tx);
    }
}

/// The stop is written to the thread, so the chat does not offer to resume a
/// turn the reader ended on purpose.
pub(crate) fn cancel(s: &mut Luma, key: &PanelKey, tx: &mut Tx) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    if let Some(thread) = p
        .thread_id()
        .filter(|_| p.is_streaming())
        .map(str::to_owned)
    {
        p.stopping = true;
        let pending = p.agent.record_stop(thread.clone());
        crate::cancel_turn(s, &thread, tx);
        let key = key.clone();
        s.spawn(pending, move |s, recorded, _| {
            let Some(p) = panel_mut(s, &key) else {
                return;
            };
            p.stopping = false;
            match recorded {
                // Seated only over the same thread, at rest: a reader who
                // moved on or sent again has newer rows.
                Ok(transcript) if p.thread_id() == Some(thread.as_str()) && !p.is_streaming() => {
                    p.seat(transcript);
                }
                Ok(_) => {}
                Err(error) => p.error = Some(error),
            }
        });
    }
    if let Some(p) = panel_mut(s, key) {
        p.settle();
    }
    crate::sync_statuses(s);
}

fn resume(s: &mut Luma, key: &PanelKey) {
    let Some(p) = panel(s, key) else {
        return;
    };
    if !p.resumable() {
        return;
    }
    let Some(thread) = p.thread_id().map(str::to_owned) else {
        return;
    };
    let agent = p.agent.clone();
    let transcript = p.transcript.clone();
    let started = crate::start_turn(s, &thread, transcript, || agent.resume(&thread));
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    match started {
        Ok(since) => {
            p.error = None;
            p.turn = Some(since);
        }
        Err(error) => p.error = Some(error),
    }
    crate::sync_statuses(s);
}

pub(crate) fn send(s: &mut Luma, key: &PanelKey, tx: &mut Tx) {
    let context = crate::turn_context(s, s.workspace.active());
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    if crate::attachments::blocked(p).is_some() {
        return;
    }
    let message = Message {
        text: p.composer.prompt(),
        comments: p.comments.all(),
        attachments: p.composer.files.take(),
        context,
    };
    if message.text.is_empty() && message.comments.is_empty() && message.attachments.is_empty() {
        return;
    }
    p.composer.clear();
    p.comments.clear();
    post(s, key, message, tx);
}

pub(crate) fn send_comment(
    s: &mut Luma,
    key: &PanelKey,
    target: &luma_core::workspace::Target,
    comment: Comment,
    tx: &mut Tx,
) {
    let message = Message {
        text: String::new(),
        comments: vec![comment],
        attachments: Vec::new(),
        context: crate::turn_context(s, Some(target)),
    };
    post(s, key, message, tx);
}

fn post(s: &mut Luma, key: &PanelKey, message: Message, tx: &mut Tx) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    let Some((service, fix)) = p.unready() else {
        p.outbox.hold(message);
        flush(s, key, tx);
        return;
    };
    p.give_back(message);
    s.library.usage(Event::agent_unready(
        service.engine().key(),
        match fix {
            Fix::Install => "install",
            Fix::SignIn => "sign_in",
        },
    ));
    // It may have been done elsewhere, in a terminal or in Settings.
    check(s, key);
}

/// Send what is held if nothing is left to wait for.
pub(crate) fn flush(s: &mut Luma, key: &PanelKey, tx: &mut Tx) {
    if panel(s, key).is_some_and(|p| p.outbox.wait(s, p.opening(), p.is_streaming()).is_none()) {
        deliver(s, key, tx);
    }
}

/// The reader would rather not wait for the analysis.
pub(crate) fn send_now(s: &mut Luma, key: &PanelKey, tx: &mut Tx) {
    if panel(s, key).is_some_and(|p| !p.opening()) {
        deliver(s, key, tx);
    }
}

fn deliver(s: &mut Luma, key: &PanelKey, tx: &mut Tx) {
    let Some(message) = panel_mut(s, key).and_then(|p| p.outbox.take()) else {
        return;
    };
    let context = message.context.clone();
    let prompt = UserPrompt {
        text: message.text.clone(),
        context: Some(TurnContext {
            comments: message.comments.clone(),
            ..context
        }),
        attachments: message.attachments.clone(),
    };
    if !submit(s, key, prompt, tx)
        && let Some(p) = panel_mut(s, key)
    {
        p.give_back(message);
    }
}

pub(crate) fn take_back(s: &mut Luma, key: &PanelKey) {
    if let Some(p) = panel_mut(s, key) {
        p.unsend();
    }
}

/// Steering rather than queueing is the runtime's own shape: the turn places
/// a redirect in the transcript at the engine's next step.
fn submit(s: &mut Luma, key: &PanelKey, prompt: UserPrompt, tx: &mut Tx) -> bool {
    let Some(p) = panel_mut(s, key) else {
        return false;
    };
    if p.selection_saving {
        return false;
    }
    p.model_picker.close();
    if let Some(context) = &prompt.context {
        crate::sent_about(s, context);
    }
    let Some(p) = panel_mut(s, key) else {
        return false;
    };
    // Detached first: a following viewport would jump to the new end, and
    // the prompt glides there instead.
    tx.release_stick_bottom(transcript_key(key));
    tx.scroll_to_bottom(transcript_key(key));
    if let Some(thread) = p
        .thread_id()
        .filter(|_| p.is_streaming())
        .map(str::to_owned)
    {
        p.send_motion.start(prompt.clone());
        chat(s).running.steer(&thread, prompt);
        return true;
    }
    let Some(thread) = p.thread_id().map(str::to_owned) else {
        p.error = Some("The conversation is still opening.".into());
        return false;
    };
    let agent = p.agent.clone();
    let transcript = p.transcript.clone();
    let sent = prompt.clone();
    let started = crate::start_turn(s, &thread, transcript, || agent.turn(&thread, prompt));
    let Some(p) = panel_mut(s, key) else {
        return false;
    };
    let since = match started {
        Ok(since) => since,
        Err(error) => {
            p.error = Some(error);
            return false;
        }
    };
    p.error = None;
    p.send_motion.start(sent);
    p.turn = Some(since);
    crate::sync_statuses(s);
    true
}

/// A suggestion *offers* a question and does not ask it.
pub(crate) fn suggest(s: &mut Luma, key: &PanelKey, prompt: &str, tx: &mut Tx) {
    if let Some(p) = panel_mut(s, key) {
        p.composer.suggest(prompt);
        tx.focus(crate::composer::field_key(key), false);
    }
}

pub(crate) fn on_turn_event(s: &mut Luma, key: &PanelKey, event: &TurnEvent) {
    if let Some(p) = panel_mut(s, key) {
        p.on_event(event);
    }
}

pub(crate) fn on_turn_ended(s: &mut Luma, key: &PanelKey, tx: &mut Tx) {
    let Some(p) = panel_mut(s, key) else {
        return;
    };
    p.settle();
    let read_only = p.read_only;
    // A request handed over during the turn goes now.
    flush(s, key, tx);
    // A reader follows a turn it did not start, so it may have attached late
    // or to a delegation its parent dropped. The rows are the thread's record;
    // end on them.
    if read_only {
        reload(s, key);
    }
    reselect(s, key);
}

/// The thread's selection as the turn left it: a first message from someone
/// who never picked an agent may have moved the thread to one signed in.
fn reselect(s: &mut Luma, key: &PanelKey) {
    let Some(p) = panel(s, key) else {
        return;
    };
    let Some(thread) = p.thread_id().map(str::to_owned) else {
        return;
    };
    let read = p.reads;
    let pending = p.agent.open_thread(thread.clone());
    let key = key.clone();
    s.spawn(pending, move |s, detail, _| {
        let Ok(detail) = detail else {
            return;
        };
        let Some(p) = panel_mut(s, &key) else {
            return;
        };
        if p.reads != read || p.thread_id() != Some(thread.as_str()) || p.selection_saving {
            return;
        }
        p.selection = Selection::from_thread(&detail.thread).ok();
    });
}

fn reload(s: &mut Luma, key: &PanelKey) {
    let Some(p) = panel(s, key) else {
        return;
    };
    let Some(thread) = p.thread_id().map(str::to_owned) else {
        return;
    };
    let pending = p.agent.open_thread(thread.clone());
    let key = key.clone();
    s.spawn(pending, move |s, detail, _| {
        let Ok(detail) = detail else {
            return;
        };
        let Ok(transcript) = Transcript::from_rows(&detail.messages) else {
            return;
        };
        let Some(p) = panel_mut(s, &key) else {
            return;
        };
        if p.thread_id() != Some(thread.as_str()) || p.turn.is_some() || p.transcript == transcript
        {
            return;
        }
        p.seat(transcript);
    });
}

pub(crate) fn toggle_tool(s: &mut Luma, key: &PanelKey, call_id: &str) {
    if let Some(p) = panel_mut(s, key) {
        if !p.expanded.remove(call_id) {
            p.expanded.insert(call_id.to_owned());
        }
        p.bump();
    }
}

pub(crate) fn toggle_work(s: &mut Luma, key: &PanelKey, run: &str) {
    if let Some(p) = panel_mut(s, key) {
        if !p.open_work.remove(run) {
            p.open_work.insert(run.to_owned());
        }
        p.bump();
    }
}

pub(crate) fn toggle_prompt(s: &mut Luma, key: &PanelKey, message: &str) {
    if let Some(p) = panel_mut(s, key) {
        if !p.open_prompts.remove(message) {
            p.open_prompts.insert(message.to_owned());
        }
        p.bump();
    }
}

pub(crate) fn set_usage_open(s: &mut Luma, key: &PanelKey, open: bool) {
    if let Some(p) = panel_mut(s, key) {
        p.usage_open = open;
    }
}

pub(crate) fn transcript_key(key: &PanelKey) -> String {
    format!("{}/transcript", key.scope())
}

fn footer_key(key: &PanelKey) -> String {
    format!("{}/footer", key.scope())
}

/// The one conversation, on whichever page shows it.
pub(crate) fn agent_panel(s: &Luma, cx: &mut Cx<Luma>) -> El {
    let key = PanelKey::Main;
    let mounted = el()
        .key(format!("{}/mount", key.scope()))
        .on_mount(move |s: &mut Luma, _| {
            crate::ensure_panel(s, None);
            crate::sync_statuses(s);
        });
    let body = match panel(s, &key) {
        Some(p) => view(s, p, cx),
        None => col().w_full().h_full(),
    };
    col()
        .key(luma_core::keymap::context::THREAD)
        .w_full()
        .h_full()
        .child(mounted)
        .child(body)
}

pub(crate) fn reader_view(s: &Luma, cx: &mut Cx<Luma>) -> El {
    match panel(s, &PanelKey::Reader) {
        Some(p) => view(s, p, cx),
        None => col().w_full().h_full(),
    }
}

fn view(s: &Luma, p: &Panel, cx: &mut Cx<Luma>) -> El {
    let theme = &p.theme;
    let key = &p.key;
    let has_transcript = !p.transcript.messages.is_empty() || !p.send_motion.pending.is_empty();
    // A read in flight has an empty transcript too, and is not centered.
    let centered = !has_transcript && p.is_open() && !p.read_only;
    let footer = if p.read_only {
        0.0
    } else {
        rune::memo::layout_size(&footer_key(key)).map_or(0.0, |size| size[1])
    };

    let mut plate = col().w_full().h_full().min_h(0.0);
    let mut conversation = col()
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .px(theme::CONTENT_GUTTER);
    if has_transcript {
        conversation = conversation.child(transcript_list(p, footer));
    }
    // The shell lands every change at once (`instant_changes`). A tool's
    // detail folds, and a first send glides the composer to its dock;
    // nothing else in the panel moves on its own.
    plate = plate.child(
        conversation
            .animated_changes()
            .agent_node(NodeRole::Card, "Conversation"),
    );
    if has_transcript && !p.read_only {
        plate = plate.child(tail_cover(footer + theme::CONTENT_GUTTER, !p.at_end));
    }
    if has_transcript && p.adrift {
        plate = plate.child(jump_to_bottom(key, footer, theme).animated_changes());
    }
    if !p.read_only {
        let footer = footer_view(s, p, centered, cx);
        plate = plate.child(if p.composer.place(p.composer_ready()) {
            footer
        } else {
            el().size(0.0, 0.0).clip_soft(0.0).child(footer)
        });
        plate = plate.child(header(p, has_transcript));
        let (drop_key, hover_key) = (key.clone(), key.clone());
        plate = plate
            .on_drop_files(move |s: &mut Luma, paths, _| {
                crate::attachments::hover(s, &drop_key, false);
                crate::attachments::drop_files(s, &drop_key, paths);
            })
            .on_drop_hover(move |s: &mut Luma, over, _| {
                crate::attachments::hover(s, &hover_key, over);
            });
    }
    let gliding = p.transcript.messages.is_empty() && !p.send_motion.pending.is_empty();
    if gliding {
        plate = plate.animated_changes();
    }
    plate.selection_group(true)
}

fn transcript_list(p: &Panel, footer: f32) -> El {
    let key = p.key.clone();
    let pending = p.send_motion.pending.len();
    let room = usize::from(p.send_motion.anchor.is_some());
    let count = p.rows.len() + pending + room;
    let rows = col()
        .key(format!("{}/rows", key.scope()))
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            count,
            64.0,
            {
                let key = key.clone();
                move |s: &Luma, i| match panel(s, &key) {
                    Some(p) => item_id(p, i).into(),
                    None => format!("gone/{i}").into(),
                }
            },
            move |s: &Luma, i| match panel(s, &key) {
                Some(p) => item(s, p, i),
                None => el(),
            },
        );
    col()
        .key(transcript_key(&p.key))
        .w_full()
        .h_full()
        .scroll(ScrollSpec::stick_bottom())
        .on_scroll_offset({
            let scrolled_to = p.scrolled_to.clone();
            move |at: rune::ScrollPos| {
                let following = at.max[1] - at.offset[1] < 1.0;
                scrolled_to.set((!following).then_some(at.offset[1]));
            }
        })
        .on_mount({
            let (scrolled_to, list) = (p.scrolled_to.clone(), transcript_key(&p.key));
            move |_: &mut Luma, tx: &mut Tx| {
                if let Some(y) = scrolled_to.get() {
                    tx.scroll_to_instant(list.clone(), 0.0, y);
                }
            }
        })
        .on_at_bottom_if({
            let key = p.key.clone();
            move |s: &mut Luma, at_end| match panel_mut(s, &key) {
                Some(p) if p.at_end != at_end => {
                    p.at_end = at_end;
                    true
                }
                _ => false,
            }
        })
        .on_scroll_tail_gap_if(theme::SCROLL_BUTTON_THRESHOLD_PX, {
            let key = p.key.clone();
            move |s: &mut Luma, far| match panel_mut(s, &key) {
                Some(p) if p.adrift != far => {
                    p.adrift = far;
                    true
                }
                _ => false,
            }
        })
        .child(
            col()
                .w_full()
                .pt(if p.read_only { 0.0 } else { theme::HEADER_FADE })
                .pb(footer + theme::TRANSCRIPT_TAIL)
                .child(rows),
        )
}

fn item_id(p: &Panel, i: usize) -> String {
    if let Some(id) = p.row_ids.get(i) {
        return id.clone();
    }
    match p.send_motion.pending.get(i - p.rows.len()) {
        Some(pending) => format!("{}/{}", p.key.scope(), pending.id),
        None => format!("{}/room", p.key.scope()),
    }
}

fn item(s: &Luma, p: &Panel, i: usize) -> El {
    let id = item_id(p, i);
    let items = p.rows.len() + p.send_motion.pending.len();
    let trailer = (i + 1 == items).then(|| p.trailer()).flatten();
    let trailer_version = trailer.map(|trailer| {
        (
            trailer.state,
            trailer.since.elapsed().as_secs(),
            trailer.seed,
        )
    });
    if let Some(row_key) = p.rows.get(i).copied() {
        let last_of_turn = p
            .rows
            .get(i + 1)
            .is_none_or(|next| next.turn != row_key.turn);
        let verdict = last_of_turn.then(|| p.turn_verdict(row_key.turn)).flatten();
        let top_gap =
            transcript::top_gap_for(i.checked_sub(1).and_then(|prev| p.rows.get(prev)), &row_key);
        let live = p.live == Some(row_key.turn);
        let thread = p.thread_id().unwrap_or_default();
        let awaiting = chat(s)
            .running
            .live(thread)
            .map(|live| live.awaiting_setup.clone())
            .unwrap_or_default();
        let version = (
            row_key.version,
            live,
            top_gap.to_bits(),
            last_of_turn,
            trailer_version,
            verdict.as_ref().map(|turn| {
                (
                    turn.asked.clone(),
                    turn.verdict.map(|verdict| verdict as u8),
                )
            }),
            p.ui_version.get(),
            awaiting.len(),
        );
        return memo(id.clone(), version, || {
            let (Some(entry), Some(message)) = (
                p.entries.get(row_key.turn),
                p.transcript.messages.get(row_key.turn),
            ) else {
                return el();
            };
            transcript::row_el(
                &row_key,
                entry,
                message,
                &transcript::RowCtx {
                    s,
                    key: &p.key,
                    row_id: &id,
                    live,
                    top_gap,
                    last_of_turn,
                    trailer,
                    expanded: &p.expanded,
                    open_work: &p.open_work,
                    open_prompts: &p.open_prompts,
                    cells: &p.cells,
                    agent: &p.agent,
                    awaiting_setup: &awaiting,
                    verdict,
                    moved: luma_lib::agent::page_moved(&p.transcript.messages, row_key.turn),
                    theme: &p.theme,
                },
            )
        });
    }
    if let Some(pending) = p.send_motion.pending.get(i - p.rows.len()) {
        // The row the turn's own will be: the same gap, column and bubble, so
        // the message does not move when that row replaces it.
        let said = pending.said();
        let mut column =
            col()
                .w_full()
                .max_w(theme::MAX_CONTENT_WIDTH)
                .child(transcript::prompt_body(
                    &said,
                    &id,
                    pending.attached(
                        pending_moved(p, i - p.rows.len()).map(|page| crate::place(s, &page)),
                    ),
                    crate::attachments::sent(
                        s,
                        crate::attachments::SentCtx {
                            key: &p.key,
                            cells: &p.cells,
                            agent: &p.agent,
                        },
                        &pending.prompt.attachments,
                        &p.theme,
                    ),
                    transcript::PromptFold::of(&said, false),
                    &p.theme,
                ));
        if let Some(trailer) = &trailer {
            column = column.child(working::trailer(trailer, &id, &p.theme));
        }
        return col()
            .w_full()
            .pt(transcript::prompt_gap(i == 0))
            .items_center()
            .child(column)
            .agent_node(NodeRole::Text, said);
    }
    el().h(send_room(p))
}

/// The page the `ix`th pending message is sent from, when it is another than
/// the last message's before it.
fn pending_moved(p: &Panel, ix: usize) -> Option<Page> {
    let page_of = |pending: &crate::send_motion::Pending| {
        pending
            .prompt
            .context
            .as_ref()
            .and_then(|context| context.page.clone())
    };
    let page = page_of(p.send_motion.pending.get(ix)?)?;
    let before = p
        .send_motion
        .pending
        .iter()
        .take(ix)
        .rev()
        .find_map(page_of)
        .or_else(|| {
            p.transcript
                .messages
                .iter()
                .rev()
                .filter(|message| message.role == Role::User)
                .filter_map(luma_lib::agent::turn_context_of)
                .find_map(|context| context.page)
        });
    (before.as_ref() != Some(&page)).then_some(page)
}

fn send_room(p: &Panel) -> f32 {
    let Some(anchor) = &p.send_motion.anchor else {
        return 0.0;
    };
    let scope = p.key.scope();
    let anchor_id = format!("{scope}/{anchor}");
    let ids = p.row_ids.iter().cloned().chain(
        p.send_motion
            .pending
            .iter()
            .map(|pending| format!("{scope}/{}", pending.id)),
    );
    let mut height = None::<f32>;
    for id in ids {
        if height.is_none() && !id.starts_with(&anchor_id) {
            continue;
        }
        let measured = rune::memo::layout_size(&id).map_or(0.0, |size| size[1]);
        height = Some(height.unwrap_or(0.0) + measured);
    }
    let viewport = rune::memo::layout_size(&transcript_key(&p.key)).map_or(0.0, |size| size[1]);
    let footer = rune::memo::layout_size(&footer_key(&p.key)).map_or(0.0, |size| size[1]);
    let visible = viewport - footer - theme::HEADER_FADE;
    crate::send_motion::room(visible, height.unwrap_or(0.0))
}

fn header(p: &Panel, has_transcript: bool) -> El {
    let history = {
        luma_ui::icon_button(IconName::Undo, luma_ui::Enabled::Yes)
            .key(format!("{}/history", p.key.scope()))
            .on_press_tx(|s: &mut Luma, tx| crate::history::show(s, tx))
            .agent_node(NodeRole::Button, "Chat history")
    };
    let fresh = {
        let key = p.key.clone();
        luma_ui::icon_button(IconName::Plus, luma_ui::Enabled::from(p.is_open()))
            .key(format!("{}/new", p.key.scope()))
            .on_press(move |s: &mut Luma| new_thread(s, &key))
            .agent_node(NodeRole::Button, "New chat")
    };
    let mut header = el()
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        .h(theme::HEADER_FADE);
    if has_transcript {
        header = header.child(progressive_blur_top(theme::HEADER_FADE));
    }
    header
        .child(
            row()
                .w_full()
                .h(theme::HEADER_HEIGHT)
                .items_center()
                .justify_end()
                .px(theme::SPACE_LG)
                .gap(theme::SPACE_XS)
                .child(history.el())
                .child(fresh.el()),
        )
        .agent_node(NodeRole::Card, "Chat header")
}

fn jump_to_bottom(key: &PanelKey, footer: f32, theme: &Theme) -> El {
    let target = transcript_key(key);
    let chip = luma_ui::float::frosted_pill(
        row()
            .key(format!("{}/jump", key.scope()))
            .h(theme::JUMP_HEIGHT)
            .px(theme::SPACE_MD)
            .gap(theme::SPACE_XS)
            .items_center()
            .cursor(Cursor::Pointer)
            .hover_fill(theme::wash(0.05))
            .child(IconName::ArrowDown.el(13.0).color(theme.text_muted))
            .child(
                text("Jump to latest")
                    .font(luma_ui::fonts::sans(12.5, luma_ui::fonts::MEDIUM).lh(18.0))
                    .color(theme.text),
            )
            .on_press_tx(move |_: &mut Luma, tx| tx.scroll_to_bottom(target.clone()))
            .agent_node(NodeRole::Button, "Jump to bottom"),
    );
    luma_ui::motion::fade_quick(
        row()
            .key(format!("{}/jump-host", key.scope()))
            .pin(
                Some(0.0),
                None,
                Some(0.0),
                Some((footer - theme::SPACE_MD).max(0.0) + theme::CONTENT_GUTTER + 10.0),
            )
            .justify_center()
            .child(chip),
    )
}

/// Stepped `backdrop_blur` bands with feathered `clip_fade` edges give a
/// progressive blur toward the top of the transcript. Two are enough to look
/// smooth, and each is five to nine render passes every time the window
/// redraws, which during playback is every refresh.
fn progressive_blur_top(height: f32) -> El {
    let mut layer = el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    if luma_ui::glass::BACKDROP_BLUR_SUPPORTED {
        for (share, feather, sigma) in [(1.00, 0.60, 2.2), (0.66, 0.50, 9.0)] {
            layer = layer.child(
                el().pin(Some(0.0), Some(0.0), Some(0.0), None)
                    .h(height * share)
                    .clip_fade(0.0, 0.0, 0.0, height * feather)
                    .child(
                        el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                            .backdrop_blur(sigma),
                    ),
            );
        }
    }
    let tint_cap = if luma_ui::glass::BACKDROP_BLUR_SUPPORTED {
        0.65
    } else {
        1.0
    };
    layer.child(
        el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .linear_gradient(std::f32::consts::PI, smoothstep_stops(true, tint_cap)),
    )
}

/// Progressive blur ramp above and behind the composer dock so scrolled
/// transcript text dissolves into glass instead of cutting off hard. The
/// composer is laid straight on it. `covering` is whether there is any text
/// behind it: the blur starts where the transcript's own room at its end
/// does, so without it nothing shows the difference.
fn tail_cover(room: f32, covering: bool) -> El {
    const RAMP: f32 = 30.0;
    const BLUR: f32 = theme::TRANSCRIPT_TAIL - theme::CONTENT_GUTTER;
    let total = room + RAMP;
    let mut cover = el().pin(Some(0.0), None, Some(0.0), Some(0.0)).h(total);
    if covering && luma_ui::glass::BACKDROP_BLUR_SUPPORTED {
        for (extra, feather, sigma) in [(BLUR, 14.0, 3.0), (10.0, 18.0, 13.0)] {
            cover = cover.child(
                el().pin(Some(0.0), None, Some(0.0), Some(0.0))
                    .h(room + extra)
                    .clip_fade(0.0, feather, 0.0, 0.0)
                    .child(
                        el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                            .backdrop_blur(sigma),
                    ),
            );
        }
    }
    let ground = theme::panel_opaque();
    let (ramp_cap, bottom_cap) = if luma_ui::glass::BACKDROP_BLUR_SUPPORTED {
        (0.72, 0.86)
    } else {
        (1.0, 1.0)
    };
    cover
        .child(
            col()
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .child(
                    el().w_full()
                        .h(RAMP)
                        .linear_gradient(std::f32::consts::PI, smoothstep_stops(false, ramp_cap)),
                )
                .child(el().w_full().h(room).linear_gradient(
                    std::f32::consts::PI,
                    vec![
                        (0.0, ground.alpha(ground.a * ramp_cap)),
                        (1.0, ground.alpha(ground.a * bottom_cap)),
                    ],
                )),
        )
        .agent_node(NodeRole::Card, "Transcript tail")
}

/// The panel's ground fading in down the band, or out when `toward_top`, on
/// smoothstep up to `max_alpha`.
fn smoothstep_stops(toward_top: bool, max_alpha: f32) -> Vec<(f32, rune::Color)> {
    let ground = theme::panel_opaque();
    (0..=8)
        .map(|step| {
            let along = step as f32 / 8.0;
            let t = if toward_top { 1.0 - along } else { along };
            (
                along,
                ground.alpha(ground.a * max_alpha * t * t * (3.0 - 2.0 * t)),
            )
        })
        .collect()
}

fn footer_view(s: &Luma, p: &Panel, centered: bool, cx: &mut Cx<Luma>) -> El {
    let theme = &p.theme;
    let key = &p.key;
    let streaming = p.is_streaming();
    let picker = p.selection.as_ref().map(|selection| {
        model_picker::chip(s, key, selection, streaming || p.selection_saving, cx)
    });
    let gauge = p
        .transcript
        .last_request()
        .map(|request| crate::usage::gauge(s, key, &request, p.usage_open, theme));
    let mut column = col()
        .key(footer_key(key))
        .w_full()
        .max_w(theme::MAX_CONTENT_WIDTH);
    if let Some(list) = crate::comments::list(&p.comments, key, theme) {
        column = column.child(list);
    }
    let wait = p.outbox.wait(s, p.opening(), streaming);
    if let Some(held) = crate::outbox::card(&p.outbox, wait, key, theme) {
        column = column.child(held);
    }
    column = column.child(crate::composer::view(s, p, streaming, picker, gauge, theme));
    if p.resumable() {
        column = column.child(resume_strip(key, theme));
    }
    let fix = p.fix_offer().map(|(service, fix)| (service, fix, p.fixing));
    if let Some(strip) = error_strip(p.error.as_deref(), p.error_recorded(), fix, key, theme) {
        column = column.child(strip);
    }
    crate::subagents::pill(&p.subagents, key, &footer_key(key), theme);
    if centered {
        if let Some(trailer) = p.trailer() {
            column = column.child(
                el().pin(Some(0.0), None, None, None)
                    .pt(theme::SPACE_SM)
                    .child(working::trailer(
                        &trailer,
                        &format!("{}/opening", key.scope()),
                        theme,
                    )),
            );
        }
    }
    // Match the composer pill's spring so growing or flipping keeps the bottom
    // edge locked to the dock while the top sweeps cleanly.
    let column = column
        .animated_changes()
        .frame_motion(luma_ui::motion::QUICK);
    let dock = col()
        .key(format!("{}/dock", key.scope()))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .items_center()
        .px(theme::CONTENT_GUTTER)
        // A spring that the column inherits left the composer a fraction of a
        // point off its dock for seconds (measured: 745.03 against 745).
        .motion(rune::Spring::NONE)
        .child(column);
    if centered {
        dock.justify_center()
    } else {
        dock.justify_end().pb(theme::CONTENT_GUTTER)
    }
}

/// Never automatic: a resume spends money, so it waits for the reader.
fn resume_strip(key: &PanelKey, theme: &Theme) -> El {
    let key = key.clone();
    row()
        .h(theme::STATUS_STRIP_HEIGHT)
        .w_full()
        .items_center()
        .justify_between()
        .gap(theme::SPACE_MD)
        .px(theme::SPACE_LG)
        .pt(theme::SPACE_XS)
        .child(
            text("The last turn stopped before it finished.")
                .font(luma_ui::fonts::sans(11.0, luma_ui::fonts::REGULAR))
                .color(theme.text_muted)
                .truncate()
                .shrink(),
        )
        .child(
            luma_ui::button("Resume", luma_ui::Enabled::Yes)
                .key(format!("{}/resume", key.scope()))
                .on_press(move |s: &mut Luma| resume(s, &key))
                .agent_node(NodeRole::Button, "Resume")
                .el(),
        )
}

/// What the strip under the composer says, if anything. A failure the
/// transcript already shows (`recorded`) is not said twice. What has a fix is
/// named in the few words that fit beside its button.
fn strip_text(error: Option<&str>, recorded: bool, fix: Option<(Service, Fix)>) -> Option<String> {
    let error = error?;
    match fix {
        Some((service, Fix::Install)) => Some(format!("{} isn't installed.", service.label())),
        Some((service, Fix::SignIn)) => Some(format!("{} isn't signed in.", service.label())),
        None if recorded => None,
        _ => Some(error.to_string()),
    }
}

fn error_strip(
    error: Option<&str>,
    recorded: bool,
    fix_offer: Option<(Service, Fix, bool)>,
    key: &PanelKey,
    theme: &Theme,
) -> Option<El> {
    let error = strip_text(
        error,
        recorded,
        fix_offer.map(|(service, fix, _)| (service, fix)),
    )?;
    let mut strip = row()
        .h(theme::STATUS_STRIP_HEIGHT)
        .w_full()
        .items_center()
        .justify_between()
        .gap(theme::SPACE_MD)
        .px(theme::SPACE_LG)
        .pt(theme::SPACE_XS)
        .child(
            text(error.clone())
                .font(luma_ui::fonts::sans(11.0, luma_ui::fonts::REGULAR))
                .color(if fix_offer.is_some() {
                    theme.text_muted
                } else {
                    theme.danger
                })
                .truncate()
                .shrink()
                .agent_node(NodeRole::Text, error),
        );
    if let Some((_, fix_kind, running)) = fix_offer {
        let label = match (fix_kind, running) {
            (Fix::SignIn, true) => "Finish in your browser…",
            (Fix::SignIn, false) => "Sign in",
            (Fix::Install, true) => "Installing…",
            (Fix::Install, false) => "Install",
        };
        let key = key.clone();
        strip = strip.child(
            luma_ui::button(label, luma_ui::Enabled::from(!running))
                .key(format!("{}/fix", key.scope()))
                .on_press(move |s: &mut Luma| fix(s, &key))
                .agent_node(NodeRole::Button, label)
                .el(),
        );
    }
    Some(strip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strip_does_not_repeat_a_reason_the_transcript_shows() {
        let reason = Some("Claude Code isn't signed in. Sign in, then send again.");
        let sign_in = Some((Service::Claude, Fix::SignIn));
        // Not on the thread: the strip is the only place it can be read.
        assert_eq!(strip_text(reason, false, None).as_deref(), reason);
        // On the thread: silent, unless it is where the fix is offered.
        assert_eq!(strip_text(reason, true, None), None);
        for recorded in [false, true] {
            let named = strip_text(reason, recorded, sign_in).expect("the fix needs its strip");
            assert!(named.len() < reason.unwrap().len(), "{named}");
            assert_eq!(
                strip_text(reason, recorded, Some((Service::Codex, Fix::Install))).as_deref(),
                Some("Codex isn't installed.")
            );
        }
        assert_eq!(strip_text(None, false, sign_in), None);
    }
}
