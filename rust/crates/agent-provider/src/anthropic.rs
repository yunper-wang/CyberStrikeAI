use std::fmt;
use std::time::Duration;

use agent_core::{ContentPart, Message, Role, StopReason, Usage};
use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::redirect::Policy;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;

use crate::sse::{SseDecoder, SseItem};
use crate::{
    ModelProvider, ModelRequest, ModelStream, ModelStreamEvent, ProviderError, StreamDiagnostics,
    ToolCallDelta, response_timeout, send_request, stream_idle_timeout, stream_request_headers,
    validated_tool_specs,
};

const DEFAULT_BASE_URL: &str = "https://api.anthropic.com/v1";
const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: u32 = 1024;
const MAX_ERROR_CHARS: usize = 2_000;

pub struct AnthropicProvider {
    api_key: String,
    base_url: String,
    client: reqwest::Client,
}

impl fmt::Debug for AnthropicProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnthropicProvider")
            .field("api_key", &"<redacted>")
            .field("base_url", &self.base_url)
            .finish()
    }
}

impl AnthropicProvider {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::with_base_url(api_key, DEFAULT_BASE_URL)
    }

    pub fn with_base_url(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        let base_url = base_url.into();
        let base_url = if base_url.trim().is_empty() {
            DEFAULT_BASE_URL.to_string()
        } else {
            base_url
        };
        Self {
            api_key: api_key.into(),
            base_url,
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .redirect(same_origin_redirects())
                .build()
                .expect("failed to build Anthropic HTTP client"),
        }
    }

    pub fn from_env() -> Result<Self, ProviderError> {
        let api_key = std::env::var("ANTHROPIC_API_KEY").map_err(|_| {
            ProviderError::Protocol("ANTHROPIC_API_KEY environment variable is not set".into())
        })?;
        let base_url = std::env::var("ANTHROPIC_BASE_URL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        Ok(Self::with_base_url(api_key, base_url))
    }
}

#[async_trait]
impl ModelProvider for AnthropicProvider {
    async fn stream(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ModelStream, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let api_key = request
            .model
            .api_key
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(&self.api_key);
        if api_key.trim().is_empty() {
            return Err(ProviderError::Protocol("Anthropic API key is empty".into()));
        }
        let base_url = request
            .model
            .base_url
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(&self.base_url);
        let builder = stream_request_headers(
            self.client
                .post(messages_url(base_url))
                .header("x-api-key", api_key)
                .header("anthropic-version", ANTHROPIC_VERSION)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .json(&build_request_body(&request)?),
        );
        let idle_timeout = stream_idle_timeout(&request.model);
        let response = send_request(
            crate::apply_custom_headers(builder, &request.model.headers)?,
            &cancel,
            response_timeout(&request.model),
            "Anthropic",
        )
        .await?;

        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(ProviderError::http_status(
                "Anthropic",
                status.as_u16(),
                truncate_text(&text, MAX_ERROR_CHARS),
            ));
        }

        let diagnostics = StreamDiagnostics::from_response("Anthropic", &response);
        diagnostics.log_start();
        let (event_tx, event_rx) = mpsc::channel(64);
        let task_cancel = cancel.clone();
        tokio::spawn(async move {
            run_stream(response, event_tx, task_cancel, idle_timeout, diagnostics).await;
        });
        Ok(Box::pin(ReceiverStream::new(event_rx)))
    }
}

