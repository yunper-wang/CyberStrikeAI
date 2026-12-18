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
use agent_tools::{InMemoryToolExecutionStore, ToolError, ToolRegistry};
use serde_json::{json, Value};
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

fn output_schema() -> Value {
    json!({
        "type": "object",
        "properties": { "count": { "type": "integer", "minimum": 0 } },
        "required": ["count"],
        "additionalProperties": false
    })
}

fn output_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "count".into(),
        description: "Return a count".into(),
        parameters: json!({ "type": "object" }),
        output_schema: Some(output_schema()),
    }
}

fn count_call(call_id: &str) -> Vec<ModelStreamEvent> {
    vec![
        ModelStreamEvent::ToolCallDelta(ToolCallDelta {
            index: 0,
            id: Some(call_id.into()),
            name: Some("count".into()),
            arguments_delta: "{}".into(),
        }),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::ToolCalls,
            usage: None,
        },
    ]
}

fn final_text(text: &str) -> Vec<ModelStreamEvent> {
    vec![
        ModelStreamEvent::TextDelta(text.into()),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::EndTurn,
            usage: None,
        },
    ]
}

#[tokio::test]
async fn invalid_tool_output_is_an_error_and_is_not_reexecuted() {
    let executions = Arc::new(AtomicUsize::new(0));
    let executions_for_tool = executions.clone();
    let mut tools = ToolRegistry::new();
    tools.register_fn("count", move |_call: ToolCall, _ctx: ToolContext| {
        let executions = executions_for_tool.clone();
        async move {
            executions.fetch_add(1, Ordering::SeqCst);
            Ok::<ToolResult, ToolError>(ToolResult::ok("not JSON"))
        }
    });
    let provider = Arc::new(ScriptedProvider::new(vec![
        count_call("call-output"),
        final_text("first"),
        count_call("call-output"),
        final_text("second"),
    ]));
    let runtime = AgentRuntime::new(
        provider,
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_execution_store(Arc::new(InMemoryToolExecutionStore::new()));

    let first = runtime.start(
        RunRequest::new("run-output", "conv-output", model(), "go")
            .with_tools(vec![output_tool_spec()]),
    );
    let _control = first.control;
    let _ = collect_events(first.events).await;
    let first_outcome = first.join.await.expect("join").expect("first run");
    assert_eq!(executions.load(Ordering::SeqCst), 1);
    assert!(first_outcome.history.iter().any(|message| {
        message.role == Role::Tool
            && message.is_error == Some(true)
            && message.text().contains("invalid tool output")
    }));

    let second = runtime.start(
        RunRequest::new("run-output", "conv-output", model(), "again")
            .with_tools(vec![output_tool_spec()]),
    );
    let _control = second.control;
    let second_events = collect_events(second.events).await;
    let second_outcome = second.join.await.expect("join").expect("second run");
    assert_eq!(executions.load(Ordering::SeqCst), 1);
    assert!(second_events.iter().any(|event| matches!(
        event,
        RunEvent::ToolExecutionReused { result, .. } if result.is_error
    )));
    let last_tool_message = second_outcome
        .history
        .iter()
        .rev()
        .find(|message| message.role == Role::Tool)
        .expect("reused tool result");
    assert!(last_tool_message.text().contains("invalid tool output"));
}

#[tokio::test]
async fn valid_structured_output_is_validated_and_forwarded_to_the_model() {
    let mut tools = ToolRegistry::new();
    tools.register_fn("count", |_call: ToolCall, _ctx: ToolContext| async move {
        Ok::<ToolResult, ToolError>(ToolResult {
            content: String::new(),
            is_error: false,
            execution_id: None,
            structured: Some(json!({ "count": 2 })),
            terminate: false,
            images: Vec::new(),
        })
    });
    let provider = Arc::new(ScriptedProvider::new(vec![
        count_call("call-valid-output"),
        final_text("done"),
    ]));
    let runtime = AgentRuntime::new(
        provider,
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    );
    let handle = runtime.start(
        RunRequest::new("run-valid-output", "conv-valid-output", model(), "go")
            .with_tools(vec![output_tool_spec()]),
    );
    let _control = handle.control;
    let _ = collect_events(handle.events).await;
    let outcome = handle.join.await.expect("join").expect("run");

    assert_eq!(outcome.response, "done");
    assert!(outcome.history.iter().any(|message| {
        message.role == Role::Tool
            && message.is_error == Some(false)
            && message.text() == "{\"count\":2}"
    }));
}
