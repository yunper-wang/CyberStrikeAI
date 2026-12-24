mod anthropic;
mod deepseek;
mod openai;
mod sse;

pub use anthropic::AnthropicProvider;
pub use deepseek::DeepSeekProvider;
pub use openai::OpenAIProvider;

use std::collections::HashSet;
use std::time::Duration;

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

pub(crate) fn validated_tool_specs(tools: &[ToolSpec]) -> Result<Vec<&ToolSpec>, ProviderError> {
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

/// Expand placeholders in a configured custom-header value.
///
/// Supported forms (documented in `config.example.yaml`):
/// - `%session_id%` — the current conversation/session id. Callers that
///   have no session (connection probes, vision) pass `None`, which
///   expands to an empty string; a header whose whole value becomes
///   empty is then skipped by [`apply_custom_headers`].
/// - `${VAR}` / `${VAR:-default}` — an environment variable. A variable
///   that is unset or empty with no default is an explicit error rather
///   than silently sending the literal placeholder or an empty
///   credential upstream.
///
/// Substitution is single-pass: text inserted from the environment or
/// the session id is never rescanned, so a value containing
/// `${OTHER}` or `%session_id%` cannot trigger a second expansion.
/// The expanded value must not contain CR/LF or other control
/// characters (header injection), and placeholder syntax errors are
/// reported without echoing the configured value, which may be secret.
pub fn expand_custom_header_value(value: &str, session_id: Option<&str>) -> Result<String, String> {
    let mut output = String::with_capacity(value.len());
    let mut rest = value;
    loop {
        let session_at = rest.find("%session_id%");
        let env_at = rest.find("${");
        let next = match (session_at, env_at) {
            (Some(session), Some(env)) => Some(session.min(env)),
            (Some(session), None) => Some(session),
            (None, Some(env)) => Some(env),
            (None, None) => None,
        };
        let Some(at) = next else {
            output.push_str(rest);
            break;
        };
        output.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(after) = rest.strip_prefix("%session_id%") {
            output.push_str(session_id.unwrap_or_default());
            rest = after;
            continue;
        }
        // rest starts with "${"
        let after = &rest[2..];
        let Some(end) = after.find('}') else {
            return Err("custom header value contains an unterminated ${...} placeholder".into());
        };
        let expression = &after[..end];
        let (name, default) = match expression.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (expression, None),
        };
        let valid_name = !name.is_empty()
            && name
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
            && name
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_');
        if !valid_name {
            return Err(
                "custom header value contains an invalid environment variable name in ${...}"
                    .into(),
            );
        }
        match std::env::var(name).ok().filter(|value| !value.is_empty()) {
            Some(expanded) => output.push_str(&expanded),
            None => match default {
                Some(default) => output.push_str(default),
                None => {
                    return Err(format!(
                        "environment variable {name} referenced by a custom header is not set or empty"
                    ));
                }
            },
        }
        rest = &after[end + 1..];
    }
    if output
        .chars()
        .any(|character| character.is_control() && character != '\t')
    {
        return Err(
            "custom header value contains control characters after placeholder expansion".into(),
        );
    }
    Ok(output)
}

pub(crate) fn apply_custom_headers(
    mut builder: RequestBuilder,
    headers: &std::collections::BTreeMap<String, String>,
) -> Result<RequestBuilder, ProviderError> {
    for (name, value) in headers {
        // The host expands %session_id% before the run starts (it owns
        // the conversation id); anything left here has no session
        // context and expands to empty.
        let expanded =
            expand_custom_header_value(value, None).map_err(ProviderError::InvalidRequest)?;
        if expanded.trim().is_empty() {
            // Documented: empty custom-header values are ignored.
            continue;
        }
        let header_name =
            reqwest::header::HeaderName::from_bytes(name.trim().as_bytes()).map_err(|_| {
                ProviderError::InvalidRequest(format!("invalid custom header name: {name}"))
            })?;
        let header_value =
            reqwest::header::HeaderValue::from_str(expanded.trim()).map_err(|_| {
                ProviderError::InvalidRequest(format!(
                    "invalid value for custom header {name} after placeholder expansion"
                ))
            })?;
        builder = builder.header(header_name, header_value);
    }
    Ok(builder)
}

/// Whether `base_url` targets the native OpenAI service. An empty URL uses
/// the provider default (`https://api.openai.com/v1`); a third-party
/// OpenAI-compatible gateway says nothing about official model capabilities,
/// so model-specific reasoning rules must not apply to it.
pub fn uses_official_openai_endpoint(base_url: Option<&str>) -> bool {
    let Some(base_url) = base_url.map(str::trim).filter(|value| !value.is_empty()) else {
        return true;
    };
    let Ok(url) = reqwest::Url::parse(base_url) else {
        return false;
    };
    url.scheme() == "https"
        && url
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case("api.openai.com"))
        && url.path().trim_end_matches('/') == "/v1"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