async fn run_stream(
    response: reqwest::Response,
    event_tx: mpsc::Sender<Result<ModelStreamEvent, ProviderError>>,
    cancel: CancellationToken,
    idle_timeout: Duration,
    mut diagnostics: StreamDiagnostics,
) {
    let mut bytes = response.bytes_stream();
    let mut decoder = SseDecoder::default();
    let mut state = StreamState::default();

    loop {
        let idle = tokio::time::sleep(idle_timeout);
        tokio::pin!(idle);
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = event_tx.send(Err(ProviderError::Cancelled)).await;
                return;
            }
            _ = &mut idle => {
                let _ = event_tx
                    .send(Err(ProviderError::Transport(format!(
                        "Anthropic stream idle timeout after {} ms ({})",
                        idle_timeout.as_millis(),
                        diagnostics.describe()
                    ))))
                    .await;
                return;
            }
            next = bytes.next() => next,
        };
        let at_eof = next.is_none();
        let mut items = Vec::new();
        let result = match next {
            Some(Ok(chunk)) => {
                diagnostics.record_chunk(chunk.len());
                decoder.push(&chunk, &mut items)
            }
            Some(Err(error)) => Err(diagnostics.body_error(error)),
            None => decoder.finish(&mut items),
        };
        if let Err(error) = result {
            let _ = event_tx.send(Err(error)).await;
            return;
        }

        for item in items {
            let events = match item {
                SseItem::Done => state.finish(),
                SseItem::Data(payload) => match state.process_payload(&payload) {
                    Ok(events) => events,
                    Err(error) => {
                        let _ = event_tx.send(Err(error)).await;
                        return;
                    }
                },
            };
            for event in events {
                if event_tx.send(Ok(event)).await.is_err() {
                    return;
                }
            }
        }
        if at_eof {
            for event in state.finish() {
                if event_tx.send(Ok(event)).await.is_err() {
                    return;
                }
            }
            break;
        }
    }
}

#[derive(Default)]
struct StreamState {
    saw_tool_call: bool,
    finished: bool,
}

impl StreamState {
    fn process_payload(&mut self, payload: &str) -> Result<Vec<ModelStreamEvent>, ProviderError> {
        let event: Value = serde_json::from_str(payload).map_err(|error| {
            ProviderError::Protocol(format!(
                "invalid Anthropic stream JSON: {error}: {}",
                truncate_text(payload, 300)
            ))
        })?;
        let event_type = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut events = Vec::new();

        match event_type {
            "message_start" => {
                if let Some(usage) = event.pointer("/message/usage") {
                    events.push(ModelStreamEvent::Usage(parse_usage(usage)));
                }
            }
            "content_block_start" => {
                let index = event.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(block) = event.get("content_block") {
                    match block.get("type").and_then(Value::as_str) {
                        Some("tool_use") => {
                            self.saw_tool_call = true;
                            events.push(ModelStreamEvent::ToolCallDelta(ToolCallDelta {
                                index,
                                id: block
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .map(ToOwned::to_owned),
                                name: block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .map(ToOwned::to_owned),
                                arguments_delta: String::new(),
                            }));
                        }
                        Some("text") => {
                            if let Some(text) = block
                                .get("text")
                                .and_then(Value::as_str)
                                .filter(|text| !text.is_empty())
                            {
                                events.push(ModelStreamEvent::TextDelta(text.to_string()));
                            }
                        }
                        Some("thinking") => {
                            if let Some(text) = block
                                .get("thinking")
                                .and_then(Value::as_str)
                                .filter(|text| !text.is_empty())
                            {
                                events.push(ModelStreamEvent::ThinkingDelta(text.to_string()));
                            }
                            if let Some(signature) = block
                                .get("signature")
                                .and_then(Value::as_str)
                                .filter(|signature| !signature.is_empty())
                            {
                                events.push(ModelStreamEvent::ThinkingSignatureDelta(
                                    signature.to_string(),
                                ));
                            }
                        }
                        _ => {}
                    }
                }
            }
            "content_block_delta" => {
                let index = event.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(delta) = event.get("delta") {
                    match delta.get("type").and_then(Value::as_str) {
                        Some("text_delta") => {
                            if let Some(text) = delta
                                .get("text")
                                .and_then(Value::as_str)
                                .filter(|text| !text.is_empty())
                            {
                                events.push(ModelStreamEvent::TextDelta(text.to_string()));
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(text) = delta
                                .get("thinking")
                                .and_then(Value::as_str)
                                .filter(|text| !text.is_empty())
                            {
                                events.push(ModelStreamEvent::ThinkingDelta(text.to_string()));
                            }
                        }
                        Some("signature_delta") => {
                            if let Some(signature) = delta.get("signature").and_then(Value::as_str)
                            {
                                events.push(ModelStreamEvent::ThinkingSignatureDelta(
                                    signature.to_string(),
                                ));
                            }
                        }
                        Some("input_json_delta") => {
                            if let Some(partial) = delta.get("partial_json").and_then(Value::as_str)
                            {
                                events.push(ModelStreamEvent::ToolCallDelta(ToolCallDelta {
                                    index,
                                    id: None,
                                    name: None,
                                    arguments_delta: partial.to_string(),
                                }));
                            }
                        }
                        _ => {}
                    }
                }
            }
            "message_delta" => {
                if let Some(usage) = event.get("usage") {
                    events.push(ModelStreamEvent::Usage(parse_usage(usage)));
                }
                if let Some(reason) = event.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.finished = true;
                    events.push(ModelStreamEvent::Finished {
                        stop_reason: map_stop_reason(reason),
                        usage: None,
                    });
                }
            }
            "message_stop" => events.extend(self.finish()),
            "error" => {
                let detail = event
                    .get("error")
                    .map(Value::to_string)
                    .unwrap_or_else(|| event.to_string());
                return Err(ProviderError::Protocol(format!(
                    "Anthropic stream error: {}",
                    truncate_text(&detail, MAX_ERROR_CHARS)
                )));
            }
            _ => {}
        }
        Ok(events)
    }

