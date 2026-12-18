use std::fmt;

/// Record replication has its own error type in
/// the SDK.
#[derive(Debug)]
pub enum SyncError {
    /// Audio availability or local media file failure.
    Media(String),
    /// HTTP request to Supabase failed
    Network(String),
    /// Supabase API returned a non-success status
    Api { status: u16, message: String },
    /// Local SQLite operation failed
    Local(String),
    /// Authentication required or token expired
    AuthRequired,
    /// The stored session was revoked by Supabase; only a sign-in can
    /// replace it, so nothing here retries.
    SessionRevoked,
}

impl SyncError {
    /// Storage answered that the object is not there. It says so with a 400
    /// whose body carries `"statusCode": "404"`, and it says the same for an
    /// object its read policy hides.
    #[must_use]
    pub fn is_missing_object(&self) -> bool {
        self.storage_says(404)
    }

    /// Storage answered that an object is already there.
    #[must_use]
    pub fn is_existing_object(&self) -> bool {
        self.storage_says(409)
    }

    fn storage_says(&self, code: u16) -> bool {
        let SyncError::Api { status, message } = self else {
            return false;
        };
        *status == code
            || serde_json::from_str::<serde_json::Value>(message)
                .is_ok_and(|body| body["statusCode"] == *code.to_string())
    }
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncError::Media(msg) => write!(f, "{msg}"),
            SyncError::Network(msg) => write!(f, "network error: {msg}"),
            SyncError::Api { status, message } => write!(f, "API error {status}: {message}"),
            SyncError::Local(msg) => write!(f, "local DB error: {msg}"),
            SyncError::AuthRequired => write!(f, "authentication required"),
            SyncError::SessionRevoked => write!(f, "session revoked; sign in again"),
        }
    }
}

impl std::error::Error for SyncError {}

impl From<sqlx::Error> for SyncError {
    fn from(e: sqlx::Error) -> Self {
        SyncError::Local(e.to_string())
    }
}

impl From<crate::database::local::auth::AuthError> for SyncError {
    fn from(error: crate::database::local::auth::AuthError) -> Self {
        use crate::database::local::auth::AuthError;
        match error {
            AuthError::SessionRevoked => SyncError::SessionRevoked,
            AuthError::Other(message) => SyncError::Local(message),
        }
    }
}

impl From<SyncError> for String {
    fn from(e: SyncError) -> String {
        e.to_string()
    }
}
