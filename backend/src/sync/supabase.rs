use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::sync::error::SyncError;

/// How long a Storage transfer may go without a byte before it is given up.
pub const STALL: Duration = Duration::from_secs(60);

pub struct Storage {
    client: reqwest::Client,
    base_url: String,
    anon_key: String,
}

impl Storage {
    #[must_use]
    pub fn from_config() -> Self {
        Self::new(
            crate::config::SUPABASE_URL.to_owned(),
            crate::config::SUPABASE_ANON_KEY.to_owned(),
        )
    }

    #[must_use]
    pub fn new(base_url: String, anon_key: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url,
            anon_key,
        }
    }

    pub async fn upload_file(
        &self,
        bucket: &str,
        path: &str,
        file_bytes: Vec<u8>,
        content_type: &str,
        access_token: &str,
    ) -> Result<String, SyncError> {
        let request = self
            .object_request(reqwest::Method::POST, bucket, path, access_token)
            .header("Content-Type", content_type)
            .header("x-upsert", "true")
            .body(file_bytes);
        succeeded(request).await?;

        Ok(format!("{}/{}", bucket, path))
    }

    /// Put a file where no object is yet, without reading it into memory. An
    /// object already there stands, and the answer is
    /// [`SyncError::is_existing_object`].
    pub async fn create_object(
        &self,
        bucket: &str,
        path: &str,
        file: tokio::fs::File,
        byte_size: u64,
        content_type: &str,
        access_token: &str,
    ) -> Result<(), SyncError> {
        // A dead connection must not hold the media loop for good. The bound
        // grows with the file, down to 32 KB/s.
        let timeout = STALL + Duration::from_secs(byte_size / (32 * 1024));
        let request = self
            .object_request(reqwest::Method::POST, bucket, path, access_token)
            .header("Content-Type", content_type)
            .header("Content-Length", byte_size)
            .timeout(timeout)
            .body(file);
        succeeded(request).await.map(drop)
    }

    /// Whether an object the caller may read is at `path`.
    pub async fn object_exists(
        &self,
        bucket: &str,
        path: &str,
        access_token: &str,
    ) -> Result<bool, SyncError> {
        let request = self
            .object_request(reqwest::Method::HEAD, bucket, path, access_token)
            .timeout(STALL);
        match succeeded(request).await {
            Ok(_) => Ok(true),
            // A HEAD has no body to say which 400 it is.
            Err(SyncError::Api {
                status: 400 | 404, ..
            }) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// One object's response, its body unread.
    pub async fn open_object(
        &self,
        bucket: &str,
        path: &str,
        access_token: &str,
    ) -> Result<reqwest::Response, SyncError> {
        succeeded(self.object_request(reqwest::Method::GET, bucket, path, access_token)).await
    }

    pub async fn download_file(
        &self,
        bucket: &str,
        path: &str,
        access_token: &str,
    ) -> Result<Vec<u8>, SyncError> {
        self.open_object(bucket, path, access_token)
            .await?
            .bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| SyncError::Network(e.to_string()))
    }

    fn object_request(
        &self,
        method: reqwest::Method,
        bucket: &str,
        path: &str,
        access_token: &str,
    ) -> reqwest::RequestBuilder {
        self.client
            .request(
                method,
                format!("{}/storage/v1/object/{bucket}/{path}", self.base_url),
            )
            .header("apikey", &self.anon_key)
            .header("Authorization", format!("Bearer {access_token}"))
    }
}

async fn succeeded(request: reqwest::RequestBuilder) -> Result<reqwest::Response, SyncError> {
    let response = request
        .send()
        .await
        .map_err(|error| SyncError::Network(error.to_string()))?;
    if response.status().is_success() {
        return Ok(response);
    }
    Err(SyncError::Api {
        status: response.status().as_u16(),
        message: response.text().await.unwrap_or_default(),
    })
}

/// The header a PostgREST request names the data format this build reads in:
/// [`crate::database::local::database::SYNC_FORMAT`]. The server
/// refuses a write from a build behind its data with a 426. See
/// `supabase/migrations/20261111120000_client_format.sql`.
pub const FORMAT_HEADER: &str = "x-luma-format";

/// The PostgREST endpoint and the key it wants beside a user's token.
pub struct Postgrest {
    http: reqwest::Client,
    url: String,
    anon_key: String,
}

impl Postgrest {
    #[must_use]
    pub fn from_config() -> Self {
        Self::new(
            crate::config::postgrest_url(),
            crate::config::SUPABASE_ANON_KEY.to_owned(),
        )
    }

    #[must_use]
    pub fn new(url: String, anon_key: String) -> Self {
        Self {
            // A request a person is waiting on: fail in seconds rather than
            // spin for a minute on a dead network.
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(8))
                .timeout(Duration::from_secs(20))
                .build()
                .unwrap_or_default(),
            url,
            anon_key,
        }
    }

    /// A function that returns nothing answers with an empty body, which is
    /// read here as JSON `null`: decode it as `()` or an `Option`. It was
    /// once read as a failure, so 0.9.0 told people an answer the server had
    /// recorded could not be recorded
    /// (`supabase/migrations/20261113140000_profile_background_answers.sql`).
    /// A test fixture and bare Postgres both hide this; only a call through
    /// PostgREST shows what a function's reply is.
    pub async fn rpc<T: DeserializeOwned>(
        &self,
        function: &str,
        args: &Value,
        token: &str,
    ) -> Result<T, SyncError> {
        let response = self
            .http
            .post(format!("{}/rpc/{function}", self.url.trim_end_matches('/')))
            .header("apikey", &self.anon_key)
            .header("Authorization", format!("Bearer {token}"))
            .header(FORMAT_HEADER, crate::database::local::database::SYNC_FORMAT)
            .json(args)
            .send()
            .await
            .map_err(|error| SyncError::Network(error.to_string()))?;
        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|error| SyncError::Network(error.to_string()))?;
        if !status.is_success() {
            return Err(SyncError::Api {
                status: status.as_u16(),
                message: body,
            });
        }
        let reply = match body.trim() {
            "" => "null",
            reply => reply,
        };
        serde_json::from_str(reply).map_err(|error| SyncError::Api {
            status: status.as_u16(),
            message: format!("unexpected {function} response {body:?}: {error}"),
        })
    }
}
