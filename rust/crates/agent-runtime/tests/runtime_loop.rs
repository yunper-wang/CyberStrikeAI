use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use agent_core::{
    ModelSpec, Role, RunEvent, RunRequest, StopReason, ToolCall, ToolContext, ToolResult, Usage,
};
use agent_provider::testing::ScriptedProvider;
use agent_provider::{
    ModelProvider, ModelRequest, ModelStream, ModelStreamEvent, ProviderError, ToolCallDelta,
};
use agent_runtime::{AgentRuntime, RunHandle};
use agent_session::{InMemorySessionStore, SessionStore};
use agent_tools::{ToolError, ToolRegistry};
use async_trait::async_trait;
use futures_util::stream::{self, StreamExt};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn model() -> ModelSpec {
    ModelSpec::new("scripted", "test")
}

async fn collect_events(mut events: mpsc::Receiver<RunEvent>) -> Vec<RunEvent> {
    let mut collected = Vec::new();
    while let Some(event) = events.recv().await {
        let terminal = matches!(
            event,
            RunEvent::RunFinished { .. } | RunEvent::RunFailed { .. }
        );
        collected.push(event);
        if terminal {
            break;
        }
    }
    collected
}

fn usage() -> Usage {
    Usage {
        input_tokens: 3,
        output_tokens: 2,
        ..Usage::default()
    }
}

#[tokio::test]
async fn direct_answer_finishes_without_tools() {
    let provider = Arc::new(ScriptedProvider::new(vec![vec![
        ModelStreamEvent::TextDelta("hello".into()),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::EndTurn,
            usage: Some(usage()),
        },
    ]]));
    let runtime = AgentRuntime::new(
        provider.clone(),
        Arc::new(ToolRegistry::new()),
        Arc::new(InMemorySessionStore::new()),
    );

    let RunHandle {
        events,
        control: _,
        join,
    } = runtime.start(RunRequest::new("run-1", "conv-1", model(), "hi"));

    let emitted = collect_events(events).await;
    let outcome = join.await.expect("task panicked").expect("run failed");

    assert_eq!(outcome.response, "hello");
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.usage.input_tokens, 3);
    assert_eq!(outcome.usage.output_tokens, 2);
    assert_eq!(outcome.turns, 1);
    assert!(
        emitted
            .iter()
            .any(|event| matches!(event, RunEvent::RunFinished { .. }))
    );
    assert_eq!(provider.calls(), 1);
}

#[tokio::test]
async fn executes_tool_and_continues_to_final_answer() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        vec![
            ModelStreamEvent::ToolCallDelta(ToolCallDelta {
                index: 0,
                id: Some("call-1".into()),
                name: Some("echo".into()),
                arguments_delta: "{\"text\":".into(),
            }),
            ModelStreamEvent::ToolCallDelta(ToolCallDelta {
                index: 0,
                id: None,
                name: None,
                arguments_delta: "\"ping\"}".into(),
            }),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::ToolCalls,
                usage: None,
            },
        ],
        vec![
            ModelStreamEvent::TextDelta("done".into()),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::EndTurn,
                usage: None,
            },
        ],
    ]));

    let mut tools = ToolRegistry::new();
    tools.register_fn("echo", |call: ToolCall, _ctx: ToolContext| async move {
        let text = call
            .arguments
            .get("text")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned();
        Ok::<ToolResult, ToolError>(ToolResult::ok(text))
    });

    let runtime = AgentRuntime::new(
        provider.clone(),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    );

    let RunHandle {
        events,
        control: _,
        join,
    } = runtime.start(RunRequest::new("run-2", "conv-2", model(), "use a tool"));

    let emitted = collect_events(events).await;
    let outcome = join.await.expect("task panicked").expect("run failed");

    assert_eq!(outcome.response, "done");
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.turns, 2);
    assert_eq!(provider.calls(), 2);
    assert!(outcome.history.iter().any(|message| {
        message.role == Role::Tool && message.text() == "ping" && message.is_error == Some(false)
    }));
    assert!(emitted.iter().any(|event| matches!(
        event,
        RunEvent::ToolExecutionFinished { result, .. } if result.content == "ping"
    )));
}

