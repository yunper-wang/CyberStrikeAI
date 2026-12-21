use std::sync::Arc;

use agent_core::{ModelSpec, RunRequest, StopReason, ToolResult};
use agent_provider::ModelStreamEvent;
use agent_provider::testing::ScriptedProvider;
use agent_runtime::AgentRuntime;
use agent_session::InMemorySessionStore;
use agent_tools::ToolRegistry;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use super::*;

fn tool_call_events() -> Vec<ModelStreamEvent> {
    vec![
        ModelStreamEvent::ToolCallDelta(agent_provider::ToolCallDelta {
            index: 0,
            id: Some("call-1".into()),
            name: Some("echo".into()),
            arguments_delta: "{\"text\":\"hello\"}".into(),
        }),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::ToolCalls,
            usage: None,
        },
    ]
}

fn final_events() -> Vec<ModelStreamEvent> {
    vec![
        ModelStreamEvent::TextDelta("done".into()),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::EndTurn,
            usage: None,
        },
    ]
}

#[tokio::test]
async fn stdio_bridge_delegates_tool_call_and_resumes_run() {
    let provider = ScriptedProvider::new(vec![tool_call_events(), final_events()]);
    let (output_tx, output_rx) = mpsc::unbounded_channel();
    let bridge = Arc::new(ToolBridge::new(output_tx.clone()));
    let runtime = AgentRuntime::new(
        Arc::new(provider),
        Arc::new(ToolRegistry::new().with_fallback(bridge.clone())),
        Arc::new(InMemorySessionStore::new()),
    );
    let host = Host::new(runtime);

    let (client, server) = tokio::io::duplex(256 * 1024);
    let (client_read, mut client_write) = tokio::io::split(client);
    let (server_read, server_write) = tokio::io::split(server);
    let serve = tokio::spawn(serve_jsonl_inner(
        host,
        Some(bridge),
        BufReader::new(server_read),
        server_write,
        output_tx,
        output_rx,
    ));

    let request = RunRequest::new(
        "run-bridge",
        "conv-bridge",
        ModelSpec::new("scripted", "test"),
        "please call echo",
    )
    .with_tools(vec![agent_core::ToolSpec {
        name: "echo".into(),
        description: "Echo text".into(),
        parameters: json!({
            "type": "object",
            "properties": { "text": { "type": "string" } },
            "required": ["text"]
        }),
        output_schema: None,
    }]);
    let mut line = serde_json::to_vec(&json!({ "type": "run", "request": request })).unwrap();
    line.push(b'\n');
    client_write.write_all(&line).await.unwrap();
    client_write.flush().await.unwrap();

    let mut lines = BufReader::new(client_read).lines();
    let mut saw_tool_call = false;
    let mut finished: Option<Value> = None;
    while let Some(line) = lines.next_line().await.unwrap() {
        let record: Value = serde_json::from_str(&line).unwrap();
        match record["type"].as_str() {
            Some("tool_call") => {
                saw_tool_call = true;
                assert_eq!(record["run_id"], "run-bridge");
                assert_eq!(record["call"]["name"], "echo");
                assert_eq!(record["call"]["arguments"]["text"], "hello");
                let reply = json!({
                    "type": "tool_result",
                    "execution_id": record["execution_id"],
                    "result": ToolResult::ok("echo: hello")
                });
                let mut reply_line = serde_json::to_vec(&reply).unwrap();
                reply_line.push(b'\n');
                client_write.write_all(&reply_line).await.unwrap();
                client_write.flush().await.unwrap();
            }
            Some("event") if record["event"]["type"] == "run_finished" => {
                finished = Some(record);
                break;
            }
            _ => {}
        }
    }
    client_write.shutdown().await.unwrap();

    serve.await.unwrap().unwrap();
    assert!(saw_tool_call, "host must receive the tool call");
    let finished = finished.expect("run must finish");
    assert_eq!(finished["event"]["response"], "done");
}
