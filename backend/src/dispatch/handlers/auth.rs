//! Sign-in, auth session storage, and the identity transitions that hang off
//! them.
//!
//! Sign-in is email OTP and nothing else. Both halves of it live here rather
//! than in a renderer because the host already owns the Supabase endpoint and
//! key, and because verifying a code has to hand its session straight to the
//! identity-switch boundary below without a round trip through a client.
//!
//! Three of the storage commands are session *storage* in name only: writing,
//! reading or clearing the Supabase session key is Luma's identity-switch
//! boundary, and it has to fence every process-global capability (Python
//! workspaces, host audio, render, MIDI devices, stem cache, analysis) against
//! the previous principal before the new one is admitted.
//!
//! Their error strings are contractual — they distinguish "the previous session
//! was restored" from "signed writes remain closed" — so the rollback helpers
//! at the bottom own that prose and no caller re-wraps it.

use sqlx::{Sqlite, SqliteConnection, Transaction};

use crate::dispatch::AppServices;
use crate::error::CommandError;
use crate::usage::Event;

/// Ask Supabase to email a six-digit login code.
///
/// Email OTP is Luma's only sign-in method: no password, no OAuth, no redirect
/// URL. A renderer that owned this call would have to own `SUPABASE_URL` and
/// the anon key too, and the host already does — so both halves of the
/// exchange live here and a renderer only says which email and which code.
pub async fn send_login_code(services: &AppServices, email: String) -> Result<(), CommandError> {
    services.usage.record(Event::sign_in_started());
    let email = email.trim();
    let sent = if plausible_email(email) {
        otp_post(
            "otp",
            &serde_json::json!({ "email": email, "create_user": true }),
        )
        .await
        .map(drop)
    } else {
        Err(SignInFailure::Address)
    };
    sent.map_err(|failure| failure.told(services, "send"))
}

/// Exchange an emailed code for a session, and install it.
///
/// Installation goes through [`set_session_item`] rather than a second
/// persistence path: verifying a code is how a session is *obtained*, but
/// admitting one is an identity switch, and there is exactly one place that
/// fences the process-global capabilities that switch invalidates.
///
/// Returns the principal now admitted, so a caller holding a cached identity
/// does not have to re-derive it from the database it just wrote.
pub async fn verify_login_code(
    services: &AppServices,
    email: String,
    code: String,
) -> Result<String, CommandError> {
    let session = otp_post(
        "verify",
        &serde_json::json!({
            "email": email.trim(),
            "token": code.trim(),
            "type": "email",
        }),
    )
    .await
    .map_err(|failure| failure.told(services, "verify"))?;
    set_session_item(
        services,
        crate::database::local::auth::SUPABASE_SESSION_KEY.to_string(),
        session,
    )
    .await?;
    if let Some(sync) = &services.sync {
        sync.session_changed();
    }
    let principal = crate::database::local::auth::get_current_user_id(&services.state_db.0)
        .await?
        .ok_or_else(|| {
            CommandError::Internal("Supabase accepted the code but installed no session".into())
        })?;
    services.usage.record(Event::sign_in_finished());
    Ok(principal)
}

/// Who this library belongs to: the admitted principal and the address to name
/// it by, or `None` when nobody is signed in.
///
/// Offline by construction — see
/// [`crate::database::local::auth::load_current_account`]. A host reads this at
/// launch, so it must never be a reason a launch fails.
pub async fn current_account(
    services: &AppServices,
) -> Result<Option<crate::database::local::auth::AuthAccount>, CommandError> {
    Ok(crate::database::local::auth::load_current_account(&services.state_db.0).await?)
}

/// Whether the signed-in account has accepted at least `version` of the terms,
/// as the server records it (see `public.terms_accepted`).
pub async fn terms_accepted(services: &AppServices, version: i32) -> Result<bool, CommandError> {
    let accepted: Option<i32> =
        terms_rpc(services, "terms_accepted", serde_json::json!({})).await?;
    Ok(accepted.is_some_and(|v| v >= version))
}

