use luma_lib::agent::{
    AgentService, Transcript, TurnEvent, UserPrompt,
    engine::catalog::{ModelChoice, Selection, Service},
    engine::plan_usage::PlanUsage,
};
use luma_lib::models::agent_threads::{AgentThread, AgentThreadDetail};

/// Off in a run on a library copy (`LUMA_CLOUD=off`), where reaching a
/// service would act on the owner's accounts.
fn reachable() -> bool {
    luma_core::runtime::Runtime::with(|runtime| runtime.cloud)
}

const UNREACHABLE: &str = "Not reachable in this run (cloud off)";

/// A manual run on a
/// library copy (`LUMA_CLOUD=off`) would run the selected model on the
/// owner's account.
pub(crate) fn turns_refused() -> Option<&'static str> {
    (!reachable()).then_some("The agent is unavailable while the cloud is off.")
}

/// [`AgentService::turn`] hands back a stream whose *work* is polled by
/// whoever reads it, and that work is `sqlx`, which needs the Tokio reactor
/// the host's database runs on. So every call is made on that runtime, and a
/// turn's events are forwarded over a channel.
///
/// The runtime's cancellation contract survives the hop: dropping [`Turn`]
/// closes the channel, the forwarder's next send fails, and it drops the
/// `TurnStream`, which is what cancels the turn, Python cell included.
#[derive(Clone)]
pub struct Agent {
    service: AgentService,
    runtime: tokio::runtime::Handle,
}

impl Agent {
    #[must_use]
    pub fn new(service: AgentService, runtime: tokio::runtime::Handle) -> Self {
        Self { service, runtime }
    }

    pub fn resolve_thread(
        &self,
    ) -> impl std::future::Future<Output = Result<AgentThreadDetail, String>> + use<> {
        let service = self.service.clone();
        let task = self
            .runtime
            .spawn(async move { service.resolve_thread().await.map_err(|e| e.to_string()) });
        async move { task.await.map_err(|error| error.to_string())? }
    }

    /// Not [`Self::resolve_thread`]: that one answers "the newest
    /// conversation", so routing a picked row through it would open that one
    /// rather than the one the reader chose. An id is a conversation's only unambiguous name.
    pub fn open_thread(
        &self,
        thread_id: String,
    ) -> impl std::future::Future<Output = Result<AgentThreadDetail, String>> + use<> {
        let service = self.service.clone();
        let task = self.runtime.spawn(async move {
            service
                .open_thread(&thread_id)
                .await
                .map_err(|e| e.to_string())
        });
        async move { task.await.map_err(|error| error.to_string())? }
    }

    pub fn new_thread(
        &self,
    ) -> impl std::future::Future<Output = Result<AgentThreadDetail, String>> + use<> {
        let service = self.service.clone();
        let task = self
            .runtime
            .spawn(async move { service.new_thread().await.map_err(|e| e.to_string()) });
        async move { task.await.map_err(|error| error.to_string())? }
    }

    pub fn history(
        &self,
    ) -> impl std::future::Future<Output = Result<luma_lib::agent::History, String>> + use<> {
        let service = self.service.clone();
        let task = self
            .runtime
            .spawn(async move { service.history().await.map_err(|e| e.to_string()) });
        async move { task.await.map_err(|error| error.to_string())? }
    }

    pub fn set_selection(
        &self,
        thread_id: String,
        selection: Selection,
    ) -> impl std::future::Future<Output = Result<AgentThread, String>> + use<> {
        let service = self.service.clone();
        let task = self.runtime.spawn(async move {
            service
                .set_thread_selection(&thread_id, selection)
                .await
                .map_err(|error| error.to_string())
        });
        async move { task.await.map_err(|error| error.to_string())? }
    }

    pub fn preferred_selection(
        &self,
    ) -> impl std::future::Future<Output = Result<Option<Selection>, String>> + use<> {
        let service = self.service.clone();
        let task = self.runtime.spawn(async move {
            service
                .preferred_selection()
                .await
                .map_err(|error| error.to_string())
        });
        async move { task.await.map_err(|error| error.to_string())? }
    }

    pub fn models(
        &self,
        service: Service,
    ) -> impl std::future::Future<Output = Result<Vec<ModelChoice>, String>> + use<> {
        let agent = self.service.clone();
        let task = reachable().then(|| {
            self.runtime
                .spawn(async move { agent.models(service).await.map_err(|e| e.to_string()) })
        });
        async move {
            match task {
                Some(task) => task.await.map_err(|e| e.to_string())?,
                None => Err(UNREACHABLE.to_string()),
            }
        }
    }

    pub fn plan_usage(
        &self,
        service: Service,
    ) -> impl std::future::Future<Output = Result<Option<PlanUsage>, String>> + use<> {
        let agent = self.service.clone();
        let task = reachable().then(|| {
            self.runtime
                .spawn(async move { agent.plan_usage(service).await.map_err(|e| e.to_string()) })
        });
        async move {
            match task {
                Some(task) => task.await.map_err(|e| e.to_string())?,
                None => Ok(None),
            }
        }
    }

