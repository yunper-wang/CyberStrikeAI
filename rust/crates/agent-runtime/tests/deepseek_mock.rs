use std::sync::Arc;
use std::time::Duration;

use agent_core::{
    ModelSpec, Role, RunEvent, RunRequest, StopReason, ToolCall, ToolContext, ToolResult,
    ToolSpec,
};
use agent_provider::DeepSeekProvider;
use agent_runtime::{AgentRuntime, RunHandle};
use agent_session::InMemorySessionStore;
use agent_tools::{ToolError, ToolRegistry};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Debug)]
struct RecordedRequest {
    head: String,
    body: Value,
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn read_request(stream: &mut TcpStream) -> RecordedRequest {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut chunk).await.expect("read header");
        assert!(read > 0, "connection closed before headers");
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find_subslice(&buffer, b"\r\n\r\n") {
            break position + 4;
        }
    };

    let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let content_length = head
        .lines()
        .find_map(|line| {
            let lower = line.to_ascii_lowercase();
            lower
                .strip_prefix("content-length:")
                .map(|value| value.trim().parse::<usize>().expect("content length"))
        })
        .unwrap_or_default();

    while buffer.len() < header_end + content_length {
        let read = stream.read(&mut chunk).await.expect("read body");
        assert!(read > 0, "connection closed before body");
        buffer.extend_from_slice(&chunk[..read]);
    }

    let body = serde_json::from_slice(&buffer[header_end..header_end + content_length])
        .expect("request JSON");
    RecordedRequest { head, body }
}

async fn respond_sse(stream: &mut TcpStream, payload: &str) {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n{payload}"
    );
    stream
        .write_all(response.as_bytes())
        .await
        .expect("write response");
    stream.shutdown().await.expect("shutdown response");
}

#[tokio::test]
async fn deepseek_provider_runs_tool_loop_through_runtime() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("local address");

    let server = tokio::spawn(async move {
        let mut recorded = Vec::new();

        for response_body in [
            concat!(
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"need echo\",",
                "\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"echo\",",
                "\"arguments\":\"{\\\"text\\\":\"}}]}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,",
                "\"function\":{\"arguments\":\"\\\"ping\\\"}\"}}]}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"\"},\"finish_reason\":\"tool_calls\"}],",
                "\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,",
                "\"prompt_cache_hit_tokens\":4}}\n\n",
                "data: [DONE]\n\n"
            ),
            concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"tool said ping\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"\"},\"finish_reason\":\"stop\"}],",
                "\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":3,",
                "\"prompt_cache_hit_tokens\":8}}\n\n",
                "data: [DONE]\n\n"
            ),
        ] {
            let (mut stream, _) = listener.accept().await.expect("accept");
            recorded.push(read_request(&mut stream).await);
            respond_sse(&mut stream, response_body).await;
        }

        recorded
    });

    let mut model = ModelSpec::new("deepseek", "deepseek-chat");
    model.base_url = Some(format!("http://{address}/v1"));
    model.api_key = Some("test-key".into());
    model.reasoning = Some(true);

    let mut tools = ToolRegistry::new();
    tools.register_fn("echo", |call: ToolCall, _ctx: ToolContext| async move {
        let text = call
            .arguments
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Ok::<ToolResult, ToolError>(ToolResult::ok(format!("echo: {text}")))
    });
    let tool_spec = ToolSpec {
        name: "echo".into(),
        description: "Echo text back".into(),
        parameters: json!({
            "type": "object",
            "properties": { "text": { "type": "string" } },
            "required": ["text"]
        }),
        output_schema: None,
    };

    let runtime = AgentRuntime::new(
        Arc::new(DeepSeekProvider::new("test-key")),
        Arc::new(tools),
        Arc::new(InMemorySessionStore::new()),
    );
    let request = RunRequest::new("run-deepseek", "conv-deepseek", model, "use echo")
        .with_tools(vec![tool_spec])
        .with_system_prompt("You are a test assistant.");

    let RunHandle {
        mut events,
        control: _,
        join,
    } = runtime.start(request);

    let mut saw_thinking = false;
    let mut saw_tool_execution = false;
    while let Some(event) = events.recv().await {
        match event {
            RunEvent::ThinkingDelta { text, .. } if text == "need echo" => {
                saw_thinking = true;
            }
            RunEvent::ToolExecutionFinished { result, .. } if result.content == "echo: ping" => {
                saw_tool_execution = true;
            }
            RunEvent::RunFinished { .. } | RunEvent::RunFailed { .. } => break,
            _ => {}
        }
    }

    let outcome = join.await.expect("task panicked").expect("run failed");
    let recorded = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("mock server timed out")
        .expect("mock server panicked");

    assert!(saw_thinking);
    assert!(saw_tool_execution);
    assert_eq!(outcome.response, "tool said ping");
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.turns, 2);
    assert_eq!(outcome.usage.input_tokens, 30);
    assert_eq!(outcome.usage.output_tokens, 8);
    assert_eq!(outcome.usage.cache_read_tokens, 12);
    assert!(outcome.history.iter().any(|message| {
        message.role == Role::Tool
            && message.text() == "echo: ping"
            && message.is_error == Some(false)
    }));

    assert_eq!(recorded.len(), 2);
    assert!(recorded[0].head.starts_with("POST /v1/chat/completions "));
    assert_eq!(recorded[0].body["stream"], true);
    assert_eq!(recorded[0].body["thinking"]["type"], "enabled");
    assert_eq!(recorded[0].body["tools"][0]["function"]["name"], "echo");

    let second_messages = recorded[1].body["messages"]
        .as_array()
        .expect("messages array");
    assert_eq!(second_messages[0]["role"], "system");
    let assistant = second_messages
        .iter()
        .find(|message| message["role"] == "assistant" && message.get("tool_calls").is_some())
        .expect("assistant tool call message");
    assert_eq!(assistant["reasoning_content"], "need echo");
    assert_eq!(
        assistant["tool_calls"][0]["function"]["arguments"],
        "{\"text\":\"ping\"}"
    );
    assert!(second_messages.iter().any(|message| {
        message["role"] == "tool"
            && message["tool_call_id"] == "call-1"
            && message["content"] == "echo: ping"
    }));
}
