//! Each provider's model list. The gateways' are public, unauthenticated GETs
//! of every model they carry; a person's own server lists what it has loaded
//! in OpenAI's shape. None is searched on the server: the Vercel AI Gateway
//! has no search, and one read for every provider is one code path. The
//! picker filters the whole list as the user types.
//!
//! The last list each endpoint returned is saved to disk, so the picker has
//! rows to show while the next read is still on the wire.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::provider::Listing;
use super::{Endpoint, ModelError, ModelId, Provider};

/// The reasoning levels a turn can send, in slider order. A model's own list
/// is cut down to these, because [`super::ReasoningLevel`] has no others.
pub const EFFORTS: [&str; 3] = ["low", "medium", "high"];

/// The window assumed for a model whose list entry gives none — or that a
/// thread names but the saved list no longer carries.
pub const FALLBACK_CONTEXT_WINDOW: u32 = 128_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemoteModel {
    /// The wire id, `creator/model`.
    pub id: String,
    pub name: String,
    /// Prompt tokens the model accepts; zero when the list does not say.
    pub context_window: u32,
    /// USD per million input and output tokens, when the model is priced by
    /// the token.
    pub price: Option<(f64, f64)>,
    /// The [`EFFORTS`] the model accepts, in slider order.
    pub efforts: Vec<String>,
    pub reasoning: bool,
    /// When the model was released, for newest-first order. Unix seconds.
    pub released: u64,
    /// Whether the model reads images, when the list says. Lists saved before
    /// this was read have no answer.
    #[serde(default)]
    pub images: Option<bool>,
    /// Whether the model calls tools, when the list says. A gateway lists
    /// only models that do; a person's server rarely says.
    #[serde(default)]
    pub tools: Option<bool>,
}

impl RemoteModel {
    /// A stand-in for a model a thread names but no saved list describes:
    /// the provider still knows it, only its details are unknown. It is sent
    /// no reasoning setting, which every server accepts.
    #[must_use]
    pub fn unlisted(id: &str) -> Self {
        Self {
            id: id.to_string(),
            name: id.to_string(),
            context_window: 0,
            price: None,
            efforts: Vec::new(),
            reasoning: false,
            released: 0,
            images: None,
            tools: None,
        }
    }
}

pub async fn fetch(endpoint: &Endpoint) -> Result<Vec<RemoteModel>, ModelError> {
    let provider = endpoint.provider();
    let response = endpoint
        .get(provider.spec().models_path)
        .send()
        .await
        .map_err(|error| super::provider::unreachable(provider.as_str(), &error))?;
    let status = response.status();
    if !status.is_success() {
        return Err(ModelError::Status {
            provider: provider.as_str(),
            status: status.as_u16(),
            body: response.text().await.unwrap_or_default(),
        });
    }
    let body: Value = response
        .json()
        .await
        .map_err(|error| ModelError::Protocol {
            provider: provider.as_str(),
            detail: error.to_string(),
        })?;
    Ok(parse(provider, &body))
}

/// An entry
/// this build cannot read is skipped rather than failing the whole list.
#[must_use]
pub fn parse(provider: Provider, body: &Value) -> Vec<RemoteModel> {
    let entries = body.get("data").and_then(Value::as_array);
    let mut models: Vec<_> = entries
        .into_iter()
        .flatten()
        .filter_map(|entry| match provider.spec().listing {
            Listing::OpenRouter => openrouter(entry),
            Listing::Vercel => vercel(entry),
            Listing::OpenAi => openai(entry),
        })
        .filter(|model| provider.accepts(&model.id) && !provider.batch_only(&model.id))
        .collect();
    models.sort_by(|a, b| b.released.cmp(&a.released));
    models
}

