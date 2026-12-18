use std::sync::Arc;

use agent_core::{ModelSpec, RunRequest, StopReason};
use agent_host::{Host, serve_http, serve_jsonl};
use agent_provider::testing::ScriptedProvider;
use agent_provider::ModelStreamEvent;
use agent_runtime::AgentRuntime;
use agent_session::InMemorySessionStore;
use agent_tools::ToolRegistry;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

fn request(run_id: &str, text: &str) -> RunRequest {
    RunRequest::new(
        run_id,
        format!("conv-{run_id}"),
        ModelSpec::new("scripted", "test"),
        text,
    )
}

fn host_with_final(answer: &str) -> Host {
    let provider = ScriptedProvider::new(vec![vec![
        ModelStreamEvent::TextDelta(answer.into()),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::EndTurn,
            usage: None,
        },
    ]]);
    let runtime = AgentRuntime::new(
        Arc::new(provider),
        Arc::new(ToolRegistry::new()),
        Arc::new(InMemorySessionStore::new()),
    );
    Host::new(runtime)
}

#[tokio::test]
async fn stdio_jsonl_accepts_run_and_emits_event_records() {
    let host = host_with_final("stdio answer");
    let (client, server) = tokio::io::duplex(64 * 1024);
    let (client_read, mut client_write) = tokio::io::split(client);
    let (server_read, server_write) = tokio::io::split(server);
    let serve = tokio::spawn(serve_jsonl(
        host,
        BufReader::new(server_read),
        server_write,
    ));

    let mut input = serde_json::to_vec(&json!({
        "type": "run",
        "request": request("run-stdio", "hello")
    }))
    .expect("encode input");
    input.push(b'\n');
    client_write.write_all(&input).await.expect("write input");
    client_write.shutdown().await.expect("close input");

    let mut output = String::new();
    BufReader::new(client_read)
        .read_to_string(&mut output)
        .await
        .expect("read output");
    serve.await.expect("join serve").expect("serve");

    let records = output
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("JSON record"))
        .collect::<Vec<_>>();
    assert!(records.iter().any(|record| {
        record["type"] == "event"
            && record["run_id"] == "run-stdio"
            && record["event"]["type"] == "run_finished"
            && record["event"]["response"] == "stdio answer"
    }));
}

#[tokio::test]
async fn http_creates_run_and_streams_ndjson_events() {
    let host = host_with_final("http answer");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(serve_http(listener, host));
    let client = reqwest::Client::new();

    let response = client
        .post(format!("http://{address}/runs"))
        .json(&request("run-http", "hello"))
        .send()
        .await
        .expect("start run");
    assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);
    assert_eq!(
        response.json::<Value>().await.expect("start response")["run_id"],
        "run-http"
    );

    let events = client
        .get(format!("http://{address}/runs/run-http/events"))
        .send()
        .await
        .expect("events request")
        .text()
        .await
        .expect("events body");
    assert!(events.contains("\"type\":\"run_finished\""));
    assert!(events.contains("\"response\":\"http answer\""));

    let control = client
        .post(format!("http://{address}/runs/run-http/control"))
        .json(&json!({ "action": "cancel" }))
        .send()
        .await
        .expect("control request");
    assert_eq!(control.status(), reqwest::StatusCode::NO_CONTENT);

    server.abort();
}
