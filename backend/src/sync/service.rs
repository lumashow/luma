//! Three long-lived tasks over one `PowerSyncDatabase`: the session watcher
//! (credentials are valid for one account, so an identity change is a
//! reconnect, not a token swap, and a revoked session is announced), the
//! status watcher, and the table watcher that coalesces downloaded writes into
//! one `replica-changed` event.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{FutureExt, StreamExt};
use luma_sync::powersync::{sdk::SyncOptions, Connections, Database, HttpClient};
use sqlx::SqlitePool;
use tokio::sync::{watch, Notify};

use crate::database::local::database::SYNC_FORMAT;
use crate::database::local::venue_graph;
use crate::events::{Event, Events};
use crate::models::sync::{SyncRefusal, SyncStatus};

use super::connector::Connector;
use super::library_lock::LibraryLock;
use super::schema;

/// The session lives in the *state* database, which the SDK's update notifiers
/// do not see — it is a different file. A poll is the honest mechanism; five
/// seconds is far below the cost of a wrong answer (a sign-in that has not
/// started syncing yet).
const SESSION_POLL: Duration = Duration::from_secs(5);

/// How often a connected build asks whether the server's data has moved past
/// it, and what its account has chosen about its chats. A release migrates
/// the server while older builds are running; this is how long one of them
/// goes on applying what it downloads. An account turns chat syncing off on
/// one device; this is how long another goes on uploading them.
const SERVER_POLL: Duration = Duration::from_secs(60);

const COALESCE: Duration = Duration::from_millis(100);

#[derive(Default)]
struct Observed {
    connected: bool,
    uploading: bool,
    downloading: bool,
    last_synced_at: Option<String>,
    caught_up: bool,
    /// The last transport error, logged once when it changes. It is not part
    /// of the status: a connection that keeps failing reads as offline, and
    /// its text is for the log, not for the status bar.
    error: Option<String>,
}

/// Shared by the connection check, the periodic poll and the upload path.
/// A 426 or a newer format stops this build even if an older poll finishes later.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Format {
    #[default]
    Unknown,
    Active(i64),
    UpdateRequired,
}

#[derive(Default)]
pub(super) struct Server(Mutex<Format>);

