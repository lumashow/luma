use std::future::Future;
use std::sync::Arc;

use luma_lib::database::local::auth::{AuthAccount, SUPABASE_SESSION_KEY};
use luma_lib::dispatch::handlers;

use super::{Library, LibraryError, offline, refused};

/// Two halves that are not interchangeable: [`Self::id`] is the proven
/// principal every row is stamped with, [`Self::email`] is the address the
/// session was obtained with and exists only to put a name on screen. A
/// session whose blob carries no address is still a perfectly good identity —
/// hence [`Self::label`], which never shows the id.
#[derive(Clone, Debug)]
pub struct Account {
    pub id: String,
    pub email: Option<String>,
}

impl From<AuthAccount> for Account {
    fn from(account: AuthAccount) -> Self {
        Self {
            id: account.id,
            email: account.email,
        }
    }
}

impl Account {
    /// The id is deliberately *not* the fallback. A uuid is not a name — it
    /// tells the reader nothing they can act on, and reads as a bug in a row
    /// that is supposed to say who they are. "Signed in" is the honest answer
    /// to a session that proved someone without saying which address it was
    /// issued to.
    #[must_use]
    pub fn label(&self) -> &str {
        match self.email.as_deref() {
            Some(email) if !email.is_empty() => email,
            _ => "Signed in",
        }
    }
}

impl Library {
    /// Distinct from `user_id().is_none()`, and the distinction is the whole
    /// point: a library nobody has signed into owes the user nothing but the
    /// sign-in screen. A library holding credentials that no longer prove
    /// anyone has lost something the user had, and only signing in again gets
    /// it back — so that is the one state that is first asked online whether
    /// the session can be renewed.
    pub fn lapsed(&self) -> Option<&str> {
        self.lapsed.as_deref()
    }

    pub fn user_id(&self) -> Option<String> {
        self.account.lock().unwrap().as_ref().map(|a| a.id.clone())
    }

    pub fn account(&self) -> Option<Account> {
        self.account.lock().unwrap().clone()
    }

    pub fn send_login_code(
        &self,
        email: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let email = email.to_owned();
        let cloud = self.cloud;
        self.call("send_login_code", move |services| async move {
            if !cloud {
                return Err(offline());
            }
            handlers::auth::send_login_code(&services, email).await
        })
    }

    /// The host performs the identity switch; this only refreshes the
    /// cached answer to [`Library::account`] so rows written next carry it.
    ///
    /// The address needs no second read: a code is only ever verified against
    /// the address it was mailed to, so this call already holds the label the
    /// new session will be shown under.
    pub fn verify_login_code(
        &self,
        email: &str,
        code: &str,
    ) -> impl Future<Output = Result<String, LibraryError>> + use<> {
        let (asked, code) = (email.to_owned(), code.to_owned());
        let cloud = self.cloud;
        let pending = self.call("verify_login_code", move |services| async move {
            if !cloud {
                return Err(offline());
            }
            handlers::auth::verify_login_code(&services, asked, code).await
        });
        let cache = Arc::clone(&self.account);
        let email = email.trim().to_string();
        async move {
            let user_id = pending.await?;
            *cache.lock().unwrap() = Some(Account {
                id: user_id.clone(),
                email: Some(email),
            });
            Ok(user_id)
        }
    }

    pub fn terms_accepted(
        &self,
        version: i32,
    ) -> impl Future<Output = Result<bool, LibraryError>> + use<> {
        let cloud = self.cloud;
        self.call("terms_accepted", move |services| async move {
            if !cloud {
                return Err(offline());
            }
            handlers::auth::terms_accepted(&services, version).await
        })
    }

    pub fn accept_terms(
        &self,
        version: i32,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let cloud = self.cloud;
        self.call("accept_terms", move |services| async move {
            if !cloud {
                return Err(offline());
            }
            handlers::auth::accept_terms(&services, version).await
        })
    }

    /// A library that talks to no server has nobody to
    /// ask and nothing to record, so it answers that it has.
    pub fn about_you_asked(&self) -> impl Future<Output = Result<bool, LibraryError>> + use<> {
        let cloud = self.cloud;
        self.call("profile_background", move |services| async move {
            if !cloud {
                return Ok(true);
            }
            Ok(handlers::auth::profile_background(&services)
                .await?
                .is_some())
        })
    }

    /// An empty answer is a skip, which the server records as asked.
    pub fn answer_about_you(
        &self,
        background: handlers::auth::ProfileBackground,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let cloud = self.cloud;
        self.call("set_profile_background", move |services| async move {
            if !cloud {
                return Err(offline());
            }
            handlers::auth::set_profile_background(&services, background).await
        })
    }

