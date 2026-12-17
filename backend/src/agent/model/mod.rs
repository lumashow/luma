//! Provider and model are separate axes. "Kimi K3 Fast" is a *model id routed
//! over OpenRouter*, not a third implementation. [`MODELS`] is the single
//! table every caller reads (the settings picker, the graph
//! agent, the venue expert, a subagent's `model` override), and
//! [`provider`] is the one place a provider is described.

pub mod completions;
pub mod connection;
#[cfg(test)]
pub(crate) mod fake_server;
pub mod provider;
pub mod remote;
#[cfg(test)]
pub(crate) mod scripted;
mod sse;

use std::collections::HashMap;
use std::fmt;

use futures_util::stream::BoxStream;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use provider::{Endpoint, Provider};

pub trait ModelClient: Send + Sync + 'static {
    /// The stream ends after [`ModelEvent::StepEnded`],
    /// or at the first error. Dropping it aborts the request.
    fn stream(&self, request: ModelRequest) -> BoxStream<'static, Result<ModelEvent, ModelError>>;
}

/// A **delta** vocabulary, not snapshots: the streaming renderer has to know
/// which characters are new, and a snapshot cannot say.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ModelEvent {
    TextDelta(String),
    ReasoningDelta(String),
    ToolCallStarted {
        id: String,
        name: String,
    },
    /// Partial JSON for the call's arguments, in arrival order.
    ToolCallArgsDelta {
        id: String,
        json: String,
    },
    ToolCallEnded {
        id: String,
    },
    StepEnded {
        stop_reason: StopReason,
        usage: Usage,
    },
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StopReason {
    #[default]
    EndTurn,
    ToolUse,
    MaxTokens,
    Refusal,
    Aborted,
}

impl StopReason {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            StopReason::EndTurn => "end_turn",
            StopReason::ToolUse => "tool_use",
            StopReason::MaxTokens => "max_tokens",
            StopReason::Refusal => "refusal",
            StopReason::Aborted => "aborted",
        }
    }
}

/// Fields the provider omits stay zero.
///
/// **The fields do not overlap**, in Anthropic's sense: `input_tokens` is what
/// the provider read *fresh*, and the two cache counts are the prefix it did
/// not. Their sum is the whole prompt. OpenAI-shaped providers report the
/// opposite convention — a `prompt_tokens` that already counts both the prefix
/// the step read *and* the prefix it wrote — so their transport subtracts on
/// the way in ([`completions`]) rather than leaving every reader to ask which
/// provider it is looking at.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
}

#[derive(Clone, Debug)]
pub struct ModelRequest {
    pub model: ModelId,
    /// The system prompt as an ordered list of text blocks, because a
    /// breakpoint attaches to a *block* and a bare string has none. Text only:
    /// no provider accepts an image or a tool result up here, so the list
    /// cannot express one.
    pub system: Vec<String>,
    pub messages: Vec<ModelMessage>,
    pub tools: Vec<ToolSpec>,
    pub reasoning: ReasoningLevel,
    pub max_tokens: u32,
    /// How long the provider should keep the prefix this step writes. The knob
    /// crosses the seam; *where* the markers land does not — each transport
    /// places them for its own wire shape.
    pub cache_retention: CacheRetention,
}

/// One knob, resolved from scratch on every request. There is deliberately no
/// breakpoint state machine behind it: a provider caches the longest matching
/// prefix whether or not the previous request's marker is still there, so the
/// conversation-tail marker advances by itself while the system and tool
/// markers stay pinned. The 4-breakpoint ceiling then holds by construction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CacheRetention {
    /// No markers at all — what a one-off fork (compaction, summarization)
    /// wants, so it does not pay a cache write nobody will read.
    None,
    /// The 5-minute default: written at 1.25x input, read at 0.1x, so it pays
    /// for itself on the second request.
    #[default]
    Short,
    /// One hour, at 2x write. Vetoed to [`CacheRetention::Short`] on a model
    /// whose spec does not carry it.
    Long,
}

/// The environment override, named for the knob rather than for a provider —
/// the same variable governs every transport.
const CACHE_RETENTION_ENV: &str = "LUMA_CACHE_RETENTION";

impl CacheRetention {
    /// An unrecognised value is the default rather than an error — a typo in a
    /// shell profile must not stop the agent from answering.
    #[must_use]
    pub fn from_env() -> Self {
        match std::env::var(CACHE_RETENTION_ENV).as_deref().map(str::trim) {
            Ok("none") => CacheRetention::None,
            Ok("long") => CacheRetention::Long,
            _ => CacheRetention::Short,
        }
    }

