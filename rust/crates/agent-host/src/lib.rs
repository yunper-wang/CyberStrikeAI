use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use agent_core::{RunEvent, RunRequest, ToolCall, ToolContext, ToolResult};
use agent_provider::{
    AnthropicProvider, DeepSeekProvider, ModelProvider, OpenAIProvider, RoutingProvider,
};
use agent_runtime::{AgentRuntime, RunControl, RunHandle};
use agent_session::{InMemorySessionStore, JsonlSessionStore, SessionStore};
use agent_tools::{ToolError, ToolExecutor, ToolRegistry};
use async_trait::async_trait;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::BoxStream;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, BufWriter};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio_stream::wrappers::UnboundedReceiverStream;

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("invalid host input: {0}")]
    InvalidInput(String),
    #[error("run already exists: {0}")]
    RunExists(String),
    #[error("run not found: {0}")]
    RunNotFound(String),
    #[error("provider initialization failed: {0}")]
    Provider(String),
    #[error("host I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("host serialization failed: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("host task failed: {0}")]
    Task(String),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ControlAction {
    Cancel,
    Steer,
    Approve,
    Deny,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HostControl {
    pub action: ControlAction,
    #[serde(default)]
    pub execution_id: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostInput {
    Run {
        request: Box<RunRequest>,
    },
    Control {
        run_id: String,
        action: ControlAction,
        #[serde(default)]
        execution_id: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        reason: Option<String>,
    },
    ToolResult {
        execution_id: String,
        result: ToolResult,
    },
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostOutput {
    Event {
        run_id: String,
        event: RunEvent,
    },
    Error {
        #[serde(skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        message: String,
    },
    ToolCall {
        run_id: String,
        call_id: String,
        execution_id: String,
        session_entry_id: Option<String>,
        provider_id: Option<String>,
        call: ToolCall,
    },
}

struct RunState {
    events: Vec<RunEvent>,
    terminal: bool,
    finished_at: Option<Instant>,
}

struct RunEntry {
    control: RunControl,
    state: Mutex<RunState>,
    version: watch::Sender<u64>,
}

impl RunEntry {
    fn new(control: RunControl) -> Self {
        let (version, _) = watch::channel(0);
        Self {
            control,
            state: Mutex::new(RunState {
                events: Vec::new(),
                terminal: false,
                finished_at: None,
            }),
            version,
        }
    }

    fn record(&self, event: RunEvent) {
        let mut state = self.state.lock().expect("run state mutex poisoned");
        let terminal = is_terminal(&event);
        state.events.push(event);
        if terminal {
            state.terminal = true;
            state.finished_at = Some(Instant::now());
        }
        drop(state);
        self.version.send_modify(|version| *version = version.wrapping_add(1));
    }

    fn snapshot_from(&self, cursor: usize) -> (Vec<RunEvent>, bool) {
        let state = self.state.lock().expect("run state mutex poisoned");
        (
            state.events.get(cursor..).unwrap_or_default().to_vec(),
            state.terminal,
        )
    }

    fn finished_at(&self) -> Option<Instant> {
        self.state
            .lock()
            .expect("run state mutex poisoned")
            .finished_at
    }
}

/// Delegates every tool execution to the process that owns the host tools.
///
/// The Rust runtime keeps the loop, schema validation and cancellation; the
/// embedding host performs the actual tool call and returns the result.
pub struct ToolBridge {
    output: mpsc::UnboundedSender<HostOutput>,
    pending: Mutex<HashMap<String, oneshot::Sender<ToolResult>>>,
}

impl ToolBridge {
    fn new(output: mpsc::UnboundedSender<HostOutput>) -> Self {
        Self {
            output,
            pending: Mutex::new(HashMap::new()),
        }
    }

    fn resolve(&self, execution_id: &str, result: ToolResult) -> bool {
        let sender = self
            .pending
            .lock()
            .expect("tool bridge mutex poisoned")
            .remove(execution_id);
        match sender {
            Some(sender) => sender.send(result).is_ok(),
            None => false,
        }
    }
}

#[async_trait]
impl ToolExecutor for ToolBridge {
    async fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        let (sender, receiver) = oneshot::channel();
        {
            let mut pending = self
                .pending
                .lock()
                .map_err(|error| ToolError::Execution(error.to_string()))?;
            if pending
                .insert(context.execution_id.clone(), sender)
                .is_some()
            {
                return Err(ToolError::Execution(format!(
                    "duplicate tool execution id: {}",
                    context.execution_id
                )));
            }
        }

        let sent = self.output.send(HostOutput::ToolCall {
            run_id: context.run_id.clone(),
            call_id: context.call_id.clone(),
            execution_id: context.execution_id.clone(),
            session_entry_id: context.session_entry_id.clone(),
            provider_id: call.provider_id.clone(),
            call,
        });
        if sent.is_err() {
            self.pending
                .lock()
                .expect("tool bridge mutex poisoned")
                .remove(&context.execution_id);
            return Err(ToolError::Execution(
                "host tool bridge is closed".to_string(),
            ));
        }

        let result = tokio::select! {
            biased;
            _ = context.cancel.cancelled() => {
                Err(ToolError::Execution("tool execution cancelled before host replied".into()))
            }
            result = receiver => {
                result.map_err(|_| ToolError::Execution("host tool bridge closed".into()))
            }
        };
        self.pending
            .lock()
            .expect("tool bridge mutex poisoned")
            .remove(&context.execution_id);
        result
    }
}

#[derive(Clone)]
pub struct Host {
    runtime: AgentRuntime,
    runs: Arc<Mutex<HashMap<String, Arc<RunEntry>>>>,
    max_retained_runs: usize,
}

impl Host {
    pub fn new(runtime: AgentRuntime) -> Self {
        Self {
            runtime,
            runs: Arc::new(Mutex::new(HashMap::new())),
            max_retained_runs: 256,
        }
    }

    pub fn with_max_retained_runs(mut self, max_runs: usize) -> Self {
        self.max_retained_runs = max_runs.max(1);
        self
    }

    pub fn from_env() -> Result<Self, HostError> {
        let provider = provider_from_env(false)?;
        let sessions = sessions_from_env();
        let runtime = AgentRuntime::new(provider, Arc::new(ToolRegistry::new()), sessions);
        Ok(Self::new(runtime))
    }

    pub fn from_env_with_tool_executor(
        fallback: Arc<dyn ToolExecutor>,
    ) -> Result<Self, HostError> {
        let provider = provider_from_env(true)?;
        let sessions = sessions_from_env();
        let tools = ToolRegistry::new().with_fallback(fallback);
        let runtime = AgentRuntime::new(provider, Arc::new(tools), sessions);
        Ok(Self::new(runtime))
    }

    pub fn start(&self, request: RunRequest) -> Result<String, HostError> {
        if request.run_id.trim().is_empty() {
            return Err(HostError::InvalidInput(
                "run_id must not be empty".into(),
            ));
        }
        let run_id = request.run_id.clone();
        let (mut events, entry, join) = {
            let mut runs = self.runs.lock().expect("host runs mutex poisoned");
            if runs.contains_key(&run_id) {
                return Err(HostError::RunExists(run_id));
            }
            let RunHandle {
                events,
                control,
                join,
            } = self.runtime.start(request);
            let entry = Arc::new(RunEntry::new(control));
            runs.insert(run_id.clone(), entry.clone());
            prune_finished_runs(&mut runs, self.max_retained_runs);
            (events, entry, join)
        };
        tokio::spawn(async move {
            let mut saw_terminal = false;
            while let Some(event) = events.recv().await {
                saw_terminal |= is_terminal(&event);
                entry.record(event);
                if saw_terminal {
                    break;
                }
            }
            let joined = join.await;
            if !saw_terminal {
                let error = match joined {
                    Ok(Ok(_)) => "event stream closed before run completion".to_string(),
                    Ok(Err(error)) => error.to_string(),
                    Err(error) => format!("runtime task failed: {error}"),
                };
                entry.record(RunEvent::RunFailed { error });
            }
        });
        Ok(run_id)
    }

    pub fn control(&self, run_id: &str, command: HostControl) -> Result<(), HostError> {
        let entry = self.entry(run_id)?;
        match command.action {
            ControlAction::Cancel => entry.control.cancel(),
            ControlAction::Steer => {
                let text = command
                    .text
                    .filter(|text| !text.trim().is_empty())
                    .ok_or_else(|| {
                        HostError::InvalidInput("steer requires non-empty text".into())
                    })?;
                entry.control.steer(text);
            }
            ControlAction::Approve => {
                let execution_id = command.execution_id.filter(|id| !id.trim().is_empty()).ok_or_else(
                    || HostError::InvalidInput("approve requires execution_id".into()),
                )?;
                entry.control.approve(execution_id);
            }
            ControlAction::Deny => {
                let execution_id = command.execution_id.filter(|id| !id.trim().is_empty()).ok_or_else(
                    || HostError::InvalidInput("deny requires execution_id".into()),
                )?;
                entry.control.deny(
                    execution_id,
                    command.reason.unwrap_or_else(|| "denied by host".into()),
                );
            }
        }
        Ok(())
    }

    pub fn subscribe_events(
        &self,
        run_id: &str,
    ) -> Result<BoxStream<'static, RunEvent>, HostError> {
        let entry = self.entry(run_id)?;
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let mut version = entry.version.subscribe();
        tokio::spawn(async move {
            let mut cursor = 0usize;
            loop {
                let (events, terminal) = entry.snapshot_from(cursor);
                cursor += events.len();
                for event in events {
                    if event_tx.send(event).is_err() {
                        return;
                    }
                }
                if terminal {
                    return;
                }
                if version.changed().await.is_err() {
                    return;
                }
            }
        });
        Ok(Box::pin(UnboundedReceiverStream::new(event_rx)))
    }

    fn entry(&self, run_id: &str) -> Result<Arc<RunEntry>, HostError> {
        self.runs
            .lock()
            .expect("host runs mutex poisoned")
            .get(run_id)
            .cloned()
            .ok_or_else(|| HostError::RunNotFound(run_id.to_string()))
    }

    pub fn shutdown(&self) {
        let entries = self
            .runs
            .lock()
            .expect("host runs mutex poisoned")
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for entry in entries {
            entry.control.cancel();
        }
    }
}

fn prune_finished_runs(
    runs: &mut HashMap<String, Arc<RunEntry>>,
    max_retained_runs: usize,
) {
    if runs.len() <= max_retained_runs {
        return;
    }
    let mut finished = runs
        .iter()
        .filter_map(|(run_id, entry)| entry.finished_at().map(|at| (at, run_id.clone())))
        .collect::<Vec<_>>();
    finished.sort_by_key(|(at, _)| *at);

    for (_, run_id) in finished {
        if runs.len() <= max_retained_runs {
            break;
        }
        runs.remove(&run_id);
    }
}

fn is_terminal(event: &RunEvent) -> bool {
    matches!(event, RunEvent::RunFinished { .. } | RunEvent::RunFailed { .. })
}

fn provider_from_env(allow_routing: bool) -> Result<Arc<dyn ModelProvider>, HostError> {
    let default = if allow_routing { "auto" } else { "echo" };
    let provider_name = std::env::var("AGENT_PROVIDER")
        .unwrap_or_else(|_| default.into())
        .to_ascii_lowercase();
    let provider: Arc<dyn ModelProvider> = match provider_name.as_str() {
        "auto" | "routing" => Arc::new(RoutingProvider::new()),
        "echo" => Arc::new(agent_provider::EchoProvider),
        "deepseek" => Arc::new(
            DeepSeekProvider::from_env().map_err(|error| HostError::Provider(error.to_string()))?,
        ),
        "openai" => Arc::new(
            OpenAIProvider::from_env().map_err(|error| HostError::Provider(error.to_string()))?,
        ),
        "anthropic" => Arc::new(
            AnthropicProvider::from_env()
                .map_err(|error| HostError::Provider(error.to_string()))?,
        ),
        other => {
            return Err(HostError::Provider(format!(
                "unsupported AGENT_PROVIDER: {other}"
            )));
        }
    };
    Ok(provider)
}

fn sessions_from_env() -> Arc<dyn SessionStore> {
    match std::env::var("AGENT_SESSION_DIR")
        .ok()
        .filter(|value| !value.trim().is_empty())
    {
        Some(directory) => Arc::new(JsonlSessionStore::new(directory)),
        None => Arc::new(InMemorySessionStore::new()),
    }
}

pub async fn serve_stdio(host: Host) -> Result<(), HostError> {
    serve_jsonl(
        host,
        BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
    )
    .await
}

/// Serves JSONL while delegating all tool calls to the embedding process.
///
/// The host sends `tool_call` records and waits for matching `tool_result`
/// records. Without a matching result the tool is never executed in-process.
pub async fn serve_stdio_bridged() -> Result<(), HostError> {
    let (output_tx, output_rx) = mpsc::unbounded_channel::<HostOutput>();
    let bridge = Arc::new(ToolBridge::new(output_tx.clone()));
    let host = Host::from_env_with_tool_executor(bridge.clone())?;
    serve_jsonl_inner(
        host,
        Some(bridge),
        BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
        output_tx,
        output_rx,
    )
    .await
}

pub async fn serve_jsonl<R, W>(
    host: Host,
    reader: R,
    writer: W,
) -> Result<(), HostError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (output_tx, output_rx) = mpsc::unbounded_channel::<HostOutput>();
    serve_jsonl_inner(host, None, reader, writer, output_tx, output_rx).await
}