    fn finish(&mut self) -> Vec<ModelStreamEvent> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        vec![ModelStreamEvent::Finished {
            stop_reason: if self.saw_tool_call {
                StopReason::ToolCalls
            } else {
                StopReason::EndTurn
            },
            usage: None,
        }]
    }
}

fn parse_usage(value: &Value) -> Usage {
    Usage {
        input_tokens: value
            .get("input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or_default() as u32,
        output_tokens: value
            .get("output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or_default() as u32,
        cache_read_tokens: value
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or_default() as u32,
        cache_write_tokens: value
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or_default() as u32,
    }
}

fn map_stop_reason(reason: &str) -> StopReason {
    match reason {
        "end_turn" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolCalls,
        "max_tokens" => StopReason::MaxTokens,
        "stop_sequence" => StopReason::StopSequence,
        other => StopReason::Other(other.to_string()),
    }
}

fn build_request_body(request: &ModelRequest) -> Result<Value, ProviderError> {
    let mut body = Map::new();
    if let Some(Value::Object(extra)) = &request.model.extra {
        for (key, value) in extra {
            if !matches!(
                key.as_str(),
                "model" | "messages" | "system" | "stream" | "tools" | "max_tokens"
            ) {
                body.insert(key.clone(), value.clone());
            }
        }
    }
    let (system, messages) = build_messages(
        &request.system_prompt,
        &request.messages,
        request.model.image_input.unwrap_or(true),
    );
    body.insert("model".into(), json!(request.model.model));
    body.insert(
        "max_tokens".into(),
        json!(request.model.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS)),
    );
    if !system.is_empty() {
        body.insert("system".into(), json!(system));
    }
    body.insert("messages".into(), Value::Array(messages));
    body.insert("stream".into(), Value::Bool(true));
    if let Some(temperature) = request.model.temperature {
        body.insert("temperature".into(), json!(temperature));
    }
    let tools = validated_tool_specs(&request.tools)?;
    if !tools.is_empty() {
        body.insert(
            "tools".into(),
            Value::Array(
                tools
                    .into_iter()
                    .map(|tool| {
                        json!({
                            "name": tool.name,
                            "description": tool.description,
                            "input_schema": tool.parameters
                        })
                    })
                    .collect(),
            ),
        );
    }
    Ok(Value::Object(body))
}

fn build_messages(
    system_prompt: &str,
    messages: &[Message],
    include_tool_images: bool,
) -> (String, Vec<Value>) {
    let mut system_parts = Vec::new();
    if !system_prompt.trim().is_empty() {
        system_parts.push(system_prompt.to_string());
    }
    let mut output: Vec<Value> = Vec::new();

    for message in messages {
        match message.role {
            Role::System => {
                let text = message.text();
                if !text.trim().is_empty() {
                    system_parts.push(text);
                }
            }
            Role::User => {
                let blocks = message
                    .content
                    .iter()
                    .filter_map(|part| match part {
                        ContentPart::Text { text } if !text.is_empty() => {
                            Some(json!({ "type": "text", "text": text }))
                        }
                        ContentPart::Image { mime_type, data } => Some(json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": mime_type,
                                "data": data
                            }
                        })),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                push_message(&mut output, "user", blocks);
            }
            Role::Assistant => {
                let mut blocks = message
                    .content
                    .iter()
                    .filter_map(|part| match part {
                        ContentPart::Text { text } if !text.is_empty() => {
                            Some(json!({ "type": "text", "text": text }))
                        }
                        ContentPart::Thinking {
                            text,
                            signature: Some(signature),
                        } if !text.is_empty() && !signature.is_empty() => Some(json!({
                            "type": "thinking",
                            "thinking": text,
                            "signature": signature
                        })),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                blocks.extend(message.tool_calls.iter().map(|call| {
                    json!({
                        "type": "tool_use",
                        "id": call.id,
                        "name": call.name,
                        "input": call.arguments
                    })
                }));
                if blocks.is_empty() {
                    blocks.push(json!({ "type": "text", "text": "" }));
                }
                push_message(&mut output, "assistant", blocks);
            }
            Role::Tool => {
                let text = message.text();
                let include_images = include_tool_images
                    && message
                        .content
                        .iter()
                        .any(|part| matches!(part, ContentPart::Image { .. }));
                let content = if include_images {
                    let mut blocks = Vec::new();
                    if !text.is_empty() {
                        blocks.push(json!({ "type": "text", "text": text }));
                    }
                    blocks.extend(message.content.iter().filter_map(|part| match part {
                        ContentPart::Image { mime_type, data } => Some(json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": mime_type,
                                "data": data
                            }
                        })),
                        _ => None,
                    }));
                    Value::Array(blocks)
                } else {
                    json!(text)
                };
                push_message(
                    &mut output,
                    "user",
                    vec![json!({
                        "type": "tool_result",
                        "tool_use_id": message.tool_call_id.clone().unwrap_or_default(),
                        "content": content,
                        "is_error": message.is_error.unwrap_or(false)
                    })],
                );
            }
        }
    }
    (system_parts.join("\n\n"), output)
}

