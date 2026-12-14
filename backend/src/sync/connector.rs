//! Replay each local PowerSync transaction in one Postgres transaction through
//! `upload_transaction`. The RPC runs as the signed-in user: RLS and existing
//! write/history triggers still own authorization, data format and attribution.
//! A refused transaction is archived locally before its queue entry is completed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use luma_sync::powersync::sdk::{
    error::PowerSyncError, BackendConnector, CrudEntry, PowerSyncCredentials, PowerSyncDatabase,
    UpdateType,
};
use serde_json::Value;
use sqlx::SqlitePool;

use crate::database::local::auth;
use crate::database::local::database::PROJECTION_VERSION;

use super::supabase::FORMAT_HEADER;

/// A connector-side failure, as an `Error` so it can be handed to
/// [`PowerSyncError::upload_error`] — the SDK's only public constructor.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct UploadError(String);

fn upload_error(message: impl Into<String>) -> PowerSyncError {
    PowerSyncError::upload_error(UploadError(message.into()))
}

/// The status the server refuses a build behind its data format with.
const UPDATE_REQUIRED: u16 = 426;

enum Failure {
    /// The server will never accept this transaction: a policy refused it, a
    /// constraint rejected it, or the request itself is malformed. Retrying
    /// would stall every later write behind it forever.
    Rejected { status: u16, body: String },
    /// The network or the server was momentarily unavailable. The SDK retries
    /// the whole transaction with backoff.
    Transient(String),
}

pub struct Connector {
    db: PowerSyncDatabase,
    pool: SqlitePool,
    credentials: Credentials,
    http: reqwest::Client,
    postgrest_url: String,
    powersync_url: String,
    anon_key: String,
    format: i64,
    /// Raised when the server's data is past `format`. Shared with the
    /// service, which reports it and stops connecting.
    outdated: Arc<AtomicBool>,
    /// Keep the same change group when a request is retried after a lost
    /// response. Entries with their own group retain that attribution.
    group: Mutex<Option<(Option<i64>, String)>>,
}

enum Credentials {
    Session(SqlitePool),
    /// A token minted for a test against the container stack, which has no
    /// Supabase auth to sign in through.
    #[cfg(test)]
    Fixed(String),
}

impl Connector {
    pub fn new(
        db: PowerSyncDatabase,
        pool: SqlitePool,
        state_pool: SqlitePool,
        outdated: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        Ok(Self {
            db,
            pool,
            credentials: Credentials::Session(state_pool),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(60))
                .build()
                .map_err(|error| error.to_string())?,
            postgrest_url: crate::config::postgrest_url(),
            powersync_url: crate::config::powersync_url(),
            anon_key: crate::config::SUPABASE_ANON_KEY.to_owned(),
            format: PROJECTION_VERSION,
            outdated,
            group: Mutex::default(),
        })
    }

    #[cfg(test)]
    pub(super) fn with_token(
        db: PowerSyncDatabase,
        pool: SqlitePool,
        token: String,
        postgrest_url: String,
        powersync_url: String,
    ) -> Self {
        Self {
            db,
            pool,
            anon_key: token.clone(),
            credentials: Credentials::Fixed(token),
            http: reqwest::Client::new(),
            postgrest_url,
            powersync_url,
            format: PROJECTION_VERSION,
            outdated: Arc::default(),
            group: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn reading(mut self, format: i64, outdated: Arc<AtomicBool>) -> Self {
        self.format = format;
        self.outdated = outdated;
        self
    }

    async fn behind(&self, token: &str) -> Option<i64> {
        let server = server_format(&self.http, &self.postgrest_url, &self.anon_key, token).await?;
        (server > self.format).then(|| {
            self.outdated.store(true, Ordering::Release);
            server
        })
    }

    async fn token(&self) -> Result<String, PowerSyncError> {
        match &self.credentials {
            Credentials::Session(state_pool) => auth::get_current_access_token(state_pool)
                .await
                .map_err(|error| upload_error(error.to_string()))?
                .ok_or_else(|| upload_error("no signed-in session")),
            #[cfg(test)]
            Credentials::Fixed(token) => Ok(token.clone()),
        }
    }

    fn url(&self, table: &str) -> String {
        format!("{}/{table}", self.postgrest_url.trim_end_matches('/'))
    }

    /// The fallback group for a queued transaction. Key it by its first queue
    /// entry, which is unique even when the SDK supplies no transaction id.
    fn group_of(&self, first_entry: Option<i64>) -> String {
        let mut current = self
            .group
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &*current {
            Some((held, group)) if *held == first_entry => group.clone(),
            _ => {
                let group = uuid::Uuid::new_v4().to_string();
                *current = Some((first_entry, group.clone()));
                group
            }
        }
    }

    async fn send_transaction(&self, operations: &Value) -> Result<(), Failure> {
        let mut token = self
            .token()
            .await
            .map_err(|e| Failure::Transient(e.to_string()))?;
        for attempt in 0..2 {
            let response = self
                .http
                .post(self.url("rpc/upload_transaction"))
                .header("apikey", &self.anon_key)
                .header("Authorization", format!("Bearer {token}"))
                .header("x-luma-build", crate::build())
                .header(FORMAT_HEADER, self.format)
                .json(&serde_json::json!({ "operations": operations }))
                .send()
                .await
                .map_err(|error| Failure::Transient(error.to_string()))?;
            let status = response.status();
            if status.is_success() {
                return Ok(());
            }
            let body = response.text().await.unwrap_or_default();
            let code = status.as_u16();
            if code == 401 && attempt == 0 {
                token = self
                    .token()
                    .await
                    .map_err(|e| Failure::Transient(e.to_string()))?;
                continue;
            }
            // An undeployed RPC must leave the queue intact until the server
            // is upgraded, rather than classify every local edit as refused.
            return Err(if transient(code) || code == 404 {
                Failure::Transient(format!("{code}: {body}"))
            } else {
                Failure::Rejected { status: code, body }
            });
        }
        unreachable!("the retry loop returns on every path")
    }

    /// Archive the original ordered payload, including attribution, and its
    /// visible refusals atomically. If storage fails, keep the upload queued.
    async fn reject_transaction(
        &self,
        entries: &[CrudEntry],
        operations: &Value,
        group: &str,
        status: u16,
        body: &str,
    ) -> Result<(), PowerSyncError> {
        log::warn!(
            "[sync] transaction {group} ({} writes) rejected ({status}): {body}",
            entries.len()
        );
        if status == UPDATE_REQUIRED {
            self.outdated.store(true, Ordering::Release);
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| upload_error(error.to_string()))?;
        sqlx::query(
            "INSERT INTO sync_rejected_transactions(id, operations_json, status, body)
             VALUES (?, ?, ?, ?) ON CONFLICT(id) DO NOTHING",
        )
        .bind(group)
        .bind(operations.to_string())
        .bind(i64::from(status))
        .bind(body)
        .execute(&mut *tx)
        .await
        .map_err(|error| upload_error(error.to_string()))?;
        for entry in entries {
            sqlx::query(
                "INSERT INTO sync_rejections(id, table_name, row_id, op, data_json, status, body, at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
                 ON CONFLICT(id) DO NOTHING",
            )
            .bind(format!("{group}:{}", entry.client_id))
            .bind(&entry.table)
            .bind(&entry.id)
            .bind(op(entry))
            .bind(entry.data.as_ref().map(|data| Value::Object(data.clone()).to_string()))
            .bind(i64::from(status))
            .bind(body)
            .execute(&mut *tx)
            .await
            .map_err(|error| upload_error(error.to_string()))?;
        }
        tx.commit()
            .await
            .map_err(|error| upload_error(error.to_string()))
    }
}

/// The format of the server's data, or `None` when it would not say: no
/// network, or a server from before it had one. The write check is the
/// server's own, so not knowing is not a reason to stay disconnected.
pub(super) async fn server_format(
    http: &reqwest::Client,
    postgrest_url: &str,
    anon_key: &str,
    token: &str,
) -> Option<i64> {
    let response = http
        .post(format!(
            "{}/rpc/data_format",
            postgrest_url.trim_end_matches('/')
        ))
        .header("apikey", anon_key)
        .header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json().await.ok()
}

fn op(entry: &CrudEntry) -> &'static str {
    match entry.update_type {
        UpdateType::Put => "PUT",
        UpdateType::Patch => "PATCH",
        UpdateType::Delete => "DELETE",
    }
}

