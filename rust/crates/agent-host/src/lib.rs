use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use agent_core::{RunEvent, RunRequest};
use agent_provider::{AnthropicProvider, DeepSeekProvider, ModelProvider, OpenAIProvider};
use agent_runtime::{AgentRuntime, RunControl, RunHandle};
use agent_session::{InMemorySessionStore, JsonlSessionStore, SessionStore};
use agent_tools::ToolRegistry;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::BoxStream;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, BufWriter};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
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
}

struct RunState {
    events: Vec<RunEvent>,
    terminal: bool,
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
}

#[derive(Clone)]
pub struct Host {
    runtime: AgentRuntime,
    runs: Arc<Mutex<HashMap<String, Arc<RunEntry>>>>,
}

impl Host {
    pub fn new(runtime: AgentRuntime) -> Self {
        Self {
            runtime,
            runs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn from_env() -> Result<Self, HostError> {
        let provider_name = std::env::var("AGENT_PROVIDER")
            .unwrap_or_else(|_| "echo".into())
            .to_ascii_lowercase();
        let provider: Arc<dyn ModelProvider> = match provider_name.as_str() {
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
        let sessions: Arc<dyn SessionStore> = match std::env::var("AGENT_SESSION_DIR")
            .ok()
            .filter(|value| !value.trim().is_empty())
        {
            Some(directory) => Arc::new(JsonlSessionStore::new(directory)),
            None => Arc::new(InMemorySessionStore::new()),
        };
        let runtime = AgentRuntime::new(provider, Arc::new(ToolRegistry::new()), sessions);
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
}

fn is_terminal(event: &RunEvent) -> bool {
    matches!(event, RunEvent::RunFinished { .. } | RunEvent::RunFailed { .. })
}

pub async fn serve_stdio(host: Host) -> Result<(), HostError> {
    serve_jsonl(
        host,
        BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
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
    let (output_tx, mut output_rx) = mpsc::unbounded_channel::<HostOutput>();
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
        }
    }

    while let Some(result) = event_tasks.join_next().await {
        result.map_err(|error| HostError::Task(error.to_string()))?;
    }
    drop(output_tx);
    writer_task
        .await
        .map_err(|error| HostError::Task(error.to_string()))??;
    Ok(())
}

#[derive(Clone)]
struct AppState {
    host: Host,
}

pub fn router(host: Host) -> Router {
    Router::new()
        .route("/runs", post(start_run))
        .route("/runs/{run_id}/events", get(run_events))
        .route("/runs/{run_id}/control", post(control_run))
        .with_state(AppState { host })
}

pub async fn serve_http(listener: TcpListener, host: Host) -> std::io::Result<()> {
    axum::serve(listener, router(host)).await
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
