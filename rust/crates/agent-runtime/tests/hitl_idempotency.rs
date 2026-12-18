use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agent_core::{
    ModelSpec, Role, RunEvent, RunRequest, StopReason, ToolCall, ToolContext, ToolResult,
};
use agent_provider::testing::ScriptedProvider;
use agent_provider::{ModelStreamEvent, ToolCallDelta};
use agent_runtime::{AgentRuntime, RunHandle};
use agent_session::InMemorySessionStore;
use agent_tools::{
    BeginExecution, InMemoryToolExecutionStore, RequireAllTools, ToolError,
    ToolExecutionStore, ToolRegistry,
};
use tokio::sync::mpsc;
use tokio::time::timeout;

fn model() -> ModelSpec {
    ModelSpec::new("scripted", "test")
}

fn tool_call_script(call_id: &str, name: &str, arguments: &str) -> Vec<ModelStreamEvent> {
    vec![
        ModelStreamEvent::ToolCallDelta(ToolCallDelta {
            index: 0,
            id: Some(call_id.into()),
            name: Some(name.into()),
            arguments_delta: arguments.into(),
        }),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::ToolCalls,
            usage: None,
        },
    ]
}

fn text_script(text: &str) -> Vec<ModelStreamEvent> {
    vec![
        ModelStreamEvent::TextDelta(text.into()),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::EndTurn,
            usage: None,
        },
    ]
}

async fn collect_until_terminal(events: &mut mpsc::Receiver<RunEvent>) -> Vec<RunEvent> {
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
async fn approved_tool_executes_after_approval_event() {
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
                .unwrap_or_default();
            Ok::<ToolResult, ToolError>(ToolResult::ok(text))
        }
    });

    let provider = ScriptedProvider::new(vec![
        tool_call_script("call-approved", "echo", "{\"text\":\"ok\"}"),
        text_script("done"),
    ]);
    let runtime = AgentRuntime::new(
        Arc::new(provider),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_approval_policy(RequireAllTools);

    let RunHandle {
        mut events,
        control,
        join,
    } = runtime.start(RunRequest::new("run-approved", "conv-approved", model(), "go"));

    let mut saw_request = false;
    let mut saw_resolved = false;
    while let Some(event) = events.recv().await {
        match &event {
            RunEvent::ToolApprovalRequested { execution_id, .. } => {
                saw_request = true;
                assert!(control.approve(execution_id.clone()));
            }
            RunEvent::ToolApprovalResolved {
                approved, reason, ..
            } => {
                saw_resolved = true;
                assert!(*approved);
                assert!(reason.is_none());
            }
            RunEvent::RunFinished { .. } | RunEvent::RunFailed { .. } => break,
            _ => {}
        }
    }

    let outcome = join.await.expect("task panicked").expect("run failed");
    assert!(saw_request);
    assert!(saw_resolved);
    assert_eq!(executions.load(Ordering::SeqCst), 1);
    assert_eq!(outcome.response, "done");
    assert!(outcome.history.iter().any(|message| {
        message.role == Role::Tool
            && message.text() == "ok"
            && message.is_error == Some(false)
    }));
}

