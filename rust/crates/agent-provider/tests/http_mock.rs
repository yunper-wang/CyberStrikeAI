use std::time::Duration;

use agent_core::{Message, ModelSpec, StopReason};
use agent_provider::{
    AnthropicProvider, ModelProvider, ModelRequest, ModelStreamEvent, OpenAIProvider,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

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
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{payload}"
    );
    stream
        .write_all(response.as_bytes())
        .await
        .expect("write response");
    stream.shutdown().await.expect("shutdown response");
}

async fn collect_events(mut stream: agent_provider::ModelStream) -> Vec<ModelStreamEvent> {
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.expect("stream item"));
    }
    events
}

#[tokio::test]
async fn openai_provider_posts_chat_completions_and_decodes_sse() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let recorded = read_request(&mut stream).await;
        respond_sse(
            &mut stream,
            concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],",
                "\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":2,",
                "\"prompt_tokens_details\":{\"cached_tokens\":3}}}\n\n",
                "data: [DONE]\n\n"
            ),
        )
        .await;
        recorded
    });
    let mut model = ModelSpec::new("openai", "gpt-4.1");
    model.base_url = Some(format!("http://{address}/v1"));
    model.reasoning = Some(true);
    let request = ModelRequest {
        model,
        system_prompt: "system".into(),
        messages: vec![Message::user("hi")],
        tools: Vec::new(),
    };

    let stream = OpenAIProvider::new("openai-key")
        .stream(request, CancellationToken::new())
        .await
        .expect("stream");
    let events = collect_events(stream).await;
    let recorded = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("server timeout")
        .expect("server task");

    assert!(recorded.head.starts_with("POST /v1/chat/completions "));
    assert!(
        recorded
            .head
            .to_ascii_lowercase()
            .contains("authorization: bearer openai-key")
    );
    assert!(recorded.body.get("thinking").is_none());
    assert_eq!(recorded.body["stream"], true);
    assert!(events.iter().any(|event| matches!(
        event,
        ModelStreamEvent::TextDelta(text) if text == "hello"
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        ModelStreamEvent::Finished {
            stop_reason: StopReason::EndTurn,
            ..
        }
    )));
}

#[tokio::test]
async fn anthropic_provider_posts_messages_and_decodes_sse() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let recorded = read_request(&mut stream).await;
        respond_sse(
            &mut stream,
            concat!(
                "event: message_start\n",
                "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5}}}\n\n",
                "event: content_block_delta\n",
                "data: {\"type\":\"content_block_delta\",\"index\":0,",
                "\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n",
                "event: message_delta\n",
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},",
                "\"usage\":{\"output_tokens\":2}}\n\n",
                "event: message_stop\n",
                "data: {\"type\":\"message_stop\"}\n\n"
            ),
        )
        .await;
        recorded
    });
    let mut model = ModelSpec::new("anthropic", "claude-sonnet-4-5");
    model.base_url = Some(format!("http://{address}/v1"));
    let request = ModelRequest {
        model,
        system_prompt: "system".into(),
        messages: vec![Message::user("hi")],
        tools: Vec::new(),
    };

    let stream = AnthropicProvider::new("anthropic-key")
        .stream(request, CancellationToken::new())
        .await
        .expect("stream");
    let events = collect_events(stream).await;
    let recorded = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("server timeout")
        .expect("server task");

    assert!(recorded.head.starts_with("POST /v1/messages "));
    let lower_head = recorded.head.to_ascii_lowercase();
    assert!(lower_head.contains("x-api-key: anthropic-key"));
    assert!(lower_head.contains("anthropic-version: 2023-06-01"));
    assert_eq!(recorded.body["max_tokens"], 1024);
    assert_eq!(recorded.body["system"], "system");
    assert!(events.iter().any(|event| matches!(
        event,
        ModelStreamEvent::TextDelta(text) if text == "hello"
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        ModelStreamEvent::Finished {
            stop_reason: StopReason::EndTurn,
            ..
        }
    )));
}

#[tokio::test]
async fn provider_returns_when_response_headers_exceed_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let _server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let _recorded = read_request(&mut stream).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
    });
    let mut model = ModelSpec::new("openai", "gpt-4.1");
    model.base_url = Some(format!("http://{address}/v1"));
    model.extra = Some(json!({ "responseTimeoutMs": 80 }));
    let request = ModelRequest {
        model,
        system_prompt: String::new(),
        messages: vec![Message::user("hi")],
        tools: Vec::new(),
    };

    let error = match OpenAIProvider::new("key")
        .stream(request, CancellationToken::new())
        .await
    {
        Ok(_) => panic!("response timeout was not enforced"),
        Err(error) => error,
    };

    assert!(
        error
            .to_string()
            .contains("did not return response headers within 80 ms")
    );
    assert!(error.is_retryable());
}