fn openrouter(entry: &Value) -> Option<RemoteModel> {
    let parameters = strings(entry.get("supported_parameters"));
    if !parameters.iter().any(|p| p == "tools") {
        return None;
    }
    let reasoning = entry.get("reasoning").filter(|r| !r.is_null());
    let name = text(entry, "name")?;
    Some(RemoteModel {
        id: text(entry, "id")?,
        // "MoonshotAI: Kimi K3" — the creator is already in the id.
        name: name
            .split_once(": ")
            .map_or(name.as_str(), |(_, rest)| rest)
            .to_string(),
        context_window: window(entry.get("context_length")),
        price: price(entry.get("pricing"), "prompt", "completion"),
        efforts: efforts(reasoning.and_then(|r| r.get("supported_efforts"))),
        reasoning: reasoning.is_some() || parameters.iter().any(|p| p == "reasoning"),
        released: entry.get("created").and_then(Value::as_u64).unwrap_or(0),
        images: reads_images(entry.pointer("/architecture/input_modalities")),
        tools: Some(true),
    })
}

fn vercel(entry: &Value) -> Option<RemoteModel> {
    let tags = strings(entry.get("tags"));
    if text(entry, "type").as_deref() != Some("language") || !tags.iter().any(|t| t == "tool-use") {
        return None;
    }
    let effort = entry
        .get("reasoning_options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|option| option.get("type").and_then(Value::as_str) == Some("effort"));
    Some(RemoteModel {
        id: text(entry, "id")?,
        name: text(entry, "name")?,
        context_window: window(entry.get("context_window")),
        price: price(entry.get("pricing"), "input", "output"),
        efforts: efforts(effort.and_then(|option| option.get("values"))),
        reasoning: tags.iter().any(|t| t == "reasoning"),
        released: ["released", "created"]
            .iter()
            .find_map(|key| entry.get(*key).and_then(Value::as_u64))
            .unwrap_or(0),
        images: reads_images(entry.pointer("/modalities/input")),
        tools: Some(true),
    })
}

/// OpenAI's list says only the id. The servers that copy it add what they
/// know under names of their own, and each is read where it is there:
/// Fireworks' `supports_*` flags and `context_length`, vLLM's
/// `max_model_len`, LM Studio's `type`, and the `capabilities` list Ollama and
/// LM Studio keep. What none says stays unknown. Reasoning is never claimed:
/// the servers spell its setting differently, and one sent to a model that
/// does not reason can fail the request.
fn openai(entry: &Value) -> Option<RemoteModel> {
    let flag = |key: &str| entry.get(key).and_then(Value::as_bool);
    let capabilities = entry
        .get("capabilities")
        .filter(|value| value.is_array())
        .map(|value| strings(Some(value)));
    let embeds = text(entry, "type").is_some_and(|kind| kind.starts_with("embedding"))
        || capabilities
            .as_ref()
            .is_some_and(|caps| caps.iter().any(|c| c == "embedding"));
    if flag("supports_chat") == Some(false) || embeds {
        return None;
    }
    let id = text(entry, "id")?;
    let window = ["context_length", "context_window", "max_model_len"]
        .iter()
        .map(|key| window(entry.get(*key)))
        .find(|window| *window > 0)
        .unwrap_or_else(|| window(entry.pointer("/meta/n_ctx_train")));
    Some(RemoteModel {
        name: text(entry, "name").unwrap_or_else(|| id.clone()),
        id,
        context_window: window,
        price: None,
        efforts: Vec::new(),
        reasoning: false,
        released: entry.get("created").and_then(Value::as_u64).unwrap_or(0),
        images: flag("supports_image_input").or_else(|| {
            capabilities
                .as_ref()
                .map(|caps| caps.iter().any(|c| c == "vision"))
        }),
        tools: flag("supports_tools").or_else(|| {
            capabilities
                .as_ref()
                .map(|caps| caps.iter().any(|c| c == "tools" || c == "tool_use"))
        }),
    })
}

/// Whether a list of input modalities names images; `None` when there is no
/// list.
fn reads_images(modalities: Option<&Value>) -> Option<bool> {
    modalities
        .and_then(Value::as_array)
        .map(|kinds| kinds.iter().any(|kind| kind == "image"))
}

fn text(entry: &Value, key: &str) -> Option<String> {
    entry
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

fn window(value: Option<&Value>) -> u32 {
    value
        .and_then(Value::as_u64)
        .and_then(|window| u32::try_from(window).ok())
        .unwrap_or(0)
}

fn efforts(value: Option<&Value>) -> Vec<String> {
    let listed = strings(value);
    EFFORTS
        .into_iter()
        .filter(|level| listed.iter().any(|l| l == level))
        .map(str::to_string)
        .collect()
}

/// Both halves priced per token, as strings; `None` when either is missing or
/// negative (OpenRouter's "priced per request" marker).
fn price(pricing: Option<&Value>, input: &str, output: &str) -> Option<(f64, f64)> {
    let per_million = |key: &str| {
        pricing?
            .get(key)?
            .as_str()?
            .parse::<f64>()
            .ok()
            .filter(|value| *value >= 0.0)
            .map(|value| value * 1_000_000.0)
    };
    Some((per_million(input)?, per_million(output)?))
}

pub async fn read_cache(path: &Path) -> Option<Vec<RemoteModel>> {
    let bytes = tokio::fs::read(path).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Written beside and renamed over the old copy, so a
/// reader never sees half a file.
pub async fn write_cache(path: &Path, models: &[RemoteModel]) -> Result<(), String> {
    let json = serde_json::to_vec(models).map_err(|error| error.to_string())?;
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|error| error.to_string())?;
    }
    let partial = path.with_extension("json.partial");
    tokio::fs::write(&partial, json)
        .await
        .map_err(|error| error.to_string())?;
    tokio::fs::rename(&partial, path)
        .await
        .map_err(|error| error.to_string())
}

/// What a turn calls before it resolves its model: a thread keeps only the
/// wire id, and the table's run-time half is empty after a restart.
pub async fn ensure(provider: Provider, value: &str, cache: &Path) -> Result<ModelId, ModelError> {
    if let Some(id) = ModelId::resolve(value, provider) {
        return Ok(id);
    }
    if !provider.accepts(value) {
        return Err(ModelError::Unknown(value.to_string()));
    }
    // A thread may name one from a list read before they were left out.
    if provider.batch_only(value) {
        return Err(ModelError::BatchOnly(value.to_string()));
    }
    let listed = read_cache(cache)
        .await
        .and_then(|models| models.into_iter().find(|model| model.id == value));
    super::register(
        provider,
        &listed.unwrap_or_else(|| RemoteModel::unlisted(value)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Two entries in OpenRouter's shape, trimmed from a live read: one
    /// reasoning model with its own effort list, one without reasoning.
    fn openrouter_body() -> Value {
        json!({ "data": [
            { "id": "openai/gpt-4o-mini", "name": "OpenAI: GPT-4o-mini", "created": 1_721_260_800,
              "context_length": 128_000,
              "pricing": { "prompt": "0.00000015", "completion": "0.0000006" },
              "supported_parameters": ["tools"], "reasoning": null },
            { "id": "moonshotai/kimi-k3", "name": "MoonshotAI: Kimi K3", "created": 1_784_215_858,
              "context_length": 1_048_576,
              "pricing": { "prompt": "0.00000189", "completion": "0.00000948" },
              "supported_parameters": ["reasoning", "tools"],
              "reasoning": { "supported_efforts": ["max", "high", "low"] } },
            { "id": "openrouter/auto", "name": "Auto Router", "created": 1,
              "pricing": { "prompt": "-1", "completion": "-1" },
              "supported_parameters": ["tools"] },
            { "id": "acme/no-tools", "name": "No Tools", "supported_parameters": ["temperature"] },
            { "id": "moonshotai/kimi-k3:batch", "name": "MoonshotAI: Kimi K3 (batch)",
              "created": 1_784_215_858, "context_length": 1_048_576,
              "pricing": { "prompt": "0.00000094", "completion": "0.00000474" },
              "supported_parameters": ["reasoning", "tools"] }
        ]})
    }

    #[test]
    fn openrouter_entries_become_runnable_models_newest_first() {
        let models = parse(Provider::OPENROUTER, &openrouter_body());
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            [
                "moonshotai/kimi-k3",
                "openai/gpt-4o-mini",
                "openrouter/auto"
            ]
        );
        let kimi = &models[0];
        assert_eq!(kimi.name, "Kimi K3");
        assert_eq!(kimi.context_window, 1_048_576);
        assert_eq!(kimi.efforts, ["low", "high"]);
        assert!(kimi.reasoning);
        let (input, output) = kimi.price.expect("priced");
        assert!((input - 1.89).abs() < 1e-9 && (output - 9.48).abs() < 1e-9);
        assert!(!models[1].reasoning && models[1].efforts.is_empty());
        assert_eq!(
            models[2].price, None,
            "per-request pricing is not a token price"
        );
    }

    #[test]
    fn vercel_lists_only_tool_using_language_models() {
        let body = json!({ "data": [
            { "id": "moonshotai/kimi-k3", "name": "Kimi K3", "type": "language",
              "released": 1_780_000_000, "context_window": 1_000_000,
              "tags": ["reasoning", "tool-use"],
              "pricing": { "input": "0.000003", "output": "0.000015" },
              "reasoning_options": [{ "type": "effort", "values": ["low", "high", "max"] }] },
            { "id": "spacexai/grok-4.5", "name": "Grok 4.5", "type": "language",
              "released": 1_770_000_000, "context_window": 500_000,
              "tags": ["reasoning", "tool-use"],
              "pricing": { "input": "0.000002", "output": "0.000006" } },
            { "id": "google/gemini-3-pro-image", "name": "Nano Banana Pro", "type": "language",
              "tags": ["image-generation"] },
            { "id": "openai/text-embedding-3", "name": "Embedding", "type": "embedding",
              "tags": ["tool-use"] }
        ]});
        let models = parse(Provider::VERCEL_AI_GATEWAY, &body);
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["moonshotai/kimi-k3", "spacexai/grok-4.5"]
        );
        assert_eq!(models[0].efforts, ["low", "high"]);
        assert!(models[1].reasoning && models[1].efforts.is_empty());
        assert_eq!(models[1].context_window, 500_000);
    }

    #[test]
    fn each_list_says_which_models_read_images() {
        let openrouter = json!({ "data": [
            { "id": "a/sees", "name": "Sees", "supported_parameters": ["tools"],
              "architecture": { "input_modalities": ["text", "image"] } },
            { "id": "a/blind", "name": "Blind", "supported_parameters": ["tools"],
              "architecture": { "input_modalities": ["text"] } },
            { "id": "a/unsaid", "name": "Unsaid", "supported_parameters": ["tools"] },
        ]});
        let vercel = json!({ "data": [
            { "id": "b/sees", "name": "Sees", "type": "language", "tags": ["tool-use"],
              "modalities": { "input": ["text", "image", "pdf"] } },
            { "id": "b/blind", "name": "Blind", "type": "language", "tags": ["tool-use"],
              "modalities": { "input": ["text"] } },
        ]});
        let images = |provider, body: &Value| -> Vec<(String, Option<bool>)> {
            let mut read: Vec<_> = parse(provider, body)
                .into_iter()
                .map(|model| (model.id, model.images))
                .collect();
            read.sort();
            read
        };
        assert_eq!(
            images(Provider::OPENROUTER, &openrouter),
            [
                ("a/blind".into(), Some(false)),
                ("a/sees".into(), Some(true)),
                ("a/unsaid".into(), None),
            ]
        );
        assert_eq!(
            images(Provider::VERCEL_AI_GATEWAY, &vercel),
            [
                ("b/blind".into(), Some(false)),
                ("b/sees".into(), Some(true))
            ]
        );
    }

    /// Three servers' lists, trimmed from their docs: Ollama says only the
    /// id, Fireworks flags what each model does, and LM Studio's list carries
    /// an embedding model beside the chat ones.
    #[test]
    fn an_openai_shaped_list_reads_what_each_server_says() {
        let body = json!({ "object": "list", "data": [
            { "id": "llama3.1:8b", "object": "model", "created": 1_721_260_800, "owned_by": "library" },
            { "id": "accounts/fireworks/models/llama-v3p1-70b-instruct", "object": "model",
              "created": 1_730_000_000, "supports_chat": true, "supports_tools": true,
              "supports_image_input": false, "context_length": 131_072 },
            { "id": "accounts/fireworks/models/flux-1", "object": "model", "supports_chat": false },
            { "id": "accounts/fireworks/models/old-chat", "object": "model",
              "created": 1_600_000_000, "supports_chat": true, "supports_tools": false },
            { "id": "text-embedding-nomic-embed-text-v1.5", "object": "model", "type": "embeddings" },
            { "id": "qwen2.5-vl", "object": "model", "max_model_len": 32_768,
              "capabilities": ["completion", "vision", "tools"] },
            { "id": "", "object": "model" }
        ]});
        let models = parse(Provider::CUSTOM, &body);
        let read: Vec<_> = models
            .iter()
            .map(|m| (m.id.as_str(), m.tools, m.images, m.context_window))
            .collect();
        assert_eq!(
            read,
            [
                (
                    "accounts/fireworks/models/llama-v3p1-70b-instruct",
                    Some(true),
                    Some(false),
                    131_072
                ),
                ("llama3.1:8b", None, None, 0),
                ("accounts/fireworks/models/old-chat", Some(false), None, 0),
                ("qwen2.5-vl", Some(true), Some(true), 32_768),
            ]
        );
        assert!(models.iter().all(|m| !m.reasoning && m.efforts.is_empty()));
        assert_eq!(models[1].name, "llama3.1:8b");
    }

    #[tokio::test]
    async fn a_saved_list_reads_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested/openrouter.json");
        assert!(read_cache(&path).await.is_none());
        let models = parse(Provider::OPENROUTER, &openrouter_body());
        write_cache(&path, &models).await.expect("written");
        assert_eq!(read_cache(&path).await, Some(models));
    }

    /// Both live lists still parse into a useful number of priced models.
    /// Run with `cargo test --lib both_live_lists -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "live: needs a network"]
    async fn both_live_lists_parse() {
        for provider in [Provider::OPENROUTER, Provider::VERCEL_AI_GATEWAY] {
            let endpoint = Endpoint::configured(provider, &Default::default()).expect("fixed");
            let models = fetch(&endpoint).await.expect("the list was read");
            let priced = models.iter().filter(|m| m.price.is_some()).count();
            println!(
                "{}: {} models, {priced} priced, newest {:?}",
                provider.as_str(),
                models.len(),
                models.iter().take(3).map(|m| &m.id).collect::<Vec<_>>()
            );
            assert!(
                models.len() > 50,
                "{} listed {}",
                provider.as_str(),
                models.len()
            );
            assert!(priced * 2 > models.len());
        }
    }

    #[tokio::test]
    async fn a_turn_registers_its_model_from_the_saved_list() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("openrouter.json");
        write_cache(&path, &parse(Provider::OPENROUTER, &openrouter_body()))
            .await
            .expect("written");

        let listed = ensure(Provider::OPENROUTER, "openai/gpt-4o-mini", &path)
            .await
            .expect("registered");
        assert_eq!(listed.key(), "openai/gpt-4o-mini");
        assert_eq!(listed.context_window(), 128_000);
        assert_eq!(
            listed.wire_id(Provider::OPENROUTER).expect("routes"),
            "openai/gpt-4o-mini"
        );
        assert!(
            listed.wire_id(Provider::VERCEL_AI_GATEWAY).is_err(),
            "registered for one gateway only"
        );
        assert_eq!(
            listed.spec().default_reasoning,
            super::super::ReasoningLevel::Off
        );

        let unlisted = ensure(Provider::OPENROUTER, "acme/unlisted-model", &path)
            .await
            .expect("registered");
        assert_eq!(unlisted.context_window(), FALLBACK_CONTEXT_WINDOW);

        assert!(ensure(Provider::OPENROUTER, "not a model", &path)
            .await
            .is_err());
        assert!(
            matches!(
                ensure(Provider::OPENROUTER, "moonshotai/kimi-k3:batch", &path).await,
                Err(ModelError::BatchOnly(_))
            ),
            "a batch row cannot answer a turn"
        );
        assert_eq!(
            ensure(Provider::OPENROUTER, "moonshotai/kimi-k3-fast", &path)
                .await
                .expect("known")
                .key(),
            "kimi-k3-fast"
        );
    }
}