/// Record that the signed-in account accepts `version` of the terms. The
/// server stamps the time, and keeps the first acceptance of a version.
pub async fn accept_terms(services: &AppServices, version: i32) -> Result<(), CommandError> {
    let _held: i32 = terms_rpc(
        services,
        "accept_terms",
        serde_json::json!({ "accepted_version": version }),
    )
    .await?;
    Ok(())
}

/// What an account says about itself: the work it does with light, and how
/// much of it. The words are the server's fixed ones
/// (`supabase/migrations/20261113120000_provenance.sql`); `role_other` is
/// the account's own, for the role `other`. Everything empty is an account
/// that skipped the questions.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileBackground {
    #[serde(default)]
    pub roles: Vec<String>,
    pub role_other: Option<String>,
    pub experience: Option<String>,
}

/// What the signed-in account has said about itself, or `None` if it has not
/// been asked — see `public.profile_background`.
pub async fn profile_background(
    services: &AppServices,
) -> Result<Option<ProfileBackground>, CommandError> {
    terms_rpc(services, "profile_background", serde_json::json!({})).await
}

/// Record what the signed-in account says about itself. An empty answer is
/// a skip, and the account is not asked again.
pub async fn set_profile_background(
    services: &AppServices,
    background: ProfileBackground,
) -> Result<(), CommandError> {
    let _: serde_json::Value = terms_rpc(
        services,
        "set_profile_background",
        serde_json::json!({
            "roles": background.roles,
            "role_other": background.role_other,
            "experience": background.experience,
        }),
    )
    .await?;
    Ok(())
}

/// What an account lets Luma do with what it makes, as the server records it
/// (`supabase/migrations/20261216120000_data_choices.sql`). Both are the
/// account's, on every device it signs in to.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct DataChoices {
    /// Whether its agent conversations sync. Off, each stays on the device
    /// that wrote it ([`crate::sync::chats`]).
    pub sync_chats: bool,
    /// Whether its scores and venues may be used to train models.
    pub train_on_shows: bool,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DataChoice {
    SyncChats,
    TrainOnShows,
}

impl DataChoice {
    /// The argument of `public.set_data_choices` that carries it.
    const fn argument(self) -> &'static str {
        match self {
            Self::SyncChats => "sync_chats",
            Self::TrainOnShows => "train_on_shows",
        }
    }
}

/// What the signed-in account has chosen. This device starts following the
/// chat choice before the answer is returned.
pub async fn data_choices(services: &AppServices) -> Result<DataChoices, CommandError> {
    let choices = terms_rpc(services, "data_choices", serde_json::json!({})).await?;
    follow_chat_choice(services, choices).await
}

/// Record one choice of the signed-in account and return what it now holds.
/// The other choice is left as the server has it, which may not be what
/// this device last read.
pub async fn set_data_choice(
    services: &AppServices,
    choice: DataChoice,
    allowed: bool,
) -> Result<DataChoices, CommandError> {
    let choices = terms_rpc(
        services,
        "set_data_choices",
        serde_json::json!({ choice.argument(): allowed }),
    )
    .await?;
    follow_chat_choice(services, choices).await
}

async fn follow_chat_choice(
    services: &AppServices,
    choices: DataChoices,
) -> Result<DataChoices, CommandError> {
    let uid = crate::database::local::auth::get_current_user_id(&services.state_db.0)
        .await?
        .ok_or_else(|| {
            CommandError::Unauthorized(crate::database::local::auth::SIGN_IN_REQUIRED.to_string())
        })?;
    crate::sync::chats::follow(&services.db.0, &uid, choices.sync_chats).await?;
    Ok(choices)
}

async fn terms_rpc<T: serde::de::DeserializeOwned>(
    services: &AppServices,
    function: &str,
    args: serde_json::Value,
) -> Result<T, CommandError> {
    let token = crate::database::local::auth::get_current_access_token(&services.state_db.0)
        .await?
        .ok_or_else(|| {
            CommandError::Unauthorized(crate::database::local::auth::SIGN_IN_REQUIRED.to_string())
        })?;
    crate::sync::supabase::Postgrest::from_config()
        .rpc(function, &args, &token)
        .await
        .map_err(|error| CommandError::Internal(error.to_string()))
}