    /// The per-model veto lives here so no transport can forget it: asking for
    /// an hour on a model that does not serve one would be billed at the 2x
    /// write rate and read back as a miss.
    #[must_use]
    pub fn control(self, model: ModelId) -> Option<Value> {
        match self {
            CacheRetention::None => None,
            CacheRetention::Long if model.spec().long_cache_retention => {
                Some(serde_json::json!({ "type": "ephemeral", "ttl": "1h" }))
            }
            _ => Some(serde_json::json!({ "type": "ephemeral" })),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema for the arguments object.
    pub schema: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelRole {
    User,
    Assistant,
}

/// One provider-facing message. Tool results ride in a `User` message, which is
/// the Anthropic shape; the OpenAI-completions transport lowers them to `tool`
/// messages on its way out.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelMessage {
    pub role: ModelRole,
    pub content: Vec<ContentBlock>,
}

#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ContentBlock {
    Text(String),
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        id: String,
        content: Vec<ContentBlock>,
        is_error: bool,
    },
    /// Base64 image data — how `preview` and matplotlib figures reach a vision
    /// model.
    Image {
        media_type: String,
        data: String,
    },
}

impl From<String> for ContentBlock {
    fn from(text: String) -> Self {
        ContentBlock::Text(text)
    }
}

impl From<&str> for ContentBlock {
    fn from(text: &str) -> Self {
        ContentBlock::Text(text.to_owned())
    }
}

/// Providers that have no
/// such control ignore it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningLevel {
    Off,
    Low,
    #[default]
    Medium,
    High,
}

impl ReasoningLevel {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ReasoningLevel::Off => "off",
            ReasoningLevel::Low => "low",
            ReasoningLevel::Medium => "medium",
            ReasoningLevel::High => "high",
        }
    }
}

/// A `None` route means "this provider does not serve this model", which is how
/// [`ModelId::wire_id`] can answer honestly instead of minting a plausible-looking
/// id the provider will reject.
#[derive(Clone, Copy, Debug)]
pub struct ModelSpec {
    /// The stable Luma id: what settings, a subagent override and the picker
    /// all store.
    pub key: &'static str,
    pub display: &'static str,
    /// The id each provider that serves this model knows it by. Two providers
    /// usually agree; they are listed apart because either can stop carrying
    /// a model without the other noticing.
    pub routes: &'static [(Provider, &'static str)],
    pub default_reasoning: ReasoningLevel,
    /// Total prompt tokens the model will accept. The denominator of every
    /// "how full is this conversation" readout, kept here so that question
    /// has one answer.
    pub context_window: u32,
    /// Whether this model honours `ttl: "1h"` on a cache breakpoint. False for
    /// every model that caches *implicitly* — it is not a capability they lack
    /// so much as a field they are never sent.
    pub long_cache_retention: bool,
}

pub static MODELS: &[ModelSpec] = &[
    ModelSpec {
        key: "claude-opus-5",
        display: "Claude Opus 5",
        routes: &[
            (Provider::OPENROUTER, "anthropic/claude-opus-5"),
            (Provider::VERCEL_AI_GATEWAY, "anthropic/claude-opus-5"),
        ],
        default_reasoning: ReasoningLevel::High,
        context_window: 1_000_000,
        long_cache_retention: true,
    },
    ModelSpec {
        key: "kimi-k3-fast",
        display: "Kimi K3 Fast",
        routes: &[
            (Provider::OPENROUTER, "moonshotai/kimi-k3-fast"),
            (Provider::VERCEL_AI_GATEWAY, "moonshotai/kimi-k3-fast"),
        ],
        default_reasoning: ReasoningLevel::Medium,
        context_window: 256_000,
        long_cache_retention: false,
    },
    ModelSpec {
        key: "grok-4.5",
        display: "Grok 4.5",
        routes: &[
            (Provider::OPENROUTER, "x-ai/grok-4.5"),
            (Provider::VERCEL_AI_GATEWAY, "xai/grok-4.5"),
        ],
        default_reasoning: ReasoningLevel::Medium,
        context_window: 256_000,
        long_cache_retention: false,
    },
];

pub const DEFAULT_MODEL: &str = "claude-opus-5";

/// The provider new API threads use, and the model it runs there when
/// nothing names one: [`Provider::default_model`].
#[must_use]
pub fn configured(settings: &HashMap<String, String>) -> (Provider, Option<String>) {
    let provider = Provider::configured(settings);
    (provider, provider.default_model(settings))
}

