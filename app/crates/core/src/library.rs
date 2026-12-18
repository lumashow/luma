//! A screen never sees a handler, an `AppServices`, or a runtime:
//! [`luma_lib::dispatch::handlers`] is the *only* way this binary reaches
//! Luma's behavior, and re-implementing a query above it would fork the app.
//!
//! Two runtimes coexist. The UI owns the main thread and its own executors;
//! `sqlx` needs a Tokio reactor. So every command runs on a Tokio runtime
//! this type owns, and [`Library::call`] hands back a future that a UI task
//! can await — a Tokio `JoinHandle` is an ordinary future, so no bridging
//! machinery is needed beyond keeping the runtime alive.
//!
//! The JSON dispatcher beside the typed handlers is for hosts that speak
//! JSON; this one has no reason to encode anything.
//!
//! Two other designs for [`LibraryError`] lost.
//! Returning [`CommandError`] itself is the smaller change, but the ways a
//! call fails *without* reaching a command — the reactor dropped the work, a
//! request was in the wrong shape — are not command errors, and naming
//! them `Internal` with a `{command}: ` prefix would break that type's
//! documented contract that `Display` is a verbatim passthrough. Reading
//! `CommandError::kind()` is the other: it is the escape hatch for a host that
//! serializes the discriminant, and a host linked against the enum that
//! compared strings would throw the conflict's revisions away a second time.

use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use luma_lib::boot::{Boot, Booted, Identity};
use luma_lib::dispatch::{SharedServices, handlers};
use luma_lib::error::CommandError;
use luma_lib::events::{Event, EventSink, Events, Show};
use luma_lib::models::tracks::TrackImportProgress;
use luma_lib::storage::StorageRoot;

mod account;
mod agent;
mod audio;
mod feedback;
mod groups;
mod live;
mod patch;
mod render;
mod scores;
mod settings;
mod sources;
mod stage;
mod tracks;
mod usage;
mod venues;

pub use account::Account;
pub use patch::{Hue, LaserEdits, Lasers, Patch};
pub use scores::ScoreContents;
pub use sources::{SourceLibrary, SourcePlaylist, SourceTrack, TrackSource};
pub use stage::Rig;
pub use tracks::TrackImportRequest;

struct LibraryEvents {
    import_progress: tokio::sync::broadcast::Sender<TrackImportProgress>,
    session_revoked: tokio::sync::broadcast::Sender<()>,
    replica_changed: tokio::sync::broadcast::Sender<Vec<String>>,
    shows: tokio::sync::broadcast::Sender<Show>,
    problem_drafts: tokio::sync::broadcast::Sender<String>,
}

impl EventSink for LibraryEvents {
    /// A send fails only while nobody is subscribed, which drops the event.
    fn emit(&self, event: Event) {
        match event {
            Event::TrackImportState(progress) => {
                let _ = self.import_progress.send(progress);
            }
            Event::ReplicaChanged { tables } => {
                let _ = self.replica_changed.send(tables);
            }
            Event::SessionRevoked => {
                let _ = self.session_revoked.send(());
            }
            Event::AgentShows(show) => {
                let _ = self.shows.send(show);
            }
            Event::ProblemDrafted(note) => {
                let _ = self.problem_drafts.send(note);
            }
        }
    }
}

/// `Display` names the command, because a screen shows one message for a load
/// made of several calls and "not found" alone would not say which one.
#[derive(Debug)]
pub struct LibraryError {
    command: &'static str,
    cause: Cause,
}

#[derive(Debug)]
enum Cause {
    Command(CommandError),
    Shape(String),
    /// The reactor never delivered the answer: the `Library` was dropped
    /// mid-call, or the task panicked.
    Cancelled(String),
}

impl LibraryError {
    /// This is where a caller tells a lost race from a failure worth
    /// reporting: match [`CommandError::Conflict`], whose `expected` and
    /// `found` are the two revisions that disagreed.
    pub fn command(&self) -> Option<&CommandError> {
        match &self.cause {
            Cause::Command(error) => Some(error),
            Cause::Shape(_) | Cause::Cancelled(_) => None,
        }
    }

