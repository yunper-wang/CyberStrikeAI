use std::sync::{Arc, OnceLock};

use agent_core::{ModelSpec, Role, RunEvent, RunRequest, StopReason, ToolResult, ToolSpec};
use agent_provider::testing::RecordingScriptedProvider;
use agent_provider::{ModelStreamEvent, ToolCallDelta};
use agent_runtime::{
    AgentRuntime, SUBAGENT_TOOL_NAME, SubagentTool, Workflow, WorkflowStep, subagent_tool_spec,
};
use agent_session::InMemorySessionStore;
use agent_tools::ToolRegistry;
use serde_json::json;
use tokio::sync::mpsc;

fn model() -> ModelSpec {
    ModelSpec::new("scripted", "test")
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

fn subagent_call(prompt: &str) -> Vec<ModelStreamEvent> {
    vec![
        ModelStreamEvent::ToolCallDelta(ToolCallDelta {
            index: 0,
            id: Some("sub-call".into()),
            name: Some(SUBAGENT_TOOL_NAME.into()),
            arguments_delta: json!({ "prompt": prompt }).to_string(),
        }),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::ToolCalls,
            usage: None,
        },
    ]
}

fn tool_call(id: &str, name: &str, arguments: serde_json::Value) -> Vec<ModelStreamEvent> {
    vec![
        ModelStreamEvent::ToolCallDelta(ToolCallDelta {
            index: 0,
            id: Some(id.into()),
            name: Some(name.into()),
            arguments_delta: arguments.to_string(),
        }),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::ToolCalls,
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

async fn collect_event_log(mut events: mpsc::Receiver<RunEvent>) -> Vec<RunEvent> {
    let mut log = Vec::new();
    while let Some(event) = events.recv().await {
        let terminal = matches!(event, RunEvent::RunFinished { .. } | RunEvent::RunFailed { .. });
        log.push(event);
        if terminal {
            break;
        }
    }
    log
}

#[tokio::test]
async fn subagent_tool_runs_an_isolated_child_and_returns_its_answer() {
    let provider = Arc::new(RecordingScriptedProvider::new(vec![
        subagent_call("inspect the input"),
        final_answer("child result"),
        final_answer("parent result"),
    ]));
    let slot = Arc::new(OnceLock::<AgentRuntime>::new());
    let subagent = SubagentTool::new(slot.clone(), model())
        .with_system_prompt("child system")
        .with_tools(vec![subagent_tool_spec()]);
    let mut tools = ToolRegistry::new();
    tools.register(SUBAGENT_TOOL_NAME, Arc::new(subagent));
    let runtime = AgentRuntime::new(
        provider.clone(),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    );
    assert!(slot.set(runtime.clone()).is_ok());

    let request = RunRequest::new("parent-run", "parent-conversation", model(), "delegate")
        .with_tools(vec![subagent_tool_spec()]);
    let handle = runtime.start(request);
    let control = handle.control;
    collect_events(handle.events).await;
    let outcome = handle.join.await.expect("join").expect("run");
    drop(control);

    assert_eq!(provider.calls(), 3);
    let requests = provider.requests();
    assert_eq!(
        requests[1].messages.last().expect("child prompt").text(),
        "inspect the input"
    );
    assert_eq!(requests[1].system_prompt, "child system");
    assert_eq!(outcome.response, "parent result");
    assert!(
        outcome
            .history
            .iter()
            .any(|message| { message.role == Role::Tool && message.text() == "child result" })
    );
}

#[tokio::test]
async fn subagent_keeps_resource_binding_and_reports_progress_to_parent() {
    let provider = Arc::new(RecordingScriptedProvider::new(vec![
        subagent_call("capture child context"),
        tool_call("capture-call", "capture", json!({})),
        final_answer("child captured"),
        final_answer("parent captured"),
    ]));
    let captured = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
    let capture_spec = ToolSpec {
        name: "capture".into(),
        description: "Capture tool context".into(),
        parameters: json!({"type": "object"}),
        output_schema: None,
    };
    let slot = Arc::new(OnceLock::<AgentRuntime>::new());
    let subagent = SubagentTool::new(slot.clone(), model())
        .with_tools(vec![subagent_tool_spec(), capture_spec.clone()]);
    let mut tools = ToolRegistry::new();
    tools.register(SUBAGENT_TOOL_NAME, Arc::new(subagent));
    tools.register_fn("capture", {
        let captured = captured.clone();
        move |_call, context| {
            let captured = captured.clone();
            async move {
                captured.lock().expect("capture lock").push((
                    context.conversation_id.clone(),
                    context.resource_conversation_id().to_owned(),
                ));
                Ok(ToolResult::ok("captured"))
            }
        }
    });
    let runtime = AgentRuntime::new(
        provider.clone(),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    );
    assert!(slot.set(runtime.clone()).is_ok());

    let request = RunRequest::new("parent-run", "parent-conversation", model(), "delegate")
        .with_tools(vec![subagent_tool_spec(), capture_spec]);
    let handle = runtime.start(request);
    let events = collect_event_log(handle.events).await;
    let outcome = handle.join.await.expect("join").expect("run");

    assert_eq!(outcome.response, "parent captured");
    let captured = captured.lock().expect("capture lock");
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].0, "parent-conversation:sub:sub-call");
    assert_eq!(captured[0].1, "parent-conversation");
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RunEvent::ToolProgress { message, .. } if message.contains("subagent")
        )
    }));
}

#[tokio::test]
async fn workflow_interpolates_input_and_previous_step_response() {
    let provider = Arc::new(RecordingScriptedProvider::new(vec![
        final_answer("draft"),
        final_answer("final"),
    ]));
    let runtime = AgentRuntime::new(
        provider.clone(),
        Arc::new(ToolRegistry::new()),
        Arc::new(InMemorySessionStore::new()),
    );
    let workflow = Workflow::new(vec![
        WorkflowStep::new("draft", "draft for {{input}}").with_system_prompt("writer"),
        WorkflowStep::new("refine", "refine {{previous}} using {{input}}")
            .with_system_prompt("editor"),
    ]);

    let result = workflow
        .run(&runtime, "workflow-1", "workflow-conv", &model(), "topic")
        .await
        .expect("workflow");

    assert_eq!(result.steps.len(), 2);
    assert_eq!(result.final_response(), Some("final"));
    let requests = provider.requests();
    assert_eq!(
        requests[0].messages.last().expect("prompt").text(),
        "draft for topic"
    );
    assert_eq!(
        requests[1].messages.last().expect("prompt").text(),
        "refine draft using topic"
    );
    assert_eq!(requests[1].system_prompt, "editor");
}
