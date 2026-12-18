pub mod agent;
mod attachments;
pub mod chip;
mod comments;
pub mod composer;
mod history;
mod model_picker;
mod outbox;
mod panel;
pub mod python_cell;
pub mod running;
mod send_motion;
pub mod subagents;
pub mod theme;
pub mod transcript;
pub mod usage;
pub mod working;

use std::collections::HashMap;
use std::time::Duration;

use luma_core::agent_links::ChatStatus;
use luma_core::workspace::{Mode, Target};
use luma_core::{Action, Area, Event, Luma};
use luma_lib::agent::{Page, ThreadScope, TurnContext, TurnEvent};
use rune::{Cx, El, Tx};

pub use agent::{Agent, Turn};
pub use model_picker::service_logo;
pub use panel::Panel;
use running::{RunningEvent, RunningTurns};

pub const AREA: Area = Area::new("chat")
    .install(|s| s.insert_area(Chat::default()))
    .on_action(on_action)
    .on_event(on_event);

/// One conversation follows the person across the app; the reader shows a
/// subagent's thread beside it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PanelKey {
    Main,
    Reader,
}

impl PanelKey {
    pub(crate) fn scope(&self) -> &'static str {
        match self {
            PanelKey::Main => "chat/main",
            PanelKey::Reader => "chat/reader",
        }
    }
}

pub struct Chat {
    pub(crate) running: RunningTurns,
    pub(crate) panels: HashMap<PanelKey, Panel>,
    pub(crate) compact: bool,
    pub(crate) escape_stops_turn: bool,
    /// The page the conversation's latest turn was sent from, where its
    /// status shows.
    about: Option<Target>,
    /// That turn ended while its page was not in front.
    unseen: bool,
    pub(crate) history: Option<history::ChatHistory>,
    pub(crate) subagents: Option<subagents::Dialog>,
    ticking: bool,
    /// A key event can still land on a field whose body just closed.
    pub(crate) orphan_input: luma_ui::text_input::TextInput,
}

impl Default for Chat {
    fn default() -> Self {
        Self {
            running: RunningTurns::default(),
            panels: HashMap::new(),
            compact: true,
            escape_stops_turn: true,
            about: None,
            unseen: false,
            history: None,
            subagents: None,
            ticking: false,
            orphan_input: luma_ui::text_input::TextInput::composer("", 0.0),
        }
    }
}

pub(crate) fn chat(s: &Luma) -> &Chat {
    s.area::<Chat>()
}

pub(crate) fn chat_mut(s: &mut Luma) -> &mut Chat {
    s.area_mut::<Chat>()
}

pub(crate) fn panel<'a>(s: &'a Luma, key: &PanelKey) -> Option<&'a Panel> {
    chat(s).panels.get(key)
}

pub(crate) fn panel_mut<'a>(s: &'a mut Luma, key: &PanelKey) -> Option<&'a mut Panel> {
    chat_mut(s).panels.get_mut(key)
}

pub fn scope(target: &Target) -> ThreadScope {
    match target {
        Target::Score {
            venue,
            track,
            score,
        } => ThreadScope::track(track, venue, score),
        Target::Venue { venue } => ThreadScope::venue(venue),
        Target::Perform { venue } => ThreadScope::perform(venue),
    }
}

/// The page a turn is about, read back from what it was sent with.
fn target(scope: &ThreadScope) -> Option<Target> {
    use luma_lib::agent::AgentKind;
    let venue = scope.venue_id.clone()?;
    Some(match scope.agent_kind {
        AgentKind::TrackCopilot => Target::Score {
            venue,
            track: scope.subject_id.clone(),
            score: scope.score_id.clone()?,
        },
        AgentKind::VenueRig => Target::Venue { venue },
        AgentKind::PerformSet => Target::Perform { venue },
    })
}

/// What `target` shows, for a turn sent from it; `None` sends from the
/// track list, which has its venue in scope and no subject of its own.
pub(crate) fn turn_context(s: &Luma, target: Option<&Target>) -> TurnContext {
    let Some(target) = target else {
        let tracks = s
            .venues
            .current()
            .filter(|_| s.workspace.mode() == Mode::Arrange);
        return TurnContext {
            scope: tracks.map(ThreadScope::venue),
            page: tracks.map(|_| Page::Songs),
            editor: None,
            perform: None,
            comments: Vec::new(),
            tabs: tracks.map(|venue| tabs(s, venue)).unwrap_or_default(),
        };
    };
    TurnContext {
        scope: Some(scope(target)),
        page: Some(page(target)),
        editor: s.agent.editor.and_then(|read| read(s, target)),
        perform: s.agent.perform.and_then(|read| read(s, target)),
        comments: Vec::new(),
        tabs: tabs(s, target.venue()),
    }
}

