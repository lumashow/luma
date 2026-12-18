use std::sync::Arc;

use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tempfile::TempDir;

use super::model::{ModelEvent, StopReason, Usage};
use super::tools::{Tool, ToolContext, ToolRegistry};
use super::*;
use crate::agent::model::scripted::ScriptedModel;
use crate::test_support::TEST_OWNER;

/// A tool that never leaves the process, so the loop can be exercised without
/// a Python kernel.
struct EchoTool;

#[async_trait]
impl Tool for EchoTool {
    fn name(&self) -> &'static str {
        "echo"
    }

    fn description(&self) -> std::borrow::Cow<'static, str> {
        "Echo the arguments back.".into()
    }

    fn schema(&self) -> Value {
        json!({ "type": "object", "properties": { "value": { "type": "string" } } })
    }

    async fn call(&self, _ctx: &ToolContext<'_>, args: Value) -> Result<Value, String> {
        Ok(json!({ "echoed": args }))
    }
}

struct Fixture {
    _dir: TempDir,
    services: crate::dispatch::SharedServices,
    thread_id: String,
}

impl Fixture {
    fn pool(&self) -> &SqlitePool {
        &self.services.db().0
    }
}

async fn fixture() -> Fixture {
    fixture_with(|_| ()).await
}

async fn fixture_with(adjust: impl FnOnce(&mut crate::dispatch::AppServices)) -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut services =
        crate::test_support::signed_in(dir.path(), dir.path().join("fixtures")).await;
    adjust(&mut services);
    let services = services.into_shared();

    sqlx::query(
        "INSERT INTO venues (id, uid, name) VALUES ('venue-1', ?1, 'Venue');
         INSERT INTO tracks (id, uid, track_hash, title, file_path)
         VALUES ('track-1', ?1, 'hash-1', 'Track', '/tmp/track.wav');
         INSERT INTO scores (id, uid, track_id, venue_id, name)
         VALUES ('score-1', ?1, 'track-1', 'venue-1', 'Score');",
    )
    .bind(TEST_OWNER)
    .execute(&services.db().0)
    .await
    .expect("subject rows");
    crate::database::local::settings::update_setting(
        &services.db().0,
        crate::settings::key::AGENT_ENGINE,
        "api",
    )
    .await
    .expect("engine");

    // Pinned to the score, as an MCP session's thread is, so a prompt that
    // names nothing is still about it.
    let thread = crate::database::local::agent_threads::create_thread(
        &services.db().0,
        crate::models::agent_threads::CreateAgentThreadInput {
            request_id: uuid::Uuid::new_v4().to_string(),
            agent_kind: "track_copilot".into(),
            subject_kind: Some("track".into()),
            subject_id: Some("track-1".into()),
            venue_id: Some("venue-1".into()),
            score_id: Some("score-1".into()),
            ..Default::default()
        },
        TEST_OWNER,
    )
    .await
    .expect("thread");

    Fixture {
        _dir: dir,
        services,
        thread_id: thread.id,
    }
}

fn agent(fixture: &Fixture, steps: Vec<Vec<ModelEvent>>) -> AgentService {
    AgentService::new(fixture.services.clone())
        .with_model(Arc::new(ScriptedModel::new(steps)))
        .with_tools(ToolRegistry::new(vec![Arc::new(EchoTool)]))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Probe {
    thread_id: String,
    draft_id: Option<String>,
    live_clips: usize,
}

struct ProbeTool(Arc<std::sync::Mutex<Vec<Probe>>>);

#[async_trait]
impl Tool for ProbeTool {
    fn name(&self) -> &'static str {
        "probe"
    }

    fn description(&self) -> std::borrow::Cow<'static, str> {
        "Record where this call is running.".into()
    }

    fn schema(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn call(&self, ctx: &ToolContext<'_>, _args: Value) -> Result<Value, String> {
        let services = ctx.services();
        let mut connection = services
            .db()
            .0
            .acquire()
            .await
            .map_err(|error| error.to_string())?;
        let live =
            crate::database::local::scores::rows::load_score(&mut connection, "score-1").await?;
        let probe = Probe {
            thread_id: ctx.thread_id.to_string(),
            draft_id: ctx.draft_id.map(ToString::to_string),
            live_clips: live.clips.len(),
        };
        self.0.lock().expect("poisoned").push(probe.clone());
        Ok(json!({ "threadId": probe.thread_id }))
    }
}

fn delegating_agent(
    fixture: &Fixture,
    steps: Vec<Vec<ModelEvent>>,
    probes: &Arc<std::sync::Mutex<Vec<Probe>>>,
) -> AgentService {
    AgentService::new(fixture.services.clone())
        .with_model(Arc::new(ScriptedModel::new(steps)))
        .with_tools(ToolRegistry::new(vec![
            Arc::new(ProbeTool(Arc::clone(probes))),
            Arc::new(super::tools::subagent::SubagentTool),
        ]))
}

fn call_step(id: &str, name: &str, arguments: &str) -> Vec<ModelEvent> {
    vec![
        ModelEvent::ToolCallStarted {
            id: id.into(),
            name: name.into(),
        },
        ModelEvent::ToolCallArgsDelta {
            id: id.into(),
            json: arguments.into(),
        },
        ModelEvent::ToolCallEnded { id: id.into() },
        ModelEvent::StepEnded {
            stop_reason: StopReason::ToolUse,
            usage: Usage::default(),
        },
    ]
}

fn reply_step(text: &str) -> Vec<ModelEvent> {
    vec![
        ModelEvent::TextDelta(text.into()),
        ModelEvent::StepEnded {
            stop_reason: StopReason::EndTurn,
            usage: Usage::default(),
        },
    ]
}

fn delegate_step(id: &str, description: &str, task: &str) -> Vec<ModelEvent> {
    call_step(
        id,
        "subagent",
        &serde_json::to_string(&json!({ "description": description, "task": task }))
            .expect("arguments"),
    )
}

async fn children_of(pool: &SqlitePool, thread_id: &str) -> Vec<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT id FROM agent_threads WHERE parent_thread_id = ? ORDER BY created_at, id",
    )
    .bind(thread_id)
    .fetch_all(pool)
    .await
    .expect("children")
}

async fn open_drafts(pool: &SqlitePool, thread_id: &str) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM drafts WHERE thread_id = ?")
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .expect("drafts")
}

fn subagent_snapshots(events: &[TurnEvent]) -> Vec<super::subagent::SubagentSnapshot> {
    events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::Subagent { snapshot } => {
                Some(serde_json::from_value(snapshot.clone()).expect("snapshot"))
            }
            _ => None,
        })
        .collect()
}

async fn live_clips(fixture: &Fixture) -> usize {
    let mut connection = fixture.pool().acquire().await.expect("connection");
    crate::database::local::scores::rows::load_score(&mut connection, "score-1")
        .await
        .expect("live score")
        .clips
        .len()
}