/// Whether `email` could be an address at all: one `@`, something before it,
/// and a dotted domain after it. Supabase creates an account for whatever it
/// is sent, so the shapes nobody can receive mail at stop here.
#[must_use]
pub fn plausible_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !email.chars().any(char::is_whitespace)
        && !domain.contains('@')
        && domain.split('.').count() >= 2
        && domain.split('.').all(|label| !label.is_empty())
}

/// Why a sign-in step failed, as the person signing in can act on it. Each
/// is one line of the sign-in column, which clips what does not fit: about
/// sixty characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SignInFailure {
    Address,
    WrongCode,
    TooManyEmails,
    TooManyAttempts,
    EmailNotSent,
    Closed,
    Unreachable,
    Service,
    Other,
}

impl SignInFailure {
    const fn prose(self) -> &'static str {
        match self {
            Self::Address => "That email address doesn't look right.",
            Self::WrongCode => "That code is wrong or has expired. Check it, or send a new one.",
            Self::TooManyEmails => {
                "Too many sign-in emails right now. Wait a minute, then try again."
            }
            Self::TooManyAttempts => "Too many attempts. Wait a minute, then try again.",
            Self::EmailNotSent => "The email could not be sent. Try again in a minute.",
            Self::Closed => "Sign-in is closed right now. Try again later.",
            Self::Unreachable => "Could not reach Luma. Check your connection and try again.",
            Self::Service => "Sign-in is having trouble right now. Try again in a minute.",
            Self::Other => "Sign-in did not work. Try again.",
        }
    }

    /// The failure by a fixed name, for [`crate::usage`].
    const fn slug(self) -> &'static str {
        match self {
            Self::Address => "address",
            Self::WrongCode => "wrong_code",
            Self::TooManyEmails => "too_many_emails",
            Self::TooManyAttempts => "too_many_attempts",
            Self::EmailNotSent => "email_not_sent",
            Self::Closed => "closed",
            Self::Unreachable => "unreachable",
            Self::Service => "service",
            Self::Other => "other",
        }
    }

    /// The error the sign-in column shows, with the failure counted.
    fn told(self, services: &AppServices, step: &'static str) -> CommandError {
        services
            .usage
            .record(Event::sign_in_failed(step, self.slug()));
        CommandError::Internal(self.prose().into())
    }

    /// GoTrue names its failures in `error_code`; the status is the fallback
    /// for a proxy or an older server that sends none. `/verify` refuses a
    /// wrong code and a spent one with the same 403.
    fn of(endpoint: &str, status: reqwest::StatusCode, body: &str) -> Self {
        let code = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|value| value.get("error_code")?.as_str().map(str::to_owned));
        match (code.as_deref(), status.as_u16()) {
            (Some("otp_expired"), _) => Self::WrongCode,
            (Some("over_email_send_rate_limit"), _) => Self::TooManyEmails,
            (Some("over_request_rate_limit"), _) | (_, 429) => Self::TooManyAttempts,
            (
                Some(
                    "validation_failed" | "email_address_invalid" | "email_address_not_authorized",
                ),
                _,
            ) => Self::Address,
            (Some("signup_disabled" | "otp_disabled" | "email_provider_disabled"), _) => {
                Self::Closed
            }
            (_, 401 | 403) if endpoint == "verify" => Self::WrongCode,
            (_, 500..) if endpoint == "otp" => Self::EmailNotSent,
            (_, 500..) => Self::Service,
            _ => Self::Other,
        }
    }
}

