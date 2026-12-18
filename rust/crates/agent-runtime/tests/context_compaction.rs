use std::sync::{Arc, Mutex};

use agent_core::{
    ContentPart, Message, ModelSpec, RunEvent, RunRequest, StopReason,
};
use agent_provider::testing::RecordingScriptedProvider;
use agent_provider::{
    ModelProvider, ModelRequest, ModelStream, ModelStreamEvent, ProviderError,
};
use agent_runtime::{
    AgentRuntime, ModelSummarizingCompactor, RunHandle, SlidingWindowCompactor,
};
use agent_session::InMemorySessionStore;
use agent_tools::ToolRegistry;
use async_trait::async_trait;
use futures_util::stream;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct RecordingProvider {
    requests: Arc<Mutex<Vec<ModelRequest>>>,
}

struct PendingProvider;

#[async_trait]
impl ModelProvider for PendingProvider {
    async fn stream(
        &self,
        _request: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<ModelStream, ProviderError> {
        Ok(Box::pin(stream::pending::<Result<
            ModelStreamEvent,
            ProviderError,
        >>()))
    }
}

fn assistant(text: &str) -> Message {
    Message::assistant(
        vec![ContentPart::Text {
            text: text.into(),
        }],
        Vec::new(),
    )
}

fn response(text: &str) -> Vec<ModelStreamEvent> {
    vec![
        ModelStreamEvent::TextDelta(text.into()),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::EndTurn,
            usage: None,
        },
    ]
}