fn push_message(output: &mut Vec<Value>, role: &str, blocks: Vec<Value>) {
    if let Some(last) = output.last_mut()
        && last.get("role").and_then(Value::as_str) == Some(role)
        && let Some(content) = last.get_mut("content").and_then(Value::as_array_mut)
    {
        content.extend(blocks);
        return;
    }
    output.push(json!({ "role": role, "content": blocks }));
}

fn messages_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with("/messages") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/messages")
    }
}

fn truncate_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut truncated: String = text.chars().take(max_chars).collect();
    truncated.push_str("...");
    truncated
}

fn same_origin_redirects() -> Policy {
    Policy::custom(|attempt| {
        if attempt.previous().len() > 3 {
            return attempt.error("too many redirects");
        }
        if let Some(previous) = attempt.previous().last() {
            let same_origin = previous.scheme() == attempt.url().scheme()
                && previous.host_str() == attempt.url().host_str()
                && previous.port_or_known_default() == attempt.url().port_or_known_default();
            if !same_origin {
                return attempt.error("cross-origin redirect blocked");
            }
        }
        attempt.follow()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_core::{ContentPart, ModelSpec, ToolCall, ToolSpec};

    #[test]
    fn builds_anthropic_messages_and_merges_tool_results() {
        let request = ModelRequest {
            model: ModelSpec::new("anthropic", "claude-sonnet-4-5"),
            system_prompt: "system".into(),
            messages: vec![
                Message::user("hello"),
                Message::assistant(
                    Vec::new(),
                    vec![
                        ToolCall {
                            id: "call-1".into(),
                            name: "echo".into(),
                            arguments: json!({ "text": "one" }),
                            provider_id: None,
                        },
                        ToolCall {
                            id: "call-2".into(),
                            name: "echo".into(),
                            arguments: json!({ "text": "two" }),
                            provider_id: None,
                        },
                    ],
                ),
                Message::tool("call-1", "echo", "one", false),
                Message::tool("call-2", "echo", "two", false),
            ],
            tools: vec![
                ToolSpec {
                    name: "echo".into(),
                    description: "Echo".into(),
                    parameters: json!({ "type": "object" }),
                    output_schema: None,
                },
                ToolSpec {
                    name: "other".into(),
                    description: "Other".into(),
                    parameters: json!({ "type": "object" }),
                    output_schema: None,
                },
                ToolSpec {
                    name: "echo".into(),
                    description: "Duplicate".into(),
                    parameters: json!({ "type": "object" }),
                    output_schema: None,
                },
            ],
        };
        let body = build_request_body(&request).expect("body");
        assert_eq!(body["max_tokens"], 1024);
        assert_eq!(body["system"], "system");
        assert_eq!(body["messages"][1]["content"][0]["type"], "tool_use");
        assert_eq!(body["messages"][2]["role"], "user");
        assert_eq!(body["messages"][2]["content"].as_array().unwrap().len(), 2);
        assert_eq!(body["tools"].as_array().unwrap().len(), 2);
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
    }

    #[test]
    fn includes_tool_result_images_as_base64_blocks() {
        let mut tool = Message::tool("call-1", "screenshot", "captured", false);
        tool.content.push(agent_core::ContentPart::Image {
            mime_type: "image/png".into(),
            data: "YWJj".into(),
        });
        let request = ModelRequest {
            model: ModelSpec::new("anthropic", "claude-sonnet-4-5"),
            system_prompt: String::new(),
            messages: vec![tool],
            tools: Vec::new(),
        };

        let body = build_request_body(&request).expect("body");

        assert_eq!(
            body["messages"][0]["content"][0]["content"][0]["text"],
            "captured"
        );
        assert_eq!(
            body["messages"][0]["content"][0]["content"][1]["source"]["data"],
            "YWJj"
        );
    }

    #[test]
    fn round_trips_signed_thinking_blocks() {
        let assistant = Message::assistant(
            vec![
                ContentPart::Thinking {
                    text: "reasoned".into(),
                    signature: Some("signed-thinking".into()),
                },
                ContentPart::Text {
                    text: "answer".into(),
                },
            ],
            vec![ToolCall {
                id: "call-1".into(),
                name: "echo".into(),
                arguments: json!({ "text": "ok" }),
                provider_id: None,
            }],
        );
        let request = ModelRequest {
            model: ModelSpec::new("anthropic", "claude-sonnet-4-5"),
            system_prompt: String::new(),
            messages: vec![assistant],
            tools: Vec::new(),
        };

        let body = build_request_body(&request).expect("body");

        assert_eq!(body["messages"][0]["content"][0]["type"], "thinking");
        assert_eq!(body["messages"][0]["content"][0]["thinking"], "reasoned");
        assert_eq!(
            body["messages"][0]["content"][0]["signature"],
            "signed-thinking"
        );
    }

    #[test]
    fn parses_anthropic_thinking_signature_delta() {
        let mut state = StreamState::default();
        let events = state
            .process_payload(
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig-1"}}"#,
            )
            .expect("signature event");

        assert!(events.iter().any(|event| matches!(
            event,
            ModelStreamEvent::ThinkingSignatureDelta(signature) if signature == "sig-1"
        )));
    }

    #[test]
    fn parses_anthropic_sse_tool_use_and_usage() {
        let mut state = StreamState::default();
        let mut events = Vec::new();
        for payload in [
            r#"{"type":"message_start","message":{"usage":{"input_tokens":12,"cache_read_input_tokens":3}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"echo"}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"text\":\"hi\"}"}}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":4}}"#,
        ] {
            events.extend(state.process_payload(payload).expect("event"));
        }
        assert!(events.iter().any(|event| matches!(
            event,
            ModelStreamEvent::ToolCallDelta(delta)
                if delta.id.as_deref() == Some("toolu_1")
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            ModelStreamEvent::ToolCallDelta(delta)
                if delta.arguments_delta == "{\"text\":\"hi\"}"
        )));
        let usage = events
            .iter()
            .filter_map(|event| match event {
                ModelStreamEvent::Usage(usage) => Some(usage),
                _ => None,
            })
            .fold(Usage::default(), |mut total, usage| {
                total.add(usage);
                total
            });
        assert_eq!(usage.input_tokens, 12);
        assert_eq!(usage.output_tokens, 4);
        assert_eq!(usage.cache_read_tokens, 3);
        assert!(state.finish().is_empty());
    }
}