/// One POST to a GoTrue endpoint that answers with JSON, returned verbatim.
///
/// Verbatim matters: `/verify`'s body *is* the session blob the host persists,
/// and re-serializing it through a typed struct would drop whatever fields
/// Supabase added since — the very bytes the principal proof is a hash of.
///
/// A failure is told in Luma's words and the server's own are logged: GoTrue
/// says "magic link" for a code, and a proxy can answer with a page.
async fn otp_post(endpoint: &str, body: &serde_json::Value) -> Result<String, SignInFailure> {
    let response = crate::database::local::auth::SupabaseAuthServer::new()
        .map_err(|error| {
            log::warn!("sign-in {endpoint}: {error}");
            SignInFailure::Other
        })?
        .request(reqwest::Method::POST, endpoint)
        .json(body)
        .send()
        .await
        .map_err(|error| {
            log::warn!("sign-in {endpoint}: {error}");
            SignInFailure::Unreachable
        })?;
    let status = response.status();
    let text = response.text().await.map_err(|error| {
        log::warn!("sign-in {endpoint}: unreadable response: {error}");
        SignInFailure::Service
    })?;
    if !status.is_success() {
        log::warn!("sign-in {endpoint}: {status}: {text}");
        return Err(SignInFailure::of(endpoint, status, &text));
    }
    Ok(text)
}

/// Read one session item. For the Supabase session key this is a *getter with
/// write side effects*: Supabase's storage adapter calls it on client
/// construction, so legacy-state bootstrap, token refresh and write-admission
/// arming all hang off it.
pub async fn get_session_item(
    services: &AppServices,
    key: String,
) -> Result<Option<String>, CommandError> {
    let state = &services.state_db;
    let db = &services.db;
    if key != crate::database::local::auth::SUPABASE_SESSION_KEY {
        return Ok(crate::database::local::auth::get_session_item(&state.0, &key).await?);
    }
    let mut session_guard = state
        .0
        .acquire()
        .await
        .map_err(|error| format!("Failed to lock authenticated session: {error}"))?;
    if crate::database::local::auth::recover_committed_signout(&db.0, &mut session_guard).await? {
        return Ok(
            crate::database::local::auth::load_renderer_session_for_connection(&mut session_guard)
                .await?
                .map(|(session, _)| session),
        );
    }
    drop(session_guard);

    // Bootstrap legacy state or refresh a proven expiring token while the
    // identity-transition lock excludes account switches and sync work.
    crate::database::local::auth::get_session_item(&state.0, &key).await?;
    let mut session_guard = state
        .0
        .acquire()
        .await
        .map_err(|error| format!("Failed to lock authenticated session: {error}"))?;
    let recovered =
        crate::database::local::auth::recover_committed_signout(&db.0, &mut session_guard).await?;
    let renderer =
        crate::database::local::auth::load_renderer_session_for_connection(&mut session_guard)
            .await?;
    if !recovered {
        let principal = renderer
            .as_ref()
            .and_then(|(_, principal)| principal.as_ref())
            .map(|principal| principal.user_id.as_str());
        crate::database::local::auth::arm_write_admission_for_identity_switch(&db.0, principal)
            .await?;
    }
    Ok(renderer.map(|(session, _)| session))
}