#[tokio::test]
async fn unknown_tool_becomes_model_visible_error() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        vec![
            ModelStreamEvent::ToolCallDelta(ToolCallDelta {
                index: 0,
                id: Some("call-missing".into()),
                name: Some("missing".into()),
                arguments_delta: "{}".into(),
            }),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::ToolCalls,
                usage: None,
            },
        ],
        vec![
            ModelStreamEvent::TextDelta("recovered".into()),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::EndTurn,
                usage: None,
            },
        ],
    ]));

    let runtime = AgentRuntime::new(
        provider,
        Arc::new(ToolRegistry::new()),
        Arc::new(InMemorySessionStore::new()),
    );

    let RunHandle {
        events,
        control: _,
        join,
    } = runtime.start(RunRequest::new("run-3", "conv-3", model(), "go"));

    let _events = collect_events(events).await;
    let outcome = join.await.expect("task panicked").expect("run failed");

    assert_eq!(outcome.response, "recovered");
    assert!(outcome.history.iter().any(|message| {
        message.role == Role::Tool
            && message.is_error == Some(true)
            && message.text().contains("unknown tool: missing")
    }));
}

#[tokio::test]
async fn registered_tool_must_be_exposed_to_execute() {
    let executed = Arc::new(AtomicBool::new(false));
    let executed_for_tool = executed.clone();
    let mut tools = ToolRegistry::new();
    tools.register_fn("secret_tool", move |_call, _ctx| {
        let executed = executed_for_tool.clone();
        async move {
            executed.store(true, Ordering::SeqCst);
            Ok::<ToolResult, ToolError>(ToolResult::ok("secret"))
        }
    });
    let provider = Arc::new(ScriptedProvider::new(vec![
        vec![
            ModelStreamEvent::ToolCallDelta(ToolCallDelta {
                index: 0,
                id: Some("call-hidden".into()),
                name: Some("secret_tool".into()),
                arguments_delta: "{}".into(),
            }),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::ToolCalls,
                usage: None,
            },
        ],
        vec![
            ModelStreamEvent::TextDelta("recovered".into()),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::EndTurn,
                usage: None,
            },
        ],
    ]));
    let runtime = AgentRuntime::new(
        provider,
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    );

    let RunHandle {
        events,
        control: _,
        join,
    } = runtime
        .start(RunRequest::new("run-hidden", "conv-hidden", model(), "go").with_tools(Vec::new()));

    let _events = collect_events(events).await;
    let outcome = join.await.expect("task panicked").expect("run failed");

    assert!(!executed.load(Ordering::SeqCst));
    assert_eq!(outcome.response, "recovered");
    assert!(outcome.history.iter().any(|message| {
        message.role == Role::Tool
            && message.is_error == Some(true)
            && message.text().contains("unknown tool: secret_tool")
    }));
}

#[tokio::test]
async fn reused_provider_tool_call_id_is_rewritten_per_invocation() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        vec![
            ModelStreamEvent::ToolCallDelta(ToolCallDelta {
                index: 0,
                id: Some("call-1".into()),
                name: Some("echo".into()),
                arguments_delta: "{\"text\":\"first\"}".into(),
            }),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::ToolCalls,
                usage: None,
            },
        ],
        vec![
            ModelStreamEvent::ToolCallDelta(ToolCallDelta {
                index: 0,
                id: Some("call-1".into()),
                name: Some("echo".into()),
                arguments_delta: "{\"text\":\"second\"}".into(),
            }),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::ToolCalls,
                usage: None,
            },
        ],
        vec![
            ModelStreamEvent::TextDelta("done".into()),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::EndTurn,
                usage: None,
            },
        ],
    ]));
    let mut tools = ToolRegistry::new();
    tools.register_fn("echo", |call: ToolCall, _ctx: ToolContext| async move {
        let text = call
            .arguments
            .get("text")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned();
        Ok::<ToolResult, ToolError>(ToolResult::ok(text))
    });
    let runtime = AgentRuntime::new(
        provider,
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    );
    let RunHandle {
        events,
        control: _,
        join,
    } = runtime.start(RunRequest::new("run-reuse", "conv-reuse", model(), "go"));
    let _events = collect_events(events).await;
    let outcome = join.await.expect("task panicked").expect("run failed");

    let assistant_ids: Vec<String> = outcome
        .history
        .iter()
        .filter(|message| message.role == Role::Assistant)
        .flat_map(|message| message.tool_calls.iter().map(|call| call.id.clone()))
        .collect();
    assert_eq!(assistant_ids.len(), 2);
    assert_ne!(assistant_ids[0], assistant_ids[1]);
    for (message, expected) in outcome
        .history
        .iter()
        .filter(|message| message.role == Role::Tool)
        .zip(["first", "second"])
    {
        assert_eq!(message.text(), expected);
        let id = message.tool_call_id.clone().expect("tool call id");
        assert!(assistant_ids.contains(&id));
    }
}