#[tokio::test]
async fn a_subagent_runs_on_its_own_thread_and_merges_into_the_parent() {
    let fixture = fixture().await;
    let probes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let service = delegating_agent(
        &fixture,
        vec![
            delegate_step(
                "call_1",
                "Fitting the ramp",
                "Fit the ramp and report back.",
            ),
            call_step("call_2", "probe", "{}"),
            reply_step("fitted the ramp"),
            reply_step("delegated"),
        ],
        &probes,
    );
    let before = live_clips(&fixture).await;

    let mut stream = service.turn(&fixture.thread_id, "delegate it".to_string().into());
    let events = drain(&mut stream).await;
    assert_eq!(
        events.last(),
        Some(&TurnEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        "the delegating turn did not complete: {events:#?}"
    );

    let [child_id] = children_of(fixture.pool(), &fixture.thread_id)
        .await
        .try_into()
        .expect("exactly one child thread");
    let child =
        crate::database::local::agent_threads::get_thread(fixture.pool(), &child_id, TEST_OWNER)
            .await
            .expect("child thread");
    assert_eq!(child.thread.parent_call_id.as_deref(), Some("call_1"));
    assert_eq!(child.thread.agent_kind, "track_copilot");
    assert_eq!(child.thread.score_id.as_deref(), Some("score-1"));
    let child_transcript = Transcript::from_rows(&child.messages).expect("child transcript");
    assert_eq!(child_transcript.messages[0].role, Role::User);
    assert!(child_transcript
        .messages
        .iter()
        .any(|message| message.text().contains("fitted the ramp")));
    assert!(child.thread.actor.is_some(), "the child turn set no actor");

    let probes = probes.lock().expect("poisoned").clone();
    let [probe] = probes.as_slice() else {
        panic!("expected exactly one probe: {probes:#?}");
    };
    assert_eq!(probe.thread_id, child_id);
    assert!(
        probe.draft_id.is_some(),
        "a subagent's tools must address its draft"
    );
    assert_eq!(
        probe.live_clips, before,
        "the live score moved before the merge"
    );

    assert_eq!(live_clips(&fixture).await, before);
    assert_eq!(open_drafts(fixture.pool(), &child_id).await, 0);

    let rows = crate::database::local::agent_threads::list_messages(
        fixture.pool(),
        &fixture.thread_id,
        TEST_OWNER,
    )
    .await
    .expect("messages");
    let transcript = Transcript::from_rows(&rows).expect("transcript");
    let tool = transcript
        .messages
        .iter()
        .flat_map(|message| &message.parts)
        .find_map(|part| match part {
            AgentChatPart::Tool(tool) if tool.tool_name() == "subagent" => Some(tool),
            _ => None,
        })
        .expect("a subagent chip");
    let output = tool.output.clone().expect("subagent output");
    assert_eq!(output["childThreadId"], json!(child_id));
    assert_eq!(output["outcome"]["status"], json!("merged"));
    assert_eq!(output["text"], json!("fitted the ramp"));

    let snapshots = subagent_snapshots(&events);
    assert!(snapshots
        .iter()
        .all(|snapshot| snapshot.child_thread_id == child_id && snapshot.call_id == "call_1"));
    assert_eq!(
        snapshots.first().map(|snapshot| snapshot.phase),
        Some(super::subagent::SubagentPhase::Running)
    );
    assert_eq!(
        snapshots.last().map(|snapshot| snapshot.phase),
        Some(super::subagent::SubagentPhase::Completed)
    );
    assert!(
        !serde_json::to_string(&rows)
            .unwrap()
            .contains("subagentSnapshot"),
        "live snapshots must not be persisted"
    );

    let mut live = Transcript::default();
    for event in &events {
        if let TurnEvent::Child { thread_id, event } = event {
            assert_eq!(thread_id, &child_id);
            super::transcript::apply(&mut live, event);
        }
    }
    assert_eq!(
        live.messages
            .iter()
            .map(|message| (message.role, message.text()))
            .collect::<Vec<_>>(),
        child_transcript
            .messages
            .iter()
            .map(|message| (message.role, message.text()))
            .collect::<Vec<_>>(),
        "the live child turn and its persisted rows disagree"
    );
}

#[tokio::test]
async fn the_last_used_chat_is_never_a_subagent_thread() {
    let fixture = fixture().await;
    let pool = fixture.pool();
    let parent =
        crate::database::local::agent_threads::get_thread_row(pool, &fixture.thread_id, TEST_OWNER)
            .await
            .expect("parent");
    let child = crate::database::local::agent_threads::create_thread(
        pool,
        crate::models::agent_threads::CreateAgentThreadInput {
            parent_thread_id: Some(parent.id.clone()),
            parent_call_id: Some("call_1".into()),
            agent_kind: parent.agent_kind.clone(),
            subject_kind: parent.subject_kind.clone(),
            subject_id: parent.subject_id.clone(),
            venue_id: parent.venue_id.clone(),
            score_id: parent.score_id.clone(),
            ..Default::default()
        },
        TEST_OWNER,
    )
    .await
    .expect("child");
    crate::database::local::agent_threads::stamp_updated_at(
        pool,
        &child.id,
        "2999-01-01T00:00:00Z",
    )
    .await;

    let agent = AgentService::new(fixture.services.clone());
    assert_eq!(
        agent.resolve_thread().await.expect("resolve").thread.id,
        parent.id
    );
    assert!(agent
        .history()
        .await
        .expect("history")
        .entries()
        .iter()
        .all(|entry| entry.thread.id != child.id));
}

#[tokio::test]
async fn a_nested_subagent_merges_into_its_parent_and_a_grandchild_is_refused() {
    let fixture = fixture().await;
    let probes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let service = delegating_agent(
        &fixture,
        vec![
            delegate_step("call_1", "Fitting the ramp", "Delegate again."),
            delegate_step("call_2", "Measuring the ramp", "Delegate once more."),
            delegate_step("call_3", "Going deeper", "Delegate a fourth time."),
            call_step("call_4", "probe", "{}"),
            reply_step("measured it"),
            reply_step("fitted it"),
            reply_step("delegated"),
        ],
        &probes,
    );
    let before = live_clips(&fixture).await;

    let mut stream = service.turn(&fixture.thread_id, "delegate it".to_string().into());
    let events = drain(&mut stream).await;
    assert_eq!(
        events.last(),
        Some(&TurnEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        "the nested turn did not complete: {events:#?}"
    );

    let [child_id] = children_of(fixture.pool(), &fixture.thread_id)
        .await
        .try_into()
        .expect("one child");
    let [grandchild_id] = children_of(fixture.pool(), &child_id)
        .await
        .try_into()
        .expect("one grandchild");
    assert!(
        children_of(fixture.pool(), &grandchild_id).await.is_empty(),
        "the depth limit let a fourth generation through"
    );

    let grandchild = crate::database::local::agent_threads::get_thread(
        fixture.pool(),
        &grandchild_id,
        TEST_OWNER,
    )
    .await
    .expect("grandchild");
    let refusal = Transcript::from_rows(&grandchild.messages)
        .expect("grandchild transcript")
        .messages
        .iter()
        .flat_map(|message| message.parts.clone())
        .find_map(|part| match part {
            AgentChatPart::Tool(tool) if tool.tool_name() == "subagent" => tool.error_text,
            _ => None,
        })
        .expect("a refused subagent call");
    assert!(refusal.contains("nested"), "{refusal}");

    assert_eq!(open_drafts(fixture.pool(), &child_id).await, 0);
    assert_eq!(open_drafts(fixture.pool(), &grandchild_id).await, 0);
    assert_eq!(live_clips(&fixture).await, before);
    let probes = probes.lock().expect("poisoned").clone();
    let [probe] = probes.as_slice() else {
        panic!("expected one probe: {probes:#?}");
    };
    assert_eq!(probe.thread_id, grandchild_id);
    assert_eq!(probe.live_clips, before);

    let child =
        crate::database::local::agent_threads::get_thread(fixture.pool(), &child_id, TEST_OWNER)
            .await
            .expect("child thread");
    let nested = Transcript::from_rows(&child.messages)
        .expect("child transcript")
        .messages
        .iter()
        .flat_map(|message| message.parts.clone())
        .find_map(|part| match part {
            AgentChatPart::Tool(tool) if tool.tool_name() == "subagent" => tool.output,
            _ => None,
        })
        .expect("the nested subagent chip");
    assert_eq!(nested["childThreadId"], json!(grandchild_id));
    assert_eq!(nested["outcome"]["status"], json!("merged"));
}

/// The Vercel AI Gateway's client, with the key its environment variable
/// holds.
fn live_gateway() -> Arc<dyn super::model::ModelClient> {
    let provider = super::model::Provider::VERCEL_AI_GATEWAY;
    super::model::Endpoint::configured(provider, &Default::default())
        .and_then(|endpoint| endpoint.client())
        .unwrap_or_else(|_| {
            panic!(
                "no gateway credential: set {} to smoke-test",
                provider.spec().key_env
            )
        })
}

/// A real model reading a real tool description, delegating, and reading the
/// child's answer back. What the scripted tests cannot reach: whether the
/// description makes the tool *usable*, and whether a provider tolerates a
/// tool call that takes a whole turn to return.
///
/// Ignored by default — it costs tokens and needs a network. Run with
/// `cargo test --lib a_live_subagent -- --ignored --nocapture`, with
/// `LUMA_AI_GATEWAY_API_KEY` set.
#[tokio::test]
#[ignore = "live: needs LUMA_AI_GATEWAY_API_KEY and a network"]
async fn a_live_subagent_answers_its_parent() {
    let fixture = fixture().await;
    let probes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let service = AgentService::new(fixture.services.clone())
        .with_model(live_gateway())
        .with_tools(ToolRegistry::new(vec![
            Arc::new(ProbeTool(Arc::clone(&probes))),
            Arc::new(super::tools::subagent::SubagentTool),
        ]));

    let mut stream = service.turn(
        &fixture.thread_id,
        "Delegate to a subagent: ask it to reply with exactly the word GERANIUM          and nothing else. Then tell me the word it replied with."
            .to_string()
            .into(),
    );
    let events = drain(&mut stream).await;
    assert_eq!(
        events.last(),
        Some(&TurnEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        "the live delegation did not complete: {events:#?}"
    );

    let [child_id] = children_of(fixture.pool(), &fixture.thread_id)
        .await
        .try_into()
        .expect("the model never delegated");
    println!("--- child thread {child_id} ---");
    let rows = crate::database::local::agent_threads::list_messages(
        fixture.pool(),
        &fixture.thread_id,
        TEST_OWNER,
    )
    .await
    .expect("messages");
    let reply = Transcript::from_rows(&rows)
        .expect("transcript")
        .messages
        .iter()
        .map(AgentChatMessage::text)
        .collect::<Vec<_>>()
        .join("\n");
    println!("{reply}");
    assert!(
        reply.contains("GERANIUM"),
        "the parent never read the child's answer back: {reply}"
    );
    assert_eq!(open_drafts(fixture.pool(), &child_id).await, 0);
}

#[tokio::test]
async fn cancelling_the_parent_turn_cancels_its_child() {
    let fixture = fixture().await;
    let child_id = cancelled_child(&fixture).await;
    let child =
        crate::database::local::agent_threads::get_thread(fixture.pool(), &child_id, TEST_OWNER)
            .await
            .expect("child thread");
    assert!(
        child.messages.iter().all(|row| row.role == "user"),
        "a cancelled child must not persist an assistant row: {:#?}",
        child.messages
    );
    assert_eq!(
        child.thread.parent_thread_id.as_deref(),
        Some(fixture.thread_id.as_str())
    );
}

async fn cancelled_child(fixture: &Fixture) -> String {
    let probes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let service = AgentService::new(fixture.services.clone())
        .with_model(Arc::new(
            ScriptedModel::new(vec![
                delegate_step("call_1", "Fitting the ramp", "Take your time."),
                call_step("call_2", "probe", "{}"),
                reply_step("finished anyway"),
                reply_step("delegated"),
            ])
            .with_cadence(std::time::Duration::from_millis(30)),
        ))
        .with_tools(ToolRegistry::new(vec![
            Arc::new(ProbeTool(probes)),
            Arc::new(super::tools::subagent::SubagentTool),
        ]));

    let mut stream = service.turn(&fixture.thread_id, "delegate it".to_string().into());
    while let Some(event) = stream.next().await {
        if matches!(event, TurnEvent::Subagent { .. }) {
            break;
        }
    }
    drop(stream);

    let [child_id] = children_of(fixture.pool(), &fixture.thread_id)
        .await
        .try_into()
        .expect("the child thread was created before the drop");
    assert_eq!(
        open_drafts(fixture.pool(), &child_id).await,
        1,
        "a cancelled child leaves its workspace active"
    );
    child_id
}

fn tool_then_reply() -> Vec<Vec<ModelEvent>> {
    vec![
        vec![
            ModelEvent::ToolCallStarted {
                id: "call_1".into(),
                name: "echo".into(),
            },
            ModelEvent::ToolCallArgsDelta {
                id: "call_1".into(),
                json: r#"{"value":"hi"}"#.into(),
            },
            ModelEvent::ToolCallEnded {
                id: "call_1".into(),
            },
            ModelEvent::StepEnded {
                stop_reason: StopReason::ToolUse,
                usage: Usage::default(),
            },
        ],
        vec![
            ModelEvent::TextDelta("all ".into()),
            ModelEvent::TextDelta("done".into()),
            ModelEvent::StepEnded {
                stop_reason: StopReason::EndTurn,
                usage: Usage::default(),
            },
        ],
    ]
}

async fn drain(stream: &mut TurnStream) -> Vec<TurnEvent> {
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event);
    }
    events
}

#[tokio::test]
async fn a_turn_with_one_tool_call_persists_its_assistant_row() {
    let fixture = fixture().await;
    let service = agent(&fixture, tool_then_reply());
    let mut stream = service.turn(&fixture.thread_id, "make it dark".to_string().into());
    let events = drain(&mut stream).await;

    assert_eq!(
        events.last(),
        Some(&TurnEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        "turn did not complete: {events:#?}"
    );

    let rows = crate::database::local::agent_threads::list_messages(
        fixture.pool(),
        &fixture.thread_id,
        TEST_OWNER,
    )
    .await
    .expect("messages");
    let transcript = Transcript::from_rows(&rows).expect("transcript");
    assert_eq!(transcript.messages.len(), 2);
    assert_eq!(transcript.messages[0].role, Role::User);

    let assistant = &transcript.messages[1];
    assert_eq!(assistant.role, Role::Assistant);
    let AgentChatPart::Tool(tool) = &assistant.parts[1] else {
        panic!("expected a tool part, got {:#?}", assistant.parts);
    };
    assert_eq!(tool.tool_name(), "echo");
    assert_eq!(tool.state, ToolState::OutputAvailable);
    assert_eq!(tool.output, Some(json!({ "echoed": { "value": "hi" } })));
    assert!(assistant.parts.iter().any(|part| *part
        == AgentChatPart::Text {
            text: "all done".into()
        }));

    assert!(crate::database::local::agent_threads::open_message(
        fixture.pool(),
        &fixture.thread_id,
        TEST_OWNER
    )
    .await
    .expect("open row")
    .is_none());
}

#[tokio::test]
async fn steering_mid_turn_lands_between_tool_steps() {
    let fixture = fixture().await;
    let scripted = Arc::new(ScriptedModel::new(tool_then_reply()));
    let service = AgentService::new(fixture.services.clone())
        .with_model(Arc::clone(&scripted) as Arc<dyn super::model::ModelClient>)
        .with_tools(ToolRegistry::new(vec![Arc::new(EchoTool)]));

    let mut stream = service.turn(&fixture.thread_id, "make it dark".to_string().into());
    stream.steer("darker");
    let events = drain(&mut stream).await;
    assert_eq!(
        events.last(),
        Some(&TurnEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        "steered turn did not complete: {events:#?}"
    );
    let steered = events
        .iter()
        .position(|event| matches!(event, TurnEvent::Steered { text, .. } if text == "darker"))
        .unwrap_or_else(|| panic!("no steer was placed: {events:#?}"));
    let tool_ended = events
        .iter()
        .position(|event| matches!(event, TurnEvent::ToolCallEnded { .. }))
        .expect("the tool ran");
    let reply = events
        .iter()
        .position(|event| matches!(event, TurnEvent::TextDelta { text } if text == "all "))
        .expect("the model replied");
    assert!(
        tool_ended < steered && steered < reply,
        "the steer must sit between the tool result and the next step: {events:#?}"
    );

    let requests = scripted.requests();
    assert_eq!(requests.len(), 2, "the steer must not cost a third step");
    let last = requests[1].messages.last().expect("messages");
    assert_eq!(last.role, super::model::ModelRole::User);
    assert!(matches!(
        last.content.first(),
        Some(super::model::ContentBlock::ToolResult { .. })
    ));
    assert!(matches!(
        last.content.last(),
        Some(super::model::ContentBlock::Text(text)) if text == "darker"
    ));

    let rows = crate::database::local::agent_threads::list_messages(
        fixture.pool(),
        &fixture.thread_id,
        TEST_OWNER,
    )
    .await
    .expect("messages");
    let transcript = Transcript::from_rows(&rows).expect("transcript");
    let shape: Vec<_> = transcript
        .messages
        .iter()
        .map(|message| (message.role, message.text()))
        .collect();
    assert_eq!(
        shape,
        vec![
            (Role::User, "make it dark".to_string()),
            (Role::Assistant, String::new()),
            (Role::User, "darker".to_string()),
            (Role::Assistant, "all done".to_string()),
        ]
    );
    assert!(!transcript.unfinished());
}

fn prompt_at(text: &str, playhead: f64) -> UserPrompt {
    UserPrompt {
        text: text.into(),
        context: Some(TurnContext {
            scope: Some(ThreadScope::track("track-1", "venue-1", "score-1")),
            page: None,
            editor: Some(EditorState::capture(playhead, None, [], None)),
            perform: None,
            comments: Vec::new(),
            tabs: Vec::new(),
        }),
        attachments: Vec::new(),
    }
}

#[tokio::test]
async fn each_message_carries_the_editor_as_it_was_sent() {
    let fixture = fixture().await;
    let scripted = Arc::new(ScriptedModel::new(tool_then_reply()));
    let service = AgentService::new(fixture.services.clone())
        .with_model(Arc::clone(&scripted) as Arc<dyn super::model::ModelClient>)
        .with_tools(ToolRegistry::new(vec![Arc::new(EchoTool)]));

    let mut stream = service.turn(&fixture.thread_id, prompt_at("make it dark", 12.5));
    stream.steer(prompt_at("darker", 40.25));
    let events = drain(&mut stream).await;
    assert!(
        matches!(
            events.last(),
            Some(TurnEvent::TurnEnded {
                outcome: TurnOutcome::Completed
            })
        ),
        "{events:#?}"
    );

    let text = |block: &super::model::ContentBlock| match block {
        super::model::ContentBlock::Text(text) => Some(text.clone()),
        _ => None,
    };
    let requests = scripted.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert!(
            request
                .system
                .iter()
                .all(|part| !part.contains("<editor-context>\n") && !part.contains("track-1")),
            "the system prompt is the same for every turn"
        );
    }
    let first: Vec<_> = requests[0].messages[0]
        .content
        .iter()
        .filter_map(text)
        .collect();
    assert_eq!(first[0], "make it dark");
    assert!(first[1].starts_with("<editor-context>\nTrack: track-1"));
    assert!(first[1].contains("Playhead: 12.50 s"), "{first:?}");
    let last: Vec<_> = requests[1]
        .messages
        .last()
        .expect("messages")
        .content
        .iter()
        .filter_map(text)
        .collect();
    assert_eq!(last[0], "darker");
    assert!(last[1].contains("Playhead: 40.25 s"), "{last:?}");

    let transcript = rows_on_disk(&fixture).await;
    let users: Vec<_> = transcript
        .messages
        .iter()
        .filter(|message| message.role == Role::User)
        .collect();
    assert_eq!(users.len(), 2);
    let playheads: Vec<_> = users
        .iter()
        .map(|message| {
            let context = super::context::of_message(message).expect("context part");
            context.editor.expect("editor").playhead.seconds
        })
        .collect();
    assert_eq!(playheads, [12.5, 40.25]);
    assert_eq!(users[1].text(), "darker");
}

#[tokio::test]
async fn rehydration_replays_the_tool_result_to_the_model() {
    let fixture = fixture().await;
    let scripted = Arc::new(ScriptedModel::new(tool_then_reply()));
    let service = AgentService::new(fixture.services.clone())
        .with_model(Arc::clone(&scripted) as Arc<dyn super::model::ModelClient>)
        .with_tools(ToolRegistry::new(vec![Arc::new(EchoTool)]));
    let mut stream = service.turn(&fixture.thread_id, "go".to_string().into());
    drain(&mut stream).await;

    let requests = scripted.requests();
    assert_eq!(requests.len(), 2, "one request per step");
    let second = &requests[1];
    assert!(second.messages.iter().any(|message| message
        .content
        .iter()
        .any(|block| matches!(block, super::model::ContentBlock::ToolUse { name, .. } if name == "echo"))));
    assert!(second.messages.iter().any(|message| message
        .content
        .iter()
        .any(|block| matches!(block, super::model::ContentBlock::ToolResult { .. }))));
}

/// The whole loop over the live wire: a real provider, a real tool, and the
/// rehydration in between. What the scripted tests cannot reach — a scripted
/// model accepts any `messages` array, and every ordering rule the provider
/// enforces on a tool round trip is invisible to it.
///
/// Ignored by default — it costs tokens and needs a network. Run with
/// `cargo test --lib a_live_turn -- --ignored --nocapture`, with
/// `LUMA_AI_GATEWAY_API_KEY` set.
#[tokio::test]
#[ignore = "live: needs LUMA_AI_GATEWAY_API_KEY and a network"]
async fn a_live_turn_runs_a_tool_and_answers_from_its_result() {
    let fixture = fixture().await;
    let service = AgentService::new(fixture.services.clone())
        .with_model(live_gateway())
        .with_tools(ToolRegistry::new(vec![Arc::new(EchoTool)]));

    let mut stream = service.turn(
        &fixture.thread_id,
        "Call the echo tool with value \"ping\", then tell me what it echoed."
            .to_string()
            .into(),
    );
    let events = drain(&mut stream).await;
    assert_eq!(
        events.last(),
        Some(&TurnEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        "the live turn did not complete: {events:#?}"
    );

    let called = events.iter().any(
        |event| matches!(event, TurnEvent::ToolCallEnded { output, .. } if matches!(output, ToolResult::Output { .. })),
    );
    assert!(called, "the live turn ran no tool: {events:#?}");

    let rows = crate::database::local::agent_threads::list_messages(
        fixture.pool(),
        &fixture.thread_id,
        TEST_OWNER,
    )
    .await
    .expect("messages");
    let transcript = Transcript::from_rows(&rows).expect("transcript");
    let reply: String = transcript
        .messages
        .iter()
        .flat_map(|message| &message.parts)
        .filter_map(|part| match part {
            AgentChatPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    println!("--- transcript ---\n{reply}");
    assert!(
        reply.contains("ping"),
        "the model never read the tool result back: {reply}"
    );
}

/// A swatch of one colour, as PNG bytes, for a turn to ask about.
fn swatch(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut png = Vec::new();
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(width, height, image::Rgb(rgb)))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("encoded");
    png
}

#[tokio::test]
async fn an_attached_image_reaches_the_model_and_stays_with_its_row() {
    let fixture = fixture().await;
    let scripted = Arc::new(ScriptedModel::new(vec![tool_then_reply().remove(1)]));
    let service = AgentService::new(fixture.services.clone())
        .with_model(Arc::clone(&scripted) as Arc<dyn super::model::ModelClient>);
    let image = service
        .attach(attachment::Source::Image {
            name: "pasted-image-1.png".into(),
            bytes: swatch(3000, 2000, [220, 20, 20]),
        })
        .await
        .expect("attached");
    let Attachment::Image {
        ref path,
        width,
        height,
        ..
    } = image
    else {
        panic!("an image: {image:?}");
    };
    assert!(width <= attachment::MAX_IMAGE_EDGE && height <= attachment::MAX_IMAGE_EDGE);
    let prompt = UserPrompt {
        text: "What colour is this?".into(),
        context: None,
        attachments: vec![image.clone()],
    };
    let events = drain(&mut service.turn(&fixture.thread_id, prompt)).await;
    assert_eq!(
        events.last(),
        Some(&TurnEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        "{events:#?}"
    );

    let requests = scripted.requests();
    let sent = &requests[0].messages[0].content;
    assert!(
        matches!(&sent[0], super::model::ContentBlock::Text(text) if text == "What colour is this?")
    );
    let Some(super::model::ContentBlock::Image { media_type, data }) = sent.get(1) else {
        panic!("the image is not in the request: {sent:?}");
    };
    assert_eq!(media_type, "image/png");
    use base64::Engine as _;
    let png = base64::engine::general_purpose::STANDARD
        .decode(data)
        .expect("base64");
    let decoded = image::load_from_memory(&png).expect("a PNG");
    assert_eq!((decoded.width(), decoded.height()), (width, height));

    let transcript = rows_on_disk(&fixture).await;
    let stored: Vec<_> = transcript.messages[0].attachments().cloned().collect();
    assert_eq!(stored, vec![image.clone()]);
    let queued: Vec<String> = sqlx::query_scalar("SELECT path FROM agent_figure_uploads")
        .fetch_all(fixture.pool())
        .await
        .expect("uploads");
    assert_eq!(
        queued,
        vec![path.clone()],
        "sending queues the image's upload"
    );
}

async fn open_manual(fixture: &Fixture, thread: &str, address: &str) -> Result<Value, String> {
    open_source(fixture, thread, address, false).await
}

/// What a cell of `thread` gets when it opens `address`.
async fn open_source(
    fixture: &Fixture,
    thread: &str,
    address: &str,
    photo: bool,
) -> Result<Value, String> {
    use crate::agent_execution::venue_host::VenueHost;
    use crate::agent_execution::worker_process::{CancelToken, HostCallContext, HostCallHandler};
    let services = &fixture.services;
    let host = VenueHost::new(
        tokio::runtime::Handle::current(),
        services.db().0.clone(),
        services.resources_root.clone(),
        services.storage().clone(),
        services.workspaces.workspace_for_test(thread).unwrap(),
        "venue".into(),
        crate::sync::triggers::TurnAttribution::turn(None, thread, None),
        None,
    );
    let payload = json!({ "from": address, "photo": photo });
    tokio::task::spawn_blocking(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let context = HostCallContext::new(CancelToken::new(), deadline, None);
        host.handle("venue.open_source", payload, &context)
    })
    .await
    .unwrap()
    .map_err(|error| error.message)
}

/// Attaching a file is what lets the agent open it, in that conversation and
/// in what it delegates, and nowhere else. Naming a path is not.
#[tokio::test]
async fn only_an_attached_file_is_opened_and_by_what_the_work_is_delegated_to() {
    let fixture = fixture().await;
    let service =
        AgentService::new(fixture.services.clone()).with_model(Arc::new(ScriptedModel::new(vec![
            tool_then_reply().remove(1),
        ])));
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("par.pdf");
    std::fs::write(&path, b"%PDF-1.7 the chart").unwrap();
    let manual = service
        .attach(attachment::Source::File(path.clone()))
        .await
        .expect("attached");
    let address = manual.address().expect("a file has an address");
    let typed = path.to_str().unwrap().to_owned();

    // Not sent yet: nothing in the conversation names it.
    let early = open_manual(&fixture, &fixture.thread_id, &address).await;
    assert!(early.unwrap_err().contains("Nothing is attached yet"));

    let prompt = UserPrompt {
        text: format!("The manual is also at {typed}"),
        context: None,
        attachments: vec![manual.clone()],
    };
    drain(&mut service.turn(&fixture.thread_id, prompt)).await;

    // What the person has moved or deleted since is not what is read.
    std::fs::remove_file(&path).unwrap();
    let opened = open_manual(&fixture, &fixture.thread_id, &address)
        .await
        .expect("opened");
    let workspace = fixture
        .services
        .workspaces
        .workspace_for_test(&fixture.thread_id)
        .unwrap();
    let staged = workspace
        .dir()
        .join(opened["artifactRel"].as_str().unwrap());
    assert!(staged.starts_with(workspace.dir().join("inputs")));
    assert!(std::fs::metadata(&staged).unwrap().permissions().readonly());
    assert_eq!(std::fs::read(&staged).unwrap(), b"%PDF-1.7 the chart");

    std::fs::write(&path, b"%PDF-1.7 the chart").unwrap();
    let refused = open_manual(&fixture, &fixture.thread_id, &typed).await;
    assert!(refused.unwrap_err().contains(&address), "it names what is");

    let parent = crate::database::local::agent_threads::get_thread(
        fixture.pool(),
        &fixture.thread_id,
        TEST_OWNER,
    )
    .await
    .unwrap()
    .thread;
    let open = |parent_thread_id: Option<String>| {
        crate::database::local::agent_threads::create_thread(
            fixture.pool(),
            crate::models::agent_threads::CreateAgentThreadInput {
                request_id: uuid::Uuid::new_v4().to_string(),
                agent_kind: parent.agent_kind.clone(),
                subject_kind: parent.subject_kind.clone(),
                subject_id: parent.subject_id.clone(),
                venue_id: parent.venue_id.clone(),
                score_id: parent.score_id.clone(),
                title: None,
                parent_call_id: parent_thread_id.as_ref().map(|_| "call".to_owned()),
                parent_thread_id,
            },
            TEST_OWNER,
        )
    };
    let child = open(Some(fixture.thread_id.clone())).await.unwrap();
    let stranger = open(None).await.unwrap();
    open_manual(&fixture, &child.id, &address)
        .await
        .expect("the delegate opens what its parent was given");
    assert!(open_manual(&fixture, &stranger.id, &address).await.is_err());

    // The bytes stay here: nothing is queued, and the chat takes them with it.
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_figure_uploads")
        .fetch_one(fixture.pool())
        .await
        .unwrap();
    assert_eq!(queued, 0);
    let storage = fixture.services.storage();
    let Attachment::Document { sha, .. } = &manual else {
        panic!("a document: {manual:?}");
    };
    assert!(storage.attachment_path(sha).is_file());
    crate::dispatch::handlers::agent_threads::agent_thread_delete(
        &fixture.services,
        fixture.thread_id.clone(),
    )
    .await
    .unwrap();
    assert!(!storage.attachment_path(sha).exists());
}

/// A picture's PNG syncs with the chat however it was attached. Its file does
/// not, and is what a fixture cites: the PNG never stands in for it.
#[tokio::test]
async fn an_image_file_syncs_the_chats_copy_and_is_cited_by_its_original_alone() {
    use base64::Engine as _;
    let fixture = fixture().await;
    let scripted = Arc::new(ScriptedModel::new(vec![tool_then_reply().remove(1)]));
    let service = AgentService::new(fixture.services.clone())
        .with_model(Arc::clone(&scripted) as Arc<dyn super::model::ModelClient>);
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("front.png");
    let original = swatch(3000, 2000, [220, 20, 20]);
    std::fs::write(&file, &original).unwrap();
    let photo = service
        .attach(attachment::Source::File(file.clone()))
        .await
        .expect("attached");
    let Attachment::Image { path, .. } = &photo else {
        panic!("an image: {photo:?}");
    };
    let storage = fixture.services.storage();
    let copy = std::fs::read(super::figures::cached(storage, path)).unwrap();
    assert_ne!(copy, original);

    let prompt = UserPrompt {
        text: "Is this the front?".into(),
        context: None,
        attachments: vec![photo.clone()],
    };
    drain(&mut service.turn(&fixture.thread_id, prompt)).await;
    let queued: Vec<String> = sqlx::query_scalar("SELECT path FROM agent_figure_uploads")
        .fetch_all(fixture.pool())
        .await
        .unwrap();
    assert_eq!(queued, [path.clone()], "the copy, and nothing else");
    let sent = &scripted.requests()[0].messages[0].content;
    let Some(super::model::ContentBlock::Image { data, .. }) = sent.get(1) else {
        panic!("the image is not in the request: {sent:?}");
    };
    let sent = base64::engine::general_purpose::STANDARD
        .decode(data)
        .unwrap();
    assert_eq!(sent, copy, "the model is sent the copy");

    let address = photo.address().unwrap();
    let opened = open_source(&fixture, &fixture.thread_id, &address, true)
        .await
        .expect("opened");
    let sha = super::figures::sha(&original);
    assert_eq!(opened["sha"], json!(sha));

    // Another device has the chat and its copy of the picture.
    std::fs::remove_file(storage.attachment_path(&sha)).unwrap();
    std::fs::remove_file(storage.fixture_source_path(&sha)).unwrap();
    let blocks = photo.blocks(storage);
    let [super::model::ContentBlock::Image { .. }, super::model::ContentBlock::Text(note)] =
        blocks.as_slice()
    else {
        panic!("still seen: {blocks:?}");
    };
    assert!(note.contains("attach it again") && !note.contains(&address));
    let refused = open_source(&fixture, &fixture.thread_id, &address, true)
        .await
        .unwrap_err();
    assert!(refused.contains("front.png") && refused.contains("attach it again"));
    let copied = storage.fixture_source_path(&super::figures::sha(&copy));
    assert!(!copied.exists(), "the copy was kept as the source");

    // Attached again here, it is the same file under the same address.
    let again = service
        .attach(attachment::Source::File(file))
        .await
        .expect("attached");
    assert_eq!(again, photo);
    let opened = open_source(&fixture, &fixture.thread_id, &address, true)
        .await
        .expect("opened");
    assert_eq!(opened["sha"], json!(sha));
}

#[tokio::test]
#[ignore = "live: needs LUMA_AI_GATEWAY_API_KEY and a network"]
async fn a_live_turn_sees_an_attached_image() {
    let fixture = fixture().await;
    let service = AgentService::new(fixture.services.clone()).with_model(live_gateway());
    let image = service
        .attach(attachment::Source::Image {
            name: "swatch.png".into(),
            bytes: swatch(256, 256, [220, 20, 20]),
        })
        .await
        .expect("attached");
    let prompt = UserPrompt {
        text: "What colour is the attached image? Answer with one word.".into(),
        context: None,
        attachments: vec![image],
    };
    let events = drain(&mut service.turn(&fixture.thread_id, prompt)).await;
    let reply: String = events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    println!("--- reply ---\n{reply}");
    assert!(
        reply.to_lowercase().contains("red"),
        "the model did not see the image: {reply}"
    );
}

#[tokio::test]
async fn dropping_the_stream_stops_the_turn() {
    let (usage, mut counted) = crate::usage::Usage::kept();
    let fixture = fixture_with(|services| services.usage = usage).await;
    let service = agent(&fixture, tool_then_reply());
    let mut stream = service.turn(&fixture.thread_id, "go".to_string().into());
    let _ = stream.next().await;
    drop(stream);

    let rows = crate::database::local::agent_threads::list_messages(
        fixture.pool(),
        &fixture.thread_id,
        TEST_OWNER,
    )
    .await
    .expect("messages");
    assert!(
        rows.iter().all(|row| row.role == "user"),
        "a cancelled turn must not persist an assistant row"
    );
    let counted: Vec<_> = counted().iter().map(crate::usage::Event::name).collect();
    assert_eq!(counted, ["agent_message_sent", "agent_turn_stopped"]);
}

/// A report an agent writes reaches the person as a draft, through the tools
/// every turn gets. An empty one opens nothing.
#[tokio::test]
async fn a_problem_report_is_drafted_for_the_person() {
    #[derive(Clone, Default)]
    struct Drafts(Arc<std::sync::Mutex<Vec<String>>>);
    impl crate::events::EventSink for Drafts {
        fn emit(&self, event: crate::events::Event) {
            if let crate::events::Event::ProblemDrafted(note) = event {
                self.0.lock().unwrap().push(note);
            }
        }
    }

    let drafts = Drafts::default();
    let events = crate::events::Events::new(drafts.clone());
    let fixture = fixture_with(|services| services.events = events).await;
    let service =
        AgentService::new(fixture.services.clone()).with_model(Arc::new(ScriptedModel::new(vec![
            call_step("call_1", "report_problem", r#"{"note":" "}"#),
            call_step(
                "call_2",
                "report_problem",
                r#"{"note":"The beat grid never finished."}"#,
            ),
            reply_step("It is ready to send."),
        ])));
    let mut stream = service.turn(&fixture.thread_id, "yes, report it".to_string().into());
    let events = drain(&mut stream).await;

    let refused: Vec<bool> = events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::ToolCallEnded { output, .. } => {
                Some(matches!(output, ToolResult::Failed { .. }))
            }
            _ => None,
        })
        .collect();
    assert_eq!(refused, [true, false], "{events:#?}");
    assert_eq!(*drafts.0.lock().unwrap(), ["The beat grid never finished."]);
}

/// The `python` tool is attributed to the durable *user* row, never to the
/// assistant row being written — that one is not inserted until the turn
/// closes, so attributing to it made every cell fail the host's durability
/// check before it could reach a kernel. The stub worker is the proof: the call
/// must get far enough to ask for one.
#[tokio::test]
async fn a_python_call_is_attributed_to_the_durable_user_turn() {
    let fixture = fixture().await;
    // No `with_tools`: the real registry, so the real python tool runs.
    let service =
        AgentService::new(fixture.services.clone()).with_model(Arc::new(ScriptedModel::new(vec![
            vec![
                ModelEvent::ToolCallStarted {
                    id: "call_1".into(),
                    name: "python".into(),
                },
                ModelEvent::ToolCallArgsDelta {
                    id: "call_1".into(),
                    json: r#"{"verb":"Measuring","verbPast":"Measured","purpose":"section energy","code":"1 + 1"}"#.into(),
                },
                ModelEvent::ToolCallEnded {
                    id: "call_1".into(),
                },
                ModelEvent::StepEnded {
                    stop_reason: StopReason::ToolUse,
                    usage: Usage::default(),
                },
            ],
            vec![
                ModelEvent::TextDelta("no kernel".into()),
                ModelEvent::StepEnded {
                    stop_reason: StopReason::EndTurn,
                    usage: Usage::default(),
                },
            ],
        ])));
    let mut stream = service.turn(&fixture.thread_id, "analyse it".to_string().into());
    let events = drain(&mut stream).await;

    // A rejected turn message fails the *call* (`ToolResult::Failed`); a cell
    // that was admitted and then found no kernel comes back as a normal result
    // whose status is `failed`. Which of the two arrives is the whole point.
    let outcome = events
        .iter()
        .find_map(|event| match event {
            TurnEvent::ToolCallEnded { output, .. } => Some(output.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the python call never ended: {events:#?}"));
    let value = match outcome {
        ToolResult::Output { value } => value,
        ToolResult::Failed { message } => {
            panic!("the python call was rejected before it reached a kernel: {message}")
        }
    };
    assert_eq!(value["status"], json!("failed"));
    assert!(
        value["notices"]
            .as_array()
            .is_some_and(|notices| notices.iter().any(|notice| notice
                .as_str()
                .is_some_and(|notice| notice.contains("this host runs no Python")))),
        "the cell stopped somewhere other than the worker: {value:#?}"
    );
}

fn history_thread(id: &str, title: Option<&str>) -> crate::models::agent_threads::AgentThread {
    crate::models::agent_threads::AgentThread {
        id: id.into(),
        owner_user_id: TEST_OWNER.into(),
        agent_kind: "track_copilot".into(),
        subject_kind: Some("track".into()),
        subject_id: Some("track-1".into()),
        venue_id: Some("venue-1".into()),
        score_id: None,
        forked_from_thread_id: None,
        forked_at_message_id: None,
        parent_thread_id: None,
        parent_call_id: None,
        title: title.map(ToString::to_string),
        actor: None,
        engine: "api".into(),
        model: Some(crate::agent::model::DEFAULT_MODEL.into()),
        provider: Some("vercel-ai-gateway".into()),
        effort: None,
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn history_message(thread: &str, seq: i64, role: &str, text: &str) -> AgentThreadMessage {
    AgentThreadMessage {
        id: format!("{thread}-{seq}"),
        thread_id: thread.into(),
        parent_message_id: None,
        seq,
        role: role.into(),
        parts: serde_json::json!([{"type": "text", "text": text}]),
        created_at: String::new(),
    }
}

#[test]
fn a_history_row_reads_its_opening_and_its_latest_reply() {
    use super::History;

    let history = History::build(
        vec![
            history_thread("a", None),
            history_thread("b", Some("Named")),
            history_thread("c", None),
        ],
        vec![
            history_message("a", 0, "user", "  where does\nthe ramp peak?  "),
            history_message("a", 1, "assistant", "Bar 3."),
            history_message("a", 2, "user", "and the release?"),
            history_message("a", 3, "assistant", "Two bars\nafter."),
        ],
    );
    let [a, b, c] = history.entries() else {
        panic!("three rows: {:?}", history.entries());
    };
    assert_eq!(a.headline(), "where does the ramp peak?");
    assert_eq!(a.latest.as_deref(), Some("Two bars after."));
    assert_eq!(b.headline(), "Named");
    assert_eq!(b.latest, None);
    assert_eq!(c.headline(), "New chat");
}

#[test]
fn a_history_row_reads_a_comment_without_its_place() {
    use super::{Comment, CursorSpan, EditorState, History};

    let cursor = CursorSpan {
        start: 2.0,
        end: Some(6.0),
        first_lane: 0,
        last_lane: 0,
        audio: false,
    };
    let comment = Comment {
        text: "too busy".into(),
        ..Comment::at(EditorState::capture(0.0, Some(cursor), [], None))
    };
    assert!(comment.place().starts_with("Selection"));
    let context = TurnContext {
        scope: None,
        page: None,
        editor: None,
        perform: None,
        comments: vec![comment],
        tabs: Vec::new(),
    };
    let mut message = history_message("a", 0, "user", "");
    message.parts = serde_json::json!([
        {"type": "text", "text": ""},
        {"type": super::context::PART_TYPE, "data": context},
    ]);
    let history = History::build(vec![history_thread("a", None)], vec![message]);
    assert_eq!(history.entries()[0].headline(), "too busy");
    assert_eq!(history.search("busy").len(), 1);
    assert!(history.search("selection").is_empty());
}

#[test]
fn a_history_search_finds_lines_and_windows_long_ones() {
    use super::History;

    let long = format!("{}Ramp here{}", "x".repeat(150), "y".repeat(200));
    let mut messages = vec![
        history_message(
            "a",
            0,
            "user",
            "Where does the RAMP peak?\nno ramp on this line either",
        ),
        history_message("a", 1, "assistant", &long),
        history_message("b", 0, "user", "nothing relevant"),
    ];
    for seq in 0..10 {
        messages.push(history_message("b", seq + 1, "assistant", "ramp ramp ramp"));
    }
    let history = History::build(
        vec![history_thread("a", None), history_thread("b", None)],
        messages,
    );

    let hits = history.search("  ramp ");
    let a_hits: Vec<_> = hits.iter().filter(|hit| hit.entry == 0).collect();
    assert_eq!(a_hits.len(), 3, "{hits:?}");
    assert_eq!(&a_hits[0].excerpt[a_hits[0].span.clone()], "RAMP");
    assert_eq!(a_hits[0].excerpt, "Where does the RAMP peak?");
    let windowed = &a_hits[2];
    assert!(windowed.excerpt.starts_with('…') && windowed.excerpt.ends_with('…'));
    assert_eq!(&windowed.excerpt[windowed.span.clone()], "Ramp");
    assert_eq!(
        hits.iter().filter(|hit| hit.entry == 1).count(),
        History::HITS_PER_ENTRY
    );
    assert!(history.search("   ").is_empty());
}

#[tokio::test]
async fn a_threads_model_is_independent_of_later_default_changes() {
    use crate::agent::engine::catalog::{Selection, Service};
    let fixture = fixture().await;
    let scripted = Arc::new(ScriptedModel::new(vec![vec![ModelEvent::TextDelta(
        "shared runtime".into(),
    )]]));
    let agent = AgentService::new(fixture.services.clone()).with_model(scripted.clone());
    agent
        .set_thread_selection(
            &fixture.thread_id,
            Selection {
                service: Service::OpenRouter,
                model: Some("kimi-k3-fast".into()),
                effort: Some("low".into()),
            },
        )
        .await
        .unwrap();
    for (key, value) in [("agent_engine", "claude"), ("agent_model", "grok-4.5")] {
        crate::database::local::settings::update_setting(fixture.pool(), key, value)
            .await
            .unwrap();
    }
    let mut turn = agent.turn(&fixture.thread_id, "Answer".to_string().into());
    let mut completed = false;
    while let Some(event) = turn.next().await {
        if let TurnEvent::TurnEnded { outcome } = event {
            assert!(matches!(outcome, TurnOutcome::Completed), "{outcome:?}");
            completed = true;
        }
    }
    assert!(completed);
    assert_eq!(scripted.requests()[0].model.spec().key, "kimi-k3-fast");
    assert_eq!(scripted.requests()[0].reasoning, model::ReasoningLevel::Low);
}

/// Records what the turn is about as its tools read it: the durable thread
/// routed by its latest prompt, which is what scopes a Python cell.
struct ContextProbe(Arc<std::sync::Mutex<Vec<Option<ThreadScope>>>>);

#[async_trait]
impl Tool for ContextProbe {
    fn name(&self) -> &'static str {
        "context_probe"
    }
    fn description(&self) -> std::borrow::Cow<'static, str> {
        "Read the working context.".into()
    }
    fn schema(&self) -> Value {
        json!({"type": "object"})
    }
    async fn call(&self, ctx: &ToolContext<'_>, _: Value) -> Result<Value, String> {
        let thread =
            super::context::execution_thread(&ctx.services().db().0, ctx.thread_id, TEST_OWNER)
                .await?;
        self.0
            .lock()
            .unwrap()
            .push(ThreadScope::try_from(&thread).ok());
        Ok(json!({"kind": thread.agent_kind}))
    }
}

fn about(scope: Option<ThreadScope>) -> Option<TurnContext> {
    Some(TurnContext {
        scope,
        page: None,
        editor: None,
        perform: None,
        comments: Vec::new(),
        tabs: Vec::new(),
    })
}

#[tokio::test]
async fn one_conversation_follows_each_turn_between_a_score_and_a_venue() {
    let fixture = fixture().await;
    let service = AgentService::new(fixture.services.clone());
    let thread = service.new_thread().await.unwrap().thread;
    sqlx::query("INSERT INTO tracks (id, uid, track_hash, title, file_path) VALUES ('track-2', NULL, 'hash-2', 'Second', '/tmp/second.wav'); INSERT INTO scores (id, uid, track_id, venue_id, name) VALUES ('score-2', NULL, 'track-2', 'venue-1', 'Second');")
        .execute(fixture.pool()).await.unwrap();
    let contexts = [
        Some(ThreadScope::track("track-1", "venue-1", "score-1")),
        Some(ThreadScope::venue("venue-1")),
        None,
        Some(ThreadScope::perform("venue-1")),
        Some(ThreadScope::track("track-2", "venue-1", "score-2")),
    ];
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let steps = contexts
        .iter()
        .enumerate()
        .flat_map(|(i, _)| {
            [
                call_step(&format!("context-{i}"), "context_probe", "{}"),
                reply_step("Done"),
            ]
        })
        .collect();
    let service = service
        .with_model(Arc::new(ScriptedModel::new(steps)))
        .with_tools(ToolRegistry::new(vec![Arc::new(ContextProbe(
            seen.clone(),
        ))]));
    for scope in contexts.clone() {
        let events = drain(&mut service.turn(
            &thread.id,
            UserPrompt {
                text: "Inspect the current context".into(),
                context: about(scope),
                attachments: Vec::new(),
            },
        ))
        .await;
        assert_eq!(
            events.last(),
            Some(&TurnEvent::TurnEnded {
                outcome: TurnOutcome::Completed
            }),
            "a turn about nothing still answers: {events:#?}"
        );
    }
    assert_eq!(*seen.lock().unwrap(), contexts);
    let reopened = service.open_thread(&thread.id).await.unwrap();
    assert_eq!(reopened.messages.len(), 10);
    assert_eq!(
        reopened.thread.agent_kind, "unbound",
        "the conversation itself is about nothing"
    );
    // `updated_at` counts seconds: the fixture's thread was made in this one.
    crate::database::local::agent_threads::stamp_updated_at(
        fixture.pool(),
        &fixture.thread_id,
        "2000-01-01T00:00:00Z",
    )
    .await;
    assert_eq!(
        service.resolve_thread().await.unwrap().thread.id,
        thread.id,
        "the app opens on the conversation last used"
    );
}

#[tokio::test]
async fn a_steer_from_another_page_moves_the_turn_there() {
    let fixture = fixture().await;
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let service = AgentService::new(fixture.services.clone())
        .with_model(Arc::new(ScriptedModel::new(vec![
            call_step("before", "context_probe", "{}"),
            call_step("after", "context_probe", "{}"),
            reply_step("Done"),
        ])))
        .with_tools(ToolRegistry::new(vec![Arc::new(ContextProbe(
            seen.clone(),
        ))]));
    let thread = service.new_thread().await.unwrap().thread;
    let score = ThreadScope::track("track-1", "venue-1", "score-1");
    let room = ThreadScope::venue("venue-1");
    let mut stream = service.turn(
        &thread.id,
        UserPrompt {
            text: "Brighten the chorus".into(),
            context: about(Some(score.clone())),
            attachments: Vec::new(),
        },
    );
    stream.steer(UserPrompt {
        text: "and aim the movers at the stage".into(),
        context: about(Some(room.clone())),
        attachments: Vec::new(),
    });
    let events = drain(&mut stream).await;
    assert_eq!(
        events.last(),
        Some(&TurnEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        "{events:#?}"
    );
    assert_eq!(*seen.lock().unwrap(), [Some(score), Some(room)]);
}

#[tokio::test]
async fn new_chat_starts_another_conversation_and_history_lists_them_all() {
    let fixture = fixture().await;
    let service = AgentService::new(fixture.services.clone());
    let pinned = fixture.thread_id.clone();
    let first = service.new_thread().await.unwrap().thread;
    let second = service.new_thread().await.unwrap().thread;
    assert_ne!(first.id, second.id);
    let mut listed: Vec<String> = service
        .history()
        .await
        .unwrap()
        .entries()
        .iter()
        .map(|entry| entry.thread.id.clone())
        .collect();
    listed.sort();
    let mut expected = vec![pinned, first.id, second.id];
    expected.sort();
    assert_eq!(listed, expected, "a page's old thread stays in history");
}

struct StorePattern;

#[async_trait]
impl Tool for StorePattern {
    fn name(&self) -> &'static str {
        "store_pattern"
    }
    fn description(&self) -> std::borrow::Cow<'static, str> {
        "Store a Perform pattern.".into()
    }
    fn schema(&self) -> Value {
        json!({"type": "object"})
    }
    async fn call(&self, ctx: &ToolContext<'_>, _: Value) -> Result<Value, String> {
        let preset = luma_patterns::presets().clip("Wash").expect("Wash");
        let pattern = crate::models::perform::PerformPattern {
            id: "8c1d2b8e-0000-4000-8000-000000000001".into(),
            venue_id: "venue-1".into(),
            name: "Wash".into(),
            selection: luma_patterns::Selection::all(),
            z_index: 0,
            blend_mode: preset.blend_mode,
            seed: 7,
            graph: preset.graph.clone(),
        };
        crate::dispatch::dispatch(
            ctx.services(),
            "save_perform_pattern",
            &json!({"venueId": "venue-1", "pattern": pattern}),
        )
        .await
        .map_err(|error| error.to_string())?;
        Ok(json!({"stored": true}))
    }
}

#[tokio::test]
async fn a_perform_turn_that_changes_the_set_says_so() {
    let fixture = fixture().await;
    let perform = ThreadScope::perform("venue-1");
    let service = AgentService::new(fixture.services.clone());
    let thread = service.new_thread().await.unwrap().thread;
    let service = service
        .with_model(Arc::new(ScriptedModel::new(vec![
            reply_step("Nothing to change."),
            call_step("store-1", "store_pattern", "{}"),
            reply_step("A wash is on the grid."),
        ])))
        .with_tools(ToolRegistry::new(vec![Arc::new(StorePattern)]));
    let prompt = |text: &str| UserPrompt {
        text: text.into(),
        context: Some(TurnContext {
            scope: Some(perform.clone()),
            page: None,
            editor: None,
            perform: None,
            comments: Vec::new(),
            tabs: Vec::new(),
        }),
        attachments: Vec::new(),
    };
    let changed = |events: &[TurnEvent]| events.contains(&TurnEvent::DocumentChanged);
    let talked = drain(&mut service.turn(&thread.id, prompt("Hello"))).await;
    assert!(!changed(&talked), "{talked:#?}");
    let stored = drain(&mut service.turn(&thread.id, prompt("Add a wash"))).await;
    assert!(changed(&stored), "{stored:#?}");
}

/// Every page reaches the whole venue, so a change made from the rig to the
/// Perform set reaches Live.
#[tokio::test]
async fn a_rig_turn_that_changes_the_set_says_so() {
    let fixture = fixture().await;
    let service = AgentService::new(fixture.services.clone());
    let thread = service.new_thread().await.unwrap().thread;
    let service = service
        .with_model(Arc::new(ScriptedModel::new(vec![
            call_step("store-1", "store_pattern", "{}"),
            reply_step("A wash is on the grid."),
        ])))
        .with_tools(ToolRegistry::new(vec![Arc::new(StorePattern)]));
    let prompt = UserPrompt {
        text: "Add a wash to Live".into(),
        context: Some(TurnContext {
            page: Some(Page::Rig),
            ..about(Some(ThreadScope::venue("venue-1"))).unwrap()
        }),
        attachments: Vec::new(),
    };
    let stored = drain(&mut service.turn(&thread.id, prompt)).await;
    assert!(stored.contains(&TurnEvent::DocumentChanged), "{stored:#?}");
}

struct BuildVenue(String);

#[async_trait]
impl Tool for BuildVenue {
    fn name(&self) -> &'static str {
        "build_venue"
    }
    fn description(&self) -> std::borrow::Cow<'static, str> {
        "Set the venue's room dimensions.".into()
    }
    fn schema(&self) -> Value {
        json!({"type": "object"})
    }
    async fn call(&self, ctx: &ToolContext<'_>, _: Value) -> Result<Value, String> {
        crate::dispatch::handlers::stage::set_room(
            ctx.services(),
            self.0.clone(),
            Some([12.0, 10.0, 6.0]),
        )
        .await
        .map_err(|error| error.to_string())?;
        Ok(json!({"built": true}))
    }
}

#[tokio::test]
async fn a_venue_turn_that_changes_the_room_says_so() {
    let fixture = fixture().await;
    let created =
        crate::dispatch::handlers::venues::create_venue(&fixture.services, "Room".into(), None)
            .await
            .expect("venue");
    let venue = ThreadScope::venue(&created.id);
    let service = AgentService::new(fixture.services.clone());
    let thread = service.new_thread().await.unwrap().thread;
    let service = service
        .with_model(Arc::new(ScriptedModel::new(vec![
            reply_step("Nothing to change."),
            call_step("room-1", "build_venue", "{}"),
            reply_step("Built a 12x10x6 room."),
        ])))
        .with_tools(ToolRegistry::new(vec![Arc::new(BuildVenue(created.id))]));
    let prompt = |text: &str| UserPrompt {
        text: text.into(),
        context: Some(TurnContext {
            scope: Some(venue.clone()),
            page: None,
            editor: None,
            perform: None,
            comments: Vec::new(),
            tabs: Vec::new(),
        }),
        attachments: Vec::new(),
    };
    let changed = |events: &[TurnEvent]| events.contains(&TurnEvent::DocumentChanged);
    let talked = drain(&mut service.turn(&thread.id, prompt("Hello"))).await;
    assert!(!changed(&talked), "{talked:#?}");
    let built = drain(&mut service.turn(&thread.id, prompt("Make a room"))).await;
    assert!(changed(&built), "{built:#?}");
}

struct WriteScoreClip;

#[async_trait]
impl Tool for WriteScoreClip {
    fn name(&self) -> &'static str {
        "write_score_clip"
    }
    fn description(&self) -> std::borrow::Cow<'static, str> {
        "Save one clip onto score-1.".into()
    }
    fn schema(&self) -> Value {
        json!({"type": "object"})
    }
    async fn call(&self, ctx: &ToolContext<'_>, _: Value) -> Result<Value, String> {
        let mut connection = ctx
            .services()
            .db()
            .0
            .acquire()
            .await
            .map_err(|error| error.to_string())?;
        let mut score =
            crate::database::local::scores::rows::load_score(&mut connection, "score-1").await?;
        let clip: luma_patterns::Clip = serde_json::from_value(json!({
            "name": "Wash",
            "start": 0.0,
            "duration": 8.0,
            "seed": 1,
            "selection": {"all": true},
            "z_index": 0,
            "blend_mode": "replace",
            "graph": {"version": 5, "nodes": {"color1": {"kind": "color", "inputs": {"color": [1.0, 0.5, 0.0]}}}}
        }))
        .map_err(|error| error.to_string())?;
        score.clips.insert("clip-1".into(), clip);
        crate::database::local::scores::rows::save_score(&mut connection, "score-1", &score)
            .await?;
        Ok(json!({"saved": true}))
    }
}

#[tokio::test]
async fn a_track_turn_that_saves_clips_says_so_after_the_tool_call() {
    let fixture = fixture().await;
    let track = ThreadScope::track("track-1", "venue-1", "score-1");
    let service = AgentService::new(fixture.services.clone())
        .with_model(Arc::new(ScriptedModel::new(vec![
            reply_step("Nothing to change."),
            call_step("score-write-1", "write_score_clip", "{}"),
            reply_step("Added a warm wash."),
        ])))
        .with_tools(ToolRegistry::new(vec![Arc::new(WriteScoreClip)]));
    let prompt = |text: &str| UserPrompt {
        text: text.into(),
        context: Some(TurnContext {
            scope: Some(track.clone()),
            page: None,
            editor: None,
            perform: None,
            comments: Vec::new(),
            tabs: Vec::new(),
        }),
        attachments: Vec::new(),
    };
    let changed = |events: &[TurnEvent]| events.contains(&TurnEvent::DocumentChanged);
    let talked = drain(&mut service.turn(&fixture.thread_id, prompt("Hello"))).await;
    assert!(!changed(&talked), "{talked:#?}");
    let wrote = drain(&mut service.turn(&fixture.thread_id, prompt("Add a wash"))).await;
    let tool_end = wrote
        .iter()
        .position(|event| matches!(event, TurnEvent::ToolCallEnded { .. }))
        .expect("tool call ended");
    let doc_changed = wrote
        .iter()
        .position(|event| matches!(event, TurnEvent::DocumentChanged))
        .expect("document changed");
    let msg_end = wrote
        .iter()
        .position(|event| matches!(event, TurnEvent::MessageEnded { .. }))
        .expect("message ended");
    assert!(
        tool_end < doc_changed && doc_changed < msg_end,
        "score edits should emit DocumentChanged right after the tool call: {wrote:#?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn native_parallel_children_do_not_block_parent_tools() {
    use std::os::unix::fs::PermissionsExt;
    struct Gate {
        started: tokio::sync::Semaphore,
        release: tokio::sync::Semaphore,
        cancel_release: tokio::sync::Semaphore,
        cancel_started: tokio::sync::mpsc::UnboundedSender<String>,
        cancel_dropped: tokio::sync::mpsc::UnboundedSender<String>,
        late_completions: std::sync::atomic::AtomicUsize,
    }
    struct CancelWitness {
        thread_id: String,
        dropped: tokio::sync::mpsc::UnboundedSender<String>,
    }
    impl Drop for CancelWitness {
        fn drop(&mut self) {
            let _ = self.dropped.send(self.thread_id.clone());
        }
    }
    #[async_trait]
    impl Tool for Gate {
        fn name(&self) -> &'static str {
            "python"
        }
        fn description(&self) -> std::borrow::Cow<'static, str> {
            "Causal test gate".into()
        }
        fn schema(&self) -> Value {
            json!({"type":"object"})
        }
        async fn call(&self, ctx: &ToolContext<'_>, args: Value) -> Result<Value, String> {
            if args["cancel"] == true {
                let _witness = CancelWitness {
                    thread_id: ctx.thread_id.to_owned(),
                    dropped: self.cancel_dropped.clone(),
                };
                self.cancel_started.send(ctx.thread_id.to_owned()).unwrap();
                self.cancel_release.acquire().await.unwrap().forget();
                self.late_completions
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                return Ok(json!({"unexpectedLateReply":true}));
            }
            if args["child"] == true {
                self.started.add_permits(1);
                self.release.acquire().await.unwrap().forget();
            } else {
                self.started.acquire_many(2).await.unwrap().forget();
                self.release.add_permits(2);
            }
            Ok(json!({"ok":true}))
        }
    }
    let fixture = fixture().await;
    sqlx::query(
        "UPDATE agent_threads SET engine='codex', model='gpt-6-astra', effort=NULL WHERE id=?",
    )
    .bind(&fixture.thread_id)
    .execute(fixture.pool())
    .await
    .unwrap();
    let executable = fixture._dir.path().join("scripted-codex");
    std::fs::write(&executable, r#"#!/usr/bin/env python3
import json,sys,uuid,os,pathlib
read=lambda: json.loads(sys.stdin.readline())
def send(x): print(json.dumps(x),flush=True)
def call(id,name,args): send({'id':id,'method':'item/tool/call','params':{'callId':id,'tool':name,'arguments':args}})
assert read()['method']=='initialize'
send({'id':1,'result':{}})
assert read()['method']=='initialized'
assert read()['method']=='account/read'
send({'id':4,'result':{'account':{'type':'chatgpt'}}})
assert read()['method']=='model/list'
send({'id':6,'result':{'data':[{'model':'gpt-6-astra','inputModalities':['text','image']}]}})
assert read()['method']=='config/read'
send({'id':5,'result':{'config':{}}})
start=read()
assert start['method'] in ['thread/start','thread/resume']
assert 'Listening to recordings' not in start['params']['developerInstructions']
for tool in start['params']['dynamicTools']:
    assert 'luma.audio.emit(' not in tool['description']
    assert tool['inputSchema']['type']=='object', tool
    assert 'anyOf' not in tool['inputSchema'], tool
send({'id':2,'result':{'thread':{'id':str(uuid.uuid4())}}})
turn=read()
send({'id':3,'result':{}})
prompt=turn['params']['input'][0]['text']
if 'CANCEL_CHILD' in prompt:
    pathlib.Path(__file__).with_name('cancel-' + str(os.getpid()) + '.pid').write_text(str(os.getpid()))
    call('cancel-child-read','python',{'cancel':True})
    read()
    pathlib.Path(__file__).with_name('late-reply-' + str(os.getpid())).touch()
elif 'CANCEL_PARENT' in prompt:
    call('cancel-child-a','subagent',{'description':'Cancel first child','task':'CANCEL_CHILD'})
    call('cancel-child-b','subagent',{'description':'Cancel second child','task':'CANCEL_CHILD'})
    read()
    read()
elif 'EARLY_DONE' in prompt:
    call('unfinished','python',{'child':True})
elif 'GATED_CHILD' in turn['params']['input'][0]['text']:
    call('child-read','python',{'child':True})
    assert read()['result']['success']
else:
    call('child-a','subagent',{'description':'First child','task':'GATED_CHILD'})
    call('child-b','subagent',{'description':'Second child','task':'GATED_CHILD'})
    call('parent-read','python',{'child':False})
    replies=[read(),read(),read()]
    assert {x['id'] for x in replies}=={'child-a','child-b','parent-read'}
    assert all(x['result']['success'] for x in replies), replies
send({'method':'item/agentMessage/delta','params':{'delta':'Finished.'}})
send({'method':'item/completed','params':{'item':{'type':'agentMessage','phase':'final_answer','text':'Finished.'}}})
send({'method':'turn/completed','params':{'turn':{'status':'completed'}}})
"#).unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    struct RestoreEnv(Option<std::ffi::OsString>);
    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            if let Some(value) = &self.0 {
                std::env::set_var("LUMA_CODEX_EXECUTABLE", value);
            } else {
                std::env::remove_var("LUMA_CODEX_EXECUTABLE");
            }
        }
    }
    let _cli_env = CLI_ENV.lock().await;
    let _restore = RestoreEnv(std::env::var_os("LUMA_CODEX_EXECUTABLE"));
    std::env::set_var("LUMA_CODEX_EXECUTABLE", &executable);
    let (cancel_started, mut starts) = tokio::sync::mpsc::unbounded_channel();
    let (cancel_dropped, mut drops) = tokio::sync::mpsc::unbounded_channel();
    let gate = Arc::new(Gate {
        started: tokio::sync::Semaphore::new(0),
        release: tokio::sync::Semaphore::new(0),
        cancel_release: tokio::sync::Semaphore::new(0),
        cancel_started,
        cancel_dropped,
        late_completions: std::sync::atomic::AtomicUsize::new(0),
    });
    let service = AgentService::new(fixture.services.clone()).with_tools(ToolRegistry::new(vec![
        Arc::new(super::tools::subagent::SubagentTool),
        gate.clone(),
    ]));
    let mut stream = service.turn(
        &fixture.thread_id,
        "Run concurrent children".to_string().into(),
    );
    let events = tokio::time::timeout(std::time::Duration::from_secs(15), drain(&mut stream))
        .await
        .expect("parent read must release both children without deadlock");
    assert_eq!(
        events.last(),
        Some(&TurnEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        "{events:#?}"
    );
    let snapshot = crate::database::local::agent_threads::get_thread(
        fixture.pool(),
        &fixture.thread_id,
        TEST_OWNER,
    )
    .await
    .unwrap();
    let transcript = Transcript::from_rows(&snapshot.messages).unwrap();
    let calls: Vec<_> = transcript
        .messages
        .iter()
        .flat_map(|m| &m.parts)
        .filter_map(|p| match p {
            AgentChatPart::Tool(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 3);
    assert!(
        calls.iter().all(|t| t.output.is_some()),
        "overlapping tool replies must all persist"
    );
    for child in children_of(fixture.pool(), &fixture.thread_id).await {
        assert!(!fixture.services.subagents.is_running(&child));
    }
    let mut stream = service.turn(&fixture.thread_id, "EARLY_DONE".to_string().into());
    let events = tokio::time::timeout(std::time::Duration::from_secs(15), drain(&mut stream))
        .await
        .unwrap();
    assert!(
        matches!(events.last(), Some(TurnEvent::TurnEnded { outcome: TurnOutcome::Failed { message } }) if message.contains("unfinished tool calls")),
        "{events:#?}"
    );
    assert!(events.iter().any(|event| matches!(event, TurnEvent::ToolCallEnded { call_id, output: ToolResult::Failed { message } } if call_id == "unfinished" && message.contains("cancelled"))));

    // Dropping the actual native parent stream is a different branch from
    // premature provider Done: no reader remains to consume terminal events.
    // Observe the children's owned tool futures and processes directly instead.
    let head_before = live_clips(&fixture).await;
    let mut stream = service.turn(&fixture.thread_id, "CANCEL_PARENT".to_string().into());
    let children = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        let mut children = std::collections::BTreeSet::new();
        while children.len() < 2 {
            tokio::select! {
                child = starts.recv() => { children.insert(child.expect("child gate entered")); }
                event = stream.next() => { assert!(event.is_some(), "parent ended before both children blocked"); }
            }
        }
        children
    }).await.expect("both native child turns must enter their tool gates");
    let pids: Vec<i32> = std::fs::read_dir(fixture._dir.path())
        .unwrap()
        .filter_map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            (name.starts_with("cancel-") && name.ends_with(".pid")).then(|| {
                std::fs::read_to_string(entry.path())
                    .unwrap()
                    .parse()
                    .unwrap()
            })
        })
        .collect();
    assert_eq!(
        pids.len(),
        2,
        "both actual native child processes were running"
    );
    for child in &children {
        assert!(fixture.services.subagents.is_running(child));
        assert_eq!(open_drafts(fixture.pool(), child).await, 1);
    }
    assert_eq!(live_clips(&fixture).await, head_before);
    drop(stream);
    let cancelled = std::collections::BTreeSet::from([
        drops.try_recv().expect("first child future dropped"),
        drops.try_recv().expect("second child future dropped"),
    ]);
    assert_eq!(
        cancelled, children,
        "parent drop cancelled both child tool futures synchronously"
    );
    for child in &children {
        assert!(!fixture.services.subagents.is_running(child));
    }
    gate.cancel_release.add_permits(2);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            // SAFETY: signal zero only probes these child PIDs; it sends no signal.
            if pids.iter().all(|pid| unsafe { libc::kill(*pid, 0) } == -1) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both native child processes must be reaped after cancellation");
    assert_eq!(
        gate.late_completions
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert!(
        std::fs::read_dir(fixture._dir.path())
            .unwrap()
            .all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("late-reply-")),
        "cancelled native tools must never send a late result"
    );
    for child in &children {
        assert_eq!(open_drafts(fixture.pool(), child).await, 1);
    }
    assert_eq!(
        live_clips(&fixture).await,
        head_before,
        "cancelled children never published live changes"
    );
}