/// Write one session item. For the Supabase session key this classifies the
/// write as a credential refresh (same principal — keep every live capability)
/// or an identity switch (different principal — fence and reset all of them),
/// with staged rollback on either path.
pub async fn set_session_item(
    services: &AppServices,
    key: String,
    value: String,
) -> Result<(), CommandError> {
    let state = &services.state_db;
    let db = &services.db;
    let analysis_tasks = &services.analysis_tasks;
    if key == crate::database::local::auth::SUPABASE_SESSION_KEY {
        let validated = crate::database::local::auth::validate_supabase_session(&value).await?;
        let principal = validated.principal();
        let mut session_guard = state
            .0
            .acquire()
            .await
            .map_err(|error| format!("Failed to lock authenticated session: {error}"))?;
        crate::database::local::auth::recover_committed_signout(&db.0, &mut session_guard).await?;
        let replacement = crate::database::local::auth::session_replacement_kind_for_connection(
            &mut session_guard,
            &principal,
        )
        .await?;
        let admission_backup =
            crate::database::local::auth::capture_write_admission(&db.0, &mut session_guard)
                .await?;

        // Supabase routinely emits TOKEN_REFRESHED for the same user. The
        // sync lock and reserved StateDb connection serialize that credential
        // rotation; app-database authority and every live capability remain
        // the same, so resetting Python/audio/render state would be wrong.
        if replacement == crate::database::local::auth::SessionReplacementKind::CredentialRefresh {
            crate::database::local::auth::replace_session_for_connection(
                &mut session_guard,
                &validated,
            )
            .await?;
            return Ok(());
        }

        let backup =
            crate::database::local::auth::capture_auth_state_for_connection(&mut session_guard)
                .await?;
        // Imports may have published a phase-one track row and still own a
        // cancellation rollback. Drain them while the old principal remains
        // admitted; closing admission first would make the compensating
        // deletion fail and strand both the row and managed audio.
        let _analysis_barrier = match analysis_tasks.suspend_for_identity_switch().await {
            Ok(barrier) => barrier,
            Err(error) => {
                return Err(rollback_auth_switch(
                    &db.0,
                    &mut session_guard,
                    &backup,
                    &admission_backup,
                    error,
                )
                .await);
            }
        };
        // Closing app-database admission is the first cross-identity commit
        // fence after import compensation. Its write lock waits out every
        // other admitted operation and prevents a later host effect from
        // racing in after process-global caches are cleared.
        crate::database::local::auth::suspend_write_admission(&db.0, &admission_backup).await?;
        let _workspace_barrier = services.reset_identity().await;
        if let Err(error) = crate::database::local::auth::replace_session_for_connection(
            &mut session_guard,
            &validated,
        )
        .await
        {
            return Err(rollback_auth_switch(
                &db.0,
                &mut session_guard,
                &backup,
                &admission_backup,
                error,
            )
            .await);
        }
        match crate::database::local::auth::arm_write_admission_for_identity_switch(
            &db.0,
            Some(&principal.user_id),
        )
        .await
        {
            Ok(_) => {}
            Err(error) => {
                return Err(rollback_auth_switch(
                    &db.0,
                    &mut session_guard,
                    &backup,
                    &admission_backup,
                    error,
                )
                .await);
            }
        };
        Ok(())
    } else {
        Ok(crate::database::local::auth::set_session_item(&state.0, &key, &value).await?)
    }
}

/// Clear one session item. Clearing the Supabase session key is the *sign-out*
/// transition, not a cache delete.
///
/// SMELL: unlike [`set_session_item`]'s identity-switch branch, this path does
/// not call [`AppServices::reset_identity`]. It relies on the caller running
/// [`wipe_database`] first. The asymmetry is load-bearing only by convention.
pub async fn remove_session_item(services: &AppServices, key: String) -> Result<(), CommandError> {
    let state = &services.state_db;
    let db = &services.db;
    if key == crate::database::local::auth::SUPABASE_SESSION_KEY {
        let mut session_guard = state
            .0
            .acquire()
            .await
            .map_err(|error| format!("Failed to lock authenticated session: {error}"))?;
        crate::database::local::auth::recover_committed_signout(&db.0, &mut session_guard).await?;
        let backup =
            crate::database::local::auth::capture_auth_state_for_connection(&mut session_guard)
                .await?;
        let admission_backup =
            crate::database::local::auth::capture_write_admission(&db.0, &mut session_guard)
                .await?;
        crate::database::local::auth::suspend_write_admission(&db.0, &admission_backup).await?;
        if let Err(error) = crate::database::local::auth::consume_signout_transition_and_clear_session_for_connection(
            &mut session_guard,
        )
        .await
        {
            return Err(rollback_auth_switch(
                &db.0,
                &mut session_guard,
                &backup,
                &admission_backup,
                error,
            )
            .await);
        }
        match crate::database::local::auth::arm_write_admission_for_identity_switch(&db.0, None)
            .await
        {
            Ok(_) => {}
            Err(error) => {
                return Err(rollback_auth_switch(
                    &db.0,
                    &mut session_guard,
                    &backup,
                    &admission_backup,
                    error,
                )
                .await);
            }
        };
        return Ok(());
    }
    Ok(crate::database::local::auth::remove_session_item(&state.0, &key).await?)
}