impl Server {
    fn state(&self) -> std::sync::MutexGuard<'_, Format> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn observe(&self, format: Option<i64>, reader: i64) {
        let mut state = self.state();
        if *state != Format::UpdateRequired {
            *state = match format {
                Some(n) if n > reader => Format::UpdateRequired,
                Some(n) if n > 0 => Format::Active(n),
                _ => Format::Unknown,
            };
        }
    }

    pub(super) fn require_update(&self) {
        *self.state() = Format::UpdateRequired;
    }

    fn outdated(&self) -> bool {
        *self.state() == Format::UpdateRequired
    }

    fn active_format(&self) -> Option<i64> {
        match *self.state() {
            Format::Active(n) => Some(n),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct Service {
    database: Arc<Database>,
    observed: Arc<Mutex<Observed>>,
    server: Arc<Server>,
    session: Arc<Notify>,
    shutdown: watch::Sender<bool>,
}

impl Service {
    /// The whole seam: a host hands over the connections, the state pool and
    /// its event bus, and gets back something that connects when somebody
    /// signs in. Everything about *what* syncs is [`super::schema`], and it is
    /// read from here so a host never names a table.
    pub async fn open(
        connections: Connections,
        state_pool: SqlitePool,
        events: Events,
    ) -> Result<Self, String> {
        let database = connections
            .start(super::schema::schema(), HttpClient::new())
            .await
            .map_err(|error| format!("could not start PowerSync: {error}"))?;
        Self::start(database, state_pool, events)
    }

    pub fn start(
        mut database: Database,
        state_pool: SqlitePool,
        events: Events,
    ) -> Result<Self, String> {
        let tasks = database.take_tasks();
        let database = Arc::new(database);
        let (shutdown, _) = watch::channel(false);
        let service = Self {
            database: Arc::clone(&database),
            observed: Arc::default(),
            server: Arc::default(),
            session: Arc::default(),
            shutdown: shutdown.clone(),
        };
        let lock = LibraryLock::beside(database.sql.connect_options().get_filename());
        let session_database = Arc::clone(&database);
        let session_events = events.clone();
        let session = Arc::clone(&service.session);
        let server = Arc::clone(&service.server);
        let session_shutdown = shutdown.subscribe();
        tokio::spawn(async move {
            // Keep the actors through disconnect. Runtime shutdown can cancel
            // this future before disconnect returns or even before first poll.
            // Locals drop in reverse, so the lock outlives the actors.
            let mut lock = lock;
            let _tasks = tasks;
            sessions(
                session_database,
                state_pool,
                session_events,
                session,
                server,
                &mut lock,
                session_shutdown,
            )
            .await;
        });
        tokio::spawn(statuses(
            Arc::clone(&database),
            Arc::clone(&service.observed),
            shutdown.subscribe(),
        ));
        tokio::spawn(replicas(database, events, shutdown.subscribe()));
        Ok(service)
    }

    #[cfg(test)]
    pub(super) fn server(&self) -> Arc<Server> {
        Arc::clone(&self.server)
    }

    /// The format of the server's data, once the server has said it and while
    /// this build reads it. An edit that older builds cannot read waits on it.
    #[must_use]
    pub fn active_format(&self) -> Option<i64> {
        self.server.active_format()
    }

    /// This process just signed someone in: connect now, not at the next
    /// poll. The poll stays for what this process cannot see — the CLI
    /// signing in against the same library.
    pub fn session_changed(&self) {
        self.session.notify_one();
    }

    /// The app database pool. Writers acquired from it carry the upload
    /// triggers, so this is the only pool application code may write through.
    #[must_use]
    pub fn pool(&self) -> &SqlitePool {
        &self.database.sql
    }

    /// `pending_uploads` is counted rather than remembered: `ps_crud` is the
    /// queue, and any other number would be a second opinion about it.
    pub async fn status(&self) -> Result<SyncStatus, String> {
        let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ps_crud")
            .fetch_one(&self.database.sql)
            .await
            .map_err(|error| error.to_string())?;
        let refused = refusals(&self.database.sql).await?;
        let observed = self.observed.lock().expect("poisoned");
        Ok(SyncStatus {
            connected: observed.connected,
            uploading: observed.uploading,
            downloading: observed.downloading,
            last_synced_at: observed.last_synced_at.clone(),
            caught_up: observed.caught_up,
            pending_uploads: usize::try_from(pending).unwrap_or(0),
            update_required: self.server.outdated(),
            refused,
            media: None,
        })
    }

    /// The rows stay, so a refused
    /// change can still be recovered from `sync_rejections`.
    pub async fn dismiss_refusals(&self) -> Result<(), String> {
        sqlx::query(
            "UPDATE sync_rejections SET dismissed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE dismissed_at IS NULL",
        )
        .execute(&self.database.sql)
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
    }

    /// Signal the watchers to exit. The session owns the SDK tasks until
    /// disconnect finishes or the runtime cancels the session.
    pub fn stop(&self) {
        let _ = self.shutdown.send(true);
    }
}

async fn sessions(
    database: Arc<Database>,
    state_pool: SqlitePool,
    events: Events,
    session: Arc<Notify>,
    server: Arc<Server>,
    lock: &mut LibraryLock,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut current: Option<String> = None;
    let mut revoked = false;
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap_or_default();
    let mut server_asked = tokio::time::Instant::now();
    loop {
        let signed_in = match crate::database::local::auth::get_current_user_id(&state_pool).await {
            Ok(user) => user,
            Err(error) => {
                log::warn!("[sync] could not read the session: {error}");
                None
            }
        };
        // Without the lock this process leaves the account unconnected and asks
        // again at the next poll, so it takes over when the other one quits.
        if signed_in != current && lock.acquire() {
            database.sync.disconnect().await;
            server.observe(None, SYNC_FORMAT);
            server_asked = tokio::time::Instant::now();
            current = signed_in;
            if let Some(principal) = &current {
                // The library on disk may be the last account's — see
                // `evict_other_account` on why that cannot be synced over.
                match crate::database::local::database::evict_other_account(
                    &database.sql,
                    principal,
                )
                .await
                {
                    Ok(true) => events.emit(Event::ReplicaChanged {
                        tables: schema::SYNCED_TABLES
                            .iter()
                            .map(|table| table.name.to_string())
                            .collect(),
                    }),
                    Ok(false) => {}
                    Err(error) => log::error!("[sync] {error}"),
                }
            }
            if let Some(principal) = &current {
                // Before the first upload: a chat this account keeps on its
                // devices must not leave in the queue's opening batch.
                follow_chat_choice(&state_pool, &database.sql, principal).await;
                match Connector::new(
                    database.sync.clone(),
                    database.sql.clone(),
                    state_pool.clone(),
                    Arc::clone(&server),
                ) {
                    // The sync rules declare `owned`, `venue` and `library`
                    // with `auto_subscribe: true`, and `SyncOptions` includes
                    // default streams already — there is nothing to subscribe
                    // to by hand.
                    Ok(connector) => database.sync.connect(SyncOptions::new(connector)).await,
                    Err(error) => log::error!("[sync] {error}"),
                }
            }
        }
        if let Some(principal) = &current {
            if server_asked.elapsed() >= SERVER_POLL {
                server_asked = tokio::time::Instant::now();
                if !server.outdated() {
                    server.observe(server_format(&http, &state_pool).await, SYNC_FORMAT);
                }
                // Asked of a build behind the server too: what it holds
                // back now is not in the queue when it updates.
                follow_chat_choice(&state_pool, &database.sql, principal).await;
            }
        }
        // A build behind the server's data would read it wrongly and have
        // every write refused: stop, rather than let the SDK retry forever.
        if server.outdated() {
            database.sync.disconnect().await;
        }
        announce_revocation(&state_pool, &events, &mut revoked).await;
        tokio::select! {
            _ = shutdown.changed() => break,
            () = session.notified() => {}
            () = tokio::time::sleep(SESSION_POLL) => {}
        }
        if *shutdown.borrow() {
            break;
        }
    }
    // Disconnect sends a command to the download actor. Stopping the SDK
    // in Service::stop races this last command when an old reader exits.
    database.sync.disconnect().await;
}

async fn server_format(http: &reqwest::Client, state_pool: &SqlitePool) -> Option<i64> {
    let token = crate::database::local::auth::get_current_access_token(state_pool)
        .await
        .ok()??;
    super::connector::server_format(
        http,
        &crate::config::postgrest_url(),
        crate::config::SUPABASE_ANON_KEY,
        &token,
    )
    .await
}

async fn follow_chat_choice(state_pool: &SqlitePool, pool: &SqlitePool, principal: &str) {
    let Ok(Some(token)) = crate::database::local::auth::get_current_access_token(state_pool).await
    else {
        return;
    };
    let server = super::supabase::Postgrest::from_config();
    let ask = serde_json::json!({});
    if let Err(error) = super::chats::choices(&server, pool, principal, &token, &ask).await {
        // Offline is the usual reason, and the next poll asks again.
        log::debug!("[sync] could not read the chat choice: {error}");
    }
}

/// The connector's credential fetch is what refreshes the token and so finds
/// out; this loop is where the host hears about it.
pub(crate) async fn announce_revocation(
    state_pool: &SqlitePool,
    events: &Events,
    announced: &mut bool,
) {
    let revoked = match crate::database::local::auth::session_revoked(state_pool).await {
        Ok(revoked) => revoked,
        Err(error) => {
            log::warn!("[sync] could not read the session: {error}");
            return;
        }
    };
    if revoked && !*announced {
        events.emit(Event::SessionRevoked);
    }
    *announced = revoked;
}

async fn statuses(
    database: Arc<Database>,
    observed: Arc<Mutex<Observed>>,
    mut shutdown: watch::Receiver<bool>,
) {
    let updates = database.sync.watch_status();
    futures_util::pin_mut!(updates);
    loop {
        let status = tokio::select! {
            _ = shutdown.changed() => break,
            status = updates.next() => match status {
                Some(status) => status,
                None => break,
            },
        };
        let mut diagnose = false;
        {
            let mut observed = observed.lock().expect("poisoned");
            let was_busy = observed.downloading || observed.uploading;
            observed.connected = status.is_connected();
            observed.downloading = status.is_downloading();
            observed.uploading = status.is_uploading();
            // The SDK keeps "has synced" per stream, and clears it with the
            // data; no stream at all is a database nothing has reached yet.
            let mut streams = status.streams().peekable();
            observed.caught_up =
                streams.peek().is_some() && streams.all(|stream| stream.subscription.has_synced());
            // The SDK retries forever and reports the failure on every tick.
            // Remembering the last one logs it once per change; it is cleared
            // when a direction actually succeeds.
            match status
                .download_error()
                .or_else(|| status.upload_error())
                .map(|error| readable(&error.to_string()))
            {
                Some(error) => {
                    if observed.error.as_deref() != Some(error.as_str()) {
                        log::warn!("[sync] {error}");
                        if error.contains("CONSTRAINT") {
                            diagnose = true;
                        }
                    }
                    observed.error = Some(error);
                }
                None if observed.connected && !observed.downloading && !observed.uploading => {
                    observed.error = None;
                }
                None => {}
            }
            // "Last synced" is the moment the two directions went quiet while
            // connected. The SDK reports it per stream; this is the whole database.
            if was_busy && observed.connected && !observed.downloading && !observed.uploading {
                observed.last_synced_at = Some(chrono::Utc::now().to_rfc3339());
            }
        }
        if diagnose {
            log::warn!("[sync] {}", refused(&database.sql).await);
        }
    }
}

/// The refusals nobody has dismissed, newest first. A hundred is more than a
/// person reads; the count past it is not worth a second query.
async fn refusals(pool: &SqlitePool) -> Result<Vec<SyncRefusal>, String> {
    let rows: Vec<(String, String, String, String, i64, String)> = sqlx::query_as(
        "SELECT id, table_name, row_id, op, status, at FROM sync_rejections
         WHERE dismissed_at IS NULL ORDER BY at DESC LIMIT 100",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(rows
        .into_iter()
        .map(|(id, table, row_id, op, status, at)| SyncRefusal {
            id,
            table,
            row_id,
            op,
            status: u16::try_from(status).unwrap_or(0),
            at,
        })
        .collect())
}

pub(super) const DOWNLOAD_APPLIES: &str = "the waiting download applies; the refusal is elsewhere";

/// A checkpoint is one transaction: one row the local schema will not take
/// rolls the whole thing back, so nothing arrives — and the SDK reports only
/// `CONSTRAINT`, without saying which of thirty tables. This replays the
/// waiting oplog through the same generated statements, in one transaction it
/// then throws away, and stops at the first refusal. Run after a failure,
/// because it is the failure that needs a name; a test also runs it to say
/// that what a device was sent holds together.
pub(super) async fn refused(pool: &SqlitePool) -> String {
    let rows: Vec<(String, String)> =
        match sqlx::query_as("SELECT row_type, data FROM ps_oplog WHERE data IS NOT NULL")
            .fetch_all(pool)
            .await
        {
            Ok(rows) => rows,
            Err(error) => return format!("the waiting download is unreadable: {error}"),
        };
    let mut connection = match pool.acquire().await {
        Ok(connection) => connection,
        Err(error) => return format!("could not replay the download: {error}"),
    };
    // Without the savepoint the replay below would commit what it writes.
    if let Err(error) = sqlx::query("SAVEPOINT diagnose")
        .execute(&mut *connection)
        .await
    {
        return format!("could not open a transaction to replay the download in: {error}");
    }
    let mut verdict = DOWNLOAD_APPLIES.to_owned();
    for (name, data) in rows {
        let Some(table) = schema::table(&name) else {
            continue;
        };
        let Ok(row) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&data)
        else {
            continue;
        };
        let (put, _) = schema::statements(table);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(put));
        for column in table.columns {
            query = query.bind(match row.get(*column) {
                None | Some(serde_json::Value::Null) => None,
                Some(serde_json::Value::String(text)) => Some(text.clone()),
                Some(value) => Some(value.to_string()),
            });
        }
        let id = row
            .get("id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        for _ in 0..table
            .local_defaults
            .iter()
            .flat_map(|(_, fill)| fill.matches('?'))
            .count()
        {
            query = query.bind(Some(id.to_owned()));
        }
        if let Err(error) = query.execute(&mut *connection).await {
            verdict = format!("{name} {id} cannot be written here: {error}");
            break;
        }
    }
    // Foreign keys are deferred, so a parent the sync rules do not ship shows
    // up at the commit the SDK makes and nowhere in the replay above.
    match violations(&mut connection).await {
        Ok(violations) if !violations.is_empty() => {
            verdict = format!("the waiting download has no parent for {violations}");
        }
        Ok(_) => {}
        Err(error) => {
            verdict = format!("{verdict}; the foreign keys could not be checked: {error}")
        }
    }
    if let Err(error) = sqlx::query("ROLLBACK TO diagnose; RELEASE diagnose")
        .execute(&mut *connection)
        .await
    {
        // The replayed rows are still pending on this connection; closing it
        // rather than returning it to the pool is what throws them away.
        drop(connection.detach());
        verdict = format!("{verdict}; the replay could not be rolled back: {error}");
    }
    verdict
}

pub(super) async fn violations(
    connection: &mut sqlx::SqliteConnection,
) -> Result<String, sqlx::Error> {
    let rows: Vec<(String, Option<i64>, String, i64)> = sqlx::query_as("PRAGMA foreign_key_check")
        .fetch_all(&mut *connection)
        .await?;
    Ok(rows
        .iter()
        .map(|(child, _, parent, _)| format!("{child} -> {parent}"))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join(", "))
}

/// A 401 is the one a person can act on: the token this build mints is not one
/// the sync service will accept, which is a sign-in problem however it is
/// spelled downstream. Everything else is passed through — an unfamiliar error
/// in full is more use than a familiar one in the wrong words.
fn readable(error: &str) -> String {
    if error.contains("401") || error.to_lowercase().contains("unauthor") {
        return format!("Sync rejected this sign-in. {error}");
    }
    error.to_owned()
}

async fn replicas(database: Arc<Database>, events: Events, mut shutdown: watch::Receiver<bool>) {
    let updates = database.sync.watch_all_updates();
    futures_util::pin_mut!(updates);
    let mut changed = BTreeSet::new();
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            tables = updates.next() => match tables {
                Some(tables) => changed.extend(
                    tables
                        .into_iter()
                        .filter(|table| schema::table(table).is_some()),
                ),
                None => break,
            },
        }
        if changed.is_empty() {
            continue;
        }
        tokio::time::sleep(COALESCE).await;
        while let Some(Some(tables)) = updates.next().now_or_never() {
            changed.extend(
                tables
                    .into_iter()
                    .filter(|table| schema::table(table).is_some()),
            );
        }
        // After the drain, so a reader that refilled the rig cache from rows
        // the download was replacing drops what it read.
        if changed
            .iter()
            .any(|table| venue_graph::RIG_TABLES.contains(&table.as_str()))
        {
            venue_graph::rig_changed();
        }
        if changed
            .iter()
            .any(|table| crate::inputs::TABLES.contains(&table.as_str()))
        {
            crate::inputs::synced();
        }
        events.emit(Event::ReplicaChanged {
            tables: std::mem::take(&mut changed).into_iter().collect(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Edits that wait for a format may not go by one this build cannot read,
    /// nor by a guess.
    #[test]
    fn the_format_is_active_once_said_and_while_this_build_reads_it() {
        let server = Server::default();
        assert_eq!(server.active_format(), None);
        server.observe(Some(SYNC_FORMAT), SYNC_FORMAT);
        assert_eq!(server.active_format(), Some(SYNC_FORMAT));
        assert!(!server.outdated());
        server.observe(None, SYNC_FORMAT);
        assert_eq!(server.active_format(), None);
        assert!(!server.outdated());
        server.observe(Some(SYNC_FORMAT + 1), SYNC_FORMAT);
        server.observe(Some(SYNC_FORMAT), SYNC_FORMAT);
        assert_eq!(server.active_format(), None);
        assert!(server.outdated());

        let rejected = Server::default();
        rejected.observe(Some(SYNC_FORMAT), SYNC_FORMAT);
        rejected.require_update();
        rejected.observe(None, SYNC_FORMAT);
        assert_eq!(rejected.active_format(), None);
        assert!(rejected.outdated());
    }
}
