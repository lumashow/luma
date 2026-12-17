//! Test connection: whether a person's endpoint answers, what it lists, and
//! whether the model streams and calls a tool. The probe is one real request
//! through the same transport a turn uses, so what it reports is what a turn
//! will meet.
//!
//! [`step`] is the settings page's half: which test is out, and which answer
//! still describes the endpoint as it is now configured.

use std::time::Duration;

use futures_util::StreamExt;
use serde_json::json;

use super::remote::{self, RemoteModel};
use super::{
    CacheRetention, ContentBlock, Endpoint, ModelError, ModelEvent, ModelMessage, ModelRequest,
    ModelRole, ReasoningLevel, ToolSpec,
};

/// A model list is small; a server that takes longer is not one to chat with.
const LIST_TIMEOUT: Duration = Duration::from_secs(15);
/// A local server loads the model on its first request, which can take a
/// while on a laptop.
const REPLY_TIMEOUT: Duration = Duration::from_secs(120);
const PING: &str = "ping";

#[derive(Clone, Debug, PartialEq)]
pub enum Report {
    /// Nothing answered at the address.
    Unreachable { reason: String },
    /// It answered, and refused: the key, the model, the request.
    Failed { reason: String },
    /// It answered and streamed. `models` is `None` when it keeps no list.
    Ready {
        models: Option<Vec<RemoteModel>>,
        tools: Tools,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tools {
    /// No model was named to ask.
    Unchecked,
    /// The model called the tool it was offered.
    Called,
    /// It answered in words instead: it may not call tools reliably.
    Ignored,
    /// The server refused tools for this model, in its own words.
    Refused(String),
}

/// How a report reads at a glance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Good,
    Warn,
    Bad,
}

impl Report {
    /// One line for the person who pressed Test, and how it reads.
    #[must_use]
    pub fn summary(&self, chosen: Option<&str>) -> (Tone, String) {
        let model = chosen.unwrap_or("The model");
        match self {
            Report::Unreachable { reason } | Report::Failed { reason } => {
                (Tone::Bad, reason.clone())
            }
            Report::Ready { models, tools } => {
                let listed = match models {
                    Some(models) if models.len() == 1 => "1 model".to_string(),
                    Some(models) => format!("{} models", models.len()),
                    None => "no model list".to_string(),
                };
                match tools {
                    Tools::Called => (
                        Tone::Good,
                        format!("Connected · {listed} · {model} streams and calls tools"),
                    ),
                    Tools::Unchecked => (
                        Tone::Good,
                        match chosen {
                            Some(model) => format!(
                                "Connected · {listed}. Test again to check {model} calls tools."
                            ),
                            None => format!(
                                "Connected · {listed}. Choose a model to check it calls tools."
                            ),
                        },
                    ),
                    Tools::Ignored => (
                        Tone::Warn,
                        format!(
                            "Connected, but {model} answered without calling the tool it was offered. The agent works through tools, so it may not get far."
                        ),
                    ),
                    Tools::Refused(said) => (
                        Tone::Bad,
                        format!(
                            "{model} can't use tools, which the agent needs. Choose a model that supports tool calling. ({said})"
                        ),
                    ),
                }
            }
        }
    }
}

/// Ask `endpoint` for its list, then, when `model` names one, stream one
/// request that offers it a tool.
pub async fn probe(endpoint: &Endpoint, model: Option<&str>) -> Report {
    let listed = match tokio::time::timeout(LIST_TIMEOUT, remote::fetch(endpoint)).await {
        Ok(Ok(models)) => Some(models),
        Ok(Err(error @ ModelError::Transport { .. })) => {
            return Report::Unreachable {
                reason: error.reason(),
            }
        }
        Ok(Err(
            error @ ModelError::Status {
                status: 401 | 403, ..
            },
        )) => {
            return Report::Failed {
                reason: error.reason(),
            }
        }
        // A server that keeps no list can still serve a model named to it.
        Ok(Err(error)) => {
            log::info!("[connection] no model list: {error}");
            None
        }
        Err(_) => {
            return Report::Unreachable {
                reason: format!(
                    "{} didn't answer within {} seconds.",
                    endpoint.base_url(),
                    LIST_TIMEOUT.as_secs()
                ),
            }
        }
    };
    let Some(model) = model else {
        return Report::Ready {
            models: listed,
            tools: Tools::Unchecked,
        };
    };
    match tokio::time::timeout(
        REPLY_TIMEOUT,
        call_a_tool(endpoint, model, listed.as_deref()),
    )
    .await
    {
        Ok(Ok(tools)) => Report::Ready {
            models: listed,
            tools,
        },
        Ok(Err(error @ ModelError::Transport { .. })) => Report::Unreachable {
            reason: error.reason(),
        },
        Ok(Err(error)) => match refuses_tools(&error) {
            Some(said) => Report::Ready {
                models: listed,
                tools: Tools::Refused(said),
            },
            None => Report::Failed {
                reason: error.reason(),
            },
        },
        Err(_) => Report::Failed {
            reason: format!(
                "{model} didn't answer within {} seconds.",
                REPLY_TIMEOUT.as_secs()
            ),
        },
    }
}

async fn call_a_tool(
    endpoint: &Endpoint,
    model: &str,
    listed: Option<&[RemoteModel]>,
) -> Result<Tools, ModelError> {
    let provider = endpoint.provider();
    let described = listed
        .and_then(|models| models.iter().find(|listed| listed.id == model))
        .cloned()
        .unwrap_or_else(|| RemoteModel::unlisted(model));
    let id = super::register(provider, &described)?;
    let mut stream = endpoint.client()?.stream(ModelRequest {
        model: id,
        system: vec!["You are checking a connection. Use the tool you are given.".into()],
        messages: vec![ModelMessage {
            role: ModelRole::User,
            content: vec![ContentBlock::Text(format!("Call the {PING} tool once."))],
        }],
        tools: vec![ToolSpec {
            name: PING.into(),
            description: "Answers pong. Call it to show you can use tools.".into(),
            schema: json!({ "type": "object", "properties": {} }),
        }],
        reasoning: ReasoningLevel::Off,
        max_tokens: 1024,
        cache_retention: CacheRetention::None,
    });
    while let Some(event) = stream.next().await {
        if let ModelEvent::ToolCallStarted { .. } = event? {
            return Ok(Tools::Called);
        }
    }
    Ok(Tools::Ignored)
}

/// A refusal that is about tools, in the server's words: Ollama's "does not
/// support tools", vLLM's "tool_choice ... requires --enable-auto-tool-choice".
fn refuses_tools(error: &ModelError) -> Option<String> {
    let ModelError::Status { status, .. } = error else {
        return None;
    };
    let reason = error.reason();
    ((400..500).contains(status) && reason.to_lowercase().contains("tool")).then(|| {
        reason
            .split_once(": ")
            .map_or(reason.as_str(), |(_, said)| said)
            .to_string()
    })
}

/// The settings page's test: one out at a time, and an answer kept only while
/// it is about the endpoint as configured.
#[derive(Debug, Default)]
pub struct Connection {
    /// Every test started, so a late answer can be told from the current one.
    started: u64,
    phase: Phase,
}

#[derive(Debug, Default, PartialEq)]
pub enum Phase {
    /// Nothing tested since the address, key or model last changed.
    #[default]
    Untested,
    Testing {
        attempt: u64,
    },
    Tested(Report),
}

#[derive(Debug)]
pub enum Event {
    /// The address or key changed: an answer about the old ones no longer
    /// holds.
    Edited,
    /// Another model was chosen: the server and its list still hold, the
    /// verdict on tools was about the old model.
    ModelChosen,
    /// Test connection was pressed.
    Test,
    Answered {
        attempt: u64,
        report: Report,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    /// Run [`probe`], and feed its report back as [`Event::Answered`].
    Probe { attempt: u64 },
}

impl Connection {
    #[must_use]
    pub fn phase(&self) -> &Phase {
        &self.phase
    }
}

pub fn step(state: &mut Connection, event: Event) -> Vec<Effect> {
    match event {
        Event::Edited => {
            state.phase = Phase::Untested;
            Vec::new()
        }
        Event::ModelChosen => {
            match &mut state.phase {
                Phase::Tested(Report::Ready { tools, .. }) => *tools = Tools::Unchecked,
                phase => *phase = Phase::Untested,
            }
            Vec::new()
        }
        Event::Test => {
            if matches!(state.phase, Phase::Testing { .. }) {
                return Vec::new();
            }
            state.started += 1;
            let attempt = state.started;
            state.phase = Phase::Testing { attempt };
            vec![Effect::Probe { attempt }]
        }
        Event::Answered { attempt, report } => {
            if state.phase == (Phase::Testing { attempt }) {
                state.phase = Phase::Tested(report);
            }
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake_server::{FakeServer, Reply};
    use super::super::Provider;
    use super::*;
    use serde_json::Value;

    fn ready() -> Report {
        Report::Ready {
            models: None,
            tools: Tools::Called,
        }
    }

    #[test]
    fn one_test_runs_at_a_time_and_its_answer_lands() {
        let mut connection = Connection::default();
        let effects = step(&mut connection, Event::Test);
        let [Effect::Probe { attempt }] = effects[..] else {
            panic!("{effects:?}");
        };
        assert!(
            step(&mut connection, Event::Test).is_empty(),
            "a second press while one is out starts nothing"
        );
        step(
            &mut connection,
            Event::Answered {
                attempt,
                report: ready(),
            },
        );
        assert_eq!(connection.phase(), &Phase::Tested(ready()));
        assert_eq!(
            step(&mut connection, Event::Test).len(),
            1,
            "a tested endpoint can be tested again"
        );
    }

    #[test]
    fn an_answer_about_an_endpoint_since_edited_is_dropped() {
        let mut connection = Connection::default();
        let first = step(&mut connection, Event::Test);
        let [Effect::Probe { attempt: stale }] = first[..] else {
            panic!("{first:?}");
        };
        step(&mut connection, Event::Edited);
        assert_eq!(connection.phase(), &Phase::Untested);
        step(
            &mut connection,
            Event::Answered {
                attempt: stale,
                report: ready(),
            },
        );
        assert_eq!(
            connection.phase(),
            &Phase::Untested,
            "the answer was about the old address"
        );

        let second = step(&mut connection, Event::Test);
        let [Effect::Probe { attempt }] = second[..] else {
            panic!("{second:?}");
        };
        assert_ne!(attempt, stale);
        step(
            &mut connection,
            Event::Answered {
                attempt: stale,
                report: Report::Failed {
                    reason: "late".into(),
                },
            },
        );
        assert_eq!(connection.phase(), &Phase::Testing { attempt });
        step(&mut connection, Event::Edited);
        step(&mut connection, Event::Test);
        assert!(
            matches!(connection.phase(), Phase::Testing { .. }),
            "editing frees the button"
        );
    }

    #[test]
    fn choosing_a_model_keeps_the_list_and_forgets_the_tools_verdict() {
        let listed = Report::Ready {
            models: Some(Vec::new()),
            tools: Tools::Refused("no tools".into()),
        };
        let mut connection = Connection::default();
        let effects = step(&mut connection, Event::Test);
        let [Effect::Probe { attempt }] = effects[..] else {
            panic!("{effects:?}");
        };
        step(
            &mut connection,
            Event::Answered {
                attempt,
                report: listed,
            },
        );
        step(&mut connection, Event::ModelChosen);
        assert_eq!(
            connection.phase(),
            &Phase::Tested(Report::Ready {
                models: Some(Vec::new()),
                tools: Tools::Unchecked,
            })
        );

        step(&mut connection, Event::Test);
        step(&mut connection, Event::ModelChosen);
        assert_eq!(
            connection.phase(),
            &Phase::Untested,
            "an answer in flight was about the old model"
        );
    }

    fn models() -> Reply {
        Reply::Json(
            200,
            json!({ "object": "list", "data": [
                { "id": "llama3.1:8b", "object": "model" },
                { "id": "gemma:2b", "object": "model" }
            ]}),
        )
    }

    fn calls_ping() -> Reply {
        Reply::Sse(vec![
            json!({ "choices": [{ "index": 0, "delta": { "role": "assistant", "tool_calls": [
                { "index": 0, "id": "call_1", "type": "function",
                  "function": { "name": "ping", "arguments": "{}" } }
            ]}}]}),
            json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }]}),
        ])
    }