async fn rows_on_disk(fixture: &Fixture) -> Transcript {
    let rows = crate::database::local::agent_threads::list_messages(
        fixture.pool(),
        &fixture.thread_id,
        TEST_OWNER,
    )
    .await
    .expect("messages");
    Transcript::from_rows(&rows).expect("transcript")
}

async fn relaunch(fixture: &Fixture) {
    fixture
        .services
        .recover_open_agent_messages()
        .await
        .expect("recovered");
}

#[tokio::test]
async fn recovery_leaves_the_row_of_a_turn_still_running() {
    let fixture = fixture().await;
    quit_after_the_tool_result(&fixture).await;
    let live = super::engine::state::RunLease::acquire(
        fixture.services.storage().path(),
        &fixture.thread_id,
        Some(TEST_OWNER),
    )
    .expect("lease");

    relaunch(&fixture).await;
    assert_eq!(rows_on_disk(&fixture).await.messages.len(), 1);

    drop(live);
    relaunch(&fixture).await;
    assert_eq!(rows_on_disk(&fixture).await.messages.len(), 2);
}

/// The script's first step, then a model that never answers: the quit lands
/// while the second step waits on the network. A scripted second step would
/// be ready in the same poll that emits `StepStarted`, and the turn could
/// finish before the reader saw the event and dropped it.
struct ThenSilent(ScriptedModel, std::sync::atomic::AtomicBool);

