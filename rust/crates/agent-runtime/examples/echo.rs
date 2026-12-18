use std::sync::Arc;

use agent_core::{ModelSpec, RunEvent, RunRequest};
use agent_provider::EchoProvider;
use agent_runtime::AgentRuntime;
use agent_session::InMemorySessionStore;
use agent_tools::ToolRegistry;

#[tokio::main]
async fn main() {
    let runtime = AgentRuntime::new(
        Arc::new(EchoProvider),
        Arc::new(ToolRegistry::new()),
        Arc::new(InMemorySessionStore::new()),
    );

    let request = RunRequest::new(
        "run-echo-1",
        "conv-echo-1",
        ModelSpec::new("echo", "echo"),
        "hello rust runtime",
    )
    .with_system_prompt("You are a concise assistant.");

    let mut handle = runtime.start(request);
    while let Some(event) = handle.events.recv().await {
        let finished = matches!(
            event,
            RunEvent::RunFinished { .. } | RunEvent::RunFailed { .. }
        );
        println!("{event:?}");
        if finished {
            break;
        }
    }

    let outcome = handle.join.await.expect("runtime task panicked");
    println!("outcome: {outcome:?}");
}