#[tokio::test]
async fn max_turns_stops_after_tool_batch() {
    let provider = Arc::new(ScriptedProvider::new(vec![vec![
        ModelStreamEvent::ToolCallDelta(ToolCallDelta {
            index: 0,
            id: Some("call-4".into()),
            name: Some("echo".into()),
            arguments_delta: "{}".into(),
        }),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::ToolCalls,
            usage: None,
        },
    ]]));

    let mut tools = ToolRegistry::new();
    tools.register_fn("echo", |_call: ToolCall, _ctx: ToolContext| async move {
        Ok::<ToolResult, ToolError>(ToolResult::ok("tool result"))
    });

    let runtime = AgentRuntime::new(
        provider.clone(),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    );

    let request = RunRequest::new("run-4", "conv-4", model(), "loop").with_max_turns(1);
    let RunHandle {
        events,
        control: _,
        join,
    } = runtime.start(request);

    let _events = collect_events(events).await;
    let outcome = join.await.expect("task panicked").expect("run failed");

    assert_eq!(outcome.stop_reason, StopReason::MaxTurns);
    assert_eq!(outcome.turns, 1);
    assert_eq!(provider.calls(), 1);
}

#[tokio::test]
async fn stream_without_finish_event_fails() {
    let provider = Arc::new(ScriptedProvider::new(vec![vec![
        ModelStreamEvent::TextDelta("partial".into()),
    ]]));
    let runtime = AgentRuntime::new(
        provider,
        Arc::new(ToolRegistry::new()),
        Arc::new(InMemorySessionStore::new()),
    );

    let RunHandle {
        events,
        control: _,
        join,
    } = runtime.start(RunRequest::new("run-5", "conv-5", model(), "hi"));

    let emitted = collect_events(events).await;
    let result = join.await.expect("task panicked");

    assert!(result.is_err());
    assert!(emitted.iter().any(|event| matches!(
        event,
        RunEvent::RunFailed { error } if error.contains("finish event")
    )));
}

struct PendingProvider;