    /// A call that never reached a command has no prose for a person, and is
    /// a bug.
    pub fn prose(&self) -> String {
        match &self.cause {
            Cause::Command(error) => error.to_string(),
            Cause::Shape(_) | Cause::Cancelled(_) => "Luma could not finish that".to_owned(),
        }
    }

    fn at(command: &'static str, cause: Cause) -> Self {
        Self { command, cause }
    }
}

impl fmt::Display for LibraryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let command = self.command;
        match &self.cause {
            Cause::Command(error) => write!(formatter, "{command}: {error}"),
            Cause::Shape(error) => write!(formatter, "{command}: unexpected shape: {error}"),
            Cause::Cancelled(error) => write!(formatter, "{command} did not complete: {error}"),
        }
    }
}

impl std::error::Error for LibraryError {}

pub struct Library {
    services: SharedServices,
    /// `None` is nobody signed in: the
    /// interval the sign-in screen covers, in which the library's commands
    /// refuse.
    ///
    /// Shared and mutable because identity is no longer fixed for the life of
    /// the process: signing in and signing out both move it, and every row a
    /// screen writes afterwards is stamped with what this says. The database's
    /// `auth_write_admission.active_uid` remains the authority — this is the
    /// cache of it, written through at the three moments it can change.
    ///
    /// One cache, not two: the id and the address it is shown under move
    /// together at every one of those moments, and a screen reading them from
    /// separate places would be able to name the previous account.
    account: Arc<Mutex<Option<Account>>>,
    fixtures_indexed: Arc<std::sync::atomic::AtomicBool>,
    /// Fixed at open: it is a fact about how this process started, and
    /// signing in afterwards does not rewrite it.
    lapsed: Option<String>,
    /// Dropping it cancels in-flight work, so it lives exactly as long as the
    /// `Library`.
    ///
    /// An `Option` only so [`Drop`] can take it and shut it down with a time
    /// limit. It is `Some` for the whole life of the `Library`.
    runtime: Option<tokio::runtime::Runtime>,
    import_progress: tokio::sync::broadcast::Sender<TrackImportProgress>,
    cloud: bool,
    session_revoked: tokio::sync::broadcast::Sender<()>,
    replica_changed: tokio::sync::broadcast::Sender<Vec<String>>,
    shows: tokio::sync::broadcast::Sender<Show>,
    problem_drafts: tokio::sync::broadcast::Sender<String>,
    /// Sent on drop; the reactor going with it is what makes the stop take.
    sync_shutdown: tokio::sync::watch::Sender<bool>,
    /// Session navigation writes are an actor, not detached calls. Its FIFO is
    /// the durable ordering boundary: selecting B after A cannot leave A as
    /// the last-open venue merely because A's SQLite task completed later.
    session_writes: tokio::sync::mpsc::UnboundedSender<SessionWrite>,
}

struct SessionWrite {
    /// The write itself, not yet polled: it runs when the actor reaches it.
    write: std::pin::Pin<Box<dyn Future<Output = Result<(), LibraryError>> + Send>>,
    reply: tokio::sync::oneshot::Sender<Result<(), LibraryError>>,
}

impl Library {
    fn runtime(&self) -> &tokio::runtime::Runtime {
        self.runtime
            .as_ref()
            .expect("the runtime lives as long as the library")
    }

    pub fn tokio(&self) -> tokio::runtime::Handle {
        self.runtime().handle().clone()
    }

    pub fn open() -> Result<Self, String> {
        Self::open_host(false)
    }

    pub fn open_desktop() -> Result<Self, String> {
        Self::open_host(true)
    }

