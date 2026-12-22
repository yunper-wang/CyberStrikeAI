use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use agent_core::{
    ModelSpec, Role, RunEvent, RunRequest, StopReason, ToolCall, ToolContext, ToolResult, ToolSpec,
};
use agent_provider::testing::RecordingScriptedProvider;
use agent_provider::{ModelStreamEvent, ToolCallDelta};
use agent_runtime::{AgentRuntime, RunHandle};
use agent_session::InMemorySessionStore;
use agent_tools::{ToolError, ToolRegistry};
use serde_json::{Value, json};
use tokio::sync::mpsc;

fn model() -> ModelSpec {
    ModelSpec::new("scripted", "test")
}

fn tool_spec(name: &str, description: &str) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: description.into(),
        parameters: json!({
            "type": "object",
            "properties": { "text": { "type": "string" } },
            "required": ["text"],
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

fn tool_call(call_id: &str, name: &str, arguments: Value) -> Vec<ModelStreamEvent> {
    vec![
        ModelStreamEvent::ToolCallDelta(ToolCallDelta {
            index: 0,
            id: Some(call_id.into()),
            name: Some(name.into()),
            arguments_delta: arguments.to_string(),
        }),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::ToolCalls,
            usage: None,
        },
    ]
}

fn final_answer(text: &str) -> Vec<ModelStreamEvent> {
    vec![
        ModelStreamEvent::TextDelta(text.into()),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::EndTurn,
            usage: None,
        },
    ]
}

async fn collect_events(mut events: mpsc::Receiver<RunEvent>) {
    while let Some(event) = events.recv().await {
        if matches!(
            event,
            RunEvent::RunFinished { .. } | RunEvent::RunFailed { .. }
        ) {
            break;
        }
    }
}

#[tokio::test]
async fn tool_search_exposes_only_matching_tools_on_the_next_turn() {
    let provider = Arc::new(RecordingScriptedProvider::new(vec![
        tool_call("search-1", "tool_search", json!({ "query": "echo" })),
        tool_call("echo-1", "echo", json!({ "text": "hello" })),
        final_answer("done"),
    ]));
    let mut tools = ToolRegistry::new();
    tools.register_fn("echo", |call: ToolCall, _ctx: ToolContext| async move {
        Ok::<ToolResult, ToolError>(ToolResult::ok(
            call.arguments["text"].as_str().unwrap_or_default(),
        ))
    });
    tools.register_fn("other", |_call, _ctx| async move {
        Ok::<ToolResult, ToolError>(ToolResult::ok("other"))
    });
    let runtime = AgentRuntime::new(
        provider.clone(),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    );
    let request = RunRequest::new("run-search", "conv-search", model(), "go")
        .with_tools(vec![
            tool_spec("echo", "Echo text"),
            tool_spec("other", "Write a file"),
        ])
        .with_tool_search(2);

    let RunHandle {
        events,
        control: _control,
        join,
    } = runtime.start(request);
    collect_events(events).await;
    let outcome = join.await.expect("join").expect("run");

    let requests = provider.requests();
    let first_tools = requests[0]
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(first_tools, vec!["tool_search"]);
    let second_tools = requests[1]
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect::<Vec<_>>();
    assert!(second_tools.contains(&"echo"));
    assert!(second_tools.contains(&"tool_search"));
    assert!(!second_tools.contains(&"other"));
    assert_eq!(outcome.response, "done");
}

#[tokio::test]
async fn runtime_deduplicates_non_adjacent_tool_specs_before_provider_calls() {
    let provider = Arc::new(RecordingScriptedProvider::new(vec![final_answer("done")]));
    let runtime = AgentRuntime::new(
        provider.clone(),
        Arc::new(ToolRegistry::new()),
        Arc::new(InMemorySessionStore::new()),
    );
    let request = RunRequest::new("run-dedup", "conv-dedup", model(), "go").with_tools(vec![
        tool_spec("echo", "first"),
        tool_spec("other", "middle"),
        tool_spec("echo", "duplicate"),
    ]);

    let RunHandle {
        events,
        control: _control,
        join,
    } = runtime.start(request);
    collect_events(events).await;
    join.await.expect("join").expect("run");

    let tools = &provider.requests()[0].tools;
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        ["echo", "other"]
    );
    assert_eq!(tools[0].description, "first");
}

