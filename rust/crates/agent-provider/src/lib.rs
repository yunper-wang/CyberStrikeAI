mod anthropic;
mod deepseek;
mod openai;
mod sse;

pub use anthropic::AnthropicProvider;
pub use deepseek::DeepSeekProvider;
pub use openai::OpenAIProvider;

use agent_core::{Message, ModelSpec, StopReason, ToolSpec, Usage};
use async_trait::async_trait;
use futures_util::stream::{self, BoxStream};
use reqwest::RequestBuilder;
use tokio_util::sync::CancellationToken;

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("provider transport error: {0}")]
    Transport(String),
    #[error("provider protocol error: {0}")]
    Protocol(String),
    #[error("provider request cancelled")]
    Cancelled,
    #[error("provider does not support: {0}")]
    Unsupported(String),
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
    ToolCallDelta(ToolCallDelta),
    Usage(Usage),
    Finished {
        stop_reason: StopReason,
        usage: Option<Usage>,
    },
}

pub type ModelStream = BoxStream<'static, Result<ModelStreamEvent, ProviderError>>;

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