/// What a turn runs on: `provider` as this machine configures it, and `model`
/// registered with what its saved list says. Never another provider: a model
/// `provider` does not serve is an error, not a reroute.
pub async fn open(
    provider: Provider,
    model: &str,
    settings: &HashMap<String, String>,
    storage: &crate::storage::StorageRoot,
) -> Result<(Endpoint, ModelId), ModelError> {
    let endpoint = Endpoint::configured(provider, settings)?;
    let cache = storage.model_catalog_path(&endpoint.catalog_name());
    let id = remote::ensure(provider, model, &cache).await?;
    Ok((endpoint, id))
}

/// A [`ModelId`] is a `&'static` reference into the model table, and this is
/// the table's run-time half: [`register`] leaks one [`ModelSpec`] for each
/// listed model a turn runs, so the id stays `Copy` and every transport keeps
/// asking the one question it already asks ([`ModelId::wire_id`]). The leak is
/// bounded by the models one session actually runs.
static REMOTE: std::sync::Mutex<Vec<&'static ModelSpec>> = std::sync::Mutex::new(Vec::new());

fn remote_specs() -> std::sync::MutexGuard<'static, Vec<&'static ModelSpec>> {
    REMOTE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn register(provider: Provider, model: &remote::RemoteModel) -> Result<ModelId, ModelError> {
    if let Some(id) = ModelId::resolve(&model.id, provider) {
        return Ok(id);
    }
    if !provider.accepts(&model.id) {
        return Err(ModelError::Unknown(model.id.clone()));
    }
    let mut specs = remote_specs();
    // Looked up again under the lock: two turns may register one model.
    if let Some(spec) = specs
        .iter()
        .find(|spec| spec.key == model.id && ModelId(spec).wire_id(provider).is_ok())
    {
        return Ok(ModelId(spec));
    }
    let key: &'static str = Box::leak(model.id.clone().into_boxed_str());
    let spec: &'static ModelSpec = Box::leak(Box::new(ModelSpec {
        key,
        display: Box::leak(model.name.clone().into_boxed_str()),
        routes: Box::leak(Box::new([(provider, key)])),
        default_reasoning: if model.reasoning {
            ReasoningLevel::Medium
        } else {
            ReasoningLevel::Off
        },
        context_window: match model.context_window {
            0 => remote::FALLBACK_CONTEXT_WINDOW,
            window => window,
        },
        long_cache_retention: false,
    }));
    specs.push(spec);
    Ok(ModelId(spec))
}

/// A validated entry of the model table — [`MODELS`], or a listed model
/// [`register`]ed at run time. Constructing one is the only way to name a
/// model, so an unvalidated free-form string cannot reach a provider.
#[derive(Clone, Copy, Debug)]
pub struct ModelId(&'static ModelSpec);

/// Two ids are the same model when they name the same [`MODELS`] entry, which
/// its key is the identity of. Not derived: that would ask [`ModelSpec`] for an
/// equality over every column, so adding a column would quietly change what
/// "the same model" means.
impl PartialEq for ModelId {
    fn eq(&self, other: &Self) -> bool {
        self.0.key == other.0.key
    }
}

impl Eq for ModelId {}

impl ModelId {
    /// Look a model up by its stable Luma key, or by any provider wire id it
    /// carries — settings written by earlier builds stored wire ids.
    /// A registered model matches on any provider; use [`ModelId::resolve`]
    /// when the provider is known.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        MODELS
            .iter()
            .find(|spec| spec.key == value || spec.routes.iter().any(|(_, id)| *id == value))
            .or_else(|| {
                remote_specs()
                    .iter()
                    .copied()
                    .find(|spec| spec.key == value)
            })
            .map(ModelId)
    }

    /// [`ModelId::parse`] for a known provider: only a model `provider`
    /// serves, by its key or by `provider`'s own wire id for it. Two providers
    /// can list one wire id, and a person's server can name a model after a
    /// table key.
    #[must_use]
    pub fn resolve(value: &str, provider: Provider) -> Option<Self> {
        let routed = |spec: &&'static ModelSpec| {
            spec.routes
                .iter()
                .any(|(by, id)| *by == provider && (spec.key == value || *id == value))
        };
        MODELS
            .iter()
            .find(routed)
            .or_else(|| remote_specs().iter().copied().find(routed))
            .map(ModelId)
    }

    #[must_use]
    pub fn spec(self) -> &'static ModelSpec {
        self.0
    }

    #[must_use]
    pub fn key(self) -> &'static str {
        self.0.key
    }

    #[must_use]
    pub fn display(self) -> &'static str {
        self.0.display
    }

    #[must_use]
    pub fn context_window(self) -> u32 {
        self.0.context_window
    }

    /// What a transport asks, having already been handed its provider — it must
    /// never fall back, or one service's id goes out over another's connection.
    pub fn wire_id(self, provider: Provider) -> Result<&'static str, ModelError> {
        self.0
            .routes
            .iter()
            .find(|(by, _)| *by == provider)
            .map(|(_, id)| *id)
            .ok_or(ModelError::Unroutable(self.0.key))
    }
}