    fn open_host(desktop: bool) -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|error| format!("failed to start the async runtime: {error}"))?;

        let storage = config_dir()?;
        // Before anything resolves a fixture: this fixes which downloaded
        // library the launch reads.
        luma_lib::fixtures::library::use_downloads(&storage);
        let resources_root = luma_lib::resources::resources_root()?;

        // An import's follower reads nothing until phase one hands back the
        // tracks, and every track reports each analysis stage twice; a lagged
        // receiver drops the oldest events, and a row whose stage events were
        // dropped can never settle. Sized for a few hundred tracks in flight.
        let (progress_tx, _) = tokio::sync::broadcast::channel(8192);
        let (session_revoked, _) = tokio::sync::broadcast::channel(4);
        let (replica_changed, _) = tokio::sync::broadcast::channel(64);
        let (shows, _) = tokio::sync::broadcast::channel(4);
        let (problem_drafts, _) = tokio::sync::broadcast::channel(4);
        let events = Events::new(LibraryEvents {
            import_progress: progress_tx.clone(),
            session_revoked: session_revoked.clone(),
            replica_changed: replica_changed.clone(),
            shows: shows.clone(),
            problem_drafts: problem_drafts.clone(),
        });
        let cloud = crate::runtime::Runtime::with(|runtime| runtime.cloud);
        // A process that will not sync opens the database without the SDK entirely: loading its core
        // extension is not free, and a library nobody is replicating has no
        // use for an upload queue.
        let syncing = cloud && !luma_lib::config::powersync_url().is_empty();
        let (services, account, lapsed) = runtime.block_on(async {
            // Auth is never a reason not to open: anything short of a proven
            // principal opens signed out, and the app shows sign-in (see
            // `crate::signin`). Boot is offline — a dead token or an airport
            // is not a launch failure.
            //
            // This host runs the agent, whose only tool is Python, so it
            // resolves the managed environment the way backend tools do.
            let Booted {
                services,
                principal: user_id,
                lapsed,
            } = luma_lib::boot::open(Boot {
                storage,
                resources_root,
                cache_dir: Some(luma_lib::storage::cache_dir()?),
                events: events.clone(),
                identity: Identity::StoredOrSignedOut,
                sync: syncing,
                output: desktop,
                audio: true,
                // Never from a build someone is developing, and never on a
                // library copy: only a released app with the cloud on.
                usage: desktop && cloud && !cfg!(debug_assertions),
            })
            .await?;
            // `current_account` makes no request — see its handler — which is the property this
            // line depends on: boot never touches the network, so a launch on
            // a plane still knows whose library this is.
            //
            // A label that cannot be read is not a launch failure and not a
            // different identity: the id is already proven, so it stands alone.
            let email = match handlers::auth::current_account(&services).await {
                Ok(Some(account)) if Some(&account.id) == user_id.as_ref() => account.email,
                _ => None,
            };
            let account = user_id.map(|id| Account { id, email });
            Ok::<_, String>((services, account, lapsed))
        })?;

        // The desktop sets its Python environment up in the background, which
        // takes minutes on a first launch or after an update changes the
        // requirements. Analysis waits for it instead of failing meanwhile.
        let services = if desktop {
            services.start_python_setup()
        } else {
            services
        };
        // Bytes move on their own clock: audio, stems and album art go through
        // Supabase Storage, not through the row protocol, and a 40 MB stem has
        // nothing to do with a checkpoint.
        let media = syncing.then(|| {
            luma_lib::sync::media::Media::new(
                services.db().0.clone(),
                services.state_pool().clone(),
                services.storage().clone(),
                services.events().clone(),
            )
        });
        let services = match &media {
            Some(media) => services.with_media(media.clone()),
            None => services,
        };
        let services = services.into_shared();
        if desktop {
            let analysis_services = services.clone();
            runtime.spawn(async move {
                if let Err(error) = analysis_services.reconcile_analysis().await {
                    log::error!("startup analysis reconciliation failed: {error}");
                }
            });
        }
        let (sync_shutdown, shutdown_rx) = tokio::sync::watch::channel(false);
        if desktop {
            let output_services = services.clone();
            let output_shutdown = shutdown_rx.clone();
            runtime.spawn(async move {
                output_services.run_output(output_shutdown).await;
            });
        }

        if let Some(media) = media {
            let media_shutdown = shutdown_rx.clone();
            runtime.spawn(async move { media.run(media_shutdown).await });
        }
        drop(shutdown_rx);
        let (session_writes, mut session_write_rx) =
            tokio::sync::mpsc::unbounded_channel::<SessionWrite>();
        runtime.spawn(async move {
            while let Some(write) = session_write_rx.recv().await {
                let result = write.write.await;
                let _ = write.reply.send(result);
            }
        });

        Ok(Self {
            services,
            account: Arc::new(Mutex::new(account)),
            fixtures_indexed: Arc::default(),
            lapsed,
            runtime: Some(runtime),
            import_progress: progress_tx,
            cloud,
            session_revoked,
            replica_changed,
            shows,
            problem_drafts,
            sync_shutdown,
            session_writes,
        })
    }

    /// On this runtime rather than a Rune wake, as the transport poll's `after`
    /// is: it keeps real time, where Rune's clock can be virtual (a headless
    /// run, the inspect socket's `clock`) and stand still.
    pub fn debounce(&self, wait: Duration) -> impl Future<Output = ()> + use<> {
        let task = self.runtime().spawn(async move {
            tokio::time::sleep(wait).await;
        });
        async move {
            task.await.ok();
        }
    }

    /// The returned future is detached from `&self` so a caller can hold it
    /// across a UI task boundary without borrowing the `Library`.
    fn call<T, F, Fut>(
        &self,
        command: &'static str,
        run: F,
    ) -> impl Future<Output = Result<T, LibraryError>> + use<T, F, Fut>
    where
        T: Send + 'static,
        F: FnOnce(SharedServices) -> Fut,
        Fut: Future<Output = Result<T, CommandError>> + Send + 'static,
    {
        self.call_after(command, Duration::ZERO, run)
    }

    /// The wait is here
    /// rather than at the call site because this runtime is the one this
    /// process has real timers on — see [`Self::transport_after`].
    fn call_after<T, F, Fut>(
        &self,
        command: &'static str,
        after: Duration,
        run: F,
    ) -> impl Future<Output = Result<T, LibraryError>> + use<T, F, Fut>
    where
        T: Send + 'static,
        F: FnOnce(SharedServices) -> Fut,
        Fut: Future<Output = Result<T, CommandError>> + Send + 'static,
    {
        self.task(command, move |services| {
            let pending = run(services);
            async move {
                if !after.is_zero() {
                    tokio::time::sleep(after).await;
                }
                pending.await.map_err(refused(command))
            }
        })
    }

    fn task<T, F, Fut>(
        &self,
        name: &'static str,
        work: F,
    ) -> impl Future<Output = Result<T, LibraryError>> + use<T, F, Fut>
    where
        T: Send + 'static,
        F: FnOnce(SharedServices) -> Fut,
        Fut: Future<Output = Result<T, LibraryError>> + Send + 'static,
    {
        let work = work(self.services.clone());
        let usage = self.services.usage().clone();
        let task = self.runtime().spawn(async move {
            let answer = work.await;
            usage::count(&usage, name, &answer);
            answer
        });
        async move {
            task.await
                .map_err(|error| LibraryError::at(name, Cause::Cancelled(error.to_string())))?
        }
    }
}

/// What a call to the owner's accounts answers while this library may not
/// talk to the cloud (`Runtime::cloud` off): the refusal an unreachable
/// server gets, so every caller already handles it. A copied library carries
/// the owner's session; with the cloud off nothing may reach that account.
fn offline() -> CommandError {
    CommandError::Internal("Could not reach Supabase: this library is offline".to_owned())
}

fn refused(command: &'static str) -> impl FnOnce(CommandError) -> LibraryError {
    move |error| LibraryError::at(command, Cause::Command(error))
}

pub fn config_dir() -> Result<StorageRoot, String> {
    match crate::runtime::Runtime::with(|runtime| runtime.config_dir.clone()) {
        Some(path) => Ok(StorageRoot::from_path(path)),
        None => StorageRoot::from_env_default(),
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        let _ = self.sync_shutdown.send(true);
        self.services.stop_sync();
        // A plain drop waits with no limit for every blocking task. PowerSync
        // runs its actors as blocking tasks that stop only when the last
        // handle to its database goes, and a handle that outlives the library
        // made quitting hang. Give them a moment, then let the process go.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(RUNTIME_SHUTDOWN);
        }
    }
}

const RUNTIME_SHUTDOWN: Duration = Duration::from_secs(2);
