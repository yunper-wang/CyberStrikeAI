use std::fmt;
use std::time::Duration;

use agent_core::{ContentPart, Message, Role, StopReason, Usage};
use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::redirect::Policy;
use serde::Deserialize;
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

const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
const MAX_ERROR_CHARS: usize = 2_000;

pub struct DeepSeekProvider {
    api_key: String,
    base_url: String,
    client: reqwest::Client,
}

impl fmt::Debug for DeepSeekProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeepSeekProvider")
            .field("api_key", &"<redacted>")
            .field("base_url", &self.base_url)
            .finish()
    }
}

impl DeepSeekProvider {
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

        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .redirect(same_origin_redirects())
            .build()
            .expect("failed to build DeepSeek HTTP client");

        Self {
            api_key: api_key.into(),
            base_url,
            client,
        }
    }

    pub fn from_env() -> Result<Self, ProviderError> {
        let api_key = std::env::var("DEEPSEEK_API_KEY").map_err(|_| {
            ProviderError::Protocol("DEEPSEEK_API_KEY environment variable is not set".into())
        })?;
        let base_url = std::env::var("DEEPSEEK_BASE_URL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        Ok(Self::with_base_url(api_key, base_url))
    }
}

#[async_trait]
impl ModelProvider for DeepSeekProvider {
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
            return Err(ProviderError::Protocol("DeepSeek API key is empty".into()));
        }

        let base_url = request
            .model
            .base_url
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(&self.base_url);
        let url = chat_completions_url(base_url);
        let body = build_request_body(&request)?;

        let builder = stream_request_headers(
            self.client
                .post(url)
                .bearer_auth(api_key)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .json(&body),
        );
        let idle_timeout = stream_idle_timeout(&request.model);
        let response = send_request(
            crate::apply_custom_headers(builder, &request.model.headers)?,
            &cancel,
            response_timeout(&request.model),
            "DeepSeek",
        )
        .await?;

        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(ProviderError::http_status(
                "DeepSeek",
                status.as_u16(),
                truncate_text(&text, MAX_ERROR_CHARS),
            ));
        }

        let diagnostics = StreamDiagnostics::from_response("DeepSeek", &response);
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
                        "DeepSeek stream idle timeout after {} ms ({})",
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

        let mut done = false;
        for item in items {
            match item {
                SseItem::Done => {
                    if let Some(event) = state.finish_on_done()
                        && event_tx.send(Ok(event)).await.is_err()
                    {
                        return;
                    }
                    done = true;
                    break;
                }
                SseItem::Data(payload) => {
                    let events = match state.process_payload(&payload) {
                        Ok(events) => events,
                        Err(error) => {
                            let _ = event_tx.send(Err(error)).await;
                            return;
                        }
                    };
                    for event in events {
                        if event_tx.send(Ok(event)).await.is_err() {
                            return;
                        }
                    }
                }
            }
        }

        if done || at_eof {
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
        let value: Value = serde_json::from_str(payload).map_err(|error| {
            ProviderError::Protocol(format!(
                "invalid DeepSeek stream JSON: {error}: {}",
                truncate_text(payload, 300)
            ))
        })?;

        if let Some(error) = value.get("error") {
            return Err(ProviderError::Protocol(format!(
                "DeepSeek stream error: {}",
                truncate_text(&error.to_string(), MAX_ERROR_CHARS)
            )));
        }

        let chunk: ChatChunk = serde_json::from_value(value).map_err(|error| {
            ProviderError::Protocol(format!("invalid DeepSeek stream chunk: {error}"))
        })?;

        let mut events = Vec::new();
        if let Some(usage) = chunk.usage {
            events.push(ModelStreamEvent::Usage(usage.into_usage()));
        }

        for choice in chunk.choices {
            if let Some(thinking) = choice
                .delta
                .reasoning_content
                .filter(|text| !text.is_empty())
            {
                events.push(ModelStreamEvent::ThinkingDelta(thinking));
            }
            if let Some(text) = choice.delta.content.filter(|text| !text.is_empty()) {
                events.push(ModelStreamEvent::TextDelta(text));
            }

            for tool_call in choice.delta.tool_calls {
                self.saw_tool_call = true;
                let function = tool_call.function.unwrap_or_default();
                events.push(ModelStreamEvent::ToolCallDelta(ToolCallDelta {
                    index: tool_call.index,
                    id: tool_call.id,
                    name: function.name,
                    arguments_delta: function.arguments.unwrap_or_default(),
                }));
            }

            if let Some(reason) = choice.finish_reason {
                let stop_reason = map_finish_reason(&reason);
                self.finished = true;
                events.push(ModelStreamEvent::Finished {
                    stop_reason,
                    usage: None,
                });
            }
        }

        Ok(events)
    }

    fn finish_on_done(&mut self) -> Option<ModelStreamEvent> {
        if self.finished {
            return None;
        }
        self.finished = true;
        Some(ModelStreamEvent::Finished {
            stop_reason: if self.saw_tool_call {
                StopReason::ToolCalls
            } else {
                StopReason::EndTurn
            },
            usage: None,
        })
    }
}

