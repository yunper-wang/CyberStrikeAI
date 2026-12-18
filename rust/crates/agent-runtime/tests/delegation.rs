use std::sync::{Arc, OnceLock};

use agent_core::{ModelSpec, Role, RunEvent, RunRequest, StopReason};
use agent_provider::testing::RecordingScriptedProvider;
use agent_provider::{ModelStreamEvent, ToolCallDelta};
use agent_runtime::{
    AgentRuntime, SUBAGENT_TOOL_NAME, SubagentTool, Workflow, WorkflowStep,
    subagent_tool_spec,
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
    assert_eq!(requests[1].messages.last().expect("child prompt").text(), "inspect the input");
    assert_eq!(requests[1].system_prompt, "child system");
    assert_eq!(outcome.response, "parent result");
    assert!(outcome.history.iter().any(|message| {
        message.role == Role::Tool && message.text() == "child result"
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
        WorkflowStep::new("draft", "draft for {{input}}")
            .with_system_prompt("writer"),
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
    assert_eq!(requests[0].messages.last().expect("prompt").text(), "draft for topic");
    assert_eq!(
        requests[1].messages.last().expect("prompt").text(),
        "refine draft using topic"
    );
    assert_eq!(requests[1].system_prompt, "editor");
}
