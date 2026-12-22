mod anthropic;
mod deepseek;
mod openai;
mod sse;

pub use anthropic::AnthropicProvider;
pub use deepseek::DeepSeekProvider;
pub use openai::OpenAIProvider;

use std::time::Duration;
use std::collections::HashSet;

use agent_core::{Message, ModelSpec, StopReason, ToolSpec, Usage, validate_tool_name};
use async_trait::async_trait;
use futures_util::stream::{self, BoxStream};
use reqwest::RequestBuilder;
use tokio_util::sync::CancellationToken;

const DEFAULT_RESPONSE_TIMEOUT_MS: u64 = 120_000;
const DEFAULT_STREAM_IDLE_TIMEOUT_MS: u64 = 120_000;
const MAX_NETWORK_TIMEOUT_MS: u64 = 10 * 60 * 1_000;

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("provider transport error: {0}")]
    Transport(String),
    #[error("provider protocol error: {0}")]
    Protocol(String),
    #[error("invalid provider request: {0}")]
    InvalidRequest(String),
    #[error("provider {provider} HTTP {status}: {message}")]
    HttpStatus {
        provider: String,
        status: u16,
        message: String,
    },
    #[error("provider request cancelled")]
    Cancelled,
    #[error("provider does not support: {0}")]
    Unsupported(String),
}

impl ProviderError {
    pub fn http_status(provider: &str, status: u16, message: impl Into<String>) -> Self {
        Self::HttpStatus {
            provider: provider.to_owned(),
            status,
            message: message.into(),
        }
    }

    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Transport(_) | Self::Protocol(_) => true,
            Self::HttpStatus { status, .. } => {
                matches!(*status, 408 | 425 | 429 | 500..=599)
            }
            Self::Cancelled | Self::Unsupported(_) | Self::InvalidRequest(_) => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModelRequest {
    pub model: ModelSpec,
    pub system_prompt: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
}

#[derive(Debug, Clone, Default)]
pub struct ToolCallDelta {
    pub index: usize,
    pub id: Option<String>,
    pub name: Option<String>,
    pub arguments_delta: String,
}

#[derive(Debug, Clone)]
pub enum ModelStreamEvent {
    TextDelta(String),
    ThinkingDelta(String),
    ThinkingSignatureDelta(String),
    ToolCallDelta(ToolCallDelta),
    Usage(Usage),
    Finished {
        stop_reason: StopReason,
        usage: Option<Usage>,
    },
}

pub type ModelStream = BoxStream<'static, Result<ModelStreamEvent, ProviderError>>;

pub(crate) fn validated_tool_specs(
    tools: &[ToolSpec],
) -> Result<Vec<&ToolSpec>, ProviderError> {
    let mut seen = HashSet::new();
    let mut validated = Vec::with_capacity(tools.len());
    for tool in tools {
        validate_tool_name(&tool.name).map_err(ProviderError::InvalidRequest)?;
        if seen.insert(tool.name.as_str()) {
            validated.push(tool);
        }
    }
    Ok(validated)
}

#[async_trait]
pub trait ModelProvider: Send + Sync {
    async fn stream(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ModelStream, ProviderError>;
}

/// Selects a built-in provider from `ModelSpec::provider` for every request.
///
/// Host adapters forward per-run model configuration (credentials, gateway URL,
/// headers) instead of fixing one provider at process startup.
pub struct RoutingProvider {
    deepseek: DeepSeekProvider,
    openai: OpenAIProvider,
    anthropic: AnthropicProvider,
}

impl Default for RoutingProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl RoutingProvider {
    pub fn new() -> Self {
        Self {
            deepseek: DeepSeekProvider::new(""),
            openai: OpenAIProvider::new(""),
            anthropic: AnthropicProvider::new(""),
        }
    }
}

impl std::fmt::Debug for RoutingProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoutingProvider").finish()
    }
}

