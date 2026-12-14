//! A model for the agent loop's tests: it answers from a script instead of a
//! network.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use futures_util::stream::{self, BoxStream, StreamExt};

use super::{ModelClient, ModelError, ModelEvent, ModelRequest, StopReason, Usage};

/// A step that does not end with [`ModelEvent::StepEnded`] gets one appended
/// with [`StopReason::EndTurn`] — the loop's contract is that every step ends,
/// and making the script restate it would only invite a hang.
pub struct ScriptedModel {
    steps: Mutex<VecDeque<Vec<ModelEvent>>>,
    seen: Mutex<Vec<ModelRequest>>,
    /// Gap between emitted events. Zero by default, which is what a reducer
    /// test wants — it asserts on the folded result and a delay would only
    /// make it slow.
    cadence: Duration,
}

impl ScriptedModel {
    #[must_use]
    pub fn new(steps: Vec<Vec<ModelEvent>>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
            seen: Mutex::new(Vec::new()),
            cadence: Duration::ZERO,
        }
    }

    /// Emit events this far apart, so a test can act on a turn half-finished:
    /// without it the whole script is ready in one poll. Opt-in rather than a
    /// default so the reducer tests, which assert on the fold, stay instant.
    #[must_use]
    pub fn with_cadence(mut self, cadence: Duration) -> Self {
        self.cadence = cadence;
        self
    }

    /// Every request the loop has made so far, in order — this is how a test
    /// asserts on rehydration without a network.
    #[must_use]
    pub fn requests(&self) -> Vec<ModelRequest> {
        self.seen.lock().expect("poisoned").clone()
    }
}

impl ModelClient for ScriptedModel {
    fn stream(&self, request: ModelRequest) -> BoxStream<'static, Result<ModelEvent, ModelError>> {
        self.seen.lock().expect("poisoned").push(request);
        let mut events = self
            .steps
            .lock()
            .expect("poisoned")
            .pop_front()
            .unwrap_or_default();
        if !matches!(events.last(), Some(ModelEvent::StepEnded { .. })) {
            events.push(ModelEvent::StepEnded {
                stop_reason: StopReason::EndTurn,
                usage: Usage::default(),
            });
        }
        let cadence = self.cadence;
        stream::iter(events.into_iter().map(Ok))
            .then(move |event| async move {
                if !cadence.is_zero() {
                    tokio::time::sleep(cadence).await;
                }
                event
            })
            .boxed()
    }
}
