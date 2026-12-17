//! A provider is data: the wire it speaks, where it answers, how its key is
//! found and what it adds to a request. [`Provider::ALL`] is every provider a
//! turn can reach, and this module is the only place that reads one: a caller
//! holds a [`Provider`] or an [`Endpoint`] and never asks which it is.
//!
//! The two gateways are presets. The custom endpoint is the person's own
//! OpenAI-compatible server (Ollama, LM Studio, llama.cpp, Fireworks): the
//! same transport as OpenRouter, at an address they give, with a key only if
//! the server wants one.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use super::{anthropic, completions, ModelClient, ModelError, ModelId, DEFAULT_MODEL};
use crate::settings::key;

/// The wire protocol a provider speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// Anthropic's `/messages`.
    Messages,
    /// OpenAI's `/chat/completions`.
    Completions,
}

/// The shape of a provider's model list, which also says what its model ids
/// look like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listing {
    OpenRouter,
    Vercel,
    /// `GET /models` as OpenAI serves it, and as every server that copies the
    /// API does: an id per model, and whatever else the server adds.
    OpenAi,
}

/// Where a provider answers.
#[derive(Clone, Copy, Debug)]
pub enum Address {
    Fixed(&'static str),
    /// The person's own: the setting holding the address they gave.
    Setting(&'static str),
}

#[derive(Debug)]
pub struct ProviderSpec {
    /// The stored spelling: settings, a thread's `provider` column.
    pub id: &'static str,
    pub label: &'static str,
    pub transport: Transport,
    /// The API root, version included, that every path is joined to.
    pub address: Address,
    /// The model list, relative to the root: filtered on the server to what a
    /// turn can use where the provider can filter.
    pub models_path: &'static str,
    pub listing: Listing,
    pub key_setting: &'static str,
    /// Checked before [`Self::key_setting`]: headless runs, CI, tests.
    pub key_env: &'static str,
    /// A local server takes no key.
    pub key_required: bool,
    /// The setting naming the model this provider runs when nothing else
    /// names one. `None` shares [`key::AGENT_MODEL`], which holds a
    /// [`super::MODELS`] key every preset routes.
    pub model_setting: Option<&'static str>,
    /// Sent with every request, the model list's included.
    pub headers: &'static [(&'static str, &'static str)],
    /// Whether the provider forwards `cache_control` to an Anthropic upstream.
    /// Every other upstream caches implicitly on a stable prefix, or rejects
    /// the field.
    pub cache_markers: bool,
}

/// A validated entry of [`Provider::ALL`]. Two are the same provider when
/// they share an id.
#[derive(Clone, Copy)]
pub struct Provider(&'static ProviderSpec);

impl Provider {
    /// How Luma reaches Anthropic models by default: one key, and the
    /// gateway's own routing behind it.
    pub const VERCEL_AI_GATEWAY: Self = Self(&ProviderSpec {
        id: "vercel-ai-gateway",
        label: "Vercel AI Gateway",
        transport: Transport::Messages,
        address: Address::Fixed("https://ai-gateway.vercel.sh/v1"),
        models_path: "/models",
        listing: Listing::Vercel,
        key_setting: "ai_gateway_api_key",
        key_env: "LUMA_AI_GATEWAY_API_KEY",
        key_required: true,
        model_setting: None,
        headers: &[],
        cache_markers: false,
    });

    pub const OPENROUTER: Self = Self(&ProviderSpec {
        id: "openrouter",
        label: "OpenRouter",
        transport: Transport::Completions,
        address: Address::Fixed("https://openrouter.ai/api/v1"),
        models_path: "/models?supported_parameters=tools&output_modalities=text&limit=1000",
        listing: Listing::OpenRouter,
        key_setting: "openrouter_api_key",
        key_env: "LUMA_OPENROUTER_API_KEY",
        key_required: true,
        model_setting: None,
        // OpenRouter's app attribution.
        headers: &[("HTTP-Referer", "https://luma.show"), ("X-Title", "Luma")],
        cache_markers: true,
    });

    pub const CUSTOM: Self = Self(&ProviderSpec {
        id: "custom",
        label: "Custom endpoint",
        transport: Transport::Completions,
        address: Address::Setting(key::CUSTOM_BASE_URL),
        models_path: "/models",
        listing: Listing::OpenAi,
        key_setting: "custom_api_key",
        key_env: "LUMA_CUSTOM_API_KEY",
        key_required: false,
        model_setting: Some(key::CUSTOM_MODEL),
        headers: &[],
        cache_markers: false,
    });

    /// In preference order.
    pub const ALL: [Self; 3] = [Self::VERCEL_AI_GATEWAY, Self::OPENROUTER, Self::CUSTOM];

    pub const DEFAULT: Self = Self::VERCEL_AI_GATEWAY;

    /// An unrecognised value is [`None`] rather than a guess, so a typo
    /// cannot silently move a person's traffic, and their key, to another
    /// service.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|provider| provider.as_str() == value)
    }

    /// The provider new API threads use.
    #[must_use]
    pub fn configured(settings: &HashMap<String, String>) -> Self {
        settings
            .get(key::AGENT_PROVIDER)
            .and_then(|value| Self::parse(value))
            .unwrap_or(Self::DEFAULT)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0.id
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        self.0.label
    }

    #[must_use]
    pub const fn spec(self) -> &'static ProviderSpec {
        self.0
    }

    /// Whether `id` has the shape of a model id this provider runs. Only the
    /// provider can say whether the model exists; this keeps a free-form
    /// string from reaching it.
    #[must_use]
    pub fn accepts(self, id: &str) -> bool {
        match self.0.listing {
            Listing::OpenRouter | Listing::Vercel => is_creator_slash_model(id),
            // `llama3.1:8b`, `qwen/qwen3-8b`,
            // `accounts/fireworks/models/llama-v3p1-70b-instruct`.
            Listing::OpenAi => {
                !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_whitespace)
            }
        }
    }