#[async_trait]
impl ModelProvider for RoutingProvider {
    async fn stream(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ModelStream, ProviderError> {
        let provider = request.model.provider.trim().to_ascii_lowercase();
        let deepseek_compat = request
            .model
            .extra
            .as_ref()
            .and_then(|extra| extra.get("thinkingFormat"))
            .and_then(|format| format.as_str())
            .is_some_and(|format| format.eq_ignore_ascii_case("deepseek"))
            || request
                .model
                .base_url
                .as_deref()
                .is_some_and(|base_url| base_url.contains("deepseek.com"));
        match provider.as_str() {
            "echo" => EchoProvider.stream(request, cancel).await,
            "deepseek" => self.deepseek.stream(request, cancel).await,
            "anthropic" | "claude" => self.anthropic.stream(request, cancel).await,
            _ if deepseek_compat => self.deepseek.stream(request, cancel).await,
            _ => self.openai.stream(request, cancel).await,
        }
    }
}

pub(crate) fn apply_custom_headers(
    mut builder: RequestBuilder,
    headers: &std::collections::BTreeMap<String, String>,
) -> RequestBuilder {
    for (name, value) in headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    builder
}

pub(crate) fn response_timeout(model: &ModelSpec) -> Duration {
    model_timeout(
        model,
        &["responseTimeoutMs", "response_timeout_ms"],
        DEFAULT_RESPONSE_TIMEOUT_MS,
    )
}

pub(crate) fn stream_idle_timeout(model: &ModelSpec) -> Duration {
    model_timeout(
        model,
        &["streamIdleTimeoutMs", "stream_idle_timeout_ms"],
        DEFAULT_STREAM_IDLE_TIMEOUT_MS,
    )
}

fn model_timeout(model: &ModelSpec, keys: &[&str], default_ms: u64) -> Duration {
    let configured = model
        .extra
        .as_ref()
        .and_then(|extra| keys.iter().find_map(|key| extra.get(*key)))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(default_ms)
        .clamp(1, MAX_NETWORK_TIMEOUT_MS);
    Duration::from_millis(configured)
}

pub(crate) async fn send_request(
    builder: RequestBuilder,
    cancel: &CancellationToken,
    timeout: Duration,
    provider: &str,
) -> Result<reqwest::Response, ProviderError> {
    let request = builder.send();
    tokio::pin!(request);
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(ProviderError::Cancelled),
        result = tokio::time::timeout(timeout, &mut request) => match result {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(error)) => Err(ProviderError::Transport(error.to_string())),
            Err(_) => Err(ProviderError::Transport(format!(
                "{provider} did not return response headers within {} ms",
                timeout.as_millis()
            ))),
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct EchoProvider;

#[async_trait]
impl ModelProvider for EchoProvider {
    async fn stream(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ModelStream, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }

        let text = request
            .messages
            .iter()
            .rev()
            .find(|message| message.role == agent_core::Role::User)
            .map(Message::text)
            .unwrap_or_default();

        let events = vec![
            Ok(ModelStreamEvent::TextDelta(text)),
            Ok(ModelStreamEvent::Usage(Usage {
                input_tokens: 1,
                output_tokens: 1,
                ..Usage::default()
            })),
            Ok(ModelStreamEvent::Finished {
                stop_reason: StopReason::EndTurn,
                usage: None,
            }),
        ];

        Ok(Box::pin(stream::iter(events)))
    }
}

#[cfg(feature = "testing")]
pub mod testing {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Debug, Clone)]
    pub struct ScriptedProvider {
        scripts: Arc<Mutex<VecDeque<Vec<ModelStreamEvent>>>>,
        calls: Arc<AtomicUsize>,
    }

    impl ScriptedProvider {
        pub fn new(scripts: Vec<Vec<ModelStreamEvent>>) -> Self {
            Self {
                scripts: Arc::new(Mutex::new(scripts.into())),
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }

        pub fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[derive(Debug, Clone)]
    pub struct RecordingScriptedProvider {
        inner: ScriptedProvider,
        requests: Arc<Mutex<Vec<ModelRequest>>>,
    }

    impl RecordingScriptedProvider {
        pub fn new(scripts: Vec<Vec<ModelStreamEvent>>) -> Self {
            Self {
                inner: ScriptedProvider::new(scripts),
                requests: Arc::new(Mutex::new(Vec::new())),
            }
        }

        pub fn calls(&self) -> usize {
            self.inner.calls()
        }

        pub fn requests(&self) -> Vec<ModelRequest> {
            self.requests
                .lock()
                .expect("recorded requests mutex poisoned")
                .clone()
        }
    }

    #[async_trait]
    impl ModelProvider for ScriptedProvider {
        async fn stream(
            &self,
            _request: ModelRequest,
            cancel: CancellationToken,
        ) -> Result<ModelStream, ProviderError> {
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }

            self.calls.fetch_add(1, Ordering::SeqCst);
            let events = self
                .scripts
                .lock()
                .expect("scripted provider mutex poisoned")
                .pop_front()
                .ok_or_else(|| ProviderError::Protocol("scripted provider exhausted".into()))?;

            let events = events.into_iter().map(Ok);
            Ok(Box::pin(stream::iter(events)))
        }
    }

    #[async_trait]
    impl ModelProvider for RecordingScriptedProvider {
        async fn stream(
            &self,
            request: ModelRequest,
            cancel: CancellationToken,
        ) -> Result<ModelStream, ProviderError> {
            self.requests
                .lock()
                .expect("recorded requests mutex poisoned")
                .push(request.clone());
            self.inner.stream(request, cancel).await
        }
    }
}