impl fmt::Display for ModelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.key)
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ModelError {
    /// No key for the provider that was actually selected, which the message
    /// names.
    #[error("no API key for {0}: set {1} or store it in settings")]
    NotConfigured(&'static str, &'static str),
    /// A provider whose address the person gives, and nobody has.
    #[error("no address for {0}")]
    NoAddress(&'static str),
    /// Nothing names a model, and the provider has none of its own.
    #[error("no model chosen for {0}")]
    NoModel(&'static str),
    #[error("unknown model '{0}'")]
    Unknown(String),
    #[error("no provider routes model '{0}'")]
    Unroutable(&'static str),
    /// One of OpenRouter's `:batch` rows: its Batch API runs them, hours
    /// later and without a stream, so a turn has no way to call one.
    #[error("'{0}' runs only through OpenRouter's Batch API")]
    BatchOnly(String),
    /// The request got no reply: nothing answered, or the connection broke.
    #[error("{provider}: {detail}")]
    Transport {
        provider: &'static str,
        detail: String,
    },
    #[error("{provider} returned {status}: {body}")]
    Status {
        provider: &'static str,
        status: u16,
        body: String,
    },
    #[error("malformed stream from {provider}: {detail}")]
    Protocol {
        provider: &'static str,
        detail: String,
    },
}

impl ModelError {
    /// The one line the person who sent the prompt is told: what went wrong
    /// and, where there is one, what to do about it. [`fmt::Display`] keeps
    /// the status and the whole body, which is what a log wants.
    #[must_use]
    pub fn reason(&self) -> String {
        let label = |provider: &str| {
            Provider::parse(provider).map_or_else(|| provider.to_string(), |p| p.label().into())
        };
        match self {
            ModelError::NotConfigured(provider, _) => format!(
                "{} needs an API key. Add one in Settings, then send again.",
                label(provider)
            ),
            ModelError::NoAddress(provider) => format!(
                "{} has no address. Add one in Settings, then send again.",
                label(provider)
            ),
            ModelError::NoModel(provider) => format!(
                "Choose a model for {}, then send again.",
                label(provider)
            ),
            ModelError::Unknown(model) => {
                format!("Luma can't run the model '{model}'. Pick another model.")
            }
            ModelError::Unroutable(model) => {
                format!("This service doesn't serve the model '{model}'. Pick another model.")
            }
            ModelError::BatchOnly(model) => format!(
                "'{model}' only runs as an OpenRouter batch job, which a chat can't use. Pick another model."
            ),
            ModelError::Transport { provider, detail } => {
                format!("Couldn't reach {}: {}", label(provider), one_line(detail))
            }
            ModelError::Status {
                provider,
                status,
                body,
            } => {
                let label = label(provider);
                match (status, said(body)) {
                    (401, _) => format!("{label} rejected the API key. Check it in Settings."),
                    (_, Some(said)) => format!("{label}: {said}"),
                    // An error frame inside a stream that began with 200.
                    (200, None) => format!("{label} ended the reply with an error."),
                    (status, None) => format!("{label} returned HTTP {status}."),
                }
            }
            ModelError::Protocol { provider, .. } => {
                format!("{} sent a reply Luma couldn't read.", label(provider))
            }
        }
    }
}

/// What an error body says, in the shapes providers use: `error.message`
/// around an HTTP failure, a bare `message` on an error frame in a stream, a
/// bare string where a local server keeps it short. OpenRouter words an
/// upstream's failure "Provider returned error" and puts the upstream's own
/// words in `metadata.raw`, so those are preferred.
fn said(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let error = match value.get("error") {
        Some(error) if !error.is_null() => error,
        _ => &value,
    };
    let upstream = error
        .pointer("/metadata/raw")
        .and_then(Value::as_str)
        .map(|raw| said(raw).unwrap_or_else(|| raw.to_string()));
    upstream
        .or_else(|| {
            error
                .get("message")
                .or(Some(error))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .map(|text| one_line(&text))
        .filter(|text| !text.is_empty())
}

/// Whitespace runs become one space, and a long text is cut: a reason is read
/// in a chat row, not a log.
pub(crate) fn one_line(text: &str) -> String {
    const MAX_CHARS: usize = 200;
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= MAX_CHARS {
        return joined;
    }
    let mut cut: String = joined.chars().take(MAX_CHARS).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A live provider's client, with the key its environment variable holds.
    fn live(provider: Provider) -> std::sync::Arc<dyn ModelClient> {
        Endpoint::configured(provider, &HashMap::new())
            .and_then(|endpoint| endpoint.client())
            .unwrap_or_else(|_| {
                panic!(
                    "no {} credential: set {} to smoke-test",
                    provider.label(),
                    provider.spec().key_env
                )
            })
    }

    #[test]
    fn models_resolve_by_key_and_by_wire_id() {
        assert_eq!(
            ModelId::parse("anthropic/claude-opus-5").map(ModelId::key),
            Some("claude-opus-5")
        );
        assert_eq!(
            ModelId::parse("moonshotai/kimi-k3-fast").map(ModelId::key),
            Some("kimi-k3-fast")
        );
        assert!(ModelId::parse("gpt-9").is_none());
    }

    /// A model runs on the provider chosen or not at all: no route through
    /// another provider is ever taken in its place, which would send a
    /// person's prompt, and their key, somewhere they did not choose.
    #[test]
    fn a_model_runs_only_where_its_provider_serves_it() {
        let kimi = ModelId::parse("kimi-k3-fast").expect("known model");
        assert_eq!(
            kimi.wire_id(Provider::OPENROUTER).expect("routable"),
            "moonshotai/kimi-k3-fast"
        );
        assert!(kimi.wire_id(Provider::CUSTOM).is_err());
        assert!(ModelId::resolve("kimi-k3-fast", Provider::CUSTOM).is_none());

        let local = register(
            Provider::CUSTOM,
            &remote::RemoteModel::unlisted("kimi-k3-fast"),
        )
        .expect("a server may name a model after a table key");
        assert_eq!(
            local.wire_id(Provider::CUSTOM).expect("routes"),
            "kimi-k3-fast"
        );
        assert!(local.wire_id(Provider::OPENROUTER).is_err());
        assert_eq!(
            ModelId::resolve("kimi-k3-fast", Provider::OPENROUTER),
            Some(kimi),
            "the table's model keeps its own routes"
        );
    }

    #[test]
    fn the_default_provider_routes_every_model() {
        for spec in MODELS {
            assert!(
                ModelId(spec).wire_id(Provider::DEFAULT).is_ok(),
                "'{}'",
                spec.key
            );
        }
    }

    /// A window of zero would divide a usage readout by nothing; a window
    /// smaller than one step's output ceiling is a typo, not a model.
    #[test]
    fn every_model_declares_a_usable_context_window() {
        for spec in MODELS {
            assert!(
                spec.context_window > crate::agent::turn::MAX_TOKENS,
                "'{}' declares a {}-token window",
                spec.key,
                spec.context_window
            );
        }
    }

    /// What each gateway failure tells the reader: the provider by its name,
    /// the provider's own words where it gave any, and never the raw body.
    #[test]
    fn a_failure_reads_as_one_plain_line() {
        let status = |status, body: &str| ModelError::Status {
            provider: Provider::OPENROUTER.as_str(),
            status,
            body: body.into(),
        };
        let cases = [
            (
                ModelError::NotConfigured("openrouter", "LUMA_OPENROUTER_API_KEY"),
                "OpenRouter needs an API key. Add one in Settings, then send again.",
            ),
            (
                status(401, r#"{"error":{"message":"No auth credentials found","code":401}}"#),
                "OpenRouter rejected the API key. Check it in Settings.",
            ),
            (
                status(
                    404,
                    r#"{"error":{"message":"No endpoints found matching your data policy.","code":404}}"#,
                ),
                "OpenRouter: No endpoints found matching your data policy.",
            ),
            (
                status(
                    400,
                    r#"{"error":{"message":"Provider returned error","code":400,
                        "metadata":{"raw":"{\"error\":{\"message\":\"max_tokens is too large\"}}"}}}"#,
                ),
                "OpenRouter: max_tokens is too large",
            ),
            // An error frame inside a stream carries the error object alone.
            (
                status(200, r#"{"message":"Rate limit\n exceeded","code":429}"#),
                "OpenRouter: Rate limit exceeded",
            ),
            (status(200, "{}"), "OpenRouter ended the reply with an error."),
            (status(502, "<html>Bad gateway</html>"), "OpenRouter returned HTTP 502."),
            (
                ModelError::Transport {
                    provider: Provider::CUSTOM.as_str(),
                    detail: "nothing answered at localhost:11434 (Connection refused)".into(),
                },
                "Couldn't reach Custom endpoint: nothing answered at localhost:11434 (Connection refused)",
            ),
            (
                ModelError::NoAddress(Provider::CUSTOM.as_str()),
                "Custom endpoint has no address. Add one in Settings, then send again.",
            ),
            // Ollama's refusal of a model without tool calling.
            (
                ModelError::Status {
                    provider: Provider::CUSTOM.as_str(),
                    status: 400,
                    body: r#"{"error":{"message":"registry.ollama.ai/library/gemma:2b does not support tools","type":"api_error"}}"#.into(),
                },
                "Custom endpoint: registry.ollama.ai/library/gemma:2b does not support tools",
            ),
            (
                ModelError::Status {
                    provider: Provider::VERCEL_AI_GATEWAY.as_str(),
                    status: 429,
                    body: r#"{"type":"error","error":{"type":"rate_limit_error","message":"Slow down"}}"#
                        .into(),
                },
                "Vercel AI Gateway: Slow down",
            ),
        ];
        for (error, reason) in cases {
            assert_eq!(error.reason(), reason, "{error}");
        }
        let long = status(
            400,
            &format!(r#"{{"error":{{"message":"{}"}}}}"#, "x".repeat(900)),
        );
        assert!(long.reason().chars().count() < 250, "{}", long.reason());
    }

    /// One real turn, resolved the way a turn resolves it: settings rows in,
    /// streamed text out. Only the live service can confirm the id space, the
    /// bearer header and the SSE schema all agree.
    ///
    /// Ignored by default — it costs tokens and needs a network. Run with
    /// `cargo test --lib a_live_gateway_turn -- --ignored --nocapture`, with
    /// `LUMA_AI_GATEWAY_API_KEY` set.
    #[tokio::test]
    #[ignore = "live: needs LUMA_AI_GATEWAY_API_KEY and a network"]
    async fn a_live_gateway_turn_streams_text() {
        use futures_util::StreamExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let storage = crate::storage::StorageRoot::from_path(dir.path().to_path_buf());
        // Exactly the rows the settings screen writes.
        let settings = std::collections::HashMap::from([
            (
                "agent_provider".to_string(),
                "vercel-ai-gateway".to_string(),
            ),
            (
                "agent_model".to_string(),
                "anthropic/claude-opus-5".to_string(),
            ),
        ]);

        let (provider, model) = configured(&settings);
        let (endpoint, id) = open(provider, &model.expect("a model"), &settings, &storage)
            .await
            .expect("the settings table did not resolve to an endpoint");
        let client = endpoint.client().unwrap_or_else(|_| {
            panic!(
                "no gateway credential on this machine: set {} to smoke-test",
                provider.spec().key_env
            )
        });
        let reasoning = id.spec().default_reasoning;
        assert_eq!(id.key(), "claude-opus-5");

        let mut stream = client.stream(ModelRequest {
            model: id,
            system: vec!["Answer in one word.".into()],
            messages: vec![ModelMessage {
                role: ModelRole::User,
                content: vec![ContentBlock::Text("Say pong.".into())],
            }],
            tools: Vec::new(),
            reasoning,
            max_tokens: 1024,
            cache_retention: CacheRetention::Short,
        });

        let mut text = String::new();
        let mut ended = None;
        while let Some(event) = stream.next().await {
            match event.expect("the gateway stream carried an error") {
                ModelEvent::TextDelta(delta) => text.push_str(&delta),
                ModelEvent::StepEnded { usage, .. } => ended = Some(usage),
                _ => {}
            }
        }
        let usage = ended.expect("the stream ended without a StepEnded");
        println!("gateway said {text:?} ({usage:?})");
        assert!(!text.trim().is_empty(), "the gateway streamed no text");
        assert!(usage.output_tokens > 0, "the gateway reported no usage");
    }

    /// The provider the settings table actually names on this machine, and the
    /// one whose usage frame arrives *after* its finish reason. Asserts the
    /// prompt count too: an output-only assertion passes on a step whose input
    /// never landed, which is exactly the shape the usage panel showed.
    ///
    /// Ignored by default — it costs tokens and needs a network. Run with
    /// `cargo test --lib a_live_openrouter -- --ignored --nocapture`, with
    /// `LUMA_OPENROUTER_API_KEY` set.
    #[tokio::test]
    #[ignore = "live: needs LUMA_OPENROUTER_API_KEY and a network"]
    async fn a_live_openrouter_turn_reports_both_halves_of_its_usage() {
        use futures_util::StreamExt;

        let client = live(Provider::OPENROUTER);
        let id = ModelId::parse(DEFAULT_MODEL).expect("known model");

        let mut stream = client.stream(ModelRequest {
            model: id,
            system: vec!["Answer in one word.".into()],
            messages: vec![ModelMessage {
                role: ModelRole::User,
                content: vec![ContentBlock::Text("Say pong.".into())],
            }],
            tools: Vec::new(),
            reasoning: ReasoningLevel::Off,
            max_tokens: 1024,
            cache_retention: CacheRetention::Short,
        });

        let mut text = String::new();
        let mut ended = None;
        while let Some(event) = stream.next().await {
            match event.expect("the openrouter stream carried an error") {
                ModelEvent::TextDelta(delta) => text.push_str(&delta),
                ModelEvent::StepEnded { usage, .. } => ended = Some(usage),
                _ => {}
            }
        }
        let usage = ended.expect("the stream ended without a StepEnded");
        println!("openrouter said {text:?} ({usage:?})");
        assert!(!text.trim().is_empty(), "openrouter streamed no text");
        assert!(usage.output_tokens > 0, "no output tokens reported");
        assert!(usage.input_tokens > 0, "no prompt tokens reported");
    }

    /// The tool round trip over the live wire, with the *real* tool spec — the
    /// half the scripted loop cannot check, because the scripted model never
    /// reads `input_schema` and never has to accept a `tool_result` back.
    ///
    /// Two steps, exactly as a turn makes them: declare the tool and let the
    /// model call it, then replay its `tool_use` alongside a `tool_result` and
    /// require it to answer from the result.
    ///
    /// Ignored by default — it costs tokens and needs a network. Run with
    /// `cargo test --lib a_live_gateway_tool -- --ignored --nocapture`, with
    /// `LUMA_AI_GATEWAY_API_KEY` set.
    #[tokio::test]
    #[ignore = "live: needs LUMA_AI_GATEWAY_API_KEY and a network"]
    async fn a_live_gateway_tool_call_round_trips() {
        use crate::agent::tools;
        use futures_util::StreamExt;

        let client = live(Provider::VERCEL_AI_GATEWAY);
        let id = ModelId::parse(DEFAULT_MODEL).expect("known model");

        // The shipped registry's own spec, not a hand-written stand-in: the
        // schema a real turn sends is the thing under test.
        let specs =
            tools::registry_for_context(&crate::storage::StorageRoot::from_path("/unused".into()))
                .specs();
        let python = specs
            .iter()
            .find(|spec| spec.name == "python")
            .expect("the track agent declares python");
        println!(
            "input_schema: {}",
            serde_json::to_string(&python.schema).expect("schema")
        );

        let step = |messages: Vec<ModelMessage>| ModelRequest {
            model: id,
            system: vec!["Use the python tool to answer. Do not answer from memory.".into()],
            messages,
            tools: specs.clone(),
            reasoning: id.spec().default_reasoning,
            max_tokens: 4096,
            cache_retention: CacheRetention::Short,
        };

        let mut stream = client.stream(step(vec![ModelMessage {
            role: ModelRole::User,
            content: vec![ContentBlock::Text(
                "Compute 6 * 7 by running a python cell.".into(),
            )],
        }]));

        let (mut call, mut args, mut stop) = (None, String::new(), None);
        while let Some(event) = stream.next().await {
            match event.expect("the gateway stream carried an error") {
                ModelEvent::ToolCallStarted { id, name } => call = Some((id, name)),
                ModelEvent::ToolCallArgsDelta { json, .. } => args.push_str(&json),
                ModelEvent::StepEnded { stop_reason, .. } => stop = Some(stop_reason),
                _ => {}
            }
        }
        let (call_id, name) = call.expect("the gateway declared the tool but streamed no tool_use");
        assert_eq!(name, "python");
        assert_eq!(stop, Some(StopReason::ToolUse));
        let input: Value = serde_json::from_str(args.trim())
            .unwrap_or_else(|error| panic!("tool arguments did not parse: {error} in {args:?}"));
        println!("called {name}({input})");
        assert!(input.get("code").is_some(), "no `code` argument: {input}");

        let mut stream = client.stream(step(vec![
            ModelMessage {
                role: ModelRole::User,
                content: vec![ContentBlock::Text(
                    "Compute 6 * 7 by running a python cell.".into(),
                )],
            },
            ModelMessage {
                role: ModelRole::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: call_id.clone(),
                    name,
                    input,
                }],
            },
            ModelMessage {
                role: ModelRole::User,
                content: vec![ContentBlock::ToolResult {
                    id: call_id,
                    content: vec![ContentBlock::Text("stdout:\n42".into())],
                    is_error: false,
                }],
            },
        ]));

        let mut text = String::new();
        while let Some(event) = stream.next().await {
            if let ModelEvent::TextDelta(delta) =
                event.expect("the gateway rejected the tool_result")
            {
                text.push_str(&delta);
            }
        }
        println!("answered {text:?}");
        assert!(text.contains("42"), "the model did not read the result");
    }

    /// Two steps in one thread against the *shipped* prefix: the real
    /// `TrackCopilot` system prompt and the real registry specs, because the
    /// prefix a real turn sends is the thing under test — a hand-written
    /// stand-in would still pass after someone inlined a catalog into the tool
    /// description.
    ///
    /// Step two appends one user block and must read back nearly all of step
    /// one's prompt. The 0.8 floor, rather than equality: the provider counts
    /// the blocks written *after* the tail marker as fresh, and a live service
    /// rounds.
    async fn two_steps_share_a_prefix(client: &dyn ModelClient, id: ModelId) {
        use crate::agent::tools;
        use futures_util::StreamExt;

        let specs =
            tools::registry_for_context(&crate::storage::StorageRoot::from_path("/unused".into()))
                .specs();
        let system = vec![crate::agent::system_prompt().to_string()];
        let first = ModelMessage {
            role: ModelRole::User,
            content: vec![ContentBlock::Text("Say only: one.".into())],
        };
        let step = |messages: Vec<ModelMessage>| ModelRequest {
            model: id,
            system: system.clone(),
            messages,
            tools: specs.clone(),
            reasoning: ReasoningLevel::Off,
            max_tokens: 256,
            cache_retention: CacheRetention::Short,
        };
        let drain = |mut stream: BoxStream<'static, Result<ModelEvent, ModelError>>| async move {
            let mut usage = None;
            while let Some(event) = stream.next().await {
                if let ModelEvent::StepEnded { usage: seen, .. } =
                    event.expect("the stream carried an error")
                {
                    usage = Some(seen);
                }
            }
            usage.expect("the stream ended without a StepEnded")
        };

        let one = drain(client.stream(step(vec![first.clone()]))).await;
        let prompt =
            one.input_tokens + one.cache_read_input_tokens + one.cache_creation_input_tokens;
        println!("step one: {one:?} (prompt {prompt})");
        assert!(prompt > 0, "step one reported no prompt tokens");

        let two = drain(client.stream(step(vec![
            first,
            ModelMessage {
                role: ModelRole::Assistant,
                content: vec![ContentBlock::Text("one".into())],
            },
            ModelMessage {
                role: ModelRole::User,
                content: vec![ContentBlock::Text("Say only: two.".into())],
            },
        ])))
        .await;
        println!("step two: {two:?}");
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let floor = (prompt as f64 * 0.8) as u64;
        assert!(
            two.cache_read_input_tokens >= floor,
            "step two read {} cached tokens, under the {floor} floor for a {prompt}-token prefix",
            two.cache_read_input_tokens
        );
    }

    /// Ignored by default — it costs tokens and needs a network. Run with
    /// `cargo test --lib a_second_gateway_step -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "live: needs LUMA_AI_GATEWAY_API_KEY and a network"]
    async fn a_second_gateway_step_reads_the_prefix_its_first_step_wrote() {
        let client = live(Provider::VERCEL_AI_GATEWAY);
        two_steps_share_a_prefix(
            &*client,
            ModelId::parse(DEFAULT_MODEL).expect("known model"),
        )
        .await;
    }

    /// The OpenAI-shaped wire, where the markers ride content parts and the
    /// `anthropic/` prefix is what turns them on.
    #[tokio::test]
    #[ignore = "live: needs LUMA_OPENROUTER_API_KEY and a network"]
    async fn a_second_openrouter_step_reads_the_prefix_its_first_step_wrote() {
        let client = live(Provider::OPENROUTER);
        two_steps_share_a_prefix(
            &*client,
            ModelId::parse(DEFAULT_MODEL).expect("known model"),
        )
        .await;
    }
}