fn operations(entries: &[CrudEntry], group: &str) -> Value {
    Value::Array(
        entries
            .iter()
            .map(|entry| {
                let mut metadata = entry
                    .metadata
                    .as_deref()
                    .and_then(|json| serde_json::from_str::<Value>(json).ok())
                    .and_then(|value| value.as_object().cloned())
                    .unwrap_or_default();
                if metadata.get("group").and_then(Value::as_str).is_none() {
                    metadata.insert("group".into(), Value::String(group.into()));
                }
                serde_json::json!({
                    "table": entry.table, "id": entry.id, "op": op(entry),
                    "data": entry.data, "metadata": metadata,
                })
            })
            .collect(),
    )
}

fn transient(status: u16) -> bool {
    status >= 500 || status == 408 || status == 429
}

#[async_trait::async_trait]
impl BackendConnector for Connector {
    async fn fetch_credentials(&self) -> Result<PowerSyncCredentials, PowerSyncError> {
        let token = self.token().await?;
        // Before the stream opens: a build behind the server's data would
        // apply rows it reads wrongly.
        if let Some(server) = self.behind(&token).await {
            return Err(upload_error(format!(
                "this build reads data format {} and the server holds format {server}",
                self.format
            )));
        }
        Ok(PowerSyncCredentials {
            endpoint: self.powersync_url.clone(),
            token,
        })
    }

    async fn upload_data(&self) -> Result<(), PowerSyncError> {
        while let Some(transaction) = self.db.next_crud_transaction().await? {
            let group = self.group_of(transaction.crud.first().map(|entry| entry.client_id));
            let operations = operations(&transaction.crud, &group);
            match self.send_transaction(&operations).await {
                Ok(()) => {}
                Err(Failure::Rejected { status, body }) => {
                    self.reject_transaction(&transaction.crud, &operations, &group, status, &body)
                        .await?;
                }
                Err(Failure::Transient(message)) => return Err(upload_error(message)),
            }
            transaction.complete().await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_server_failures_and_backpressure_are_retried() {
        assert!(transient(500) && transient(503) && transient(408) && transient(429));
        assert!(!transient(400) && !transient(401) && !transient(403));
        assert!(!transient(409) && !transient(422));
    }
}