#[derive(Deserialize)]
struct ChatChunk {
    #[serde(default)]
    choices: Vec<ChatChoice>,
    #[serde(default)]
    usage: Option<UsagePayload>,
}

#[derive(Default, Deserialize)]
struct ChatChoice {
    #[serde(default)]
    delta: Delta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct Delta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ToolCallChunk>,
}

#[derive(Default, Deserialize)]
struct ToolCallChunk {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<FunctionChunk>,
}

#[derive(Default, Deserialize)]
struct FunctionChunk {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Default, Deserialize)]
struct UsagePayload {
    #[serde(default)]
    prompt_tokens: u32,
    #[serde(default)]
    completion_tokens: u32,
    #[serde(default)]
    prompt_cache_hit_tokens: Option<u32>,
    #[serde(default)]
    prompt_tokens_details: Option<PromptTokensDetails>,
}

#[derive(Default, Deserialize)]
struct PromptTokensDetails {
    #[serde(default)]
    cached_tokens: Option<u32>,
}

impl UsagePayload {
    fn into_usage(self) -> Usage {
        Usage {
            input_tokens: self.prompt_tokens,
            output_tokens: self.completion_tokens,
            cache_read_tokens: self
                .prompt_cache_hit_tokens
                .or_else(|| {
                    self.prompt_tokens_details
                        .and_then(|details| details.cached_tokens)
                })
                .unwrap_or_default(),
            cache_write_tokens: 0,
        }
    }
}

fn map_finish_reason(reason: &str) -> StopReason {
    match reason {
        "stop" => StopReason::EndTurn,
        "tool_calls" => StopReason::ToolCalls,
        "length" => StopReason::MaxTokens,
        "aborted" => StopReason::Cancelled,
        other => StopReason::Other(other.to_string()),
    }
}

fn build_request_body(request: &ModelRequest) -> Result<Value, ProviderError> {
    let mut body = Map::new();

    if let Some(Value::Object(extra)) = &request.model.extra {
        for (key, value) in extra {
            if !matches!(
                key.as_str(),
                "model" | "messages" | "stream" | "stream_options" | "tools"
            ) {
                body.insert(key.clone(), value.clone());
            }
        }
    }

    body.insert("model".into(), json!(request.model.model));
    body.insert(
        "messages".into(),
        Value::Array(build_messages(
            &request.system_prompt,
            &request.messages,
            request.model.image_input.unwrap_or(true),
        )),
    );
    body.insert("stream".into(), Value::Bool(true));
    body.insert("stream_options".into(), json!({ "include_usage": true }));

    if let Some(max_tokens) = request.model.max_tokens {
        body.insert("max_tokens".into(), json!(max_tokens));
    }
    if let Some(temperature) = request.model.temperature {
        body.insert("temperature".into(), json!(temperature));
    }
    if let Some(reasoning) = request.model.reasoning {
        body.insert(
            "thinking".into(),
            json!({ "type": if reasoning { "enabled" } else { "disabled" } }),
        );
    }

    let validated_tools = validated_tool_specs(&request.tools)?;
    if !validated_tools.is_empty() {
        let tools: Vec<Value> = validated_tools
            .into_iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                    }
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }

    Ok(Value::Object(body))
}