impl super::model::ModelClient for ThenSilent {
    fn stream(
        &self,
        request: super::model::ModelRequest,
    ) -> futures_util::stream::BoxStream<'static, Result<ModelEvent, super::model::ModelError>>
    {
        if self.1.swap(true, std::sync::atomic::Ordering::SeqCst) {
            futures_util::stream::pending().boxed()
        } else {
            self.0.stream(request)
        }
    }
}

async fn quit_after_the_tool_result(fixture: &Fixture) {
    let first = tool_then_reply().into_iter().take(1).collect();
    let service = AgentService::new(fixture.services.clone())
        .with_model(Arc::new(ThenSilent(
            ScriptedModel::new(first),
            std::sync::atomic::AtomicBool::new(false),
        )))
        .with_tools(ToolRegistry::new(vec![Arc::new(EchoTool)]));
    let mut stream = service.turn(&fixture.thread_id, "make it dark".to_string().into());
    let mut ended = false;
    while let Some(event) = stream.next().await {
        match event {
            TurnEvent::ToolCallEnded { .. } => ended = true,
            TurnEvent::StepStarted if ended => break,
            TurnEvent::TurnEnded { outcome } => panic!("the turn ended first: {outcome:?}"),
            _ => {}
        }
    }
    drop(stream);
}

