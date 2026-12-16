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

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use luma_core::agent_links::ChatStatus;
use luma_core::workspace::Target;
use luma_core::{Action, Area, Event, Luma};
use luma_lib::agent::{ThreadScope, TurnContext, TurnEvent};
use rune::{Cx, El, Tx};

pub use agent::{Agent, Turn};
pub use model_picker::service_logo;
pub use panel::Panel;
use running::{RunningEvent, RunningTurns};

pub const AREA: Area = Area::new("chat")
    .install(|s| {
        s.insert_area(Chat::default());
        s.agent.thread = Some(|s, target| {
            panel(s, &PanelKey::Body(target.clone()))
                .and_then(Panel::thread_id)
                .map(str::to_string)
        });
    })
    .on_action(on_action)
    .on_event(on_event);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PanelKey {
    Body(Target),
    Reader,
}

impl PanelKey {
    pub(crate) fn scope(&self) -> String {
        match self {
            PanelKey::Body(Target::Score { score, .. }) => format!("chat/score/{score}"),
            PanelKey::Body(Target::Venue { venue }) => format!("chat/venue/{venue}"),
            PanelKey::Body(Target::Perform { venue }) => format!("chat/perform/{venue}"),
            PanelKey::Reader => "chat/reader".to_string(),
        }
    }
}

pub struct Chat {
    pub(crate) running: RunningTurns,
    pub(crate) panels: HashMap<PanelKey, Panel>,
    pub(crate) compact: bool,
    pub(crate) escape_stops_turn: bool,
    unseen: HashSet<Target>,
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
            unseen: HashSet::new(),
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

pub(crate) fn front_key(s: &Luma) -> Option<PanelKey> {
    s.workspace.active().cloned().map(PanelKey::Body)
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

pub(crate) fn turn_context(s: &Luma, key: &PanelKey) -> TurnContext {
    let PanelKey::Body(target) = key else {
        return TurnContext {
            scope: None,
            editor: None,
            perform: None,
            comments: Vec::new(),
        };
    };
    TurnContext {
        scope: Some(scope(target)),
        editor: s.agent.editor.and_then(|read| read(s, target)),
        perform: s.agent.perform.and_then(|read| read(s, target)),
        comments: Vec::new(),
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

pub(crate) fn ensure_panel(s: &mut Luma, target: &Target, thread: Option<&str>) {
    let key = PanelKey::Body(target.clone());
    if chat(s).panels.contains_key(&key) {
        if let Some(thread) = thread {
            panel::open_thread(s, &key, thread);
        }
        return;
    }
    let (service, runtime) = s.library.agent_service();
    let agent = Agent::new(service, runtime);
    let compact = chat(s).compact;
    let panel = Panel::new(key.clone(), agent, Some(scope(target)), false, compact);
    chat_mut(s).panels.insert(key.clone(), panel);
    match thread {
        Some(thread) => panel::open_thread(s, &key, thread),
        None => panel::load(s, &key),
    }
}

/// Follow a hand-off: show the place a chat sent a request to, and give that
/// place's chat the request as its next message.
pub fn hand_over(s: &mut Luma, handoff: luma_lib::events::Handoff, tx: &mut Tx) {
    use luma_lib::events::HandoffPlace;
    let venue = handoff.venue_id;
    let target = match handoff.place {
        HandoffPlace::Song { track_id, score_id } => Target::Score {
            venue,
            track: track_id,
            score: score_id,
        },
        HandoffPlace::Perform => Target::Perform { venue },
    };
    s.emit(
        Event::Open {
            target: target.clone(),
            thread: None,
        },
        tx,
    );
    let Some(brief) = handoff.brief else {
        return;
    };
    s.shell.agent_hidden = false;
    ensure_panel(s, &target, None);
    panel::hand_over(s, &PanelKey::Body(target), brief, tx);
}

pub(crate) fn open_reader(s: &mut Luma, thread: &str) {
    let (service, runtime) = s.library.agent_service();
    let agent = Agent::new(service, runtime);
    let key = PanelKey::Reader;
    let compact = chat(s).compact;
    chat_mut(s).panels.insert(
        key.clone(),
        Panel::new(key.clone(), agent, None, true, compact),
    );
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
                let front = s.workspace.active().cloned();
                for key in &following {
                    panel::on_turn_ended(s, key);
                    if let PanelKey::Body(target) = key {
                        if Some(target) != front.as_ref() {
                            chat_mut(s).unseen.insert(target.clone());
                        }
                    }
                }
            }
        }
    }
    sync_statuses(s);
}

pub(crate) fn sync_statuses(s: &mut Luma) {
    let front = s.workspace.active().cloned();
    if let Some(front) = &front {
        chat_mut(s).unseen.remove(front);
    }
    let chat = chat(s);
    let statuses = chat
        .panels
        .iter()
        .filter_map(|(key, panel)| {
            let PanelKey::Body(target) = key else {
                return None;
            };
            let status = if panel.is_streaming() {
                Some(ChatStatus::Working)
            } else {
                chat.unseen.contains(target).then_some(ChatStatus::Finished)
            }?;
            Some((target.clone(), status))
        })
        .collect();
    s.agent.statuses = statuses;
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
            let key = PanelKey::Body(target.clone());
            chat_mut(s).panels.remove(&key);
            chat_mut(s).unseen.remove(target);
            sync_statuses(s);
        }
        Event::SuggestToAgent(prompt) => {
            let Some(key) = front_key(s) else {
                return;
            };
            s.shell.agent_hidden = false;
            panel::suggest(s, &key, prompt, tx);
        }
        Event::Comment {
            target,
            comment,
            send,
        } => {
            let key = PanelKey::Body(target.clone());
            if *send {
                panel::send_comment(s, &key, comment.clone(), tx);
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
        Event::AnalysisMoved(tracks) => {
            let waiting: Vec<PanelKey> = chat(s)
                .panels
                .keys()
                .filter(|key| {
                    matches!(key, PanelKey::Body(Target::Score { track, .. }) if tracks.contains(track))
                })
                .cloned()
                .collect();
            for key in waiting {
                panel::flush(s, &key, tx);
            }
        }
        Event::ReplicaChanged(tables) => {
            if chat(s).history.is_some() && tables.iter().any(|table| table != "drafts") {
                history::refresh(s);
            }
        }
        Event::Open {
            target,
            thread: Some(thread),
        } => ensure_panel(s, target, Some(thread)),
        Event::SignedOut => {
            chat_mut(s).history = None;
            chat_mut(s).subagents = None;
            close_reader(s);
        }
        _ => {}
    }
}