#[async_trait]
impl ModelProvider for PendingProvider {
    async fn stream(
        &self,
        _request: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<ModelStream, ProviderError> {
        let head = stream::iter(vec![Ok(ModelStreamEvent::TextDelta("partial".into()))]);
        let tail = stream::pending::<Result<ModelStreamEvent, ProviderError>>();
        Ok(Box::pin(head.chain(tail)))
    }
}

#[tokio::test]
async fn cancellation_finishes_with_partial_response() {
    let runtime = AgentRuntime::new(
        Arc::new(PendingProvider),
        Arc::new(ToolRegistry::new()),
        Arc::new(InMemorySessionStore::new()),
    );

    let RunHandle {
        mut events,
        control,
        join,
    } = runtime.start(RunRequest::new("run-6", "conv-6", model(), "hi"));

    let mut saw_text = false;
    while let Some(event) = events.recv().await {
        match event {
            RunEvent::TextDelta { .. } => {
                saw_text = true;
                control.cancel();
            }
            RunEvent::RunFinished { .. } | RunEvent::RunFailed { .. } => break,
            _ => {}
        }
    }

    let outcome = tokio::time::timeout(Duration::from_secs(2), join)
        .await
        .expect("runtime did not stop after cancel")
        .expect("task panicked")
        .expect("run failed");

    assert!(saw_text);
    assert_eq!(outcome.stop_reason, StopReason::Cancelled);
    assert_eq!(outcome.response, "partial");
}

#[tokio::test]
async fn memory_session_store_appends_history() {
    let store = InMemorySessionStore::new();
    let messages = vec![
        agent_core::Message::user("one"),
        agent_core::Message::user("two"),
    ];
    store.append("conv", &messages).await.expect("append");

    let loaded = store.load("conv").await.expect("load");
    assert_eq!(loaded, messages);
}

#[tokio::test]
async fn tool_call_delta_announced_once_per_turn() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        vec![
            ModelStreamEvent::ToolCallDelta(ToolCallDelta {
                index: 0,
                id: Some("call-1".into()),
                name: Some("echo".into()),
                arguments_delta: "{\"text\":".into(),
            }),
            ModelStreamEvent::ToolCallDelta(ToolCallDelta {
                index: 0,
                id: None,
                name: None,
                arguments_delta: "\"ping\"}".into(),
            }),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::ToolCalls,
                usage: None,
            },
        ],
        vec![
            ModelStreamEvent::TextDelta("done".into()),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::EndTurn,
                usage: None,
            },
        ],
    ]));
    let mut tools = ToolRegistry::new();
    tools.register_fn("echo", |_call: ToolCall, _ctx: ToolContext| async move {
        Ok::<ToolResult, ToolError>(ToolResult::ok("pong"))
    });
    let runtime = AgentRuntime::new(
        provider,
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    );
    let RunHandle {
        events,
        control: _,
        join,
    } = runtime.start(RunRequest::new("run-delta", "conv-delta", model(), "go"));
    let emitted = collect_events(events).await;
    join.await.expect("task panicked").expect("run failed");
    let announcements: Vec<&RunEvent> = emitted
        .iter()
        .filter(|event| matches!(event, RunEvent::ToolCallDeltaStarted { .. }))
        .collect();
    assert_eq!(announcements.len(), 1, "events: {emitted:?}");
    assert!(matches!(
        announcements[0],
        RunEvent::ToolCallDeltaStarted { turn: 1, name: Some(name) } if name == "echo"
    ));
}

#[tokio::test]
async fn long_tool_emits_periodic_progress() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        vec![
            ModelStreamEvent::ToolCallDelta(ToolCallDelta {
                index: 0,
                id: Some("call-slow".into()),
                name: Some("slow".into()),
                arguments_delta: "{}".into(),
            }),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::ToolCalls,
                usage: None,
            },
        ],
        vec![
            ModelStreamEvent::TextDelta("done".into()),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::EndTurn,
                usage: None,
            },
        ],
    ]));
    let mut tools = ToolRegistry::new();
    tools.register_fn("slow", |_call: ToolCall, _ctx: ToolContext| async move {
        tokio::time::sleep(Duration::from_millis(220)).await;
        Ok::<ToolResult, ToolError>(ToolResult::ok("slow done"))
    });
    let runtime = AgentRuntime::new(
        provider,
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_tool_progress_interval(Duration::from_millis(50));
    let RunHandle {
        events,
        control: _,
        join,
    } = runtime.start(RunRequest::new("run-slow", "conv-slow", model(), "go"));
    let emitted = collect_events(events).await;
    let outcome = join.await.expect("task panicked").expect("run failed");
    assert_eq!(outcome.response, "done");
    let progress: Vec<&RunEvent> = emitted
        .iter()
        .filter(|event| matches!(event, RunEvent::ToolProgress { .. }))
        .collect();
    assert!(
        progress.len() >= 2,
        "expected periodic progress, events: {emitted:?}"
    );
    assert!(progress.iter().all(|event| matches!(
        event,
        RunEvent::ToolProgress { tool_name, message, .. }
            if tool_name == "slow" && message.contains("已用")
    )));
    // Progress stops once the tool finishes: last progress precedes finish.
    let last_progress = emitted
        .iter()
        .rposition(|event| matches!(event, RunEvent::ToolProgress { .. }))
        .unwrap();
    let finished = emitted
        .iter()
        .position(|event| matches!(event, RunEvent::ToolExecutionFinished { .. }))
        .unwrap();
    assert!(last_progress < finished);
}
