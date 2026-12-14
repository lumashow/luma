//! A turn belongs to its thread, not to whichever conversation a panel is
//! showing. Switching score, track or chat lets go of the view and leaves the
//! turn running. The live transcript kept here is what gets seated when a
//! panel comes back: the backend writes rows at step boundaries, so a thread
//! read back mid-turn is missing the reply that is being written.
//!
//! A subagent's turn is folded here too, from the [`TurnEvent::Child`] events
//! its parent's turn carries, so a reader opened on the child attaches to it
//! exactly as a panel attaches to its own.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use luma_lib::agent::{Transcript, TurnEvent, TurnSteer, UserPrompt};

use crate::agent::Turn;

/// Each one is a model stream and, often, a Python cell; past a few the reader
/// cannot follow them anyway.
pub const MAX_RUNNING: usize = 4;

#[derive(Debug)]
pub enum RunningEvent {
    Event { thread: String, event: TurnEvent },
    Ended { thread: String },
}

pub(crate) struct Live {
    pub(crate) since: Instant,
    pub(crate) transcript: Transcript,
    /// The turn's `python` calls waiting for the host's Python setup, by call
    /// id. No transcript carries it ([`TurnEvent::PythonSetupWait`]); kept
    /// here so a panel that attaches mid-wait still says why the call is slow.
    pub(crate) awaiting_setup: HashSet<String>,
}

impl Live {
    fn new(since: Instant, transcript: Transcript) -> Self {
        Self {
            since,
            transcript,
            awaiting_setup: HashSet::new(),
        }
    }

    fn fold(&mut self, event: &TurnEvent) {
        luma_lib::agent::apply(&mut self.transcript, event);
        match event {
            TurnEvent::PythonSetupWait {
                call_id,
                waiting: true,
            } => {
                self.awaiting_setup.insert(call_id.clone());
            }
            TurnEvent::PythonSetupWait {
                call_id,
                waiting: false,
            }
            | TurnEvent::ToolCallEnded { call_id, .. } => {
                self.awaiting_setup.remove(call_id);
            }
            _ => {}
        }
    }
}

struct Running {
    /// Which start this is: a reader of an earlier turn on the same thread
    /// can still deliver after a stop and a new send, and is ignored.
    generation: u64,
    /// Aborting the task drops the turn, which cancels it.
    reader: Option<tokio::task::AbortHandle>,
    steer: TurnSteer,
    live: Live,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(reader) = &self.reader {
            reader.abort();
        }
    }
}

struct Child {
    /// The thread whose turn carries this one's events: a running turn or,
    /// for a nested delegation, another child.
    parent: String,
    live: Live,
}

pub(crate) struct Started {
    pub(crate) since: Instant,
    pub(crate) generation: u64,
    pub(crate) events: tokio::sync::mpsc::UnboundedReceiver<TurnEvent>,
}

#[derive(Default)]
pub struct RunningTurns {
    turns: HashMap<String, Running>,
    children: HashMap<String, Child>,
    generations: u64,
}

impl RunningTurns {
    /// `begin` builds the [`Turn`] and runs only once the turn is admitted, so
    /// a refused send never reaches the backend. Refused when [`MAX_RUNNING`]
    /// turns are running, or when this thread's is: a second turn on one
    /// thread is a steer, and inserting it would silently cancel the first.
    pub(crate) fn start(
        &mut self,
        thread: &str,
        transcript: Transcript,
        begin: impl FnOnce() -> Turn,
    ) -> Result<Started, String> {
        if self.turns.contains_key(thread) {
            return Err("This chat is already running.".into());
        }
        if self.turns.len() >= MAX_RUNNING {
            return Err(format!("{MAX_RUNNING} chats are running. Stop one first."));
        }
        let Turn { events, steer } = begin();
        self.generations += 1;
        let since = Instant::now();
        self.turns.insert(
            thread.to_owned(),
            Running {
                generation: self.generations,
                reader: None,
                steer,
                live: Live::new(since, transcript),
            },
        );
        Ok(Started {
            since,
            generation: self.generations,
            events,
        })
    }

    pub(crate) fn attach_reader(
        &mut self,
        thread: &str,
        generation: u64,
        reader: tokio::task::AbortHandle,
    ) {
        match self.turns.get_mut(thread) {
            Some(running) if running.generation == generation => running.reader = Some(reader),
            _ => reader.abort(),
        }
    }

    pub fn steer(&self, thread: &str, prompt: UserPrompt) {
        if let Some(running) = self.turns.get(thread) {
            running.steer.send(prompt);
        }
    }

    /// Also the *end*-of-turn path: a turn that ran out and one the reader
    /// stopped leave the registry in the same state and say so the same way.
    #[must_use]
    pub fn cancel(&mut self, thread: &str) -> Vec<RunningEvent> {
        let mut heard = Vec::new();
        if self.turns.remove(thread).is_some() {
            self.ended(thread, &mut heard);
        }
        heard
    }

    #[must_use]
    pub(crate) fn finished(&mut self, thread: &str, generation: u64) -> Vec<RunningEvent> {
        match self.turns.get(thread) {
            Some(running) if running.generation == generation => self.cancel(thread),
            _ => Vec::new(),
        }
    }