async fn serve_jsonl_inner<R, W>(
    host: Host,
    bridge: Option<Arc<ToolBridge>>,
    reader: R,
    writer: W,
    output_tx: mpsc::UnboundedSender<HostOutput>,
    output_rx: mpsc::UnboundedReceiver<HostOutput>,
) -> Result<(), HostError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let mut output_rx = output_rx;
    let writer_task = tokio::spawn(async move {
        let mut writer = BufWriter::new(writer);
        while let Some(message) = output_rx.recv().await {
            let mut line = serde_json::to_vec(&message)?;
            line.push(b'\n');
            writer.write_all(&line).await?;
            writer.flush().await?;
        }
        writer.shutdown().await?;
        Ok::<(), HostError>(())
    });

    let mut lines = reader.lines();
    let mut event_tasks = JoinSet::new();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let input = match serde_json::from_str::<HostInput>(&line) {
            Ok(input) => input,
            Err(error) => {
                let _ = output_tx
                    .send(HostOutput::Error {
                        run_id: None,
                        message: format!("invalid JSON input: {error}"),
                    });
                continue;
            }
        };
        match input {
            HostInput::Run { request } => {
                let request = *request;
                let run_id = request.run_id.clone();
                match host.start(request) {
                    Ok(run_id) => match host.subscribe_events(&run_id) {
                        Ok(mut stream) => {
                            let output_tx = output_tx.clone();
                            event_tasks.spawn(async move {
                                while let Some(event) = stream.next().await {
                                    if output_tx
                                        .send(HostOutput::Event {
                                            run_id: run_id.clone(),
                                            event,
                                        })
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            });
                        }
                        Err(error) => {
                            let _ = output_tx
                                .send(HostOutput::Error {
                                    run_id: Some(run_id),
                                    message: error.to_string(),
                                });
                        }
                    },
                    Err(error) => {
                        let _ = output_tx
                            .send(HostOutput::Error {
                                run_id: Some(run_id),
                                message: error.to_string(),
                            });
                    }
                }
            }
            HostInput::Control {
                run_id,
                action,
                execution_id,
                text,
                reason,
            } => {
                if let Err(error) = host.control(
                    &run_id,
                    HostControl {
                        action,
                        execution_id,
                        text,
                        reason,
                    },
                ) {
                    let _ = output_tx
                        .send(HostOutput::Error {
                            run_id: Some(run_id),
                            message: error.to_string(),
                        });
                }
            }
            HostInput::ToolResult {
                execution_id,
                result,
            } => {
                let resolved = bridge
                    .as_ref()
                    .is_some_and(|bridge| bridge.resolve(&execution_id, result));
                if !resolved {
                    let _ = output_tx.send(HostOutput::Error {
                        run_id: None,
                        message: format!("unexpected tool_result for {execution_id}"),
                    });
                }
            }
        }
    }

    if bridge.is_some() {
        host.shutdown();
    }

    while let Some(result) = event_tasks.join_next().await {
        result.map_err(|error| HostError::Task(error.to_string()))?;
    }
    drop(bridge);
    drop(host);
    drop(output_tx);
    writer_task
        .await
        .map_err(|error| HostError::Task(error.to_string()))??;
    Ok(())
}