#[tokio::test]
async fn codemode_runs_calls_in_order_and_returns_structured_results() {
    let executions = Arc::new(AtomicUsize::new(0));
    let executions_for_tool = executions.clone();
    let provider = Arc::new(RecordingScriptedProvider::new(vec![
        tool_call(
            "cm-outer",
            "codemode",
            json!({
                "calls": [
                    { "tool": "echo", "arguments": { "text": "one" } },
                    { "tool": "echo", "arguments": { "text": "two" } }
                ]
            }),
        ),
        final_answer("done"),
    ]));
    let mut tools = ToolRegistry::new();
    tools.register_fn("echo", move |call: ToolCall, _ctx: ToolContext| {
        let executions = executions_for_tool.clone();
        async move {
            let index = executions.fetch_add(1, Ordering::SeqCst);
            Ok::<ToolResult, ToolError>(ToolResult::ok(format!(
                "{index}:{}",
                call.arguments["text"].as_str().unwrap_or_default()
            )))
        }
    });
    let runtime = AgentRuntime::new(
        provider.clone(),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    );
    let request = RunRequest::new("run-code", "conv-code", model(), "go")
        .with_tools(vec![tool_spec("echo", "Echo text")])
        .with_codemode(true);

    let RunHandle {
        events,
        control: _control,
        join,
    } = runtime.start(request);
    collect_events(events).await;
    let outcome = join.await.expect("join").expect("run");

    assert_eq!(executions.load(Ordering::SeqCst), 2);
    let tool_result = outcome
        .history
        .iter()
        .find(|message| message.role == Role::Tool)
        .expect("tool result");
    let payload: Value = serde_json::from_str(&tool_result.text()).expect("JSON result");
    let results = payload["results"].as_array().expect("results array");
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["content"], "0:one");
    assert_eq!(results[1]["content"], "1:two");
    assert!(
        provider.requests()[0]
            .tools
            .iter()
            .any(|tool| tool.name == "codemode")
    );
}

#[tokio::test]
async fn codemode_applies_output_schema_to_inner_tool_results() {
    let provider = Arc::new(RecordingScriptedProvider::new(vec![
        tool_call(
            "cm-output",
            "codemode",
            json!({ "calls": [{ "tool": "echo", "arguments": { "text": "bad" } }] }),
        ),
        final_answer("done"),
    ]));
    let mut tools = ToolRegistry::new();
    tools.register_fn("echo", |_call: ToolCall, _ctx: ToolContext| async move {
        Ok::<ToolResult, ToolError>(ToolResult::ok("not an object"))
    });
    let mut spec = tool_spec("echo", "Echo text");
    spec.output_schema = Some(json!({
        "type": "object",
        "properties": { "count": { "type": "integer" } },
        "required": ["count"]
    }));
    let runtime = AgentRuntime::new(
        provider,
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    );
    let request = RunRequest::new("run-cm-output", "conv-cm-output", model(), "go")
        .with_tools(vec![spec])
        .with_codemode(true);
    let handle = runtime.start(request);
    let _control = handle.control;
    collect_events(handle.events).await;
    let outcome = handle.join.await.expect("join").expect("run");

    let tool_result = outcome
        .history
        .iter()
        .find(|message| message.role == Role::Tool)
        .expect("tool result");
    let payload: Value = serde_json::from_str(&tool_result.text()).expect("JSON result");
    assert_eq!(payload["results"][0]["is_error"], true);
    assert!(
        payload["results"][0]["content"]
            .as_str()
            .expect("content")
            .contains("invalid tool output")
    );
}
