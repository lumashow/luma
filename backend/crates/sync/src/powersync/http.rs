use std::sync::Mutex;

use async_trait::async_trait;
use futures_util::{stream, StreamExt, TryStreamExt};

use super::sdk::{
    error::PowerSyncError,
    http::{HttpClient as Transport, Request, Response},
};

/// The SDK reports a refused request as its status alone and drops the body,
/// which is where the service says why: a 500 is every fault from a sync rule
/// over its limits to a database it cannot reach.
#[derive(Default)]
pub struct HttpClient {
    client: powersync_http::Client,
    /// The last refusal. The SDK retries every few seconds for as long as it
    /// lasts, so it is logged when it changes.
    refusal: Mutex<Option<String>>,
}

impl HttpClient {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `refusal` differs from the last request's.
    fn changed(&self, refusal: Option<&str>) -> bool {
        let mut last = self.refusal.lock().expect("poisoned");
        let changed = last.as_deref() != refusal;
        *last = refusal.map(str::to_owned);
        changed
    }
}

#[async_trait]
impl Transport for HttpClient {
    async fn send(&self, request: Request) -> Result<Response, PowerSyncError> {
        let path = request.url.path().to_owned();
        let mut response = self.client.send(request).await?;
        if response.status == 200 {
            self.changed(None);
            return Ok(response);
        }
        let mut reason = Vec::new();
        while let Some(chunk) = response.body.reader.try_next().await? {
            reason.extend_from_slice(&chunk);
            if reason.len() >= REASON_BYTES {
                break;
            }
        }
        reason.truncate(REASON_BYTES);
        response.body.reader = stream::empty().boxed();
        let refusal = format!(
            "{path} refused with {}: {}",
            response.status,
            String::from_utf8_lossy(&reason)
        );
        if self.changed(Some(&refusal)) {
            log::warn!("[sync] {refusal}");
        }
        Ok(response)
    }
}

/// A proxy in front of the service may answer with a page of HTML.
const REASON_BYTES: usize = 2048;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lasting_refusal_is_news_once() {
        let client = HttpClient::new();
        assert!(client.changed(Some("500: too many buckets")));
        assert!(!client.changed(Some("500: too many buckets")));
        assert!(client.changed(Some("503: restarting")));
        assert!(client.changed(None));
        assert!(client.changed(Some("503: restarting")));
    }
}