    fn says(text: &str) -> Reply {
        Reply::Sse(vec![
            json!({ "choices": [{ "index": 0, "delta": { "content": text } }]}),
            json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }]}),
        ])
    }

    fn endpoint(server: &FakeServer, key: Option<&str>) -> Endpoint {
        Endpoint::new(Provider::CUSTOM, server.url(), key.map(str::to_string))
    }

    #[tokio::test]
    async fn a_model_that_calls_the_tool_is_ready() {
        let server = FakeServer::start(|request| match request.path.as_str() {
            "/v1/models" => models(),
            _ => calls_ping(),
        })
        .await;
        let report = probe(&endpoint(&server, None), Some("llama3.1:8b")).await;
        let Report::Ready {
            models: Some(models),
            tools: Tools::Called,
        } = &report
        else {
            panic!("{report:?}");
        };
        assert_eq!(models.len(), 2);
        assert_eq!(report.summary(Some("llama3.1:8b")).0, Tone::Good);

        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert!(
            requests.iter().all(|r| r.header("authorization").is_none()),
            "no key, no Authorization header"
        );
        let body: Value = serde_json::from_str(&requests[1].body).expect("json");
        assert_eq!(requests[1].path, "/v1/chat/completions");
        assert_eq!(body["model"], "llama3.1:8b");
        assert_eq!(body["stream"], true);
        assert_eq!(body["tools"][0]["function"]["name"], "ping");
        assert!(body.get("reasoning").is_none(), "{body}");
    }

    #[tokio::test]
    async fn a_key_is_sent_as_a_bearer_token() {
        let server = FakeServer::start(|_| models()).await;
        let report = probe(&endpoint(&server, Some("fw-secret")), None).await;
        assert!(matches!(
            report,
            Report::Ready {
                tools: Tools::Unchecked,
                ..
            }
        ));
        assert_eq!(
            server.requests()[0].header("authorization"),
            Some("Bearer fw-secret")
        );
    }

    #[tokio::test]
    async fn a_model_without_tool_calling_is_named_before_any_chat() {
        let server = FakeServer::start(|request| match request.path.as_str() {
            "/v1/models" => models(),
            _ => Reply::Json(
                400,
                json!({ "error": { "message": "registry.ollama.ai/library/gemma:2b does not support tools",
                                   "type": "api_error" } }),
            ),
        })
        .await;
        let report = probe(&endpoint(&server, None), Some("gemma:2b")).await;
        let Report::Ready {
            tools: Tools::Refused(said),
            ..
        } = &report
        else {
            panic!("{report:?}");
        };
        assert!(said.contains("does not support tools"), "{said}");
        let (tone, line) = report.summary(Some("gemma:2b"));
        assert_eq!(tone, Tone::Bad);
        assert!(line.starts_with("gemma:2b can't use tools"), "{line}");
    }

    #[tokio::test]
    async fn a_model_that_answers_in_words_is_a_warning() {
        let server = FakeServer::start(|request| match request.path.as_str() {
            "/v1/models" => Reply::Json(404, json!({ "error": "not found" })),
            _ => says("pong"),
        })
        .await;
        let report = probe(&endpoint(&server, None), Some("tiny")).await;
        assert_eq!(
            report,
            Report::Ready {
                models: None,
                tools: Tools::Ignored
            },
            "a server without a list still serves the model named to it"
        );
        assert_eq!(report.summary(Some("tiny")).0, Tone::Warn);
    }

    #[tokio::test]
    async fn a_rejected_key_fails_before_any_model_is_asked() {
        let server = FakeServer::start(|_| {
            Reply::Json(401, json!({ "error": { "message": "invalid api key" } }))
        })
        .await;
        let report = probe(&endpoint(&server, Some("wrong")), Some("llama3.1:8b")).await;
        let Report::Failed { reason } = &report else {
            panic!("{report:?}");
        };
        assert!(reason.contains("rejected the API key"), "{reason}");
        assert_eq!(server.requests().len(), 1);
    }

    #[tokio::test]
    async fn nothing_listening_reads_as_unreachable() {
        let address = FakeServer::closed_address().await;
        let report = probe(
            &Endpoint::new(Provider::CUSTOM, format!("http://{address}/v1"), None),
            Some("llama3.1:8b"),
        )
        .await;
        let Report::Unreachable { reason } = &report else {
            panic!("{report:?}");
        };
        assert!(
            reason.starts_with(&format!(
                "Couldn't reach Custom endpoint: nothing answered at {address}"
            )),
            "{reason}"
        );
    }
}