    /// Whether `id` is one of OpenRouter's `:batch` rows. Its Batch API runs
    /// those, hours later and with `stream: true` refused, so no turn can
    /// call one. The model list carries them beside the rows a turn can run.
    #[must_use]
    pub fn batch_only(self, id: &str) -> bool {
        self.0.listing == Listing::OpenRouter && id.ends_with(":batch")
    }

    /// The model this provider runs when nothing names one, if it has one: a
    /// stored model it accepts, else [`DEFAULT_MODEL`] where it routes it.
    #[must_use]
    pub fn default_model(self, settings: &HashMap<String, String>) -> Option<String> {
        settings
            .get(self.0.model_setting.unwrap_or(key::AGENT_MODEL))
            .map(|stored| stored.trim())
            .filter(|stored| !stored.is_empty())
            .and_then(|stored| match ModelId::resolve(stored, self) {
                Some(id) => Some(id.key().to_string()),
                None => self.accepts(stored).then(|| stored.to_string()),
            })
            .or_else(|| ModelId::resolve(DEFAULT_MODEL, self).map(|id| id.key().to_string()))
    }

    /// The key: the environment first, then the settings table.
    fn key(self, settings: &HashMap<String, String>) -> Option<String> {
        std::env::var(self.0.key_env)
            .ok()
            .or_else(|| settings.get(self.0.key_setting).cloned())
            .map(|key| key.trim().to_string())
            .filter(|key| !key.is_empty())
    }
}

impl PartialEq for Provider {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl Eq for Provider {}

impl std::hash::Hash for Provider {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.id.hash(state);
    }
}

impl fmt::Debug for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.id)
    }
}

/// `creator/model`, in the characters both gateways use.
fn is_creator_slash_model(value: &str) -> bool {
    let Some((creator, model)) = value.split_once('/') else {
        return false;
    };
    let part = |text: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '~'))
    };
    part(creator) && part(model)
}

/// A server that has not accepted the connection by now is not there. Long
/// enough for a host across the world, short enough that "nothing answered"
/// arrives while the person is still looking.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A provider and what a request to it needs: the address and the key.
#[derive(Clone)]
pub struct Endpoint {
    provider: Provider,
    base_url: String,
    key: Option<String>,
    http: reqwest::Client,
}

impl Endpoint {
    /// `provider` as this machine's settings configure it. Fails only for an
    /// address nobody has given; a missing key fails when a request needs it
    /// ([`Self::client`]), since a model list reads without one.
    pub fn configured(
        provider: Provider,
        settings: &HashMap<String, String>,
    ) -> Result<Self, ModelError> {
        let base_url = match provider.0.address {
            Address::Fixed(url) => url.to_string(),
            Address::Setting(setting) => settings
                .get(setting)
                .and_then(|address| normalize_base_url(address).ok())
                .ok_or(ModelError::NoAddress(provider.as_str()))?,
        };
        Ok(Self::new(provider, base_url, provider.key(settings)))
    }

    /// An endpoint at `base_url` itself: what [`Self::configured`] builds, and
    /// what a test points at a local fake.
    #[must_use]
    pub fn new(provider: Provider, base_url: impl Into<String>, key: Option<String>) -> Self {
        Self {
            provider,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            key,
            http: reqwest::Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .build()
                .unwrap_or_default(),
        }
    }

    #[must_use]
    pub fn provider(&self) -> Provider {
        self.provider
    }

    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// The client that streams this endpoint's turns.
    pub fn client(&self) -> Result<Arc<dyn ModelClient>, ModelError> {
        let spec = self.provider.0;
        if spec.key_required && self.key.is_none() {
            return Err(ModelError::NotConfigured(spec.id, spec.key_env));
        }
        Ok(match spec.transport {
            Transport::Messages => Arc::new(anthropic::AnthropicClient::new(self.clone())),
            Transport::Completions => Arc::new(completions::CompletionsClient::new(self.clone())),
        })
    }

