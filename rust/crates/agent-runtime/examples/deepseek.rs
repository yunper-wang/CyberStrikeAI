use std::sync::Arc;

use agent_core::{ModelSpec, RunEvent, RunRequest};
use agent_provider::DeepSeekProvider;
use agent_runtime::AgentRuntime;
use agent_session::InMemorySessionStore;
use agent_tools::ToolRegistry;

#[tokio::main]
async fn main() {
    let provider = DeepSeekProvider::from_env().expect("set DEEPSEEK_API_KEY first");
    let model_name =
        std::env::var("DEEPSEEK_MODEL").unwrap_or_else(|_| "deepseek-chat".to_string());
    let prompt = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let prompt = if prompt.trim().is_empty() {
        "Reply with OK only.".to_string()
    } else {
        prompt
    };

    let runtime = AgentRuntime::new(
        Arc::new(provider),
        Arc::new(ToolRegistry::new()),
        Arc::new(InMemorySessionStore::new()),
    );
    let request = RunRequest::new(
        "run-deepseek-1",
        "conv-deepseek-1",
        ModelSpec::new("deepseek", model_name),
        prompt,
    )
    .with_system_prompt("You are a concise assistant.");

    let mut handle = runtime.start(request);
    while let Some(event) = handle.events.recv().await {
        match &event {
            RunEvent::TextDelta { text, .. } => print!("{text}"),
            RunEvent::RunFailed { error } => eprintln!("run failed: {error}"),
            _ => {}
        }
        if matches!(
            event,
            RunEvent::RunFinished { .. } | RunEvent::RunFailed { .. }
        ) {
            break;
        }
    }

    match handle.join.await.expect("runtime task panicked") {
        Ok(outcome) => println!("\n\n[turns={}]", outcome.turns),
        Err(error) => {
            eprintln!("runtime error: {error}");
            std::process::exit(1);
        }
    }
}