#[tokio::test]
async fn a_quit_after_a_tool_result_keeps_the_step_and_its_result() {
    let fixture = fixture().await;
    quit_after_the_tool_result(&fixture).await;
    assert_eq!(
        rows_on_disk(&fixture).await.messages.len(),
        1,
        "a running turn must not write its synced row at every step"
    );

    relaunch(&fixture).await;
    let transcript = rows_on_disk(&fixture).await;
    assert_eq!(transcript.messages.len(), 2, "{transcript:#?}");
    let assistant = &transcript.messages[1];
    assert_eq!(assistant.role, Role::Assistant);
    let tool = assistant
        .parts
        .iter()
        .find_map(|part| match part {
            AgentChatPart::Tool(tool) => Some(tool),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the tool call was lost: {assistant:#?}"));
    assert_eq!(tool.state, ToolState::OutputAvailable);
    assert_eq!(tool.output, Some(json!({ "echoed": { "value": "hi" } })));
    assert!(
        transcript.unfinished(),
        "a turn cut off after a tool step must read as unfinished"
    );
}

#[tokio::test]
async fn resume_continues_the_open_row_from_the_saved_rows() {
    let fixture = fixture().await;
    quit_after_the_tool_result(&fixture).await;
    relaunch(&fixture).await;
    let open_row = rows_on_disk(&fixture).await.messages[1].id.clone();

    let scripted = Arc::new(ScriptedModel::new(vec![reply_step("resumed")]));
    let service = AgentService::new(fixture.services.clone())
        .with_model(Arc::clone(&scripted) as Arc<dyn super::model::ModelClient>)
        .with_tools(ToolRegistry::new(vec![Arc::new(EchoTool)]));
    let events = drain(&mut service.resume(&fixture.thread_id)).await;
    assert_eq!(
        events.last(),
        Some(&TurnEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        "{events:#?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TurnEvent::MessageStarted { .. })),
        "a resume writes into the open row, and asks nothing new: {events:#?}"
    );

    let request = &scripted.requests()[0];
    let last = request.messages.last().expect("messages");
    assert!(matches!(
        last.content.as_slice(),
        [super::model::ContentBlock::ToolResult {
            is_error: false,
            ..
        }]
    ));

    let transcript = rows_on_disk(&fixture).await;
    assert_eq!(transcript.messages.len(), 2, "{transcript:#?}");
    assert_eq!(transcript.messages[1].id, open_row);
    assert_eq!(transcript.messages[1].text(), "resumed");
    assert!(!transcript.unfinished());
}

struct HangTool;

#[async_trait]
impl Tool for HangTool {
    fn name(&self) -> &'static str {
        "hang"
    }

    fn description(&self) -> std::borrow::Cow<'static, str> {
        "Never return.".into()
    }

    fn schema(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn call(&self, _ctx: &ToolContext<'_>, _args: Value) -> Result<Value, String> {
        std::future::pending().await
    }
}

async fn quit_during_a_tool(fixture: &Fixture) {
    let service = AgentService::new(fixture.services.clone())
        .with_model(Arc::new(ScriptedModel::new(vec![call_step(
            "call_1", "hang", "{}",
        )])))
        .with_tools(ToolRegistry::new(vec![Arc::new(HangTool)]));
    let mut stream = service.turn(&fixture.thread_id, "go".to_string().into());
    let drive = async { while stream.next().await.is_some() {} };
    let saved = async {
        loop {
            let open = crate::database::local::agent_threads::open_message(
                fixture.pool(),
                &fixture.thread_id,
                TEST_OWNER,
            )
            .await
            .expect("open row");
            if open.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        () = drive => panic!("the turn ended although its tool never returns"),
        () = saved => {}
    }
    drop(stream);
}

#[tokio::test]
async fn resume_answers_a_call_cut_off_by_a_quit_as_interrupted() {
    let fixture = fixture().await;
    quit_during_a_tool(&fixture).await;
    relaunch(&fixture).await;
    assert!(rows_on_disk(&fixture).await.unfinished());

    let scripted = Arc::new(ScriptedModel::new(vec![reply_step("picking up")]));
    let service = AgentService::new(fixture.services.clone())
        .with_model(Arc::clone(&scripted) as Arc<dyn super::model::ModelClient>)
        .with_tools(ToolRegistry::new(vec![Arc::new(HangTool)]));
    let events = drain(&mut service.resume(&fixture.thread_id)).await;
    assert_eq!(
        events.last(),
        Some(&TurnEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        "{events:#?}"
    );
    let request = &scripted.requests()[0];
    assert!(
        matches!(
            request
                .messages
                .last()
                .map(|message| message.content.as_slice()),
            Some([super::model::ContentBlock::ToolResult { is_error: true, .. }])
        ),
        "the provider must see the cut-off call answered: {:#?}",
        request.messages
    );
    let transcript = rows_on_disk(&fixture).await;
    let AgentChatPart::Tool(tool) = transcript.messages[1]
        .parts
        .iter()
        .find(|part| matches!(part, AgentChatPart::Tool(_)))
        .expect("tool part")
    else {
        unreachable!()
    };
    assert_eq!(tool.error_text.as_deref(), Some(transcript::INTERRUPTED));
    assert!(!transcript.unfinished());
}

#[tokio::test]
async fn a_recorded_stop_is_not_offered_for_resume() {
    let fixture = fixture().await;
    quit_during_a_tool(&fixture).await;
    let service = agent(&fixture, Vec::new());

    let transcript = service
        .record_stop(&fixture.thread_id)
        .await
        .expect("stop recorded");
    assert!(!transcript.unfinished(), "{transcript:#?}");
    assert_eq!(rows_on_disk(&fixture).await, transcript);
    let events = drain(&mut service.resume(&fixture.thread_id)).await;
    assert!(
        matches!(
            events.last(),
            Some(TurnEvent::TurnEnded {
                outcome: TurnOutcome::Failed { .. }
            })
        ),
        "a stopped turn has nothing to resume: {events:#?}"
    );
}

/// A provider that refuses every request the way a gateway does: an HTTP
/// status and a JSON body.
struct Refusing(u16, &'static str);

impl super::model::ModelClient for Refusing {
    fn stream(
        &self,
        _: super::model::ModelRequest,
    ) -> futures_util::stream::BoxStream<'static, Result<ModelEvent, super::model::ModelError>>
    {
        let error = super::model::ModelError::Status {
            provider: super::model::Provider::OPENROUTER.as_str(),
            status: self.0,
            body: self.1.into(),
        };
        futures_util::stream::once(async move { Err(error) }).boxed()
    }
}

/// A provider that starts answering, then breaks off with an error frame.
struct Cut(&'static str);

impl super::model::ModelClient for Cut {
    fn stream(
        &self,
        _: super::model::ModelRequest,
    ) -> futures_util::stream::BoxStream<'static, Result<ModelEvent, super::model::ModelError>>
    {
        let error = super::model::ModelError::Status {
            provider: super::model::Provider::OPENROUTER.as_str(),
            status: 200,
            body: r#"{"message":"Overloaded"}"#.into(),
        };
        futures_util::stream::iter([Ok(ModelEvent::TextDelta(self.0.into())), Err(error)]).boxed()
    }
}

fn folded(events: &[TurnEvent]) -> Transcript {
    let mut transcript = Transcript::default();
    for event in events {
        apply(&mut transcript, event);
    }
    transcript
}

fn failure_of(events: &[TurnEvent]) -> &str {
    match events.last() {
        Some(TurnEvent::TurnEnded {
            outcome: TurnOutcome::Failed { message },
        }) => message,
        _ => panic!("the turn did not fail: {events:#?}"),
    }
}

#[tokio::test]
async fn a_refused_request_leaves_its_reason_on_the_thread_and_resumes() {
    let fixture = fixture().await;
    let refused = AgentService::new(fixture.services.clone())
        .with_model(Arc::new(Refusing(
            404,
            r#"{"error":{"message":"No endpoints found matching your data policy.","code":404}}"#,
        )))
        .with_tools(ToolRegistry::new(vec![Arc::new(EchoTool)]));
    let events =
        drain(&mut refused.turn(&fixture.thread_id, "make it dark".to_string().into())).await;
    let reason = "OpenRouter: No endpoints found matching your data policy.";
    assert_eq!(failure_of(&events), reason);

    // What a relaunch reads is what the host was shown: the prompt, then a
    // row that says why nothing answered it.
    let stored = rows_on_disk(&fixture).await;
    assert_eq!(stored.messages.len(), 2, "{stored:#?}");
    assert_eq!(stored.failure(), Some(reason));
    assert!(stored.unfinished(), "a failed turn can be resumed");
    let heard = folded(&events);
    assert_eq!(heard.failure(), Some(reason));
    assert_eq!(heard.head_message_id(), stored.head_message_id());
    assert!(
        crate::database::local::agent_threads::open_message(
            fixture.pool(),
            &fixture.thread_id,
            TEST_OWNER
        )
        .await
        .expect("open row")
        .is_none(),
        "the failed row is closed"
    );

    let working = agent(&fixture, vec![reply_step("Dark now.")]);
    let events = drain(&mut working.resume(&fixture.thread_id)).await;
    assert_eq!(
        events.last(),
        Some(&TurnEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        "{events:#?}"
    );
    let resumed = rows_on_disk(&fixture).await;
    assert_eq!(resumed.messages.len(), 2, "the failed row was continued");
    assert_eq!(resumed.failure(), None);
    assert!(!resumed.unfinished(), "{resumed:#?}");
    assert_eq!(resumed.messages[1].text(), "Dark now.");
}

/// Resuming a failed turn retries it. A retry that fails again replaces the
/// reason rather than adding a second, and one that says nothing has not
/// answered, whatever the row said before the failure.
#[tokio::test]
async fn a_retried_failure_says_why_once_and_an_empty_retry_is_no_answer() {
    let fixture = fixture().await;
    let failures = |transcript: &Transcript| {
        transcript.messages[1]
            .parts
            .iter()
            .filter(|part| matches!(part, AgentChatPart::Failed { .. }))
            .count()
    };
    let service = |model: Arc<dyn super::model::ModelClient>| {
        AgentService::new(fixture.services.clone())
            .with_model(model)
            .with_tools(ToolRegistry::new(vec![Arc::new(EchoTool)]))
    };
    let events = drain(
        &mut service(Arc::new(Cut("Let me look.")))
            .turn(&fixture.thread_id, "make it dark".to_string().into()),
    )
    .await;
    assert_eq!(failure_of(&events), "OpenRouter: Overloaded");

    let refused = Arc::new(Refusing(
        404,
        r#"{"error":{"message":"No endpoints found."}}"#,
    ));
    drain(&mut service(refused).resume(&fixture.thread_id)).await;
    let stored = rows_on_disk(&fixture).await;
    assert_eq!(stored.failure(), Some("OpenRouter: No endpoints found."));
    assert_eq!(failures(&stored), 1, "{stored:#?}");

    let events = drain(&mut agent(&fixture, vec![Vec::new()]).resume(&fixture.thread_id)).await;
    assert_eq!(failure_of(&events), "The model sent back an empty reply.");
    let stored = rows_on_disk(&fixture).await;
    assert_eq!(
        stored.failure(),
        Some("The model sent back an empty reply.")
    );
    assert_eq!(failures(&stored), 1, "{stored:#?}");
    assert!(stored.unfinished());

    drain(&mut agent(&fixture, vec![reply_step("Dark now.")]).resume(&fixture.thread_id)).await;
    let stored = rows_on_disk(&fixture).await;
    assert!(!stored.unfinished(), "{stored:#?}");
    assert_eq!(stored.messages.len(), 2);
    assert!(stored.messages[1].text().contains("Dark now."));
}

/// A failure is explained only where a prompt still waits: never on a
/// reply that answered it, nor on a prompt that never reached the disk.
#[test]
fn a_failure_after_the_answer_leaves_the_answer_alone() {
    use super::turn::unanswered;
    let user = |id: &str| AgentChatMessage {
        id: id.into(),
        role: Role::User,
        parts: vec![AgentChatPart::Text {
            text: "make it dark".into(),
        }],
    };
    let mut transcript = Transcript {
        messages: vec![user("u1")],
    };
    assert!(unanswered(&transcript, Some("u1")));
    assert!(
        !unanswered(&transcript, None),
        "the prompt never became durable"
    );

    for event in [
        TurnEvent::MessageStarted {
            id: "a1".into(),
            role: Role::Assistant,
        },
        TurnEvent::StepStarted,
    ] {
        apply(&mut transcript, &event);
    }
    assert!(unanswered(&transcript, Some("u1")), "nothing said yet");
    apply(
        &mut transcript,
        &TurnEvent::TextDelta {
            text: "Dark now.".into(),
        },
    );
    assert!(
        unanswered(&transcript, Some("u1")),
        "the step has not ended"
    );
    apply(
        &mut transcript,
        &TurnEvent::MessageEnded {
            id: "a1".into(),
            stop_reason: StopReason::EndTurn,
            usage: Usage::default(),
            worked_ms: 1,
        },
    );
    assert!(!unanswered(&transcript, Some("a1")), "{transcript:#?}");
}

/// What the gateway conversations looked like when they synced: a prompt and
/// nothing after it. A gateway picked with no key stored fails before the
/// model is asked, which is before any assistant row existed.
#[tokio::test]
async fn a_gateway_turn_without_a_key_says_so_on_the_thread() {
    use crate::agent::engine::catalog::{Selection, Service};
    use crate::agent::model::Provider;
    let fixture = fixture().await;
    // A key in the environment would send this turn to the network.
    std::env::remove_var(Provider::OPENROUTER.spec().key_env);
    let service = AgentService::new(fixture.services.clone())
        .with_tools(ToolRegistry::new(vec![Arc::new(EchoTool)]));
    service
        .set_thread_selection(
            &fixture.thread_id,
            Selection {
                service: Service::OpenRouter,
                model: Some("acme/listed-model".into()),
                effort: None,
            },
        )
        .await
        .expect("a listed gateway model");

    let events =
        drain(&mut service.turn(&fixture.thread_id, "make it dark".to_string().into())).await;
    let reason = "OpenRouter needs an API key. Add one in Settings, then send again.";
    assert_eq!(failure_of(&events), reason);
    let stored = rows_on_disk(&fixture).await;
    assert_eq!(stored.messages.len(), 2, "{stored:#?}");
    assert_eq!(stored.messages[0].role, Role::User);
    assert_eq!(stored.failure(), Some(reason));
}

/// A turn on a person's own server, end to end through the real transport:
/// the reply streams, the tool the model calls runs, and its result goes back
/// as a `tool` message the second request carries. Only that server is asked.
#[tokio::test]
async fn a_custom_endpoint_turn_streams_and_calls_a_tool() {
    use crate::agent::engine::catalog::{Selection, Service};
    use crate::agent::model::fake_server::{FakeServer, Reply};
    let server = FakeServer::start(|request| {
        let answered = request.json()["messages"]
            .as_array()
            .is_some_and(|messages| messages.iter().any(|m| m["role"] == "tool"));
        if answered {
            Reply::Sse(vec![
                json!({ "choices": [{ "index": 0, "delta": { "content": "Dark " } }] }),
                json!({ "choices": [{ "index": 0, "delta": { "content": "now." } }] }),
                json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
                        "usage": { "prompt_tokens": 900, "completion_tokens": 3 } }),
            ])
        } else {
            Reply::Sse(vec![
                json!({ "choices": [{ "index": 0, "delta": { "tool_calls": [
                    { "index": 0, "id": "call_1", "type": "function",
                      "function": { "name": "echo", "arguments": "{\"value\":" } }
                ]}}]}),
                json!({ "choices": [{ "index": 0, "delta": { "tool_calls": [
                    { "index": 0, "function": { "arguments": "\"dark\"}" } }
                ]}}]}),
                json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }] }),
            ])
        }
    })
    .await;
    let fixture = fixture().await;
    crate::database::local::settings::update_setting(
        fixture.pool(),
        crate::settings::key::CUSTOM_BASE_URL,
        &server.url(),
    )
    .await
    .expect("saved");
    let service = AgentService::new(fixture.services.clone())
        .with_tools(ToolRegistry::new(vec![Arc::new(EchoTool)]));
    service
        .set_thread_selection(
            &fixture.thread_id,
            Selection {
                service: Service::Custom,
                model: Some("llama3.1:8b".into()),
                effort: None,
            },
        )
        .await
        .expect("a model the server names");

    let events =
        drain(&mut service.turn(&fixture.thread_id, "make it dark".to_string().into())).await;
    assert!(
        matches!(
            events.last(),
            Some(TurnEvent::TurnEnded {
                outcome: TurnOutcome::Completed
            })
        ),
        "{events:#?}"
    );
    let text: String = events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.ends_with("Dark now."), "{text}");
    assert!(events.iter().any(|event| matches!(
        event,
        TurnEvent::ToolCallStarted { name, input, .. } if name == "echo" && input["value"] == "dark"
    )));

    let requests = server.requests();
    let asked: Vec<_> = requests
        .iter()
        .map(|r| (r.method.as_str(), r.path.as_str()))
        .collect();
    assert_eq!(
        asked,
        [
            ("POST", "/v1/chat/completions"),
            ("POST", "/v1/chat/completions")
        ]
    );
    let first = requests[0].json();
    assert_eq!(first["model"], "llama3.1:8b");
    assert_eq!(first["stream"], true);
    assert_eq!(first["tools"][0]["function"]["name"], "echo");
    let reply = requests[1].json()["messages"]
        .as_array()
        .and_then(|messages| messages.iter().find(|m| m["role"] == "tool").cloned())
        .expect("the tool's result went back");
    assert_eq!(reply["tool_call_id"], "call_1");
}

/// An endpoint that is down fails the turn with where nothing answered. No
/// other provider is tried in its place: keeping prompts on a person's own
/// machine is why they chose it.
#[tokio::test]
async fn an_unreachable_custom_endpoint_says_so_and_runs_nowhere_else() {
    use crate::agent::engine::catalog::{Selection, Service};
    use crate::agent::model::fake_server::FakeServer;
    let address = FakeServer::closed_address().await;
    let fixture = fixture().await;
    crate::database::local::settings::update_setting(
        fixture.pool(),
        crate::settings::key::CUSTOM_BASE_URL,
        &format!("http://{address}/v1"),
    )
    .await
    .expect("saved");
    let service = AgentService::new(fixture.services.clone())
        .with_tools(ToolRegistry::new(vec![Arc::new(EchoTool)]));
    service
        .set_thread_selection(
            &fixture.thread_id,
            Selection {
                service: Service::Custom,
                model: Some("llama3.1:8b".into()),
                effort: None,
            },
        )
        .await
        .expect("a model the server names");

    let events =
        drain(&mut service.turn(&fixture.thread_id, "make it dark".to_string().into())).await;
    let reason = failure_of(&events);
    assert!(
        reason.starts_with(&format!(
            "Couldn't reach Custom endpoint: nothing answered at {address}"
        )),
        "{reason}"
    );
    assert_eq!(rows_on_disk(&fixture).await.failure(), Some(reason));
}

/// A custom endpoint nobody gave an address is said so, before any request.
#[tokio::test]
async fn a_custom_endpoint_without_an_address_says_so() {
    use crate::agent::engine::catalog::{Selection, Service};
    let fixture = fixture().await;
    let service = AgentService::new(fixture.services.clone())
        .with_tools(ToolRegistry::new(vec![Arc::new(EchoTool)]));
    service
        .set_thread_selection(
            &fixture.thread_id,
            Selection {
                service: Service::Custom,
                model: Some("llama3.1:8b".into()),
                effort: None,
            },
        )
        .await
        .expect("a model the server names");
    let events =
        drain(&mut service.turn(&fixture.thread_id, "make it dark".to_string().into())).await;
    assert_eq!(
        failure_of(&events),
        "Custom endpoint has no address. Add one in Settings, then send again."
    );
}

#[tokio::test]
async fn a_batch_only_model_is_refused_before_it_is_asked() {
    use crate::agent::engine::catalog::{Selection, Service};
    let fixture = fixture().await;
    let scripted = Arc::new(ScriptedModel::new(vec![reply_step("never sent")]));
    let service = AgentService::new(fixture.services.clone()).with_model(scripted.clone());
    service
        .set_thread_selection(
            &fixture.thread_id,
            Selection {
                service: Service::OpenRouter,
                model: Some("acme/listed-model:batch".into()),
                effort: None,
            },
        )
        .await
        .expect("saved by a build that listed batch rows");

    let events =
        drain(&mut service.turn(&fixture.thread_id, "make it dark".to_string().into())).await;
    assert!(
        failure_of(&events).contains("batch job"),
        "{}",
        failure_of(&events)
    );
    assert!(scripted.requests().is_empty(), "no request was made");
    assert_eq!(
        rows_on_disk(&fixture).await.failure(),
        Some(failure_of(&events))
    );
}

/// An engine that ends its run having said nothing has not answered: the
/// turn fails with a reason instead of completing on a blank row.
#[tokio::test]
async fn an_empty_reply_fails_the_turn_with_a_reason() {
    let fixture = fixture().await;
    let service = agent(&fixture, vec![Vec::new(), reply_step("Dark now.")]);
    let events =
        drain(&mut service.turn(&fixture.thread_id, "make it dark".to_string().into())).await;
    let reason = "The model sent back an empty reply.";
    assert_eq!(failure_of(&events), reason);
    let stored = rows_on_disk(&fixture).await;
    assert_eq!(stored.failure(), Some(reason));
    assert_eq!(
        stored.requests().count(),
        1,
        "the empty step is still on record: {stored:#?}"
    );

    let events = drain(&mut service.resume(&fixture.thread_id)).await;
    assert_eq!(
        events.last(),
        Some(&TurnEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        "{events:#?}"
    );
    assert_eq!(rows_on_disk(&fixture).await.messages[1].text(), "Dark now.");
}

#[tokio::test]
async fn the_context_gauge_moves_at_every_step() {
    let fixture = fixture().await;
    let step = |mut events: Vec<ModelEvent>, prompt: u64| {
        if let Some(ModelEvent::StepEnded { usage, .. }) = events.last_mut() {
            usage.cache_read_input_tokens = prompt;
        }
        events
    };
    let service = agent(
        &fixture,
        vec![
            step(call_step("call_1", "echo", r#"{"value":"hi"}"#), 20_000),
            step(reply_step("done"), 30_000),
        ],
    );
    let mut stream = service.turn(&fixture.thread_id, "go".to_string().into());
    let mut live = Transcript::default();
    let mut readings = Vec::new();
    while let Some(event) = stream.next().await {
        transcript::apply(&mut live, &event);
        let ended = matches!(event, TurnEvent::StepEnded { .. });
        if ended {
            readings.push(live.last_request().expect("a step").prompt_tokens());
        }
    }
    assert_eq!(readings.len(), 2, "one reading per step");
    assert!(
        readings[0] < readings[1],
        "the gauge did not move between steps: {readings:?}"
    );
}

/// A stand-in `claude` for a whole turn: it calls `echo`, takes the steer the
/// test sends while the call runs, reports the request's usage, replays the
/// steer where it took it, and answers. Started without `--model` it is only
/// asked for its models, so a turn that ran no named model never gets one.
const FAKE_CLAUDE: &str = r#"#!/usr/bin/env python3
import json,sys
if 'auth' in sys.argv:
    print(json.dumps({'loggedIn':True,'authMethod':'claude.ai'})); sys.exit(0)
read=lambda: json.loads(sys.stdin.readline())
def send(x): print(json.dumps(x),flush=True)
assert read()['request']['subtype']=='initialize'
if '--model' not in sys.argv:
    send({'type':'control_response','response':{'request_id':'initialize','subtype':'success','response':{'models':[{'value':'default','resolvedModel':'claude-sonnet-5','displayName':'Default (recommended)'},{'value':'claude-sonnet-5','resolvedModel':'claude-sonnet-5','displayName':'Sonnet 5'}]}}})
    sys.exit(0)
import pathlib
pathlib.Path(__file__).with_name('model').write_text(sys.argv[sys.argv.index('--model')+1])
send({'type':'control_response','response':{'request_id':'initialize','subtype':'success','response':{}}})
assert read()['type']=='user'
send({'type':'system','subtype':'init','session_id':'native','model':'claude-sonnet-5'})
if pathlib.Path(__file__).with_name('silent').exists():
    send({'type':'result','is_error':False,'result':'','usage':{'input_tokens':5,'output_tokens':0}})
    sys.stdin.readline()
    sys.exit()
send({'type':'control_request','request_id':'call','request':{'subtype':'mcp_message','server_name':'luma','message':{'id':1,'method':'tools/call','params':{'name':'echo','arguments':{'value':'hi'}}}}})
steer=None
reply=None
while steer is None or reply is None:
    line=read()
    if line['type']=='user': steer=line
    else: reply=line
content=steer['message']['content']
assert content[0]=={'type':'text','text':'darker'}, content
assert content[1]['text'].startswith('<editor-context>') and 'Playhead: 40.25 s' in content[1]['text'], content
send({'type':'stream_event','parent_tool_use_id':None,'event':{'type':'message_start','message':{'usage':{'input_tokens':10,'cache_read_input_tokens':9000}}}})
send({'type':'stream_event','parent_tool_use_id':None,'event':{'type':'message_delta','usage':{'output_tokens':20}}})
send({'type':'user','uuid':steer['uuid'],'isReplay':True,'parent_tool_use_id':None,'message':steer['message']})
send({'type':'stream_event','parent_tool_use_id':None,'event':{'delta':{'type':'text_delta','text':'darker it is'}}})
send({'type':'stream_event','parent_tool_use_id':None,'event':{'type':'message_start','message':{'usage':{'input_tokens':10,'cache_read_input_tokens':9500}}}})
send({'type':'stream_event','parent_tool_use_id':None,'event':{'type':'message_delta','usage':{'output_tokens':5}}})
send({'type':'result','is_error':False,'result':'darker it is','usage':{'input_tokens':20,'output_tokens':25},'modelUsage':{'claude-sonnet-5':{'contextWindow':200000}}})
sys.stdin.readline()
"#;

#[tokio::test]
async fn a_claude_turn_places_its_steer_where_the_cli_took_it_and_checkpoints() {
    let _cli_env = CLI_ENV.lock().await;
    let fixture = fixture().await;
    let fake = fixture._dir.path().join("claude");
    std::fs::write(&fake, FAKE_CLAUDE).expect("fake claude");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    std::env::set_var("LUMA_CLAUDE_EXECUTABLE", &fake);
    sqlx::query("UPDATE agent_threads SET engine = 'claude', model = NULL WHERE id = ?")
        .bind(&fixture.thread_id)
        .execute(fixture.pool())
        .await
        .expect("claude thread");

    let service = AgentService::new(fixture.services.clone())
        .with_tools(ToolRegistry::new(vec![Arc::new(EchoTool)]));
    let mut stream = service.turn(&fixture.thread_id, "make it dark".to_string().into());
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        if matches!(event, TurnEvent::ToolCallStarted { .. }) {
            stream.steer(prompt_at("darker", 40.25));
        }
        events.push(event);
    }
    std::env::remove_var("LUMA_CLAUDE_EXECUTABLE");
    assert_eq!(
        events.last(),
        Some(&TurnEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        "{events:#?}"
    );

    let transcript = rows_on_disk(&fixture).await;
    let shape: Vec<_> = transcript
        .messages
        .iter()
        .map(|message| (message.role, message.text()))
        .collect();
    assert_eq!(
        shape,
        vec![
            (Role::User, "make it dark".to_string()),
            (Role::Assistant, String::new()),
            (Role::User, "darker".to_string()),
            (Role::Assistant, "darker it is".to_string()),
        ],
        "the steer sits after the call it followed: {transcript:#?}"
    );
    assert!(matches!(
        &transcript.messages[1].parts[..],
        [
            AgentChatPart::StepStart,
            AgentChatPart::Tool(_),
            AgentChatPart::ProviderMessage { .. }
        ]
    ));
    let steered = super::context::of_message(&transcript.messages[2]).expect("context part");
    assert_eq!(steered.editor.expect("editor").playhead.seconds, 40.25);
    let prompts: Vec<_> = transcript.requests().map(|r| r.prompt_tokens()).collect();
    assert_eq!(prompts, vec![9010, 9510]);
    assert!(!transcript.unfinished(), "{transcript:#?}");

    let ran = std::fs::read_to_string(fixture._dir.path().join("model")).expect("a named model");
    assert!(!ran.is_empty());
    let lease = super::engine::state::RunLease::acquire(
        fixture.services.storage().path(),
        &fixture.thread_id,
        Some(TEST_OWNER),
    )
    .expect("lease");
    let resumed = lease
        .resume(
            super::engine::Engine::Claude,
            &Some(ran),
            transcript.head_message_id().as_deref(),
        )
        .expect("checkpoint read")
        .expect("checkpoint at the head");
    assert_eq!(resumed.id, "native");
    drop(lease);

    // The CLI reports a blank result when the model said nothing: that is
    // no answer, whatever frame it came in.
    std::env::set_var("LUMA_CLAUDE_EXECUTABLE", &fake);
    std::fs::write(fixture._dir.path().join("silent"), "").expect("silent");
    let events = drain(&mut service.turn(&fixture.thread_id, "and now?".to_string().into())).await;
    std::env::remove_var("LUMA_CLAUDE_EXECUTABLE");
    assert_eq!(failure_of(&events), "The model sent back an empty reply.");
    assert_eq!(
        rows_on_disk(&fixture).await.failure(),
        Some("The model sent back an empty reply.")
    );
}

const FAKE_AGY: &str = r#"#!/usr/bin/env python3
import json,sys,pathlib,urllib.request
if sys.argv[1]=='models':
    print('carbon-low\tCarbon (Low)\ncarbon-high\tCarbon (High)')
    sys.exit()
read=lambda: json.loads(sys.stdin.readline())
def send(x): print(json.dumps(x),flush=True)
assert read()['method']=='initialize'
send({'jsonrpc':'2.0','id':1,'result':{}})
new=read()
if pathlib.Path(__file__).with_name('signed-out').exists():
    send({'jsonrpc':'2.0','id':2,'error':{'code':-32000,'message':'Authentication required'}})
    sys.exit()
send({'jsonrpc':'2.0','id':2,'result':{'sessionId':'native','models':{'currentModelId':'carbon-low','availableModels':[{'modelId':'carbon-low'},{'modelId':'carbon-high'}]}}})
model=read()
assert model['params']['modelId']=='carbon-high', model
send({'jsonrpc':'2.0','id':model['id'],'result':{}})
prompt=read()
assert prompt['method']=='session/prompt', prompt
if not pathlib.Path(__file__).with_name('silent').exists():
    server=new['params']['mcpServers'][0]
    send({'jsonrpc':'2.0','id':'p','method':'session/request_permission','params':{
        'toolCall':{'name':'mcp_luma_echo'},
        'options':[{'optionId':'allow','kind':'allow_once'},{'optionId':'deny','kind':'reject_once'}]}})
    assert read()['result']['outcome']['optionId']=='allow'
    headers={h['name']:h['value'] for h in server['headers']}
    headers['Content-Type']='application/json'
    body=json.dumps({'jsonrpc':'2.0','id':1,'method':'tools/call','params':{'name':'echo','arguments':{'value':'hi'}}}).encode()
    with urllib.request.urlopen(urllib.request.Request(server['url'],body,headers)) as response:
        assert json.loads(response.read())['result']['isError']==False
    send({'jsonrpc':'2.0','method':'session/update','params':{'update':{
        'sessionUpdate':'agent_message_chunk','content':{'type':'text','text':'Dark now.'}}}})
send({'jsonrpc':'2.0','id':prompt['id'],'result':{'stopReason':'end_turn','usage':{'inputTokens':10,'outputTokens':2}}})
sys.stdin.readline()
"#;

#[cfg(unix)]
#[tokio::test]
async fn an_antigravity_turn_calls_lumas_tools_and_a_missing_login_asks_for_sign_in() {
    let _cli_env = CLI_ENV.lock().await;
    use std::os::unix::fs::PermissionsExt;
    let fixture = fixture().await;
    let fake = fixture._dir.path().join("agy");
    std::fs::write(&fake, FAKE_AGY).expect("fake agy");
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    std::env::set_var("LUMA_AGY_EXECUTABLE", &fake);
    sqlx::query("UPDATE agent_threads SET engine = 'antigravity', model = NULL WHERE id = ?")
        .bind(&fixture.thread_id)
        .execute(fixture.pool())
        .await
        .expect("antigravity thread");
    let service = AgentService::new(fixture.services.clone())
        .with_tools(ToolRegistry::new(vec![Arc::new(EchoTool)]));

    let mut stream = service.turn(&fixture.thread_id, "make it dark".to_string().into());
    let events = drain(&mut stream).await;
    assert_eq!(
        events.last(),
        Some(&TurnEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        "{events:#?}"
    );
    assert!(events.iter().any(|event| matches!(
        event,
        TurnEvent::ToolCallEnded {
            output: ToolResult::Output { .. },
            ..
        }
    )));
    assert!(events
        .iter()
        .any(|event| matches!(event, TurnEvent::TextDelta { text } if text == "Dark now.")));

    // A CLI that ends its run without a word has not answered.
    let silent = fixture._dir.path().join("silent");
    std::fs::write(&silent, "").expect("silent");
    let mut stream = service.turn(&fixture.thread_id, "and now?".to_string().into());
    let events = drain(&mut stream).await;
    std::fs::remove_file(&silent).expect("speaks again");
    assert_eq!(failure_of(&events), "The model sent back an empty reply.");
    assert_eq!(
        rows_on_disk(&fixture).await.failure(),
        Some("The model sent back an empty reply.")
    );

    std::fs::write(fixture._dir.path().join("signed-out"), "").expect("sign out");
    let mut stream = service.turn(&fixture.thread_id, "darker".to_string().into());
    let events = drain(&mut stream).await;
    std::env::remove_var("LUMA_AGY_EXECUTABLE");
    let Some(TurnEvent::TurnEnded {
        outcome: TurnOutcome::Failed { message },
    }) = events.last()
    else {
        panic!("{events:#?}")
    };
    assert!(super::engine::auth::signed_out(message), "{message}");
}

/// Tests that point `LUMA_<CLI>_EXECUTABLE` at a fake CLI, one at a time:
/// the variable is the process's.
static CLI_ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A fake Claude that is installed and signed out, and a fake Codex signed in
/// with ChatGPT that answers its account and then quits.
#[cfg(unix)]
fn signed_out_claude_signed_in_codex(
    dir: &std::path::Path,
) -> [(&'static str, std::path::PathBuf); 2] {
    use std::os::unix::fs::PermissionsExt;
    let claude = dir.join("fake-claude");
    std::fs::write(
        &claude,
        "#!/bin/sh\n[ \"$1 $2\" = \"auth status\" ] && echo '{\"loggedIn\":false}'\nexit 0\n",
    )
    .unwrap();
    let codex = dir.join("fake-codex");
    std::fs::write(
        &codex,
        r#"#!/usr/bin/env python3
import json,sys
for line in sys.stdin:
    message=json.loads(line)
    if message.get('method')=='initialize':
        print(json.dumps({'id':message['id'],'result':{}}),flush=True)
    elif message.get('method')=='account/read':
        print(json.dumps({'id':message['id'],'result':{'account':{'type':'chatgpt'}}}),flush=True)
    elif 'id' in message:
        sys.exit(1)
"#,
    )
    .unwrap();
    for path in [&claude, &codex] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    [
        ("LUMA_CLAUDE_EXECUTABLE", claude),
        ("LUMA_CODEX_EXECUTABLE", codex),
    ]
}

/// Puts the variables back as they were when dropped.
struct FakeClis(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl FakeClis {
    fn set(clis: [(&'static str, std::path::PathBuf); 2]) -> Self {
        Self(
            clis.into_iter()
                .map(|(name, path)| {
                    let was = std::env::var_os(name);
                    std::env::set_var(name, path);
                    (name, was)
                })
                .collect(),
        )
    }
}

impl Drop for FakeClis {
    fn drop(&mut self) {
        for (name, was) in &self.0 {
            match was {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

/// The first message of a thread on the default, signed-out Claude, sent by
/// someone who picked an agent or not. Answers the engine the thread ends on
/// and whether a pick was saved.
#[cfg(unix)]
async fn first_message_on_signed_out_claude(picked: bool) -> (String, bool) {
    let _cli_env = CLI_ENV.lock().await;
    let fixture = fixture().await;
    let _clis = FakeClis::set(signed_out_claude_signed_in_codex(fixture._dir.path()));
    let pool = fixture.pool();
    sqlx::query("DELETE FROM settings WHERE key = ?")
        .bind(crate::settings::key::AGENT_ENGINE)
        .execute(pool)
        .await
        .unwrap();
    if picked {
        crate::database::local::settings::update_setting(
            pool,
            crate::settings::key::AGENT_ENGINE,
            "claude",
        )
        .await
        .unwrap();
    }
    sqlx::query("UPDATE agent_threads SET engine='claude', model=NULL, provider=NULL, effort=NULL WHERE id=?")
        .bind(&fixture.thread_id)
        .execute(pool)
        .await
        .unwrap();
    let service = AgentService::new(fixture.services.clone());
    let mut stream = service.turn(&fixture.thread_id, "Light the chorus".to_string().into());
    tokio::time::timeout(std::time::Duration::from_secs(30), drain(&mut stream))
        .await
        .expect("the turn ends");
    let thread =
        crate::database::local::agent_threads::get_thread(pool, &fixture.thread_id, TEST_OWNER)
            .await
            .unwrap()
            .thread;
    let settings = crate::database::local::settings::get_all_settings(pool)
        .await
        .unwrap();
    (thread.engine, crate::settings::agent_picked(&settings))
}

#[cfg(unix)]
#[tokio::test]
async fn a_first_message_moves_to_a_signed_in_agent_when_none_was_picked() {
    let (engine, picked) = first_message_on_signed_out_claude(false).await;
    assert_eq!(engine, "codex");
    assert!(picked, "the agent it moved to is remembered as the pick");
}

#[cfg(unix)]
#[tokio::test]
async fn a_picked_agent_stays_even_when_it_is_signed_out() {
    let (engine, _) = first_message_on_signed_out_claude(true).await;
    assert_eq!(engine, "claude");
}