    /// See [`AgentService::unready`]. A run that reaches no service has its
    /// turns refused for that instead.
    pub fn unready(
        &self,
        service: Service,
    ) -> impl std::future::Future<Output = Option<String>> + use<> {
        let agent = self.service.clone();
        let task = reachable().then(|| {
            self.runtime
                .spawn(async move { agent.unready(service).await.map(|e| e.to_string()) })
        });
        async move { task?.await.ok().flatten() }
    }

    pub fn sign_in(
        &self,
        service: Service,
    ) -> impl std::future::Future<Output = Result<(), String>> + use<> {
        let agent = self.service.clone();
        let task = reachable().then(|| {
            self.runtime
                .spawn(async move { agent.sign_in(service).await.map_err(|e| e.to_string()) })
        });
        async move {
            match task {
                Some(task) => task.await.map_err(|e| e.to_string())?,
                None => Err(UNREACHABLE.to_string()),
            }
        }
    }

    pub fn install(
        &self,
        service: Service,
    ) -> impl std::future::Future<Output = Result<(), String>> + use<> {
        let agent = self.service.clone();
        let task = reachable().then(|| {
            self.runtime
                .spawn(async move { agent.install(service).await.map_err(|e| e.to_string()) })
        });
        async move {
            match task {
                Some(task) => task.await.map_err(|e| e.to_string())?,
                None => Err(UNREACHABLE.to_string()),
            }
        }
    }

    pub fn cached_models(
        &self,
        service: Service,
    ) -> impl std::future::Future<Output = Option<Vec<ModelChoice>>> + use<> {
        let agent = self.service.clone();
        let task = self
            .runtime
            .spawn(async move { agent.cached_models(service).await });
        async move { task.await.ok().flatten() }
    }

    /// An error is the sentence to show the person.
    pub fn attach(
        &self,
        source: luma_lib::agent::attachment::Source,
    ) -> impl std::future::Future<Output = Result<luma_lib::agent::Attachment, String>> + Send + use<>
    {
        let service = self.service.clone();
        let task = self
            .runtime
            .spawn(async move { service.attach(source).await.map_err(|e| e.to_string()) });
        async move { task.await.map_err(|error| error.to_string())? }
    }

    /// Whether this device has the file behind `attachment`.
    pub fn has_attached(
        &self,
        attachment: luma_lib::agent::Attachment,
    ) -> impl std::future::Future<Output = bool> + Send + use<> {
        let service = self.service.clone();
        let task = self
            .runtime
            .spawn(async move { service.has_attached(attachment).await });
        async move { task.await.unwrap_or(false) }
    }

    pub fn figure(
        &self,
        path: String,
    ) -> impl std::future::Future<Output = Result<Vec<u8>, String>> + Send + use<> {
        let service = self.service.clone();
        let task = self
            .runtime
            .spawn(async move { service.figure(&path).await.map_err(|e| e.to_string()) });
        async move { task.await.map_err(|error| error.to_string())? }
    }

    /// The stream is built here rather than inside the spawned
    /// task so its steering handle can be handed back with it — a turn a host
    /// could not redirect would force the composer to lock while one ran.
    #[must_use]
    pub fn turn(&self, thread_id: &str, prompt: UserPrompt) -> Turn {
        self.drive(self.service.turn(thread_id, prompt))
    }

    /// Only on the reader's request.
    #[must_use]
    pub fn resume(&self, thread_id: &str) -> Turn {
        self.drive(self.service.resume(thread_id))
    }

    pub fn record_stop(
        &self,
        thread_id: String,
    ) -> impl std::future::Future<Output = Result<Transcript, String>> + use<> {
        let agent = self.service.clone();
        let task = self.runtime.spawn(async move {
            agent
                .record_stop(&thread_id)
                .await
                .map_err(|e| e.to_string())
        });
        async move { task.await.map_err(|e| e.to_string())? }
    }

    fn drive(&self, mut stream: luma_lib::agent::TurnStream) -> Turn {
        let (events, rx) = tokio::sync::mpsc::unbounded_channel();
        let steer = stream.steering();
        // Drop the stream — which cancels the turn and releases its run lease —
        // as soon as the panel lets go, not at the next event: a long tool
        // call emits nothing, and a send in the meantime would find the
        // thread still locked.
        self.runtime.spawn(async move {
            use futures::{StreamExt as _, future::Either};
            loop {
                let next = std::pin::pin!(stream.next());
                let closed = std::pin::pin!(events.closed());
                match futures::future::select(next, closed).await {
                    Either::Left((Some(event), _)) => {
                        if events.send(event).is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        });
        Turn { events: rx, steer }
    }
}

/// Dropping it cancels the turn.
///
/// Driven by [`crate::running::RunningTurns`], never by a panel.
pub struct Turn {
    pub(crate) events: tokio::sync::mpsc::UnboundedReceiver<TurnEvent>,
    pub(crate) steer: luma_lib::agent::TurnSteer,
}

impl Turn {
    pub async fn next(&mut self) -> Option<TurnEvent> {
        self.events.recv().await
    }

    /// Sending to a turn
    /// that has already ended is a no-op, not an error — the race is ordinary.
    #[must_use]
    pub fn steering(&self) -> luma_lib::agent::TurnSteer {
        self.steer.clone()
    }
}
