use std::sync::{Arc, Mutex};

use agent_core::{Message, ModelSpec, RunEvent, RunRequest, StopReason};
use agent_provider::{
    ModelProvider, ModelRequest, ModelStream, ModelStreamEvent, ProviderError,
};
use agent_runtime::{AgentRuntime, RunHandle, SlidingWindowCompactor};
use agent_session::InMemorySessionStore;
use agent_tools::ToolRegistry;
use async_trait::async_trait;
use futures_util::stream;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct RecordingProvider {
    requests: Arc<Mutex<Vec<ModelRequest>>>,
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