    fn ended(&mut self, thread: &str, heard: &mut Vec<RunningEvent>) {
        let orphans: Vec<String> = self
            .children
            .iter()
            .filter(|(_, child)| child.parent == thread)
            .map(|(id, _)| id.clone())
            .collect();
        for orphan in orphans {
            if self.children.remove(&orphan).is_some() {
                self.ended(&orphan, heard);
            }
        }
        heard.push(RunningEvent::Ended {
            thread: thread.to_owned(),
        });
    }

    /// A subagent's thread is not running: it is its parent's work.
    #[must_use]
    pub fn is_running(&self, thread: &str) -> bool {
        self.turns.contains_key(thread)
    }

    pub(crate) fn live(&self, thread: &str) -> Option<&Live> {
        self.turns
            .get(thread)
            .map(|running| &running.live)
            .or_else(|| self.children.get(thread).map(|child| &child.live))
    }

    #[must_use]
    pub(crate) fn fold(
        &mut self,
        thread: &str,
        generation: u64,
        event: TurnEvent,
    ) -> Vec<RunningEvent> {
        let mut heard = Vec::new();
        if self
            .turns
            .get(thread)
            .is_some_and(|running| running.generation == generation)
        {
            self.fold_into(thread, event, &mut heard);
        }
        heard
    }

    fn fold_into(&mut self, thread: &str, event: TurnEvent, heard: &mut Vec<RunningEvent>) {
        if let TurnEvent::Child {
            thread_id: child,
            event,
        } = event
        {
            return self.fold_child(thread, child, *event, heard);
        }
        let live = match self.turns.get_mut(thread) {
            Some(running) => &mut running.live,
            None => match self.children.get_mut(thread) {
                Some(child) => &mut child.live,
                None => return,
            },
        };
        live.fold(&event);
        heard.push(RunningEvent::Event {
            thread: thread.to_owned(),
            event,
        });
    }