#[tokio::test]
async fn denied_tool_does_not_execute_and_model_can_recover() {
    let executions = Arc::new(AtomicUsize::new(0));
    let executions_for_tool = executions.clone();
    let mut tools = ToolRegistry::new();
    tools.register_fn("danger", move |_call: ToolCall, _ctx: ToolContext| {
        let executions = executions_for_tool.clone();
        async move {
            executions.fetch_add(1, Ordering::SeqCst);
            Ok::<ToolResult, ToolError>(ToolResult::ok("should not run"))
        }
    });

    let provider = ScriptedProvider::new(vec![
        tool_call_script("call-denied", "danger", "{}"),
        text_script("denied handled"),
    ]);
    let runtime = AgentRuntime::new(
        Arc::new(provider),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_approval_policy(RequireAllTools);

    let RunHandle {
        mut events,
        control,
        join,
    } = runtime.start(RunRequest::new(
        "run-denied",
        "conv-denied",
        model(),
        "go",
    ));

    let mut saw_denial = false;
    while let Some(event) = events.recv().await {
        match &event {
            RunEvent::ToolApprovalRequested { execution_id, .. } => {
                assert!(control.deny(execution_id.clone(), "blocked by policy"));
            }
            RunEvent::ToolApprovalResolved {
                approved, reason, ..
            } => {
                saw_denial = !*approved && reason.as_deref() == Some("blocked by policy");
            }
            RunEvent::RunFinished { .. } | RunEvent::RunFailed { .. } => break,
            _ => {}
        }
    }

    let outcome = join.await.expect("task panicked").expect("run failed");
    assert!(saw_denial);
    assert_eq!(executions.load(Ordering::SeqCst), 0);
    assert_eq!(outcome.response, "denied handled");
    assert!(outcome.history.iter().any(|message| {
        message.role == Role::Tool
            && message.is_error == Some(true)
            && message.text().contains("blocked by policy")
    }));
}

#[tokio::test]
async fn completed_execution_is_reused_by_deterministic_execution_id() {
    let executions = Arc::new(AtomicUsize::new(0));
    let executions_for_tool = executions.clone();
    let mut tools = ToolRegistry::new();
    tools.register_fn("echo", move |_call: ToolCall, _ctx: ToolContext| {
        let executions = executions_for_tool.clone();
        async move {
            executions.fetch_add(1, Ordering::SeqCst);
            Ok::<ToolResult, ToolError>(ToolResult::ok("original result"))
        }
    });

    let provider = ScriptedProvider::new(vec![
        tool_call_script("call-same", "echo", "{}"),
        text_script("first"),
        tool_call_script("call-same", "echo", "{}"),
        text_script("second"),
    ]);
    let store = Arc::new(InMemoryToolExecutionStore::new());
    let runtime = AgentRuntime::new(
        Arc::new(provider),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_execution_store(store.clone());

    let mut first = runtime.start(RunRequest::new(
        "run-shared",
        "conv-a",
        model(),
        "first",
    ));
    let _ = collect_until_terminal(&mut first.events).await;
    let first_outcome = first.join.await.expect("task panicked").expect("run failed");
    assert_eq!(first_outcome.response, "first");

    let RunHandle {
        mut events,
        control: _,
        join,
    } = runtime.start(RunRequest::new(
        "run-shared",
        "conv-b",
        model(),
        "second",
    ));
    let emitted = collect_until_terminal(&mut events).await;
    let second_outcome = join.await.expect("task panicked").expect("run failed");

    assert_eq!(executions.load(Ordering::SeqCst), 1);
    assert_eq!(second_outcome.response, "second");
    assert!(emitted
        .iter()
        .any(|event| matches!(event, RunEvent::ToolExecutionReused { .. })));
    assert!(!emitted
        .iter()
        .any(|event| matches!(event, RunEvent::ToolExecutionFinished { .. })));
    assert!(second_outcome.history.iter().any(|message| {
        message.role == Role::Tool && message.text() == "original result"
    }));
    assert_eq!(store.len(), 1);
}

#[tokio::test]
async fn in_flight_execution_is_not_replayed_automatically() {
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

    let store = Arc::new(InMemoryToolExecutionStore::new());
    let _ = store
        .begin("run-uncertain:call-u")
        .await
        .expect("mark in-flight");

    let provider = ScriptedProvider::new(vec![
        tool_call_script("call-u", "echo", "{}"),
        text_script("noted"),
    ]);
    let runtime = AgentRuntime::new(
        Arc::new(provider),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_execution_store(store);

    let RunHandle {
        mut events,
        control: _,
        join,
    } = runtime.start(RunRequest::new(
        "run-uncertain",
        "conv-u",
        model(),
        "go",
    ));
    let _ = collect_until_terminal(&mut events).await;
    let outcome = join.await.expect("task panicked").expect("run failed");

    assert_eq!(executions.load(Ordering::SeqCst), 0);
    assert_eq!(outcome.response, "noted");
    assert!(outcome.history.iter().any(|message| {
        message.role == Role::Tool
            && message.is_error == Some(true)
            && message.text().contains("uncertain")
    }));
}

#[tokio::test]
async fn cancellation_while_waiting_for_approval_skips_tool_and_persists_error_result() {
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

    let provider = ScriptedProvider::new(vec![tool_call_script(
        "call-cancel",
        "echo",
        "{}",
    )]);
    let runtime = AgentRuntime::new(
        Arc::new(provider),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_approval_policy(RequireAllTools);

    let RunHandle {
        mut events,
        control,
        join,
    } = runtime.start(RunRequest::new(
        "run-cancel",
        "conv-cancel",
        model(),
        "go",
    ));

    while let Some(event) = events.recv().await {
        match event {
            RunEvent::ToolApprovalRequested { .. } => control.cancel(),
            RunEvent::RunFinished { .. } | RunEvent::RunFailed { .. } => break,
            _ => {}
        }
    }

    let outcome = timeout(Duration::from_secs(2), join)
        .await
        .expect("runtime did not stop after cancel")
        .expect("task panicked")
        .expect("run failed");

    assert_eq!(outcome.stop_reason, StopReason::Cancelled);
    assert_eq!(executions.load(Ordering::SeqCst), 0);
    assert!(outcome.history.iter().any(|message| {
        message.role == Role::Tool
            && message.is_error == Some(true)
            && message.text().contains("cancelled before approval")
    }));
}

#[tokio::test]
async fn approval_timeout_denies_tool_without_executing_it() {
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
        tool_call_script("call-timeout", "echo", "{}"),
        text_script("timeout handled"),
    ]);
    let runtime = AgentRuntime::new(
        Arc::new(provider),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_approval_policy(RequireAllTools)
    .with_approval_timeout(Duration::from_millis(20));

    let RunHandle {
        mut events,
        control: _control,
        join,
    } = runtime.start(RunRequest::new(
        "run-timeout",
        "conv-timeout",
        model(),
        "go",
    ));

    let emitted = timeout(Duration::from_secs(2), collect_until_terminal(&mut events))
        .await
        .expect("approval timeout did not resolve");
    let outcome = timeout(Duration::from_secs(2), join)
        .await
        .expect("runtime did not finish")
        .expect("task panicked")
        .expect("run failed");

    assert_eq!(executions.load(Ordering::SeqCst), 0);
    assert_eq!(outcome.response, "timeout handled");
    assert!(emitted.iter().any(|event| matches!(
        event,
        RunEvent::ToolApprovalResolved {
            approved: false,
            reason: Some(reason),
            ..
        } if reason.contains("timed out")
    )));
    assert!(outcome.history.iter().any(|message| {
        message.role == Role::Tool
            && message.is_error == Some(true)
            && message.text().contains("timed out")
    }));
}

#[tokio::test]
async fn cancellation_stops_a_hung_tool_and_marks_its_receipt_uncertain() {
    let mut tools = ToolRegistry::new();
    tools.register_fn("slow", |_call: ToolCall, _ctx: ToolContext| async move {
        std::future::pending::<Result<ToolResult, ToolError>>().await
    });
    let store = Arc::new(InMemoryToolExecutionStore::new());
    let provider = ScriptedProvider::new(vec![tool_call_script("call-slow", "slow", "{}")]);
    let runtime = AgentRuntime::new(
        Arc::new(provider),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_execution_store(store.clone());
    let RunHandle {
        mut events,
        control,
        join,
    } = runtime.start(RunRequest::new(
        "run-cancel-tool",
        "conv-cancel-tool",
        model(),
        "go",
    ));

    timeout(Duration::from_secs(2), async {
        while let Some(event) = events.recv().await {
            match event {
                RunEvent::ToolExecutionStarted { .. } => control.cancel(),
                RunEvent::RunFinished { .. } | RunEvent::RunFailed { .. } => break,
                _ => {}
            }
        }
    })
    .await
    .expect("runtime did not stop while tool was pending");

    let outcome = timeout(Duration::from_secs(2), join)
        .await
        .expect("runtime task did not finish")
        .expect("task panicked")
        .expect("run failed");
    assert_eq!(outcome.stop_reason, StopReason::Cancelled);
    assert!(outcome.history.iter().any(|message| {
        message.role == Role::Tool
            && message.is_error == Some(true)
            && message.text().contains("uncertain")
    }));
    assert_eq!(
        store
            .begin("run-cancel-tool:call-slow")
            .await
            .expect("receipt lookup"),
        BeginExecution::Uncertain
    );
}