    /// The file name this endpoint's model list is saved under. A person's
    /// own endpoint is named by its address too, so the list one server gave
    /// is never shown for another.
    #[must_use]
    pub fn catalog_name(&self) -> String {
        match self.provider.0.address {
            Address::Fixed(_) => self.provider.as_str().to_string(),
            Address::Setting(_) => {
                let address: String = self
                    .base_url
                    .split_once("://")
                    .map_or(self.base_url.as_str(), |(_, rest)| rest)
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect();
                format!("{}-{address}", self.provider.as_str())
            }
        }
    }

    pub(super) fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.authorize(self.http.get(self.url(path)))
    }

    pub(super) fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.authorize(self.http.post(self.url(path)))
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    fn authorize(&self, mut request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        // Bearer for both transports: the Vercel gateway rejects `x-api-key`
        // cross-origin and authenticates the bearer form.
        if let Some(key) = &self.key {
            request = request.bearer_auth(key);
        }
        for (name, value) in self.provider.0.headers {
            request = request.header(*name, *value);
        }
        request
    }
}

/// What a request that never got a reply says: where nothing answered, in
/// words, and the operating system's own words after them.
pub(super) fn unreachable(provider: &'static str, error: &reqwest::Error) -> ModelError {
    let host = error.url().and_then(|url| {
        let host = url.host_str()?;
        Some(match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        })
    });
    let cause = root_cause(error);
    let detail = match host {
        Some(host) if error.is_connect() => format!("nothing answered at {host} ({cause})"),
        Some(host) if error.is_timeout() => format!("{host} stopped answering"),
        _ => cause,
    };
    ModelError::Transport { provider, detail }
}

fn root_cause(error: &(dyn std::error::Error + 'static)) -> String {
    let mut cause = error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    cause.to_string()
}

/// The root a person typed, as requests join paths to it: `http` or `https`,
/// no trailing slash, and the API version where they gave only a host. A
/// whole request URL pasted from a server's docs is cut back to its root.
/// Without a scheme, a server on this machine or the local network is taken
/// to speak `http`, any other `https`.
pub fn normalize_base_url(text: &str) -> Result<String, String> {
    let text = text.trim();
    let text = if text.contains("://") {
        text.to_string()
    } else {
        format!("{}://{text}", default_scheme(text))
    };
    let mut url = reqwest::Url::parse(&text)
        .map_err(|_| "Enter an address like http://localhost:11434/v1".to_string())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("The address must start with http:// or https://".into());
    }
    url.set_query(None);
    url.set_fragment(None);
    let mut path = url.path().trim_end_matches('/').to_string();
    for suffix in ["/chat/completions", "/completions", "/models"] {
        if let Some(root) = path.strip_suffix(suffix) {
            path = root.to_string();
            break;
        }
    }
    if path.is_empty() {
        path = "/v1".into();
    }
    url.set_path(&path);
    Ok(url.as_str().trim_end_matches('/').to_string())
}