#[derive(Clone)]
struct AppState {
    host: Host,
    auth_token: Option<Arc<str>>,
}

pub fn router(host: Host) -> Router {
    router_with_token(host, None)
}

pub fn router_with_token(host: Host, auth_token: Option<String>) -> Router {
    let state = AppState {
        host,
        auth_token: auth_token
            .map(|token| token.trim().to_string())
            .filter(|token| !token.is_empty())
            .map(Arc::<str>::from),
    };
    let protected = Router::new()
        .route("/runs", post(start_run))
        .route("/runs/{run_id}/events", get(run_events))
        .route("/runs/{run_id}/control", post(control_run))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_bearer_auth,
        ));
    let health = Router::new()
        .route("/healthz", get(health))
        .route("/readyz", get(health));
    Router::new()
        .merge(protected)
        .merge(health)
        .with_state(state)
}

pub async fn serve_http(listener: TcpListener, host: Host) -> std::io::Result<()> {
    serve_http_with_token(listener, host, None).await
}

pub async fn serve_http_with_token(
    listener: TcpListener,
    host: Host,
    auth_token: Option<String>,
) -> std::io::Result<()> {
    let shutdown_host = host.clone();
    axum::serve(listener, router_with_token(host, auth_token))
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            shutdown_host.shutdown();
        })
        .await
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn require_bearer_auth(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let Some(expected) = state.auth_token.as_deref() else {
        return next.run(request).await;
    };
    let authorized = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .is_some_and(|(scheme, provided)| {
            scheme.eq_ignore_ascii_case("bearer")
                && constant_time_eq(provided.trim().as_bytes(), expected.as_bytes())
        });
    if authorized {
        next.run(request).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            Json(json!({ "error": "missing or invalid bearer token" })),
        )
            .into_response()
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0u8, |difference, (left, right)| difference | (left ^ right))
        == 0
}