fn build_messages(
    system_prompt: &str,
    messages: &[Message],
    include_tool_images: bool,
) -> Vec<Value> {
    let mut output = Vec::new();
    if !system_prompt.is_empty() {
        output.push(json!({ "role": "system", "content": system_prompt }));
    }

    for message in messages {
        let text = message.text();
        match message.role {
            Role::System => output.push(json!({ "role": "system", "content": text })),
            Role::User => {
                let has_images = message
                    .content
                    .iter()
                    .any(|part| matches!(part, ContentPart::Image { .. }));
                if has_images {
                    let parts = message
                        .content
                        .iter()
                        .filter_map(|part| match part {
                            ContentPart::Text { text } if !text.is_empty() => {
                                Some(json!({ "type": "text", "text": text }))
                            }
                            ContentPart::Image { mime_type, data } => Some(json!({
                                "type": "image_url",
                                "image_url": {
                                    "url": format!("data:{mime_type};base64,{data}")
                                }
                            })),
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                    output.push(json!({ "role": "user", "content": parts }));
                } else {
                    output.push(json!({ "role": "user", "content": text }));
                }
            }
            Role::Assistant => {
                let reasoning = message
                    .content
                    .iter()
                    .filter_map(|part| match part {
                        ContentPart::Thinking { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");

                let mut object = Map::new();
                object.insert("role".into(), json!("assistant"));
                if text.is_empty() && message.tool_calls.is_empty() {
                    object.insert("content".into(), json!(""));
                } else if text.is_empty() {
                    object.insert("content".into(), Value::Null);
                } else {
                    object.insert("content".into(), json!(text));
                }
                if !reasoning.is_empty() {
                    object.insert("reasoning_content".into(), json!(reasoning));
                }
                if !message.tool_calls.is_empty() {
                    object.insert(
                        "tool_calls".into(),
                        Value::Array(
                            message
                                .tool_calls
                                .iter()
                                .map(|call| {
                                    json!({
                                        "id": call.id,
                                        "type": "function",
                                        "function": {
                                            "name": call.name,
                                            "arguments": call.arguments.to_string(),
                                        }
                                    })
                                })
                                .collect(),
                        ),
                    );
                }
                output.push(Value::Object(object));
            }
            Role::Tool => {
                let images = if include_tool_images {
                    message
                        .content
                        .iter()
                        .filter_map(|part| match part {
                            ContentPart::Image { mime_type, data } => Some(json!({
                                "type": "image_url",
                                "image_url": {
                                    "url": format!("data:{mime_type};base64,{data}")
                                }
                            })),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                if images.is_empty() {
                    output.push(json!({
                        "role": "tool",
                        "tool_call_id": message.tool_call_id.clone().unwrap_or_default(),
                        "content": text,
                    }));
                } else {
                    let mut parts = Vec::with_capacity(images.len() + 1);
                    if !text.is_empty() {
                        parts.push(json!({ "type": "text", "text": text }));
                    }
                    parts.extend(images);
                    output.push(json!({
                        "role": "tool",
                        "tool_call_id": message.tool_call_id.clone().unwrap_or_default(),
                        "content": parts,
                    }));
                }
            }
        }
    }

    output
}

fn chat_completions_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/chat/completions")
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
    use agent_core::{ModelSpec, ToolCall, ToolSpec};

    #[test]
    fn builds_url_and_preserves_v1_path() {
        assert_eq!(
            chat_completions_url("https://api.deepseek.com"),
            "https://api.deepseek.com/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://api.deepseek.com/v1/"),
            "https://api.deepseek.com/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://gateway.example/v1/chat/completions"),
            "https://gateway.example/v1/chat/completions"
        );
    }

    #[test]
    fn builds_request_with_tools_and_reasoning_history() {
        let assistant = Message {
            role: Role::Assistant,
            content: vec![
                ContentPart::Thinking {
                    text: "need echo".into(),
                    signature: None,
                },
                ContentPart::Text {
                    text: "calling".into(),
                },
            ],
            tool_calls: vec![ToolCall {
                id: "call-1".into(),
                name: "echo".into(),
                arguments: json!({ "text": "hi" }),
                provider_id: None,
            }],
            tool_call_id: None,
            name: None,
            is_error: None,
        };
        let request = ModelRequest {
            model: ModelSpec {
                reasoning: Some(true),
                max_tokens: Some(100),
                temperature: Some(0.2),
                extra: Some(json!({
                    "reasoning_effort": "high",
                    "stream": false,
                    "messages": "blocked"
                })),
                ..ModelSpec::new("deepseek", "deepseek-chat")
            },
            system_prompt: "system".into(),
            messages: vec![
                Message::user("hello"),
                assistant,
                Message::tool("call-1", "echo", "hi", false),
            ],
            tools: vec![
                ToolSpec {
                    name: "echo".into(),
                    description: "Echo text".into(),
                    parameters: json!({ "type": "object" }),
                    output_schema: None,
                },
                ToolSpec {
                    name: "other".into(),
                    description: "Other tool".into(),
                    parameters: json!({ "type": "object" }),
                    output_schema: None,
                },
                ToolSpec {
                    name: "echo".into(),
                    description: "Duplicate echo".into(),
                    parameters: json!({ "type": "object" }),
                    output_schema: None,
                },
            ],
        };

        let body = build_request_body(&request).expect("request body");
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["reasoning_effort"], "high");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][2]["reasoning_content"], "need echo");
        assert_eq!(
            body["messages"][2]["tool_calls"][0]["function"]["arguments"],
            "{\"text\":\"hi\"}"
        );
        assert_eq!(body["messages"][3]["tool_call_id"], "call-1");
        assert_eq!(body["tools"][0]["function"]["name"], "echo");
        assert_eq!(body["tools"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn encodes_user_image_as_data_url_content_part() {
        let request = ModelRequest {
            model: ModelSpec::new("deepseek", "deepseek-chat"),
            system_prompt: String::new(),
            messages: vec![Message {
                role: Role::User,
                content: vec![
                    ContentPart::Text {
                        text: "inspect".into(),
                    },
                    ContentPart::Image {
                        mime_type: "image/png".into(),
                        data: "YWJj".into(),
                    },
                ],
                tool_calls: Vec::new(),
                tool_call_id: None,
                name: None,
                is_error: None,
            }],
            tools: Vec::new(),
        };
        let body = build_request_body(&request).expect("request body");
        assert_eq!(body["messages"][0]["content"][0]["type"], "text");
        assert_eq!(
            body["messages"][0]["content"][1]["image_url"]["url"],
            "data:image/png;base64,YWJj"
        );
    }

    #[test]
    fn includes_tool_result_images_and_honors_image_input_switch() {
        let mut tool = Message::tool("call-1", "screenshot", "captured", false);
        tool.content.push(ContentPart::Image {
            mime_type: "image/png".into(),
            data: "YWJj".into(),
        });
        let request = ModelRequest {
            model: ModelSpec::new("deepseek", "deepseek-chat"),
            system_prompt: String::new(),
            messages: vec![tool.clone()],
            tools: Vec::new(),
        };
        let body = build_request_body(&request).expect("request body");
        assert_eq!(
            body["messages"][0]["content"][1]["image_url"]["url"],
            "data:image/png;base64,YWJj"
        );

        let mut text_only_request = request;
        text_only_request.model.image_input = Some(false);
        let text_only = build_request_body(&text_only_request).expect("request body");
        assert_eq!(text_only["messages"][0]["content"], "captured");
    }

    #[test]
    fn parses_sse_stream_with_tool_calls_usage_and_done() {
        let mut decoder = SseDecoder::default();
        let mut items = Vec::new();
        let raw = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"echo\",\"arguments\":\"{\\\"text\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"hi\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"prompt_cache_hit_tokens\":4}}\n\n",
            "data: [DONE]\n\n"
        );
        for chunk in raw.as_bytes().chunks(17) {
            decoder.push(chunk, &mut items).expect("decode chunk");
        }
        decoder.finish(&mut items).expect("finish");

        let data_items: Vec<&str> = items
            .iter()
            .filter_map(|item| match item {
                SseItem::Data(payload) => Some(payload.as_str()),
                SseItem::Done => None,
            })
            .collect();
        assert_eq!(data_items.len(), 3);
        assert!(items.contains(&SseItem::Done));

        let mut state = StreamState::default();
        let mut events = Vec::new();
        for payload in data_items {
            events.extend(state.process_payload(payload).expect("process"));
        }
        assert!(matches!(
            &events[0],
            ModelStreamEvent::ThinkingDelta(text) if text == "think"
        ));
        assert!(events.iter().any(|event| matches!(
            event,
            ModelStreamEvent::ToolCallDelta(delta)
                if delta.index == 0
                    && delta.id.as_deref() == Some("call-1")
                    && delta.name.as_deref() == Some("echo")
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            ModelStreamEvent::ToolCallDelta(delta) if delta.arguments_delta == "\"hi\"}"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            ModelStreamEvent::Usage(usage)
                if usage.input_tokens == 10
                    && usage.output_tokens == 5
                    && usage.cache_read_tokens == 4
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            ModelStreamEvent::Finished {
                stop_reason: StopReason::ToolCalls,
                ..
            }
        )));
        assert!(state.finish_on_done().is_none());
    }

    #[test]
    fn synthesizes_finish_when_done_without_finish_reason() {
        let mut state = StreamState::default();
        let _ = state
            .process_payload("{\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}")
            .expect("process");
        assert!(matches!(
            state.finish_on_done(),
            Some(ModelStreamEvent::Finished {
                stop_reason: StopReason::EndTurn,
                ..
            })
        ));
    }
}