/// Arrange's tabs on `venue`, in the order they are shown.
fn tabs(s: &Luma, venue: &str) -> Vec<Page> {
    s.workspace
        .tabs()
        .filter_map(|tab| match tab {
            None => Some(Page::Songs),
            Some(target) => (target.venue() == venue).then(|| page(target)),
        })
        .collect()
}

/// Where a message was sent from, as its note says.
pub(crate) fn place(s: &Luma, page: &Page) -> String {
    match page {
        Page::Songs => "From the track list".into(),
        Page::Rig => "From Rig".into(),
        Page::Live => "From Live".into(),
        Page::Score { track_id, .. } => match s.tracks.get(track_id) {
            Some(row) => format!("From {}", luma_core::tracks::name(row)),
            None => "From a track".into(),
        },
    }
}

fn page(target: &Target) -> Page {
    match target {
        Target::Score { track, score, .. } => Page::Score {
            track_id: track.clone(),
            score_id: score.clone(),
        },
        Target::Venue { .. } => Page::Rig,
        Target::Perform { .. } => Page::Live,
    }
}

pub fn agent_panel(s: &Luma, cx: &mut Cx<Luma>) -> El {
    panel::agent_panel(s, cx)
}

pub fn history_dialog(s: &Luma, cx: &mut Cx<Luma>) -> El {
    history::view(s, cx)
}

pub fn subagents_dialog(s: &Luma, cx: &mut Cx<Luma>) -> El {
    subagents::view(s, cx)
}

/// The conversation, opened on the last one used unless `thread` is named.
pub(crate) fn ensure_panel(s: &mut Luma, thread: Option<&str>) {
    let key = PanelKey::Main;
    if chat(s).panels.contains_key(&key) {
        if let Some(thread) = thread {
            panel::open_thread(s, &key, thread);
        }
        return;
    }
    let (service, runtime) = s.library.agent_service();
    let agent = Agent::new(service, runtime);
    let compact = chat(s).compact;
    let panel = Panel::new(key.clone(), agent, false, compact);
    chat_mut(s).panels.insert(key.clone(), panel);
    match thread {
        Some(thread) => panel::open_thread(s, &key, thread),
        None => panel::load(s, &key),
    }
}

/// Follow `luma.views`: show the page. The conversation's status moves with
/// it, to where the agent now works.
pub fn show(s: &mut Luma, show: luma_lib::events::Show, tx: &mut Tx) {
    let venue = show.venue_id;
    let target = match show.page {
        Page::Songs => None,
        Page::Score { track_id, score_id } => Some(Target::Score {
            venue,
            track: track_id,
            score: score_id,
        }),
        Page::Rig => Some(Target::Venue { venue }),
        Page::Live => Some(Target::Perform { venue }),
    };
    chat_mut(s).about.clone_from(&target);
    sync_statuses(s);
    match target {
        Some(target) => s.emit(
            Event::Open {
                target,
                thread: None,
            },
            tx,
        ),
        None => {
            s.act(Action::ShowTrackList, tx);
        }
    }
}

pub(crate) fn open_reader(s: &mut Luma, thread: &str) {
    let (service, runtime) = s.library.agent_service();
    let agent = Agent::new(service, runtime);
    let key = PanelKey::Reader;
    let compact = chat(s).compact;
    chat_mut(s)
        .panels
        .insert(key.clone(), Panel::new(key.clone(), agent, true, compact));
    panel::open_thread(s, &key, thread);
}

pub(crate) fn close_reader(s: &mut Luma) {
    chat_mut(s).panels.remove(&PanelKey::Reader);
}

pub(crate) fn start_turn(
    s: &mut Luma,
    thread: &str,
    transcript: luma_lib::agent::Transcript,
    begin: impl FnOnce() -> Turn,
) -> Result<std::time::Instant, String> {
    if let Some(refused) = agent::turns_refused() {
        return Err(refused.to_string());
    }
    let started = chat_mut(s).running.start(thread, transcript, begin)?;
    let (since, generation, mut events) = (started.since, started.generation, started.events);
    let app = s.handle().clone();
    let id = thread.to_owned();
    let reader = s.library.tokio().spawn(async move {
        while let Some(event) = events.recv().await {
            let id = id.clone();
            app.update(move |s, tx| {
                let heard = chat_mut(s).running.fold(&id, generation, event);
                hear(s, heard, tx);
            });
        }
        app.update(move |s, tx| {
            let heard = chat_mut(s).running.finished(&id, generation);
            hear(s, heard, tx);
        });
    });
    chat_mut(s)
        .running
        .attach_reader(thread, generation, reader.abort_handle());
    tick(s);
    sync_statuses(s);
    Ok(since)
}

pub(crate) fn cancel_turn(s: &mut Luma, thread: &str, tx: &mut Tx) {
    let heard = chat_mut(s).running.cancel(thread);
    hear(s, heard, tx);
}