async fn start_run(
    State(state): State<AppState>,
    Json(request): Json<RunRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let run_id = request.run_id.clone();
    state.host.start(request)?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "run_id": run_id }))))
}

async fn run_events(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
) -> Result<Response, ApiError> {
    let stream = state.host.subscribe_events(&run_id)?;
    let body_stream = stream.map(|event| {
        let mut bytes = serde_json::to_vec(&event)
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        bytes.push(b'\n');
        Ok::<Bytes, std::io::Error>(Bytes::from(bytes))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .body(Body::from_stream(body_stream))
        .map_err(|error| HostError::Task(error.to_string()).into())
}

async fn control_run(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    Json(command): Json<HostControl>,
) -> Result<StatusCode, ApiError> {
    state.host.control(&run_id, command)?;
    Ok(StatusCode::NO_CONTENT)
}

struct ApiError(HostError);

impl From<HostError> for ApiError {
    fn from(error: HostError) -> Self {
        Self(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match self.0 {
            HostError::InvalidInput(_) => StatusCode::BAD_REQUEST,
            HostError::RunExists(_) => StatusCode::CONFLICT,
            HostError::RunNotFound(_) => StatusCode::NOT_FOUND,
            HostError::Provider(_) => StatusCode::BAD_GATEWAY,
            HostError::Io(_)
            | HostError::Serialization(_)
            | HostError::Task(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, Json(json!({ "error": self.0.to_string() }))).into_response()
    }
}

#[cfg(test)]
mod bridge_tests;