/// Undo an identity switch that failed before the replacement was admitted.
///
/// Returns the error rather than a `Result`: every path here is a failure, and
/// the value is which failure the caller reports. The three messages are a
/// contract — "restored", "signed writes remain disabled" and "refusing stale
/// rollback" mean different things to a user staring at a sign-in dialog.
async fn rollback_auth_switch(
    pool: &sqlx::SqlitePool,
    connection: &mut SqliteConnection,
    backup: &crate::database::local::auth::AuthStateBackup,
    admission_backup: &crate::database::local::auth::WriteAdmissionSnapshot,
    cause: String,
) -> CommandError {
    if let Err(rollback_error) =
        crate::database::local::auth::restore_auth_state_for_connection(connection, backup).await
    {
        return CommandError::Internal(format!(
            "Authenticated identity switch failed: {cause}. Restoring the previous session also failed; signed writes remain disabled: {rollback_error}"
        ));
    }
    if let Err(rollback_error) =
        crate::database::local::auth::restore_write_admission(pool, admission_backup).await
    {
        return CommandError::Internal(format!(
            "Authenticated identity switch failed: {cause}. The previous session was restored, but restoring its write admission failed; signed writes remain disabled: {rollback_error}"
        ));
    }
    CommandError::Internal(format!(
        "Authenticated identity switch failed and the previous session was restored: {cause}"
    ))
}

/// Sign out's host-side commit boundary: it closes this device's write
/// admission for the signed-in account and deletes nothing. Venues, songs and
/// their analysis stay as that account's cache, hidden until it signs in
/// again (`auth_visible_tracks`, `auth_venue_access`), so a song that has not
/// finished uploading is still here to upload.
pub async fn wipe_database(services: &AppServices) -> Result<(), CommandError> {
    let db = &services.db;
    let state = &services.state_db;
    let analysis_tasks = &services.analysis_tasks;

    {
        let mut session_guard = state
            .0
            .acquire()
            .await
            .map_err(|error| format!("Failed to lock authenticated session: {error}"))?;
        if crate::database::local::auth::recover_committed_signout(&db.0, &mut session_guard)
            .await?
        {
            return Ok(());
        }
    }

    // StateDb has one connection by construction. Keeping it checked out
    // freezes session persistence until the wipe commits, which is what
    // catches a concurrent refresh/sign-in/sign-out race.
    let mut session_guard = state
        .0
        .acquire()
        .await
        .map_err(|error| format!("Failed to lock authenticated session: {error}"))?;
    let principal =
        crate::database::local::auth::load_verified_principal_for_connection(&mut session_guard)
            .await?
            .map(|principal| principal.user_id)
            .ok_or("Cannot sign out without an authenticated session")?;

    // Analysis owns SQLite and cache publication, so close its admission and
    // drain the current generation before taking the wipe transaction's write
    // lock.
    let _analysis_barrier = analysis_tasks.suspend_for_identity_switch().await?;

    let mut transaction =
        db.0.begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| format!("Failed to begin sign-out: {error}"))?;
    close_signed_write_admission(&mut transaction, &principal).await?;

    // BEGIN IMMEDIATE first waits out every admitted live operation. Keeping
    // that write fence through the reset prevents new host-audio/render/device
    // effects from completing after prior-principal capabilities are cleared.
    let _workspace_barrier = services.reset_identity().await;

    leave_logout_maintenance(&mut transaction).await?;
    transaction
        .commit()
        .await
        .map_err(|error| format!("Failed to commit sign-out: {error}"))?;
    let recovered =
        crate::database::local::auth::recover_committed_signout(&db.0, &mut session_guard)
            .await
            .map_err(|error| {
                format!(
                    "Signed writes were closed, but sign-out recovery failed; writes remain disabled until recovery completes: {error}"
                )
            })?;
    if !recovered {
        return Err(
            "Signed writes were closed, but the committed sign-out journal was not recoverable; writes remain disabled"
                .into(),
        );
    }
    println!("[auth] Signed writes closed on sign-out");
    Ok(())
}