fn hear(s: &mut Luma, heard: Vec<RunningEvent>, tx: &mut Tx) {
    for event in heard {
        let thread = match &event {
            RunningEvent::Event { thread, .. } | RunningEvent::Ended { thread } => thread.clone(),
        };
        let following: Vec<PanelKey> = chat(s)
            .panels
            .iter()
            .filter(|(_, panel)| panel.thread_id() == Some(thread.as_str()))
            .map(|(key, _)| key.clone())
            .collect();
        match &event {
            RunningEvent::Event { event, .. } => {
                for key in &following {
                    panel::on_turn_event(s, key, event);
                }
                if matches!(event, TurnEvent::DocumentChanged)
                    && chat(s).running.is_running(&thread)
                {
                    s.emit(Event::DocumentsChanged, tx);
                }
            }
            RunningEvent::Ended { .. } => {
                // Before the panels hear it: a request held for the turn's end
                // starts the next one.
                if following.contains(&PanelKey::Main) {
                    chat_mut(s).unseen = true;
                }
                for key in &following {
                    panel::on_turn_ended(s, key, tx);
                }
            }
        }
    }
    sync_statuses(s);
}

/// The conversation's status, on the page its latest turn was sent from:
/// working while it runs, finished until that page is next in front.
pub(crate) fn sync_statuses(s: &mut Luma) {
    let front = s.workspace.active().cloned();
    let chat = chat_mut(s);
    if front.is_some() && front == chat.about {
        chat.unseen = false;
    }
    let streaming = chat
        .panels
        .get(&PanelKey::Main)
        .is_some_and(Panel::is_streaming);
    let status = if streaming {
        Some(ChatStatus::Working)
    } else {
        chat.unseen.then_some(ChatStatus::Finished)
    };
    s.agent.statuses = chat.about.clone().zip(status).into_iter().collect();
}

/// A turn was sent with `context`: its status shows on the page it names.
pub(crate) fn sent_about(s: &mut Luma, context: &TurnContext) {
    let chat = chat_mut(s);
    chat.about = match context.page {
        Some(Page::Songs) => None,
        _ => context.scope.as_ref().and_then(target),
    };
    chat.unseen = false;
}

fn tick(s: &mut Luma) {
    if std::mem::replace(&mut chat_mut(s).ticking, true) {
        return;
    }
    s.after(Duration::from_secs(1), |s, _| {
        chat_mut(s).ticking = false;
        if chat(s).panels.values().any(Panel::is_streaming) {
            tick(s);
        }
    });
}

fn on_action(s: &mut Luma, action: Action, tx: &mut Tx) -> bool {
    match action {
        Action::DismissOverlay => {
            if chat(s).history.is_some() || chat(s).subagents.is_some() {
                return s.dismiss_overlay(tx);
            }
            false
        }
        _ => false,
    }
}

fn on_event(s: &mut Luma, event: &Event, tx: &mut Tx) {
    // TODO(rig): rig opens the venue body itself, as arrange and live open
    // theirs; until it does, a venue page has no body and so no chat.
    if let Event::Open {
        target: target @ Target::Venue { .. },
        ..
    } = event
        && s.workspace.active() != Some(target)
    {
        s.workspace.open(target.clone(), || ());
    }
    match event {
        Event::Closed(target) => {
            let chat = chat_mut(s);
            if chat.about.as_ref() == Some(target) {
                chat.about = None;
                chat.unseen = false;
            }
            sync_statuses(s);
        }
        Event::SuggestToAgent(prompt) => {
            s.shell.agent_hidden = false;
            ensure_panel(s, None);
            panel::suggest(s, &PanelKey::Main, prompt, tx);
        }
        Event::Comment {
            target,
            comment,
            send,
        } => {
            ensure_panel(s, None);
            let key = PanelKey::Main;
            if *send {
                panel::send_comment(s, &key, target, comment.clone(), tx);
            } else if let Some(panel) = panel_mut(s, &key) {
                panel.comments.add(comment.clone());
            }
        }
        Event::ChatSettings {
            compact_turns,
            escape_stops_turn,
        } => {
            let chat = chat_mut(s);
            chat.escape_stops_turn = *escape_stops_turn;
            if chat.compact != *compact_turns {
                chat.compact = *compact_turns;
                for panel in chat.panels.values_mut() {
                    panel.relayout(*compact_turns);
                }
            }
        }
        Event::AnalysisMoved(_) => panel::flush(s, &PanelKey::Main, tx),
        Event::ReplicaChanged(tables) => {
            if chat(s).history.is_some() && tables.iter().any(|table| table != "drafts") {
                history::refresh(s);
            }
        }
        Event::Open {
            thread: Some(thread),
            ..
        } => ensure_panel(s, Some(thread)),
        Event::SignedOut => {
            chat_mut(s).history = None;
            chat_mut(s).subagents = None;
            close_reader(s);
        }
        _ => {}
    }
}