#[tokio::test]
async fn provider_stops_when_sse_stream_becomes_idle() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let _server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let _recorded = read_request(&mut stream).await;
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            )
            .await
            .expect("write headers");
        stream.flush().await.expect("flush headers");
        tokio::time::sleep(Duration::from_secs(2)).await;
    });
    let mut model = ModelSpec::new("anthropic", "claude-sonnet-4-5");
    model.base_url = Some(format!("http://{address}/v1"));
    model.extra = Some(json!({ "streamIdleTimeoutMs": 80 }));
    let request = ModelRequest {
        model,
        system_prompt: String::new(),
        messages: vec![Message::user("hi")],
        tools: Vec::new(),
    };
    let mut stream = AnthropicProvider::new("key")
        .stream(request, CancellationToken::new())
        .await
        .expect("stream");
    let error = tokio::time::timeout(Duration::from_secs(1), async {
        while let Some(item) = stream.next().await {
            if let Err(error) = item {
                return error;
            }
        }
        panic!("stream ended without an idle timeout");
    })
    .await
    .expect("idle timeout ran");

    assert!(
        error
            .to_string()
            .contains("stream idle timeout after 80 ms")
    );
    assert!(error.is_retryable());
}

#[test]
fn provider_error_retryability_distinguishes_auth_and_transient_statuses() {
    assert!(!agent_provider::ProviderError::http_status("OpenAI", 401, "bad key").is_retryable());
    assert!(agent_provider::ProviderError::http_status("OpenAI", 429, "rate limit").is_retryable());
    assert!(
        agent_provider::ProviderError::http_status("OpenAI", 503, "unavailable").is_retryable()
    );
}

#[tokio::test]
async fn custom_headers_expand_env_placeholders_before_sending() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let recorded = read_request(&mut stream).await;
        respond_sse(
            &mut stream,
            concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            ),
        )
        .await;
        recorded
    });
    let mut model = ModelSpec::new("openai", "gpt-4.1");
    model.base_url = Some(format!("http://{address}/v1"));
    model.headers.insert("x-env".into(), "${PATH}".into());
    model.headers.insert(
        "x-default".into(),
        "${CSAI_HEADER_UNSET_9F3K:-fallback-value}".into(),
    );
    // No session context at the provider layer: expands to empty and
    // the header is skipped rather than sent as a literal placeholder.
    model.headers.insert("x-session".into(), "%session_id%".into());
    let request = ModelRequest {
        model,
        system_prompt: String::new(),
        messages: vec![Message::user("hi")],
        tools: Vec::new(),
    };

    let stream = OpenAIProvider::new("key")
        .stream(request, CancellationToken::new())
        .await
        .expect("stream");
    let _events = collect_events(stream).await;
    let recorded = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("server timeout")
        .expect("server task");

    let lower_head = recorded.head.to_ascii_lowercase();
    let path = std::env::var("PATH").expect("PATH set");
    assert!(
        lower_head.contains(&format!("x-env: {}", path.to_ascii_lowercase())),
        "head: {}",
        recorded.head
    );
    assert!(lower_head.contains("x-default: fallback-value"), "head: {}", recorded.head);
    assert!(!lower_head.contains("x-session:"), "head: {}", recorded.head);
    assert!(!recorded.head.contains("${"), "head: {}", recorded.head);
    assert!(!recorded.head.contains("%session_id%"), "head: {}", recorded.head);
}

#[tokio::test]
async fn custom_header_with_missing_env_fails_before_sending() {
    let mut model = ModelSpec::new("openai", "gpt-4.1");
    // Nothing listens here: expansion must error before any connect.
    model.base_url = Some("http://127.0.0.1:9/v1".into());
    model
        .headers
        .insert("x-key".into(), "${CSAI_HEADER_UNSET_9F3K}".into());
    let request = ModelRequest {
        model,
        system_prompt: String::new(),
        messages: vec![Message::user("hi")],
        tools: Vec::new(),
    };

    let error = match OpenAIProvider::new("key")
        .stream(request, CancellationToken::new())
        .await
    {
        Ok(_) => panic!("missing env placeholder must error"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("CSAI_HEADER_UNSET_9F3K"),
        "error: {error}"
    );
    assert!(!error.is_retryable(), "config error must not be retried: {error}");
}