    fn fold_child(
        &mut self,
        parent: &str,
        child: String,
        event: TurnEvent,
        heard: &mut Vec<RunningEvent>,
    ) {
        let ends = matches!(event, TurnEvent::TurnEnded { .. });
        if !self.children.contains_key(&child) {
            if ends || self.live(parent).is_none() {
                return;
            }
            self.children.insert(
                child.clone(),
                Child {
                    parent: parent.to_owned(),
                    live: Live::new(Instant::now(), Transcript::default()),
                },
            );
        }
        self.fold_into(&child, event, heard);
        if ends && self.children.remove(&child).is_some() {
            self.ended(&child, heard);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_lib::agent::Role;
    use tokio::sync::mpsc;

    fn turn() -> (Turn, mpsc::UnboundedReceiver<UserPrompt>) {
        let (_events, rx) = mpsc::unbounded_channel();
        let (steer, steered) = TurnSteer::channel();
        (Turn { events: rx, steer }, steered)
    }

    fn start(running: &mut RunningTurns, thread: &str) -> Result<u64, String> {
        let (turn, _) = turn();
        running
            .start(thread, Transcript::default(), || turn)
            .map(|started| started.generation)
    }

    fn ended(heard: &[RunningEvent]) -> Vec<String> {
        heard
            .iter()
            .filter_map(|event| match event {
                RunningEvent::Ended { thread } => Some(thread.clone()),
                RunningEvent::Event { .. } => None,
            })
            .collect()
    }

    #[test]
    fn a_call_waiting_for_python_setup_is_live_state_of_its_turn() {
        let mut running = RunningTurns::default();
        let generation = start(&mut running, "a").unwrap();
        for call in ["c1", "c2"] {
            let _ = running.fold(
                "a",
                generation,
                TurnEvent::PythonSetupWait {
                    call_id: call.into(),
                    waiting: true,
                },
            );
        }
        assert_eq!(running.live("a").unwrap().awaiting_setup.len(), 2);
        let _ = running.fold(
            "a",
            generation,
            TurnEvent::PythonSetupWait {
                call_id: "c1".into(),
                waiting: false,
            },
        );
        let _ = running.fold(
            "a",
            generation,
            TurnEvent::ToolCallEnded {
                call_id: "c2".into(),
                output: luma_lib::agent::ToolResult::Failed {
                    message: "stopped".into(),
                },
            },
        );
        assert!(running.live("a").unwrap().awaiting_setup.is_empty());
    }

    #[test]
    fn a_turn_nobody_watches_keeps_running() {
        let mut running = RunningTurns::default();
        let generation = start(&mut running, "a").unwrap();
        let _ = running.fold(
            "a",
            generation,
            TurnEvent::MessageStarted {
                id: "m1".into(),
                role: Role::Assistant,
            },
        );
        let _ = running.fold(
            "a",
            generation,
            TurnEvent::TextDelta {
                text: "half a reply".into(),
            },
        );
        assert!(running.is_running("a"));
        assert_eq!(running.live("a").unwrap().transcript.messages.len(), 1);
    }

    #[test]
    fn cancel_drops_the_turn() {
        let mut running = RunningTurns::default();
        start(&mut running, "a").unwrap();
        start(&mut running, "b").unwrap();
        let heard = running.cancel("a");
        assert!(!running.is_running("a"));
        assert!(running.is_running("b"));
        assert_eq!(ended(&heard), ["a"]);
    }

    #[test]
    fn a_stale_reader_cannot_reach_the_next_turn() {
        let mut running = RunningTurns::default();
        let first = start(&mut running, "a").unwrap();
        let _ = running.cancel("a");
        start(&mut running, "a").unwrap();
        let heard = running.fold(
            "a",
            first,
            TurnEvent::MessageStarted {
                id: "m".into(),
                role: Role::Assistant,
            },
        );
        assert!(heard.is_empty());
        assert!(running.finished("a", first).is_empty());
        assert!(running.is_running("a"));
    }

    #[test]
    fn a_finished_turn_leaves() {
        let mut running = RunningTurns::default();
        let generation = start(&mut running, "a").unwrap();
        let heard = running.finished("a", generation);
        assert!(!running.is_running("a"));
        assert_eq!(ended(&heard), ["a"]);
    }

    #[test]
    fn steering_reaches_the_running_turn() {
        let mut running = RunningTurns::default();
        let (turn, mut steered) = turn();
        running.start("a", Transcript::default(), || turn).unwrap();
        running.steer("a", "and the lasers".into());
        assert_eq!(steered.try_recv().unwrap().text, "and the lasers");
    }

    #[test]
    fn the_limit_refuses_without_starting() {
        let mut running = RunningTurns::default();
        for at in 0..MAX_RUNNING {
            start(&mut running, &format!("t{at}")).unwrap();
        }
        let refused = running.start("over", Transcript::default(), || {
            panic!("a refused turn reached the backend")
        });
        assert!(refused.is_err());
        let _ = running.cancel("t0");
        assert!(start(&mut running, "over").is_ok());
    }

    fn child(thread: &str, event: TurnEvent) -> TurnEvent {
        TurnEvent::Child {
            thread_id: thread.into(),
            event: Box::new(event),
        }
    }

    #[test]
    fn a_child_turn_is_live_under_its_own_thread() {
        let mut running = RunningTurns::default();
        let parent = start(&mut running, "parent").unwrap();
        let mut heard = Vec::new();
        for event in [
            TurnEvent::MessageStarted {
                id: "c1".into(),
                role: Role::Assistant,
            },
            TurnEvent::TextDelta {
                text: "half a child reply".into(),
            },
        ] {
            heard.extend(running.fold("parent", parent, child("child", event)));
        }
        let child_events = heard
            .iter()
            .filter(
                |event| matches!(event, RunningEvent::Event { thread, .. } if thread == "child"),
            )
            .count();
        assert_eq!(child_events, 2);
        let live = running.live("child").expect("the child is not live");
        assert_eq!(live.transcript.messages[0].text(), "half a child reply");
        assert!(
            running
                .live("parent")
                .unwrap()
                .transcript
                .messages
                .is_empty(),
            "a child's events reached its parent's transcript"
        );
        assert!(!running.is_running("child"));
        assert!(running.cancel("child").is_empty());
        assert!(running.live("child").is_some());

        let heard = running.fold(
            "parent",
            parent,
            child(
                "child",
                TurnEvent::TurnEnded {
                    outcome: luma_lib::agent::TurnOutcome::Completed,
                },
            ),
        );
        assert!(running.live("child").is_none());
        assert!(running.is_running("parent"));
        assert_eq!(ended(&heard), ["child"]);
    }

    #[test]
    fn stopping_the_parent_ends_its_children() {
        let mut running = RunningTurns::default();
        let parent = start(&mut running, "parent").unwrap();
        let started = TurnEvent::MessageStarted {
            id: "m".into(),
            role: Role::Assistant,
        };
        let _ = running.fold("parent", parent, child("child", started.clone()));
        let _ = running.fold(
            "parent",
            parent,
            child("child", child("grandchild", started)),
        );
        assert!(running.live("grandchild").is_some());
        let mut ended = ended(&running.cancel("parent"));
        assert!(running.live("child").is_none() && running.live("grandchild").is_none());
        ended.sort();
        assert_eq!(ended, ["child", "grandchild", "parent"]);
    }

    #[test]
    fn children_take_no_room_from_the_limit() {
        let mut running = RunningTurns::default();
        let parent = start(&mut running, "t0").unwrap();
        for at in 0..MAX_RUNNING {
            let _ = running.fold(
                "t0",
                parent,
                child(
                    &format!("child{at}"),
                    TurnEvent::MessageStarted {
                        id: "m".into(),
                        role: Role::Assistant,
                    },
                ),
            );
        }
        for at in 1..MAX_RUNNING {
            start(&mut running, &format!("t{at}")).unwrap();
        }
    }

    #[test]
    fn one_turn_per_thread() {
        let mut running = RunningTurns::default();
        start(&mut running, "a").unwrap();
        assert!(start(&mut running, "a").is_err());
        assert!(running.is_running("a"));
    }
}