fn default_scheme(address: &str) -> &'static str {
    let host = address.split(['/', '?']).next().unwrap_or_default();
    let host = match host.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => host.rsplit_once(':').map_or(host, |(host, _)| host),
    };
    let nearby = match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        Ok(std::net::IpAddr::V6(ip)) => ip.is_loopback(),
        Err(_) => host == "localhost" || host.ends_with(".local") || !host.contains('.'),
    };
    if nearby {
        "http"
    } else {
        "https"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_provider_round_trips_through_its_stored_spelling() {
        for provider in Provider::ALL {
            assert_eq!(Provider::parse(provider.as_str()), Some(provider));
        }
        assert_eq!(Provider::parse("vercel"), None);
        assert_eq!(Provider::parse("anthropic"), None);
    }

    #[test]
    fn a_typed_address_becomes_a_root_requests_join_to() {
        for (typed, root) in [
            ("http://localhost:11434/v1", "http://localhost:11434/v1"),
            ("  http://localhost:1234/v1/ ", "http://localhost:1234/v1"),
            ("http://localhost:11434", "http://localhost:11434/v1"),
            (
                "https://api.fireworks.ai/inference/v1",
                "https://api.fireworks.ai/inference/v1",
            ),
            (
                "http://127.0.0.1:8080/v1/chat/completions",
                "http://127.0.0.1:8080/v1",
            ),
            (
                "http://gpu-box.local:8000/v1/models?x=1",
                "http://gpu-box.local:8000/v1",
            ),
            ("localhost:11434", "http://localhost:11434/v1"),
            ("192.168.1.20:8000/v1", "http://192.168.1.20:8000/v1"),
            ("[::1]:1234", "http://[::1]:1234/v1"),
            ("gpu-box:8080", "http://gpu-box:8080/v1"),
            (
                "api.fireworks.ai/inference/v1",
                "https://api.fireworks.ai/inference/v1",
            ),
        ] {
            assert_eq!(normalize_base_url(typed).as_deref(), Ok(root), "{typed}");
            assert_eq!(normalize_base_url(root).as_deref(), Ok(root), "idempotent");
        }
        for bad in ["", "ftp://host/v1", "not a url"] {
            assert!(normalize_base_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn model_ids_are_checked_in_each_providers_own_shape() {
        for good in [
            "openai/gpt-5.6-sol",
            "moonshotai/kimi-k3:batch",
            "~moonshotai/kimi-latest",
        ] {
            assert!(Provider::OPENROUTER.accepts(good), "{good}");
        }
        for bad in ["gpt-5", "a/", "/b", "a/b/c", "a/b c", ""] {
            assert!(!Provider::OPENROUTER.accepts(bad), "{bad}");
            assert!(!Provider::VERCEL_AI_GATEWAY.accepts(bad), "{bad}");
        }
        for good in [
            "llama3.1:8b",
            "qwen/qwen3-8b",
            "accounts/fireworks/models/llama-v3p1-70b-instruct",
        ] {
            assert!(Provider::CUSTOM.accepts(good), "{good}");
        }
        assert!(!Provider::CUSTOM.accepts("two words"));
        assert!(!Provider::CUSTOM.accepts(""));
        assert!(Provider::OPENROUTER.batch_only("a/b:batch"));
        assert!(!Provider::CUSTOM.batch_only("a/b:batch"));
    }

    fn settings(rows: &[(&str, &str)]) -> HashMap<String, String> {
        rows.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn a_custom_endpoint_needs_an_address_and_no_key() {
        std::env::remove_var(Provider::CUSTOM.spec().key_env);
        assert!(matches!(
            Endpoint::configured(Provider::CUSTOM, &settings(&[])),
            Err(ModelError::NoAddress(_))
        ));
        let endpoint = Endpoint::configured(
            Provider::CUSTOM,
            &settings(&[(key::CUSTOM_BASE_URL, "http://localhost:11434")]),
        )
        .expect("an address");
        assert_eq!(endpoint.base_url(), "http://localhost:11434/v1");
        assert!(endpoint.client().is_ok(), "a local server takes no key");
    }

    #[test]
    fn a_gateway_lists_without_a_key_and_needs_one_to_run() {
        let provider = Provider::OPENROUTER;
        std::env::remove_var(provider.spec().key_env);
        let endpoint = Endpoint::configured(provider, &settings(&[])).expect("a fixed address");
        assert!(matches!(
            endpoint.client(),
            Err(ModelError::NotConfigured(..))
        ));
        let keyed =
            Endpoint::configured(provider, &settings(&[(provider.spec().key_setting, " k ")]))
                .expect("a fixed address");
        assert!(keyed.client().is_ok());
    }

    #[test]
    fn each_server_keeps_its_own_saved_list() {
        let at = |address: &str| Endpoint::new(Provider::CUSTOM, address, None).catalog_name();
        assert_ne!(
            at("http://localhost:11434/v1"),
            at("http://localhost:1234/v1")
        );
        assert_eq!(
            at("http://localhost:11434/v1"),
            at("http://localhost:11434/v1/")
        );
        assert_eq!(
            Endpoint::new(Provider::OPENROUTER, "http://x", None).catalog_name(),
            "openrouter",
            "a preset keeps the name its saved list already has"
        );
    }

    #[test]
    fn the_default_model_is_one_the_provider_runs() {
        let preset = Provider::OPENROUTER;
        assert_eq!(
            preset.default_model(&settings(&[])).as_deref(),
            Some(DEFAULT_MODEL)
        );
        assert_eq!(
            preset
                .default_model(&settings(&[(key::AGENT_MODEL, "anthropic/claude-opus-5")]))
                .as_deref(),
            Some("claude-opus-5"),
            "a stored wire id reads as the table's key"
        );
        assert_eq!(
            preset
                .default_model(&settings(&[(key::AGENT_MODEL, "free text")]))
                .as_deref(),
            Some(DEFAULT_MODEL)
        );
        let custom = Provider::CUSTOM;
        assert_eq!(custom.default_model(&settings(&[])), None);
        assert_eq!(
            custom
                .default_model(&settings(&[
                    (key::AGENT_MODEL, "claude-opus-5"),
                    (key::CUSTOM_MODEL, " llama3.1:8b ")
                ]))
                .as_deref(),
            Some("llama3.1:8b"),
            "the endpoint keeps its own model"
        );
    }
}