async fn close_signed_write_admission(
    transaction: &mut Transaction<'_, Sqlite>,
    principal: &str,
) -> Result<(), String> {
    let result = sqlx::query(
        "UPDATE auth_write_admission
         SET accepting = 0, maintenance = 1, generation = generation + 1
         WHERE singleton = 1 AND armed = 1 AND accepting = 1 AND active_uid = ?",
    )
    .bind(principal)
    .execute(&mut **transaction)
    .await
    .map_err(|error| format!("Failed to close signed-write admission: {error}"))?;
    if result.rows_affected() != 1 {
        return Err(
            "Signed-write admission no longer belongs to the authenticated principal; nothing was deleted"
                .into(),
        );
    }
    Ok(())
}

#[cfg(test)]
pub(crate) async fn wipe_database_pool(
    pool: &sqlx::SqlitePool,
    principal: &str,
) -> Result<(), String> {
    let mut transaction = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| format!("Failed to begin sign-out: {error}"))?;
    close_signed_write_admission(&mut transaction, principal).await?;
    leave_logout_maintenance(&mut transaction).await?;
    transaction
        .commit()
        .await
        .map_err(|error| format!("Failed to commit sign-out: {error}"))?;
    Ok(())
}

async fn leave_logout_maintenance(transaction: &mut Transaction<'_, Sqlite>) -> Result<(), String> {
    sqlx::query(
        "UPDATE auth_write_admission SET maintenance = 0
         WHERE singleton = 1 AND maintenance = 1 AND accepting = 0",
    )
    .execute(&mut **transaction)
    .await
    .map_err(|error| format!("Failed to leave logout maintenance mode: {error}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

    #[test]
    fn only_addresses_that_could_receive_mail_are_sent_a_code() {
        for address in ["ada@example.com", "a.b+tag@mail.example.co.uk"] {
            assert!(plausible_email(address), "{address}");
        }
        for address in [
            "",
            "@",
            "a@b",
            "ada@",
            "@example.com",
            "ada@example.",
            "ada@.com",
            "ada@@example.com",
            "ada lovelace@example.com",
        ] {
            assert!(!plausible_email(address), "{address}");
        }
    }

    /// The server's reply decides what the person is told to do next, and
    /// its own words are never what they read.
    #[test]
    fn a_refused_sign_in_says_what_to_do() {
        use reqwest::StatusCode;
        fn of(endpoint: &str, status: u16, body: &str) -> SignInFailure {
            SignInFailure::of(endpoint, StatusCode::from_u16(status).unwrap(), body)
        }
        let coded = |code: &str| format!(r#"{{"code":400,"error_code":"{code}","msg":"x"}}"#);
        assert_eq!(
            of("verify", 403, &coded("otp_expired")),
            SignInFailure::WrongCode
        );
        assert_eq!(of("verify", 403, "{}"), SignInFailure::WrongCode);
        assert_eq!(
            of("otp", 429, &coded("over_email_send_rate_limit")),
            SignInFailure::TooManyEmails
        );
        assert_eq!(of("otp", 429, "<html>"), SignInFailure::TooManyAttempts);
        assert_eq!(
            of("otp", 400, &coded("validation_failed")),
            SignInFailure::Address
        );
        assert_eq!(
            of("otp", 500, &coded("unexpected_failure")),
            SignInFailure::EmailNotSent
        );
        assert_eq!(of("verify", 502, "<html>"), SignInFailure::Service);
        assert_eq!(of("otp", 418, "{}"), SignInFailure::Other);
    }

    /// Signing out deletes nothing: a song with a score, a song without one
    /// and the venue are all still on this device afterwards.
    #[tokio::test]
    async fn sign_out_keeps_the_library() {
        let directory = tempfile::tempdir().unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(directory.path().join("wipe.db"))
                    .journal_mode(SqliteJournalMode::Wal)
                    .create_if_missing(true)
                    .foreign_keys(false),
            )
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        crate::database::local::auth::arm_write_admission(&pool, Some("alice"))
            .await
            .unwrap();
        for statement in [
            "INSERT INTO venues (id, uid, name) VALUES ('ven', 'alice', 'Basement')",
            "INSERT INTO tracks (id, uid, track_hash, file_path) VALUES ('t', 'alice', 'h', '/t')",
            "INSERT INTO scores (id, uid, track_id, venue_id) VALUES ('s', 'alice', 't', 'ven')",
            "INSERT INTO tracks (id, uid, track_hash, file_path) VALUES ('loose', 'alice', 'l', '/l')",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }

        wipe_database_pool(&pool, "alice").await.unwrap();

        let remaining: Vec<String> = sqlx::query_scalar("SELECT id FROM tracks ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, ["loose", "t"]);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM venues")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1,
            "signing out must not destroy a venue"
        );
    }

    /// A song that has not uploaded yet is still queued after signing out,
    /// and signing out queues nothing of its own. The next write on the same
    /// connection is an edit again.
    #[tokio::test]
    async fn sign_out_leaves_the_upload_queue_as_it_was() {
        let directory = tempfile::tempdir().unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(directory.path().join("wipe.db"))
                    .journal_mode(SqliteJournalMode::Wal)
                    .create_if_missing(true)
                    .foreign_keys(true),
            )
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        crate::database::local::auth::arm_write_admission(&pool, Some("alice"))
            .await
            .unwrap();
        {
            // The one connection, with the upload queue on it, as the app's
            // writers have.
            let mut connection = pool.acquire().await.unwrap();
            sqlx::raw_sql(
                "CREATE TEMP TABLE powersync_crud (seq INTEGER PRIMARY KEY AUTOINCREMENT, \
                 op TEXT, id TEXT, type TEXT, data TEXT, metadata TEXT);",
            )
            .execute(&mut *connection)
            .await
            .unwrap();
            crate::sync::triggers::install(&mut connection)
                .await
                .unwrap();
        }
        for statement in [
            "INSERT INTO tracks (id, uid, track_hash, file_path) VALUES ('loose', 'alice', 'l', '/l')",
            "INSERT INTO track_beats (id, track_id, uid, beats_json, downbeats_json) VALUES ('grid', 'loose', 'alice', '[]', '[]')",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }

        const QUEUE: &str =
            "SELECT op || ' ' || type || ' ' || id FROM powersync_crud ORDER BY seq";
        let waiting: Vec<String> = sqlx::query_scalar(QUEUE).fetch_all(&pool).await.unwrap();
        assert!(!waiting.is_empty(), "the import was not queued for upload");

        wipe_database_pool(&pool, "alice").await.unwrap();

        let after: Vec<String> = sqlx::query_scalar(QUEUE).fetch_all(&pool).await.unwrap();
        assert_eq!(after, waiting);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM tracks")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1,
            "signing out deleted a song that was waiting to upload"
        );

        crate::database::local::auth::arm_write_admission(&pool, Some("alice"))
            .await
            .unwrap();
        sqlx::query("INSERT INTO venues (id, uid, name) VALUES ('ven', 'alice', 'Basement')")
            .execute(&pool)
            .await
            .unwrap();
        let later: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM powersync_crud WHERE type = 'venues'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(later, 1, "an edit after signing out was not queued");
    }

    /// The admission gate is who this device may write as.
    ///
    /// No local trigger checks a synced row's `uid`, because a download writes
    /// those tables directly. The checks are the gate itself, which the commands read through
    /// `AppServices::require_session`, and Postgres row-level security, which
    /// is the authority a second device cannot talk its way past —
    /// `deploy/test-stack/run.py` is where that is checked.
    #[tokio::test]
    async fn admission_names_the_principal_this_device_writes_as() {
        let directory = tempfile::tempdir().unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(directory.path().join("admission.db"))
                    .journal_mode(SqliteJournalMode::Wal)
                    .create_if_missing(true)
                    .foreign_keys(false),
            )
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();

        crate::database::local::auth::arm_write_admission(&pool, Some("alice"))
            .await
            .unwrap();
        assert_eq!(
            crate::database::local::auth::admitted_principal(&pool)
                .await
                .unwrap()
                .as_deref(),
            Some("alice")
        );

        // Nobody signed in. A command that reads or writes the library asks
        // `require_session` and is refused.
        crate::database::local::auth::arm_write_admission(&pool, None)
            .await
            .unwrap();
        assert_eq!(
            crate::database::local::auth::admitted_principal(&pool)
                .await
                .unwrap(),
            None
        );
    }
}