fn matches_openai_model(model: &str, names: &[&str]) -> bool {
    names.iter().any(|name| {
        model == *name
            || model
                .strip_prefix(&format!("{name}-"))
                .is_some_and(is_iso_date)
    })
}

fn is_iso_date(value: &str) -> bool {
    let mut parts = value.split('-');
    let (Some(year), Some(month), Some(day), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    year.len() == 4
        && month.len() == 2
        && day.len() == 2
        && [year, month, day]
            .iter()
            .all(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
        && matches!(month.parse::<u32>(), Ok(1..=12))
        && matches!(day.parse::<u32>(), Ok(1..=31))
}

/// Known official OpenAI models that accept `reasoning_effort: "none"`.
/// Deliberately an allowlist: future GPT versions, Codex models, and pro
/// variants are not assumed to support it.
pub fn supports_openai_reasoning_none(provider: &str, base_url: Option<&str>, model: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "" | "openai" | "openai_compatible"
    ) && uses_official_openai_endpoint(base_url)
        && matches_openai_model(
            model.trim(),
            &[
                "gpt-5.5",
                "gpt-5.6",
                "gpt-5.6-sol",
                "gpt-5.6-terra",
                "gpt-5.6-luna",
                "gpt-6-sol",
                "gpt-6-luna",
            ],
        )
}

/// Models whose Chat Completions function tools require reasoning to be
/// explicitly disabled with `reasoning_effort: "none"`.
pub(crate) fn openai_chat_tools_need_none(
    provider: &str,
    base_url: Option<&str>,
    model: &str,
) -> bool {
    supports_openai_reasoning_none(provider, base_url, model)
        && !matches_openai_model(model.trim(), &["gpt-5.5"])
}

/// Models for which disabling reasoning cannot make Chat Completions tool
/// calling work; they require the Responses API.
pub(crate) fn openai_tools_require_responses(
    provider: &str,
    base_url: Option<&str>,
    model: &str,
) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "" | "openai" | "openai_compatible"
    ) && uses_official_openai_endpoint(base_url)
        && matches_openai_model(model.trim(), &["gpt-6-astra", "gpt-6.1-sol"])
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
            Ok(Err(error)) => Err(transport_error(
                &format!("{provider} request failed"),
                error,
            )),
            Err(_) => Err(ProviderError::Transport(format!(
                "{provider} did not return response headers within {} ms",
                timeout.as_millis()
            ))),
        }
    }
}

/// Builds a transport error that keeps reqwest's full source chain.
///
/// `error.to_string()` alone collapses distinct failures (connection reset,
/// incomplete chunked body, TLS record error, forced content-encoding the
/// client cannot decode) into the same opaque "error decoding response
/// body", which makes upstream/proxy problems impossible to tell apart.
pub(crate) fn transport_error(context: &str, error: reqwest::Error) -> ProviderError {
    use std::error::Error as _;

    let mut kinds = Vec::new();
    if error.is_timeout() {
        kinds.push("timeout");
    }
    if error.is_connect() {
        kinds.push("connect");
    }
    if error.is_request() {
        kinds.push("request");
    }
    if error.is_body() {
        kinds.push("body");
    }
    if error.is_decode() {
        kinds.push("decode");
    }
    if error.is_redirect() {
        kinds.push("redirect");
    }
    if error.is_status() {
        kinds.push("status");
    }

    let mut detail = format!("{context}: {error}");
    if !kinds.is_empty() {
        detail.push_str(&format!(" [kind={}]", kinds.join("+")));
    }
    if let Some(status) = error.status() {
        detail.push_str(&format!(" [status={status}]"));
    }
    if let Some(url) = error.url() {
        // Scheme/host/port/path only: never log query strings, which may
        // carry credentials on some gateways.
        let mut safe = url.clone();
        safe.set_query(None);
        safe.set_fragment(None);
        detail.push_str(&format!(" [url={safe}]"));
    }
    let mut source = error.source();
    while let Some(cause) = source {
        detail.push_str(&format!("; caused by: {cause}"));
        source = cause.source();
    }
    eprintln!("[csai-provider] transport error: {detail}");
    ProviderError::Transport(detail)
}