#[async_trait]
impl ModelProvider for RecordingProvider {
    async fn stream(
        &self,
        request: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<ModelStream, ProviderError> {
        self.requests
            .lock()
            .expect("requests mutex poisoned")
            .push(request);
        let events = vec![
            Ok(ModelStreamEvent::TextDelta("ok".into())),
            Ok(ModelStreamEvent::Finished {
                stop_reason: StopReason::EndTurn,
                usage: None,
            }),
        ];
        Ok(Box::pin(stream::iter(events)))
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
async fn runtime_sends_compacted_context_but_persists_full_history() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let provider = RecordingProvider {
        requests: requests.clone(),
    };
    let runtime = AgentRuntime::new(
        Arc::new(provider),
        Arc::new(ToolRegistry::new()),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_compactor(SlidingWindowCompactor::new(3, 200));

    let history = vec![
        Message::user("u1"),
        Message::user("assistant one"),
        Message::user("u2"),
        Message::user("assistant two"),
        Message::user("u3"),
        Message::user("assistant three"),
    ];
    let request = RunRequest::new(
        "run-compact",
        "conv-compact",
        ModelSpec::new("scripted", "test"),
        "u4",
    )
    .with_history(history.clone());

    let RunHandle {
        events,
        control: _,
        join,
    } = runtime.start(request);
    let emitted = collect_events(events).await;
    let outcome = join.await.expect("task panicked").expect("run failed");

    let captured = requests.lock().expect("requests mutex poisoned");
    assert_eq!(captured.len(), 1);
    let sent = &captured[0].messages;
    assert_eq!(sent.len(), 4);
    assert!(sent[0].text().starts_with("<conversation_summary>"));
    assert_eq!(sent.last().expect("last").text(), "u4");

    assert!(emitted.iter().any(|event| matches!(
        event,
        RunEvent::ContextCompacted {
            original_messages: 7,
            compacted_messages: 4,
            ..
        }
    )));
    assert_eq!(outcome.history.len(), history.len() + 2);
    assert_eq!(outcome.response, "ok");
}

#[tokio::test]
async fn model_compactor_summarizes_dropped_turns_before_sending_context() {
    let provider = Arc::new(RecordingScriptedProvider::new(vec![
        response("summary-ok"),
        response("final"),
    ]));
    let model = ModelSpec::new("scripted", "summary-model");
    let compactor = ModelSummarizingCompactor::new(provider.clone(), model.clone(), 4, 5_000);
    let runtime = AgentRuntime::new(
        provider.clone(),
        Arc::new(ToolRegistry::new()),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_compactor(compactor);

    let history = vec![
        Message::user("u1"),
        assistant("a1"),
        Message::user("u2"),
        assistant("a2"),
        Message::user("u3"),
        assistant("a3"),
    ];
    let request = RunRequest::new(
        "run-model-compact",
        "conv-model-compact",
        model,
        "u4",
    )
    .with_history(history.clone());

    let RunHandle {
        events,
        control: _control,
        join,
    } = runtime.start(request);
    let emitted = collect_events(events).await;
    let outcome = join.await.expect("task panicked").expect("run failed");
    let requests = provider.requests();

    assert_eq!(provider.calls(), 2);
    assert_eq!(requests[0].messages.len(), 1);
    assert!(requests[0].system_prompt.contains("summary"));
    assert!(requests[0].messages[0].text().contains("u1"));
    assert!(requests[0].messages[0].text().contains("u2"));
    assert!(!requests[0].messages[0].text().contains("u3"));
    assert!(requests[0].tools.is_empty());
    assert_eq!(requests[0].model.max_tokens, Some(512));

    let compacted = &requests[1].messages;
    assert_eq!(compacted.len(), 4);
    assert!(compacted[0]
        .text()
        .starts_with("<conversation_summary>"));
    assert!(compacted[0].text().contains("summary-ok"));
    assert_eq!(compacted.last().expect("last").text(), "u4");
    assert_eq!(outcome.response, "final");
    assert_eq!(outcome.history.len(), history.len() + 2);
    assert!(emitted.iter().any(|event| matches!(
        event,
        RunEvent::ContextCompacted {
            original_messages: 7,
            compacted_messages: 4,
            summary: Some(summary),
        } if summary == "summary-ok"
    )));
}

#[tokio::test]
async fn empty_model_summary_fails_the_run_explicitly() {
    let provider = Arc::new(RecordingScriptedProvider::new(vec![response("")]));
    let compactor = ModelSummarizingCompactor::new(
        provider.clone(),
        ModelSpec::new("scripted", "summary-model"),
        1,
        1,
    );
    let runtime = AgentRuntime::new(
        provider.clone(),
        Arc::new(ToolRegistry::new()),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_compactor(compactor);
    let request = RunRequest::new(
        "run-summary-fail",
        "conv-summary-fail",
        ModelSpec::new("scripted", "test"),
        "now",
    )
    .with_history(vec![Message::user("before")]);

    let RunHandle {
        events,
        control: _control,
        join,
    } = runtime.start(request);
    let emitted = collect_events(events).await;
    let error = join
        .await
        .expect("task panicked")
        .expect_err("empty summary must fail");

    assert!(error.to_string().contains("empty response"));
    assert_eq!(provider.calls(), 1);
    assert!(emitted.iter().any(|event| matches!(
        event,
        RunEvent::RunFailed { error } if error.contains("empty response")
    )));
}

#[tokio::test]
async fn cancellation_interrupts_a_pending_summary_provider() {
    let provider = Arc::new(PendingProvider);
    let compactor = ModelSummarizingCompactor::new(
        provider,
        ModelSpec::new("scripted", "summary-model"),
        1,
        1,
    );
    let runtime = AgentRuntime::new(
        Arc::new(PendingProvider),
        Arc::new(ToolRegistry::new()),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_compactor(compactor);
    let request = RunRequest::new(
        "run-summary-cancel",
        "conv-summary-cancel",
        ModelSpec::new("scripted", "test"),
        "now",
    )
    .with_history(vec![Message::user("before")]);

    let handle = runtime.start(request);
    let control = handle.control;
    let mut events = handle.events;
    let mut cancelled = false;
    while let Some(event) = events.recv().await {
        if matches!(event, RunEvent::TurnStarted { .. }) {
            control.cancel();
            cancelled = true;
        }
        if matches!(
            event,
            RunEvent::RunFinished { .. } | RunEvent::RunFailed { .. }
        ) {
            break;
        }
    }
    let outcome = handle.join.await.expect("task panicked").expect("run");

    assert!(cancelled);
    assert_eq!(outcome.stop_reason, StopReason::Cancelled);
    assert_eq!(outcome.turns, 0);
}