    /// What the account lets Luma do with what it makes, after recording
    /// each choice given. A library that talks to no server has no account
    /// to ask.
    pub fn data_choices(
        &self,
        sync_chats: Option<bool>,
        train_on_shows: Option<bool>,
    ) -> impl Future<Output = Result<handlers::auth::DataChoices, LibraryError>> + use<> {
        let cloud = self.cloud;
        self.call("data_choices", move |services| async move {
            if !cloud {
                return Err(offline());
            }
            handlers::auth::data_choices(&services, sync_chats, train_on_shows).await
        })
    }

    /// What a report says about the app, as it would be sent.
    pub fn report_details(
        &self,
    ) -> impl Future<Output = Result<String, LibraryError>> + use<> {
        self.call("report_details", |services| async move {
            handlers::report::report_details(&services).await
        })
    }

    pub fn report_problem(
        &self,
        note: String,
        details: Option<String>,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let cloud = self.cloud;
        self.call("report_problem", move |services| async move {
            if !cloud {
                return Err(offline());
            }
            handlers::report::report_problem(&services, note, details).await
        })
    }

    pub fn cloud_sync_enabled(&self) -> bool {
        self.cloud
    }

    pub fn sync_status(
        &self,
    ) -> impl Future<Output = Result<luma_lib::models::sync::SyncStatus, LibraryError>> + use<>
    {
        self.call("sync_status", |services| async move {
            handlers::sync::sync_status(&services).await
        })
    }

    pub fn dismiss_sync_refusals(&self) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        self.call("dismiss_sync_refusals", |services| async move {
            handlers::sync::dismiss_sync_refusals(&services).await
        })
    }

    /// The refresh is the host's `get_session_item` on the session key —
    /// reading it is what refreshes an expiring token and re-arms admission
    /// for the identity it proves — followed by `current_account` for the
    /// label. Sequenced inside one spawned task for the same reason
    /// [`Self::sign_out`] is: [`Self::call`] starts immediately, and the
    /// label must be read *after* the identity switch it describes.
    ///
    /// `Ok(None)` is a session Supabase would not renew; `Err` is a network
    /// that would not say. Neither is a principal, and the caller treats them
    /// alike — the difference is only worth a log line.
    pub fn refresh_session(
        &self,
    ) -> impl Future<Output = Result<Option<Account>, LibraryError>> + use<> {
        let cache = Arc::clone(&self.account);
        let cloud = self.cloud;
        let task = self.task("refresh_session", move |services| async move {
            if !cloud {
                return Err(refused("get_session_item")(offline()));
            }
            handlers::auth::get_session_item(&services, SUPABASE_SESSION_KEY.to_owned())
                .await
                .map_err(refused("get_session_item"))?;
            let account = handlers::auth::current_account(&services)
                .await
                .map_err(refused("current_account"))?;
            Ok(account.map(Account::from))
        });
        async move {
            let account = task.await?;
            *cache.lock().unwrap() = account.clone();
            Ok(account)
        }
    }

    /// Two commands in this order because they are two commit points and only
    /// this order is recoverable — `wipe_database` is the durability boundary
    /// and leaves a journal that `remove_session_item` consumes. A host that
    /// reversed them would delete the
    /// credential it still needs to flush with.
    ///
    /// Both run inside *one* spawned task, not two: [`Self::call`] starts
    /// the moment it is called, so holding two of its futures and awaiting
    /// them in order sequences the awaits and nothing else — the commands
    /// themselves race for the sync lock, and a release that won would clear
    /// the credential the wipe is still flushing with. That is the reversal
    /// this comment says is unrecoverable, arrived at by accident.
    pub fn sign_out(&self) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let cache = Arc::clone(&self.account);
        let task = self.task("sign_out", |services| async move {
            handlers::auth::wipe_database(&services)
                .await
                .map_err(refused("wipe_database"))?;
            handlers::auth::remove_session_item(&services, SUPABASE_SESSION_KEY.to_owned())
                .await
                .map_err(refused("remove_session_item"))
        });
        async move {
            task.await?;
            *cache.lock().unwrap() = None;
            Ok(())
        }
    }

    /// A download is not an edit anybody made on this device, so nothing the
    /// UI holds knows it happened. This is how it finds out.
    pub fn replica_changed(&self) -> tokio::sync::broadcast::Receiver<Vec<String>> {
        self.replica_changed.subscribe()
    }

    /// Fires when Supabase refuses to renew the stored session — its refresh
    /// token was spent by another process, or the session was revoked.
    pub fn session_revoked(&self) -> tokio::sync::broadcast::Receiver<()> {
        self.session_revoked.subscribe()
    }
}