/// Headers for streaming model responses.
///
/// `Accept-Encoding: identity` matters: this workspace builds reqwest
/// without gzip/brotli/deflate support, so a gateway or proxy that forces
/// a compressed SSE body produces an undecodable stream. Asking for an
/// uncompressed body keeps the stream readable everywhere. Custom channel
/// headers are applied after these and may still override them.
pub(crate) fn stream_request_headers(builder: RequestBuilder) -> RequestBuilder {
    builder
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .header(reqwest::header::CACHE_CONTROL, "no-cache")
}

/// Per-stream diagnostics so a mid-stream failure says how far it got.
pub(crate) struct StreamDiagnostics {
    provider: &'static str,
    status: u16,
    content_type: Option<String>,
    content_encoding: Option<String>,
    content_length: Option<u64>,
    started: std::time::Instant,
    bytes_received: u64,
    chunks_received: u64,
}

impl StreamDiagnostics {
    pub(crate) fn from_response(provider: &'static str, response: &reqwest::Response) -> Self {
        let header = |name: reqwest::header::HeaderName| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        Self {
            provider,
            status: response.status().as_u16(),
            content_type: header(reqwest::header::CONTENT_TYPE),
            content_encoding: header(reqwest::header::CONTENT_ENCODING),
            content_length: response.content_length(),
            started: std::time::Instant::now(),
            bytes_received: 0,
            chunks_received: 0,
        }
    }

    pub(crate) fn log_start(&self) {
        eprintln!(
            "[csai-provider] {} stream started: {}",
            self.provider,
            self.describe()
        );
        if let Some(encoding) = &self.content_encoding
            && !encoding.eq_ignore_ascii_case("identity")
        {
            eprintln!(
                "[csai-provider] {} warning: upstream sent content-encoding={}                  despite Accept-Encoding: identity; this client cannot decode                  compressed SSE bodies",
                self.provider, encoding
            );
        }
    }

    pub(crate) fn record_chunk(&mut self, len: usize) {
        self.bytes_received += len as u64;
        self.chunks_received += 1;
    }

    pub(crate) fn describe(&self) -> String {
        format!(
            "status={} content-type={} content-encoding={} content-length={}              received={} bytes in {} chunks over {} ms",
            self.status,
            self.content_type.as_deref().unwrap_or("-"),
            self.content_encoding.as_deref().unwrap_or("-"),
            self.content_length
                .map(|value| value.to_string())
                .unwrap_or_else(|| "-".to_owned()),
            self.bytes_received,
            self.chunks_received,
            self.started.elapsed().as_millis(),
        )
    }

    pub(crate) fn body_error(&self, error: reqwest::Error) -> ProviderError {
        transport_error(
            &format!("{} stream body failed ({})", self.provider, self.describe()),
            error,
        )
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

#[cfg(test)]
mod header_expansion_tests {
    use super::expand_custom_header_value;

    #[test]
    fn expands_session_id_and_env_default() {
        assert_eq!(
            expand_custom_header_value("sess-%session_id%", Some("conv-1")).expect("session"),
            "sess-conv-1"
        );
        assert_eq!(
            expand_custom_header_value("%session_id%", None).expect("no session"),
            ""
        );
        assert_eq!(
            expand_custom_header_value("${CSAI_HEADER_EXPANSION_UNSET_9F3K:-fallback-value}", None)
                .expect("default"),
            "fallback-value"
        );
        // PATH is present in any sane test environment; the expanded
        // value must be the variable's content, not the placeholder.
        let path = std::env::var("PATH").expect("PATH set");
        assert_eq!(
            expand_custom_header_value("${PATH}", None).expect("env"),
            path
        );
    }

    #[test]
    fn missing_env_without_default_is_an_explicit_error() {
        let error = expand_custom_header_value("${CSAI_HEADER_EXPANSION_UNSET_9F3K}", None)
            .expect_err("missing env must error");
        assert!(
            error.contains("CSAI_HEADER_EXPANSION_UNSET_9F3K"),
            "{error}"
        );
    }

    #[test]
    fn rejects_injection_and_malformed_placeholders() {
        // CR/LF smuggled through a default value.
        assert!(expand_custom_header_value("${CSAI_UNSET_9F3K:-ok\r\nInjected: 1}", None).is_err());
        assert!(expand_custom_header_value("${1BAD}", None).is_err());
        assert!(expand_custom_header_value("${UNTERMINATED", None).is_err());
        assert!(expand_custom_header_value("${}", None).is_err());
        // Session ids are data, not a second expansion round.
        assert_eq!(
            expand_custom_header_value("%session_id%", Some("${PATH}")).expect("literal"),
            "${PATH}"
        );
    }
}
