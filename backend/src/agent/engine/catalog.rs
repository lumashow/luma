use super::{AgentError, Engine};
use crate::agent::model::{self, remote, Endpoint, ModelId, Provider};
use crate::models::agent_threads::AgentThread;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Service {
    Claude,
    Codex,
    Antigravity,
    OpenRouter,
    /// Also where a selection saved for the removed first-party Anthropic API
    /// (`"anthropic"`) lands.
    #[serde(alias = "anthropic")]
    Vercel,
    /// The person's own OpenAI-compatible server.
    Custom,
}

impl Service {
    pub const ALL: [Self; 6] = [
        Self::Claude,
        Self::Codex,
        Self::Antigravity,
        Self::OpenRouter,
        Self::Vercel,
        Self::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
            Self::OpenRouter => "OpenRouter",
            Self::Vercel => "Vercel AI Gateway",
            Self::Custom => "Custom endpoint",
        }
    }

    pub fn engine(self) -> Engine {
        match self {
            Self::Claude => Engine::Claude,
            Self::Codex => Engine::Codex,
            Self::Antigravity => Engine::Antigravity,
            Self::OpenRouter | Self::Vercel | Self::Custom => Engine::Api,
        }
    }

    /// The provider an API service's turns go to; `None` for a CLI's.
    pub fn provider(self) -> Option<Provider> {
        match self {
            Self::OpenRouter => Some(Provider::OPENROUTER),
            Self::Vercel => Some(Provider::VERCEL_AI_GATEWAY),
            Self::Custom => Some(Provider::CUSTOM),
            Self::Claude | Self::Codex | Self::Antigravity => None,
        }
    }

    fn api(provider: Provider) -> Self {
        Self::ALL
            .into_iter()
            .find(|service| service.provider() == Some(provider))
            .expect("every provider is a service")
    }

    fn of(engine: Engine, provider: Option<&str>) -> Self {
        match engine {
            Engine::Claude => Self::Claude,
            Engine::Codex => Self::Codex,
            Engine::Antigravity => Self::Antigravity,
            Engine::Api => Self::api(
                provider
                    .and_then(Provider::parse)
                    .unwrap_or(Provider::DEFAULT),
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    pub service: Service,
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
}

impl Selection {
    pub fn from_thread(thread: &AgentThread) -> Result<Self, AgentError> {
        Ok(Self {
            service: Service::of(Engine::parse(&thread.engine)?, thread.provider.as_deref()),
            model: thread.model.clone(),
            effort: thread.effort.clone(),
        })
    }

    pub fn configured(settings: &HashMap<String, String>) -> Result<Self, AgentError> {
        if let Some(saved) = settings.get(crate::settings::key::AGENT_SELECTION) {
            let selection: Self = serde_json::from_str(saved).map_err(|error| {
                AgentError::Storage(format!("Invalid saved model selection: {error}"))
            })?;
            selection.validate()?;
            return Ok(selection);
        }
        let engine = Engine::configured(settings)?;
        let (service, model) = if engine == Engine::Api {
            let (provider, model) = model::configured(settings);
            (Service::api(provider), model)
        } else {
            (
                Service::of(engine, None),
                settings
                    .get(&format!("agent_{}_model", engine.key()))
                    .filter(|s| !s.trim().is_empty())
                    .cloned(),
            )
        };
        Ok(Self {
            service,
            model,
            effort: None,
        })
    }

    pub fn validate(&self) -> Result<(), AgentError> {
        if let Some(effort) = &self.effort {
            if effort.trim().is_empty() {
                return Err(AgentError::Invalid(format!("Unknown effort: {effort}")));
            }
            if self.service.provider().is_some() {
                self.api_reasoning()?;
            }
        }
        if let Some(provider) = self.service.provider() {
            let model = self
                .model
                .as_deref()
                .ok_or_else(|| AgentError::Invalid("Choose an API model".into()))?;
            // One the provider serves, or picked from its own list: the
            // provider checks it exists when a turn sends it.
            if ModelId::resolve(model, provider).is_none() && !provider.accepts(model) {
                return Err(AgentError::Invalid("Choose an API model".into()));
            }
        } else if self
            .model
            .as_ref()
            .is_some_and(|model| model.trim().is_empty())
        {
            return Err(AgentError::Invalid("Model cannot be empty".into()));
        }
        Ok(())
    }

    /// This selection with a model named, from `models`, the service's list:
    /// a selection that names none (a new chat, or one saved when the picker
    /// had a "Default" row) runs the list's first row, which is the user's
    /// own default where the service has one.
    #[must_use]
    pub fn resolve(self, models: &[ModelChoice]) -> Self {
        match (&self.model, models.first()) {
            (None, Some(first)) => Self {
                model: Some(first.resolved_model.clone()),
                effort: self
                    .effort
                    .as_deref()
                    .and_then(|effort| first.effort(Some(effort))),
                ..self
            },
            _ => self,
        }
    }

    pub fn api_reasoning(&self) -> Result<Option<model::ReasoningLevel>, AgentError> {
        self.effort
            .as_ref()
            .map(|effort| {
                serde_json::from_value(serde_json::json!(effort))
                    .map_err(|_| AgentError::Invalid(format!("Unsupported API effort: {effort}")))
            })
            .transpose()
    }
}

/// Every row names a concrete model: a service's
/// default is its first row, not a row of its own.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelChoice {
    pub id: String,
    pub label: String,
    /// The id a selection saves: [`Self::id`], or the model table's key for
    /// a gateway row the table also carries.
    pub resolved_model: String,
    pub effort_levels: Vec<String>,
    /// Prompt tokens the model accepts, when its list says.
    #[serde(default)]
    pub context_window: Option<u32>,
    /// USD per million input and output tokens, when its list says.
    #[serde(default)]
    pub price: Option<(f64, f64)>,
    /// Whether the model reads images, when its list says.
    #[serde(default)]
    pub images: Option<bool>,
    /// Whether the model calls tools, when its list says. A CLI's models
    /// always do.
    #[serde(default)]
    pub tools: Option<bool>,
}

/// Whether a message with images may go to `model`, the selected row of its
/// service's list: the one place this is decided. A model whose list does not
/// say, or a list not read yet, is given the images, and a provider that
/// refuses them says so in the turn's error.
#[must_use]
pub fn takes_images(model: Option<&ModelChoice>) -> bool {
    model.and_then(|model| model.images).unwrap_or(true)
}

/// Whether `model`, the selected row of its service's list, is known to call
/// no tools: the agent works through tools, so the picker says so before the
/// person writes to it. A model whose list does not say is not warned about.
#[must_use]
pub fn lacks_tools(model: Option<&ModelChoice>) -> bool {
    model.and_then(|model| model.tools) == Some(false)
}

impl ModelChoice {
    pub fn matches(&self, model: &Option<String>) -> bool {
        model
            .as_deref()
            .is_some_and(|model| model == self.id || model == self.resolved_model)
    }

    pub fn selection(&self, service: Service, previous: &Selection) -> Selection {
        Selection {
            service,
            model: Some(self.resolved_model.clone()),
            effort: self.effort(previous.effort.as_deref()),
        }
    }

    pub fn effort(&self, wanted: Option<&str>) -> Option<String> {
        let offered = |level: &str| self.effort_levels.iter().find(|l| *l == level);
        wanted
            .and_then(offered)
            .or_else(|| offered("high"))
            .or_else(|| offered("medium"))
            .or_else(|| self.effort_levels.first())
            .cloned()
    }
}

/// A CLI service's models, read from the CLI. An API service's come from its
/// provider's list ([`refresh_listed`]).
pub async fn cli_models(
    service: Service,
    cwd: &std::path::Path,
) -> Result<Vec<ModelChoice>, AgentError> {
    let models = async {
        match service {
            Service::Claude => super::claude::models(cwd).await,
            Service::Codex => super::codex::models(cwd).await,
            Service::Antigravity => super::antigravity::models(cwd).await,
            Service::OpenRouter | Service::Vercel | Service::Custom => Err(AgentError::Invalid(
                format!("{} has no CLI", service.label()),
            )),
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(15), models)
        .await
        .map_err(|_| {
            AgentError::Invalid(format!("{} model discovery timed out", service.label()))
        })?
}

/// `endpoint`'s list, read fresh and saved to `cache`. When the endpoint
/// cannot be reached, it reads the saved copy, so the picker is never empty
/// only because the network is; a turn still says the endpoint is down.
pub async fn refresh_listed(
    endpoint: &Endpoint,
    cache: &std::path::Path,
) -> Result<Vec<ModelChoice>, AgentError> {
    let provider = endpoint.provider();
    let read = tokio::time::timeout(std::time::Duration::from_secs(15), remote::fetch(endpoint))
        .await
        .unwrap_or_else(|_| {
            Err(model::ModelError::Transport {
                provider: provider.as_str(),
                detail: "the model list took too long".into(),
            })
        });
    match read {
        Ok(models) => {
            // A cache that cannot be written costs the next open its instant
            // rows, not this one its list.
            if let Err(error) = remote::write_cache(cache, &models).await {
                log::warn!(
                    "[models] could not save the {} list: {error}",
                    provider.as_str()
                );
            }
            Ok(api_choices(provider, models))
        }
        Err(error) => match remote::read_cache(cache).await {
            Some(models) => Ok(api_choices(provider, models)),
            None => Err(error.into()),
        },
    }
}

pub async fn cached_listed(
    provider: Provider,
    cache: &std::path::Path,
) -> Option<Vec<ModelChoice>> {
    remote::read_cache(cache)
        .await
        .map(|models| api_choices(provider, models))
}

/// `choices` with `default`, the provider's own model, at the top when its
/// list does not carry it: a server that keeps no list, or a model typed in
/// rather than picked.
#[must_use]
pub fn with_default(
    provider: Provider,
    mut choices: Vec<ModelChoice>,
    default: Option<String>,
) -> Vec<ModelChoice> {
    let Some(default) = default else {
        return choices;
    };
    if !choices
        .iter()
        .any(|choice| choice.matches(&Some(default.clone())))
    {
        let listed = remote::RemoteModel {
            name: ModelId::resolve(&default, provider)
                .map_or_else(|| default.clone(), |id| id.display().to_string()),
            ..remote::RemoteModel::unlisted(&default)
        };
        choices.insert(0, api_choices(provider, vec![listed]).remove(0));
    }
    choices
}

pub async fn saved_choices(cache: &std::path::Path) -> Option<Vec<ModelChoice>> {
    let bytes = tokio::fs::read(cache).await.ok()?;
    serde_json::from_slice::<Vec<ModelChoice>>(&bytes)
        .ok()
        .filter(|models| !models.is_empty())
}

/// Written beside and renamed over the old
/// copy, so a reader never sees half a file.
pub async fn save_choices(cache: &std::path::Path, models: &[ModelChoice]) -> Result<(), String> {
    let json = serde_json::to_vec(models).map_err(|error| error.to_string())?;
    if let Some(dir) = cache.parent() {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|error| error.to_string())?;
    }
    let partial = cache.with_extension("json.partial");
    tokio::fs::write(&partial, json)
        .await
        .map_err(|error| error.to_string())?;
    tokio::fs::rename(&partial, cache)
        .await
        .map_err(|error| error.to_string())
}

/// A row the model table also carries is chosen under the table's key,
/// so a thread that saved that key still finds its row.
fn api_choices(provider: Provider, listed: Vec<remote::RemoteModel>) -> Vec<ModelChoice> {
    listed
        .into_iter()
        .map(|model| {
            let key = ModelId::resolve(&model.id, provider)
                .filter(|id| id.wire_id(provider).ok() == Some(model.id.as_str()))
                .map(|id| id.key().to_string());
            ModelChoice {
                resolved_model: key.unwrap_or_else(|| model.id.clone()),
                id: model.id,
                label: model.name,
                effort_levels: model.efforts,
                context_window: (model.context_window > 0).then_some(model.context_window),
                price: model.price,
                images: model.images,
                tools: model.tools,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_pin_versions_and_clamp_effort_to_the_model() {
        let model = ModelChoice {
            id: "sonnet".into(),
            resolved_model: "claude-sonnet-5".into(),
            label: "Sonnet 5".into(),
            effort_levels: vec!["low".into(), "high".into()],
            context_window: None,
            price: None,
            images: None,
            tools: None,
        };
        let previous = Selection {
            service: Service::Claude,
            model: None,
            effort: Some("high".into()),
        };
        let chosen = model.selection(Service::Claude, &previous);
        assert_eq!(chosen.model.as_deref(), Some("claude-sonnet-5"));
        assert_eq!(chosen.effort.as_deref(), Some("high"));
        assert!(model.matches(&chosen.model));
        assert!(model.matches(&Some("sonnet".into())));
        assert!(model
            .selection(
                Service::Claude,
                &Selection {
                    effort: Some("max".into()),
                    ..previous
                }
            )
            .effort
            .as_deref()
            .is_some_and(|effort| effort == "high"));
        assert_eq!(
            ModelChoice {
                effort_levels: Vec::new(),
                ..model.clone()
            }
            .effort(Some("high")),
            None
        );
        assert_eq!(
            ModelChoice {
                effort_levels: vec!["minimal".into(), "low".into()],
                ..model.clone()
            }
            .effort(None)
            .as_deref(),
            Some("minimal")
        );
        assert!(!model.matches(&None));
    }

    #[test]
    fn an_unnamed_model_resolves_to_the_first_row() {
        let row = |id: &str, efforts: &[&str]| ModelChoice {
            id: id.into(),
            label: id.into(),
            resolved_model: id.into(),
            effort_levels: efforts.iter().map(|e| e.to_string()).collect(),
            context_window: None,
            price: None,
            images: None,
            tools: None,
        };
        let models = [row("first", &["low", "high"]), row("second", &["max"])];
        let unset = |effort: Option<&str>| Selection {
            service: Service::Claude,
            model: None,
            effort: effort.map(str::to_string),
        };
        let resolved = unset(Some("max")).resolve(&models);
        assert!(models[0].matches(&resolved.model));
        assert!(resolved
            .effort
            .as_deref()
            .is_some_and(|effort| models[0].effort_levels.iter().any(|e| e == effort)));
        assert_eq!(unset(None).resolve(&models).effort, None);
        let named = Selection {
            model: Some("second".into()),
            ..unset(Some("max"))
        };
        assert_eq!(named.clone().resolve(&models), named);
        assert_eq!(unset(None).resolve(&[]), unset(None));
    }

    #[test]
    fn selections_never_silently_route_to_a_different_service() {
        assert!(Selection {
            service: Service::OpenRouter,
            model: Some("kimi-k3-fast".into()),
            effort: None
        }
        .validate()
        .is_ok());
        assert!(Selection {
            service: Service::Vercel,
            model: None,
            effort: None
        }
        .validate()
        .is_err());
    }

    #[test]
    fn a_listed_gateway_model_is_a_valid_selection() {
        let listed = |service| Selection {
            service,
            model: Some("openai/gpt-5.6-sol".into()),
            effort: Some("high".into()),
        };
        assert!(listed(Service::OpenRouter).validate().is_ok());
        assert!(listed(Service::Vercel).validate().is_ok());
        assert!(Selection {
            service: Service::OpenRouter,
            model: Some("free text".into()),
            effort: None
        }
        .validate()
        .is_err());
    }

    #[test]
    fn a_saved_anthropic_selection_loads_on_the_default_gateway() {
        let settings = HashMap::from([(
            crate::settings::key::AGENT_SELECTION.to_string(),
            r#"{"service":"anthropic","model":"claude-opus-5","effort":null}"#.to_string(),
        )]);
        let selection = Selection::configured(&settings).expect("loads");
        assert_eq!(selection.service, Service::Vercel);
        assert_eq!(selection.model.as_deref(), Some("claude-opus-5"));
        assert_eq!(Service::of(Engine::Api, Some("anthropic")), Service::Vercel);
        assert_eq!(
            serde_json::to_string(&Service::Vercel).unwrap(),
            r#""vercel""#
        );
    }

    #[test]
    fn gateway_rows_are_only_what_the_gateway_lists() {
        let listed = remote::parse(
            Provider::OPENROUTER,
            &serde_json::json!({ "data": [
                { "id": "moonshotai/kimi-k3-fast", "name": "MoonshotAI: Kimi K3 Fast",
                  "created": 2, "context_length": 256_000,
                  "pricing": { "prompt": "0.0000045", "completion": "0.00002" },
                  "supported_parameters": ["tools", "reasoning"],
                  "reasoning": { "supported_efforts": ["low", "high", "max"] } },
                { "id": "openai/gpt-5.6-sol", "name": "OpenAI: GPT-5.6 Sol", "created": 3,
                  "context_length": 400_000,
                  "pricing": { "prompt": "0.000001", "completion": "0.000005" },
                  "supported_parameters": ["tools"] }
            ]}),
        );
        let choices = api_choices(Provider::OPENROUTER, listed);
        let ids: Vec<_> = choices.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["openai/gpt-5.6-sol", "moonshotai/kimi-k3-fast"]);
        let kimi = &choices[1];
        assert_eq!(kimi.label, "Kimi K3 Fast");
        assert_eq!(kimi.effort_levels, ["low", "high"]);
        assert!(kimi.matches(&Some("kimi-k3-fast".into())));
        let previous = Selection {
            service: Service::OpenRouter,
            model: None,
            effort: None,
        };
        assert_eq!(
            kimi.selection(Service::OpenRouter, &previous)
                .model
                .as_deref(),
            Some("kimi-k3-fast")
        );
        let sol = &choices[0];
        assert_eq!(sol.label, "GPT-5.6 Sol");
        assert_eq!(sol.context_window, Some(400_000));
        assert_eq!(
            sol.selection(Service::OpenRouter, &previous)
                .model
                .as_deref(),
            Some("openai/gpt-5.6-sol")
        );
        assert!(api_choices(Provider::VERCEL_AI_GATEWAY, Vec::new()).is_empty());
    }

    #[tokio::test]
    #[ignore = "requires installed Codex and Claude CLIs; makes no inference requests"]
    async fn installed_cli_catalogs_are_discoverable_without_starting_a_turn() {
        let cwd = tempfile::tempdir().unwrap();
        for service in [Service::Claude, Service::Codex] {
            let models = cli_models(service, cwd.path()).await.unwrap();
            assert!(!models.is_empty());
            assert!(models.iter().all(|model| !model.label.is_empty()));
            assert!(models.iter().any(|model| !model.effort_levels.is_empty()));
            for model in &models {
                eprintln!(
                    "{}: {} {:?} {:?} {:?}",
                    service.label(),
                    model.label,
                    model.resolved_model,
                    model.effort_levels,
                    model.context_window
                );
            }
        }
    }
}
