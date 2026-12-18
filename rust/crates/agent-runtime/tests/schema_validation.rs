use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use agent_core::{
    ModelSpec, Role, RunEvent, RunRequest, StopReason, ToolCall, ToolContext, ToolResult,
    ToolSpec,
};
use agent_provider::testing::ScriptedProvider;
use agent_provider::{ModelStreamEvent, ToolCallDelta};
use agent_runtime::{AgentRuntime, RunHandle};
use agent_session::InMemorySessionStore;
use agent_tools::{ToolError, ToolRegistry};
use serde_json::json;
use tokio::sync::mpsc;

fn model() -> ModelSpec {
    ModelSpec::new("scripted", "test")
}

fn echo_spec() -> ToolSpec {
    ToolSpec {
        name: "echo".into(),
        description: "Echo text".into(),
        parameters: json!({
            "type": "object",
            "properties": { "text": { "type": "string" } },
            "required": ["text"],
            "additionalProperties": false
        }),
        output_schema: None,
    }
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

#[tokio::test]
async fn invalid_arguments_are_rejected_before_tool_execution() {
    let executions = Arc::new(AtomicUsize::new(0));
    let executions_for_tool = executions.clone();
    let mut tools = ToolRegistry::new();
    tools.register_fn("echo", move |_call: ToolCall, _ctx: ToolContext| {
        let executions = executions_for_tool.clone();
        async move {
            executions.fetch_add(1, Ordering::SeqCst);
            Ok::<ToolResult, ToolError>(ToolResult::ok("must not run"))
        }
    });

    let provider = ScriptedProvider::new(vec![
        vec![
            ModelStreamEvent::ToolCallDelta(ToolCallDelta {
                index: 0,
                id: Some("call-invalid".into()),
                name: Some("echo".into()),
                arguments_delta: "{\"text\":42}".into(),
            }),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::ToolCalls,
                usage: None,
            },
        ],
        vec![
            ModelStreamEvent::TextDelta("fixed".into()),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::EndTurn,
                usage: None,
            },
        ],
    ]);
    let runtime = AgentRuntime::new(
        Arc::new(provider),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    );
    let request = RunRequest::new("run-schema-1", "conv-schema-1", model(), "go")
        .with_tools(vec![echo_spec()]);

    let RunHandle {
        events,
        control: _,
        join,
    } = runtime.start(request);
    let emitted = collect_events(events).await;
    let outcome = join.await.expect("task panicked").expect("run failed");

    assert_eq!(executions.load(Ordering::SeqCst), 0);
    assert_eq!(outcome.response, "fixed");
    assert!(outcome.history.iter().any(|message| {
        message.role == Role::Tool
            && message.is_error == Some(true)
            && message.text().contains("invalid tool arguments")
            && message.text().contains("schema")
    }));
    assert!(emitted.iter().any(|event| matches!(
        event,
        RunEvent::ToolExecutionFinished { result, .. } if result.is_error
    )));
    assert!(!emitted
        .iter()
        .any(|event| matches!(event, RunEvent::ToolExecutionStarted { .. })));
}

#[tokio::test]
async fn valid_arguments_pass_validation_and_execute() {
    let executions = Arc::new(AtomicUsize::new(0));
    let executions_for_tool = executions.clone();
    let mut tools = ToolRegistry::new();
    tools.register_fn("echo", move |call: ToolCall, _ctx: ToolContext| {
        let executions = executions_for_tool.clone();
        async move {
            executions.fetch_add(1, Ordering::SeqCst);
            let text = call
                .arguments
                .get("text")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_owned();
            Ok::<ToolResult, ToolError>(ToolResult::ok(text))
        }
    });

    let provider = ScriptedProvider::new(vec![
        vec![
            ModelStreamEvent::ToolCallDelta(ToolCallDelta {
                index: 0,
                id: Some("call-valid".into()),
                name: Some("echo".into()),
                arguments_delta: "{\"text\":\"ok\"}".into(),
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
    ]);
    let runtime = AgentRuntime::new(
        Arc::new(provider),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    );
    let request = RunRequest::new("run-schema-2", "conv-schema-2", model(), "go")
        .with_tools(vec![echo_spec()]);

    let RunHandle {
        events,
        control: _,
        join,
    } = runtime.start(request);
    let _ = collect_events(events).await;
    let outcome = join.await.expect("task panicked").expect("run failed");

    assert_eq!(executions.load(Ordering::SeqCst), 1);
    assert_eq!(outcome.response, "done");
    assert!(outcome.history.iter().any(|message| {
        message.role == Role::Tool
            && message.is_error == Some(false)
            && message.text() == "ok"
    }));
}
