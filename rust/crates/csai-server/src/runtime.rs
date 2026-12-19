use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_core::{
    ContentPart, Message as AgentMessage, ModelSpec, RunEvent, RunRequest, StopReason, ToolSpec,
    ToolCall, Usage,
};
use agent_builtin_tools::BuiltinToolset;
use agent_provider::RoutingProvider;
use agent_runtime::{
    AcceptanceCriterion, EvidenceRecord, EvidenceStore, JsonlEvidenceStore, JsonlMissionStore,
    Mission, MissionCheckpoint, MissionResult, MissionSpec, MissionStore, RunControl, RunHandle,
    SlidingWindowCompactor, ToolOutputPolicy,
};
use agent_session::InMemorySessionStore;
use agent_tool_recipes::{RecipeExecutor, load_recipes};
use agent_tools::JsonlToolExecutionStore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use uuid::Uuid;

use crate::config::{AppConfig, OpenAiConfig};
use crate::db::{AgentRunRecord, Database, DatabaseError};

#[derive(Clone)]
pub struct RuntimeService {
    runtime: agent_runtime::AgentRuntime,
    runtime_tools: crate::runtime_tools::RuntimeToolset,
    model: ModelSpec,
    tools: Vec<ToolSpec>,
    timeout: Option<Duration>,
    max_turns: u32,
    evidence_store: Arc<JsonlEvidenceStore>,
    mission_store: Arc<JsonlMissionStore>,
    db: Database,
    runs: Arc<Mutex<RunRegistry>>,
    admission: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatRequest {
    pub conversation_id: Option<String>,
    pub message: String,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    pub objective: String,
    pub criteria: Vec<MissionCriterionInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_repair_rounds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_review_attempts: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MissionCriterionInput {
    Text(String),
    Detailed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        description: String,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatResponse {
    pub conversation_id: String,
    pub run_id: String,
    pub user_message: crate::db::Message,
    pub assistant_message: crate::db::Message,
    pub stop_reason: StopReason,
    pub usage: Usage,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeRunSnapshot {
    pub run_id: String,
    pub conversation_id: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<ChatResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum RunCompletion {
    Completed(Box<ChatResponse>),
    Failed(String),
    TimedOut,
}

pub struct RunEntry {
    conversation_id: String,
    history: Mutex<Vec<RunEvent>>,
    revision: watch::Sender<u64>,
    completion: watch::Receiver<Option<RunCompletion>>,
    control: Mutex<Option<RunControl>>,
}

impl RunEntry {
    pub fn conversation_id(&self) -> &str {
        &self.conversation_id
    }

    pub fn history(&self) -> Vec<RunEvent> {
        self.history
            .lock()
            .map(|history| history.clone())
            .unwrap_or_default()
    }

    pub fn revision(&self) -> u64 {
        *self.revision.borrow()
    }

    pub fn revision_receiver(&self) -> watch::Receiver<u64> {
        self.revision.subscribe()
    }

    pub fn completion(&self) -> Option<RunCompletion> {
        self.completion.borrow().clone()
    }

    pub fn is_finished(&self) -> bool {
        self.completion.borrow().is_some()
    }

    pub fn cancel(&self) -> bool {
        self.with_control(|control| {
            control.cancel();
        })
        .is_some()
    }

    pub fn steer(&self, text: impl Into<String>) -> bool {
        let text = text.into();
        self.with_control(|control| control.steer(text.clone()))
            .unwrap_or(false)
    }

    pub fn approve(&self, execution_id: impl Into<String>) -> bool {
        let execution_id = execution_id.into();
        self.with_control(|control| control.approve(execution_id.clone()))
            .unwrap_or(false)
    }

    pub fn deny(&self, execution_id: impl Into<String>, reason: impl Into<String>) -> bool {
        let execution_id = execution_id.into();
        let reason = reason.into();
        self.with_control(|control| control.deny(execution_id.clone(), reason.clone()))
            .unwrap_or(false)
    }

    pub(crate) async fn wait_completion(&self) -> RunCompletion {
        let mut receiver = self.completion.clone();
        loop {
            let value = receiver.borrow_and_update().clone();
            if let Some(completion) = value {
                return completion;
            }
            if receiver.changed().await.is_err() {
                return RunCompletion::Failed("runtime completion channel closed".into());
            }
        }
    }

    fn append_event(&self, event: RunEvent) {
        if let Ok(mut history) = self.history.lock() {
            history.push(event);
            self.revision.send_modify(|value| *value = value.saturating_add(1));
        }
    }

    fn notify_finished(&self) {
        self.revision
            .send_modify(|value| *value = value.saturating_add(1));
    }

    fn with_control<T>(&self, operation: impl FnOnce(&RunControl) -> T) -> Option<T> {
        self.control
            .lock()
            .ok()
            .and_then(|control| control.as_ref().map(operation))
    }
}

pub struct StartedChat {
    pub run_id: String,
    pub conversation_id: String,
    pub user_message: crate::db::Message,
    pub entry: Arc<RunEntry>,
}

pub enum StartChatOutcome {
    Started(StartedChat),
    Existing(AgentRunRecord),
}

#[derive(Default)]
struct RunRegistry {
    entries: HashMap<String, Arc<RunEntry>>,
    order: VecDeque<String>,
}

impl RunRegistry {
    fn insert(&mut self, run_id: String, entry: Arc<RunEntry>) {
        const MAX_RETAINED_RUNS: usize = 256;
        if self.entries.len() >= MAX_RETAINED_RUNS {
            let attempts = self.order.len();
            for _ in 0..attempts {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                if self
                    .entries
                    .get(&oldest)
                    .is_some_and(|candidate| candidate.is_finished())
                {
                    self.entries.remove(&oldest);
                    break;
                }
                self.order.push_back(oldest);
            }
        }
        self.entries.insert(run_id.clone(), entry);
        self.order.push_back(run_id);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RuntimeServiceError {
    #[error("message must not be empty")]
    EmptyMessage,
    #[error("invalid runtime request: {0}")]
    InvalidRequest(String),
    #[error("requested model channel was not found: {0}")]
    UnknownChannel(String),
    #[error("database error: {0}")]
    Database(#[from] DatabaseError),
    #[error("runtime task failed: {0}")]
    Join(String),
    #[error("runtime failed: {0}")]
    Runtime(String),
    #[error("runtime timed out")]
    Timeout,
    #[error("Idempotency-Key must contain 1-200 bytes")]
    InvalidIdempotencyKey,
    #[error("idempotency key reused with different request")]
    IdempotencyConflict,
}

impl RuntimeService {
    pub async fn new(
        config: &AppConfig,
        db: Database,
        config_document: Arc<std::sync::RwLock<serde_yaml::Value>>,
        tool_guard: crate::tool_guard::ToolGuardState,
        web_search: crate::web_search::WebSearchState,
        external_mcp: crate::external_mcp::ExternalMcpManager,
    ) -> std::io::Result<Self> {
        let provider = Arc::new(RoutingProvider::new());
        let workspace = if config.agent.workspace_root_dir.trim().is_empty() {
            "tmp/rust-agent-workspace"
        } else {
            config.agent.workspace_root_dir.trim()
        };
        let workspace_root = PathBuf::from(workspace);
        let builtin = BuiltinToolset::new(
            workspace,
            config.agent.enable_shell,
            config.agent.enable_network_tools,
        )?;
        let config_directory = config
            .source_path
            .as_deref()
            .and_then(std::path::Path::parent)
            .unwrap_or_else(|| std::path::Path::new(""));
        let tools_directory = if config.security.tools_dir.trim().is_empty() {
            None
        } else {
            let configured = PathBuf::from(config.security.tools_dir.trim());
            Some(if configured.is_absolute() {
                configured
            } else {
                config_directory.join(configured)
            })
        };
        let loaded_recipes = load_recipes(tools_directory.as_deref(), &config.security.tools)
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        for warning in loaded_recipes.warnings {
            eprintln!("csai-server: {warning}");
        }
        let tool_timeout = config
            .agent
            .tool_timeout_minutes
            .filter(|minutes| *minutes > 0)
            .map(|minutes| Duration::from_secs(minutes.saturating_mul(60)));
        let recipes = Arc::new(RecipeExecutor::new(
            loaded_recipes.recipes,
            &config.security.tool_description_mode,
            tool_timeout,
        ));
        let mut tool_specs = builtin.specs;
        tool_specs.extend(recipes.specs());
        tool_specs.extend(crate::runtime_tools::RuntimeToolset::base_specs());
        let runtime_tools = crate::runtime_tools::RuntimeToolset::new(
            builtin.registry,
            recipes,
            tool_guard,
            web_search,
            external_mcp,
            config_document,
            db.clone(),
        );
        let mut tool_registry = agent_tools::ToolRegistry::new();
        tool_registry =
            tool_registry.with_fallback(Arc::new(runtime_tools.clone()));
        let tools = Arc::new(tool_registry);
        let sessions = Arc::new(InMemorySessionStore::new());
        let execution_store = JsonlToolExecutionStore::open(
            workspace_root
                .join(".runtime")
                .join("tool-executions.jsonl"),
        )
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
        let evidence_store = Arc::new(
            JsonlEvidenceStore::open(workspace_root.join(".runtime").join("evidence.jsonl"))
                .await
                .map_err(|error| std::io::Error::other(error.to_string()))?,
        );
        let mission_store = Arc::new(
            JsonlMissionStore::open(workspace_root.join(".runtime").join("missions.jsonl"))
                .await
                .map_err(|error| std::io::Error::other(error.to_string()))?,
        );
        let runtime = agent_runtime::runtime_with(provider, tools, sessions)
            .with_compactor(SlidingWindowCompactor::new(80, 160_000))
            .with_tool_output_policy(
                ToolOutputPolicy::new()
                    .with_spill_dir(workspace_root.join(".tool-output")),
            )
            .with_execution_store(Arc::new(execution_store))
            .with_evidence_store(evidence_store.clone());
        let model = configured_model(config);
        let timeout = config
            .agent
            .task_timeout_minutes
            .filter(|minutes| *minutes > 0)
            .map(|minutes| Duration::from_secs(minutes.saturating_mul(60)));
        Ok(Self {
            runtime,
            runtime_tools,
            model,
            tools: tool_specs,
            timeout,
            max_turns: config.agent.max_iterations.max(1),
            evidence_store,
            mission_store,
            db,
            runs: Arc::new(Mutex::new(RunRegistry::default())),
            admission: Arc::new(tokio::sync::Mutex::new(())),
        })
    }

    pub async fn chat(
        &self,
        owner_user_id: &str,
        request: ChatRequest,
    ) -> Result<ChatResponse, RuntimeServiceError> {
        let started = self.start_chat(owner_user_id, request).await?;
        match started.entry.wait_completion().await {
            RunCompletion::Completed(response) => Ok(*response),
            RunCompletion::Failed(error) => Err(RuntimeServiceError::Runtime(error)),
            RunCompletion::TimedOut => Err(RuntimeServiceError::Timeout),
        }
    }

    pub async fn run_mission(
        &self,
        owner_user_id: &str,
        request: MissionRequest,
    ) -> Result<MissionResult, RuntimeServiceError> {
        let requested_id = request
            .mission_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        if requested_id.len() > 200 {
            return Err(RuntimeServiceError::InvalidRequest(
                "missionId must contain at most 200 bytes".into(),
            ));
        }
        let mission_id = format!("{owner_user_id}:{requested_id}");
        let criteria = request
            .criteria
            .into_iter()
            .enumerate()
            .map(|(index, criterion)| match criterion {
                MissionCriterionInput::Text(description) => {
                    AcceptanceCriterion::new(format!("criterion-{}", index + 1), description)
                }
                MissionCriterionInput::Detailed { id, description } => AcceptanceCriterion::new(
                    id.filter(|value| !value.trim().is_empty())
                        .unwrap_or_else(|| format!("criterion-{}", index + 1)),
                    description,
                ),
            })
            .collect::<Vec<_>>();
        let spec = MissionSpec::new(mission_id, request.objective, self.model.clone())
            .with_criteria(criteria)
            .with_tools(self.tools.clone())
            .with_max_turns(request.max_turns.unwrap_or(self.max_turns))
            .with_max_repair_rounds(request.max_repair_rounds.unwrap_or(2))
            .with_max_review_attempts(request.max_review_attempts.unwrap_or(2));
        let mission = Mission::new(spec);
        let future = mission.run_with_store(&self.runtime, self.mission_store.as_ref());
        let result = if let Some(timeout) = self.timeout {
            tokio::time::timeout(timeout, future)
                .await
                .map_err(|_| RuntimeServiceError::Timeout)?
        } else {
            future.await
        }
        .map_err(|error| match error {
            agent_core::RuntimeError::InvalidRequest(message) => {
                RuntimeServiceError::InvalidRequest(message)
            }
            other => RuntimeServiceError::Runtime(other.to_string()),
        })?;
        Ok(result)
    }

    pub async fn mission_status(
        &self,
        owner_user_id: &str,
        mission_id: &str,
    ) -> Result<Option<MissionCheckpoint>, RuntimeServiceError> {
        let prefix = format!("{owner_user_id}:");
        let scoped_id = if mission_id.starts_with(&prefix) {
            mission_id.to_owned()
        } else {
            format!("{owner_user_id}:{mission_id}")
        };
        self.mission_store
            .load(&scoped_id)
            .await
            .map_err(|error| RuntimeServiceError::Runtime(error.to_string()))
    }

    pub async fn evidence(
        &self,
        run_id: Option<&str>,
        conversation_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<EvidenceRecord>, RuntimeServiceError> {
        let mut records = self
            .evidence_store
            .list()
            .await
            .map_err(|error| RuntimeServiceError::Runtime(error.to_string()))?
            .into_iter()
            .filter(|record| {
                run_id.is_none_or(|expected| record.run_id == expected)
                    && conversation_id
                        .is_none_or(|expected| record.conversation_id == expected)
            })
            .collect::<Vec<_>>();
        let limit = limit.clamp(1, 500);
        if records.len() > limit {
            records.drain(0..records.len() - limit);
        }
        Ok(records)
    }

    pub async fn evidence_for_mission(
        &self,
        owner_user_id: &str,
        mission_id: &str,
        limit: usize,
    ) -> Result<Option<Vec<EvidenceRecord>>, RuntimeServiceError> {
        let Some(checkpoint) = self.mission_status(owner_user_id, mission_id).await? else {
            return Ok(None);
        };
        let prefix = format!("{}:worker:", checkpoint.contract.mission_id);
        let mut records = self
            .evidence_store
            .list()
            .await
            .map_err(|error| RuntimeServiceError::Runtime(error.to_string()))?
            .into_iter()
            .filter(|record| record.run_id.starts_with(&prefix))
            .collect::<Vec<_>>();
        records.sort_by(|left, right| {
            left.created_at_ms
                .cmp(&right.created_at_ms)
                .then_with(|| left.id.cmp(&right.id))
        });
        let limit = limit.clamp(1, 500);
        if records.len() > limit {
            records.drain(0..records.len() - limit);
        }
        Ok(Some(records))
    }

    pub async fn start_chat(
        &self,
        owner_user_id: &str,
        request: ChatRequest,
    ) -> Result<StartedChat, RuntimeServiceError> {
        match self
            .start_chat_idempotent(owner_user_id, request, None)
            .await?
        {
            StartChatOutcome::Started(started) => Ok(started),
            StartChatOutcome::Existing(_) => {
                Err(RuntimeServiceError::IdempotencyConflict)
            }
        }
    }

    pub async fn start_chat_idempotent(
        &self,
        owner_user_id: &str,
        request: ChatRequest,
        idempotency_key: Option<&str>,
    ) -> Result<StartChatOutcome, RuntimeServiceError> {
        let _admission = if idempotency_key.is_some() {
            Some(self.admission.lock().await)
        } else {
            None
        };
        if let Some(key) = idempotency_key
            && (key.trim().is_empty() || key.len() > 200)
        {
            return Err(RuntimeServiceError::InvalidIdempotencyKey);
        }
        let fingerprint = request_fingerprint(&request);
        if let Some(key) = idempotency_key
            && let Some(existing) = self
                .db
                .find_agent_run_by_key(owner_user_id, key)
                .await?
        {
            if existing.fingerprint != fingerprint {
                return Err(RuntimeServiceError::IdempotencyConflict);
            }
            return Ok(StartChatOutcome::Existing(existing));
        }
        if request.message.trim().is_empty() {
            return Err(RuntimeServiceError::EmptyMessage);
        }
        let conversation = match request.conversation_id.as_deref() {
            Some(id) if !id.is_empty() => self
                .db
                .get_conversation(id, false)
                .await?
                .ok_or_else(|| DatabaseError::Invalid("conversation not found".into()))?,
            _ => self
                .db
                .create_conversation(owner_user_id, "新对话", "")
                .await?,
        };
        let history = to_agent_history(&self.db.get_messages(&conversation.id).await?);
        let user_message = self
            .db
            .add_message(&conversation.id, "user", &request.message)
            .await?;
        let run_id = Uuid::new_v4().to_string();
        let stored_key = idempotency_key.unwrap_or(&run_id).to_owned();
        let mut model = self.model.clone();
        if let Some(requested) = request.model.as_deref().map(str::trim)
            && !requested.is_empty()
        {
            model.model = requested.to_owned();
        }

        let mut tools = self.tools.clone();
        for spec in self.runtime_tools.external_specs().await {
            if !tools.iter().any(|existing| existing.name == spec.name) {
                tools.push(spec);
            }
        }
        let hitl_config = self
            .db
            .get_hitl_conversation_config(&conversation.id)
            .await?;
        let mut run_request = RunRequest::new(
            run_id.clone(),
            conversation.id.clone(),
            model,
            request.message,
        )
        .with_history(history)
        .with_tools(tools)
        .with_max_turns(self.max_turns)
        .with_step_wrapup(true);
        if let Some(hitl) = hitl_config.filter(|config| {
            config.enabled && !config.mode.eq_ignore_ascii_case("off")
        }) {
            run_request = run_request
                .with_approval_requirement(
                    hitl.sensitive_tools.is_empty(),
                    hitl.sensitive_tools,
                )
                .with_approval_timeout_ms(
                    (hitl.timeout_seconds > 0)
                        .then_some(hitl.timeout_seconds.saturating_mul(1_000) as u64),
                );
        }
        self.db
            .create_agent_run(&AgentRunRecord {
                run_id: run_id.clone(),
                user_id: owner_user_id.to_owned(),
                idempotency_key: stored_key,
                fingerprint,
                conversation_id: conversation.id.clone(),
                assistant_message_id: String::new(),
                status: "running".into(),
                result: serde_json::json!({}),
                created_at: String::new(),
                updated_at: String::new(),
            })
            .await?;
        let RunHandle {
            events,
            control,
            join,
        } = self.runtime.start(run_request);
        let (revision, _) = watch::channel(0u64);
        let (completion_tx, completion_rx) = watch::channel(None);
        let entry = Arc::new(RunEntry {
            conversation_id: conversation.id.clone(),
            history: Mutex::new(Vec::new()),
            revision,
            completion: completion_rx,
            control: Mutex::new(Some(control)),
        });
        if let Ok(mut runs) = self.runs.lock() {
            runs.insert(run_id.clone(), entry.clone());
        }
        let timed_out = Arc::new(AtomicBool::new(false));
        if let Some(timeout) = self.timeout {
            let timer_entry = entry.clone();
            let timer_flag = timed_out.clone();
            tokio::spawn(async move {
                tokio::time::sleep(timeout).await;
                if !timer_entry.is_finished() {
                    timer_flag.store(true, Ordering::SeqCst);
                    timer_entry.cancel();
                }
            });
        }
        let db = self.db.clone();
        let background_entry = entry.clone();
        let background_run_id = run_id.clone();
        let background_conversation_id = conversation.id.clone();
        let background_user_message = user_message.clone();
        let background_owner_user_id = owner_user_id.to_owned();
        tokio::spawn(async move {
            let mut events = events;
            let mut join = join;
            let mut events_open = true;
            let mut sequence = 0_u64;
            let mut tool_calls: HashMap<String, ToolCall> = HashMap::new();
            let mut running_tool_executions = Vec::new();
            let run_result = loop {
                tokio::select! {
                    event = events.recv(), if events_open => match event {
                        Some(event) => {
                            persist_runtime_tool_event(
                                &db,
                                &background_owner_user_id,
                                &background_conversation_id,
                                &event,
                                &mut tool_calls,
                                &mut running_tool_executions,
                            )
                            .await;
                            sequence = sequence.saturating_add(1);
                            let stored = serde_json::to_value(&event).unwrap_or_default();
                            let _ = db
                                .append_agent_run_event(
                                    &background_run_id,
                                    sequence,
                                    &stored,
                                )
                                .await;
                            background_entry.append_event(event);
                        }
                        None => events_open = false,
                    },
                    result = &mut join => break result,
                }
            };
            while let Ok(event) = events.try_recv() {
                persist_runtime_tool_event(
                    &db,
                    &background_owner_user_id,
                    &background_conversation_id,
                    &event,
                    &mut tool_calls,
                    &mut running_tool_executions,
                )
                .await;
                sequence = sequence.saturating_add(1);
                let stored = serde_json::to_value(&event).unwrap_or_default();
                let _ = db
                    .append_agent_run_event(&background_run_id, sequence, &stored)
                    .await;
                background_entry.append_event(event);
            }
            let _ = db
                .mark_tool_executions_orphaned(&running_tool_executions)
                .await;
            let completion = if timed_out.load(Ordering::SeqCst) {
                let error = "runtime timed out";
                let _ = db
                    .add_message(
                        &background_conversation_id,
                        "assistant",
                        &format!("Error: {error}"),
                    )
                    .await;
                RunCompletion::TimedOut
            } else {
                match run_result {
                    Ok(Ok(outcome)) => match db
                        .add_message(&background_conversation_id, "assistant", &outcome.response)
                        .await
                    {
                        Ok(assistant_message) => {
                            RunCompletion::Completed(Box::new(ChatResponse {
                                conversation_id: background_conversation_id.clone(),
                                run_id: background_run_id.clone(),
                                user_message: background_user_message.clone(),
                                assistant_message,
                                stop_reason: outcome.stop_reason,
                                usage: outcome.usage,
                            }))
                        }
                        Err(error) => RunCompletion::Failed(error.to_string()),
                    },
                    Ok(Err(error)) => {
                        let message = error.to_string();
                        let _ = db
                            .add_message(
                                &background_conversation_id,
                                "assistant",
                                &format!("Error: {message}"),
                            )
                            .await;
                        RunCompletion::Failed(message)
                    }
                    Err(error) => RunCompletion::Failed(error.to_string()),
                }
            };
            let (status, result) = match &completion {
                RunCompletion::Completed(response) => {
                    let status = if response.stop_reason == StopReason::Cancelled {
                        "cancelled"
                    } else {
                        "completed"
                    };
                    (
                        status,
                        serde_json::json!({ "response": response }),
                    )
                }
                RunCompletion::Failed(error) => (
                    "failed",
                    serde_json::json!({ "error": error }),
                ),
                RunCompletion::TimedOut => (
                    "timeout",
                    serde_json::json!({ "error": "runtime timed out" }),
                ),
            };
            let assistant_message_id = match &completion {
                RunCompletion::Completed(response) => {
                    Some(response.assistant_message.id.as_str())
                }
                _ => None,
            };
            let _ = db
                .finish_agent_run(
                    &background_run_id,
                    status,
                    &result,
                    assistant_message_id,
                )
                .await;
            let _ = completion_tx.send(Some(completion));
            background_entry.notify_finished();
        });
        Ok(StartChatOutcome::Started(StartedChat {
            run_id,
            conversation_id: conversation.id,
            user_message,
            entry,
        }))
    }

    pub fn run(&self, run_id: &str) -> Option<Arc<RunEntry>> {
        self.runs
            .lock()
            .ok()
            .and_then(|runs| runs.entries.get(run_id).cloned())
    }

    pub fn list_runs(&self) -> Vec<RuntimeRunSnapshot> {
        self.runs
            .lock()
            .map(|runs| {
                runs.entries
                    .iter()
                    .map(|(run_id, entry)| {
                        let mut snapshot = RuntimeRunSnapshot {
                            run_id: run_id.clone(),
                            conversation_id: entry.conversation_id().to_owned(),
                            status: "running".into(),
                            response: None,
                            error: None,
                        };
                        match entry.completion() {
                            Some(RunCompletion::Completed(response)) => {
                                snapshot.status = "completed".into();
                                snapshot.response = Some(*response);
                            }
                            Some(RunCompletion::Failed(error)) => {
                                snapshot.status = "failed".into();
                                snapshot.error = Some(error);
                            }
                            Some(RunCompletion::TimedOut) => {
                                snapshot.status = "timeout".into();
                            }
                            None => {}
                        }
                        snapshot
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn cancel_conversation_runs(&self, conversation_id: &str) -> usize {
        self.runs
            .lock()
            .map(|runs| {
                runs.entries
                    .values()
                    .filter(|entry| entry.conversation_id() == conversation_id)
                    .filter(|entry| entry.cancel())
                    .count()
            })
            .unwrap_or_default()
    }

    pub fn resolve_approval(
        &self,
        execution_id: &str,
        approved: bool,
        reason: Option<&str>,
    ) -> bool {
        let run_id = execution_id.split(':').next().unwrap_or(execution_id);
        let Some(entry) = self.run(run_id) else {
            return false;
        };
        if approved {
            entry.approve(execution_id)
        } else {
            entry.deny(
                execution_id,
                reason
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or("denied"),
            )
        }
    }

    pub fn tool_specs(&self) -> &[ToolSpec] {
        &self.tools
    }

    pub async fn all_tool_specs(&self) -> Vec<ToolSpec> {
        let mut specs = self.tools.clone();
        for spec in self.runtime_tools.external_specs().await {
            if !specs.iter().any(|existing| existing.name == spec.name) {
                specs.push(spec);
            }
        }
        specs
    }

    pub async fn execute_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<agent_core::ToolResult, String> {
        let mut specs = self.tools.clone();
        specs.extend(self.runtime_tools.external_specs().await);
        let spec = specs
            .iter()
            .find(|spec| spec.name == name)
            .ok_or_else(|| format!("unknown tool: {name}"))?;
        agent_tools::validate_arguments(spec, &arguments).map_err(|error| error.to_string())?;
        let run_id = Uuid::new_v4().to_string();
        let call_id = Uuid::new_v4().to_string();
        Ok(self
            .runtime_tools
            .execute(
                agent_core::ToolCall {
                    id: call_id.clone(),
                    name: name.to_owned(),
                    arguments,
                    provider_id: None,
                },
                agent_core::ToolContext {
                    run_id: run_id.clone(),
                    conversation_id: "workflow".into(),
                    call_id,
                    execution_id: format!("{run_id}:workflow"),
                    cancel: tokio_util::sync::CancellationToken::new(),
                    session_entry_id: None,
                },
            )
            .await)
    }
}

async fn persist_runtime_tool_event(
    db: &Database,
    owner_user_id: &str,
    conversation_id: &str,
    event: &RunEvent,
    tool_calls: &mut HashMap<String, ToolCall>,
    running_executions: &mut Vec<String>,
) {
    match event {
        RunEvent::ToolCallRequested { call } => {
            tool_calls.insert(call.id.clone(), call.clone());
        }
        RunEvent::ToolApprovalRequested { execution_id, call } => {
            let _ = db
                .record_runtime_hitl_request(
                    execution_id,
                    conversation_id,
                    &call.name,
                    &call.id,
                    &call.arguments,
                )
                .await;
        }
        RunEvent::ToolApprovalResolved {
            execution_id,
            approved,
            reason,
        } => {
            let _ = db
                .resolve_runtime_hitl_event(
                    execution_id,
                    *approved,
                    reason.as_deref().unwrap_or_default(),
                )
                .await;
        }
        RunEvent::ToolExecutionStarted {
            call_id,
            execution_id,
            name,
        } => {
            let call = tool_calls.get(call_id);
            let arguments = call
                .map(|call| call.arguments.clone())
                .unwrap_or_else(|| serde_json::json!({}));
            let _ = db
                .start_tool_execution(
                    execution_id,
                    name,
                    &arguments,
                    owner_user_id,
                    conversation_id,
                )
                .await;
            if !running_executions.iter().any(|item| item == execution_id) {
                running_executions.push(execution_id.clone());
            }
        }
        RunEvent::ToolExecutionFinished { call_id, result }
        | RunEvent::ToolExecutionReused { call_id, result } => {
            let Some(execution_id) = result.execution_id.as_deref() else {
                return;
            };
            let call = tool_calls.get(call_id);
            let name = call
                .map(|call| call.name.as_str())
                .unwrap_or("unknown_tool");
            let arguments = call
                .map(|call| call.arguments.clone())
                .unwrap_or_else(|| serde_json::json!({}));
            let status = if result.is_error {
                "failed"
            } else {
                "completed"
            };
            let error = result.is_error.then_some(result.content.as_str());
            let _ = db
                .finish_tool_execution(
                    execution_id,
                    name,
                    &arguments,
                    status,
                    &result.content,
                    error,
                    owner_user_id,
                    conversation_id,
                )
                .await;
            running_executions.retain(|item| item != execution_id);
        }
        _ => {}
    }
}

fn to_agent_history(messages: &[crate::db::Message]) -> Vec<AgentMessage> {
    messages
        .iter()
        .filter_map(|message| match message.role.as_str() {
            "user" => Some(AgentMessage::user(message.content.clone())),
            "assistant" => Some(AgentMessage::assistant(
                vec![ContentPart::Text {
                    text: message.content.clone(),
                }],
                Vec::new(),
            )),
            "system" => Some(AgentMessage::system(message.content.clone())),
            _ => None,
        })
        .collect()
}

fn request_fingerprint(request: &ChatRequest) -> String {
    let bytes = serde_json::to_vec(request).unwrap_or_default();
    hex::encode(Sha256::digest(bytes))
}

fn configured_model(config: &AppConfig) -> ModelSpec {
    if !config.ai.channels.is_empty() {
        let selected = if !config.ai.default_channel.trim().is_empty() {
            config.ai.channels.get(config.ai.default_channel.trim())
        } else {
            config.ai.channels.values().next()
        };
        if let Some(channel) = selected {
            let mut model = ModelSpec {
                provider: normalized_provider(&channel.provider),
                model: channel.model.clone(),
                base_url: non_empty(&channel.base_url),
                api_key: non_empty(&channel.api_key),
                max_tokens: channel.max_completion_tokens,
                headers: channel.headers.clone(),
                ..ModelSpec::new("", "")
            };
            if let Some(context_window) = channel.context_window {
                model.context_window = context_window;
            }
            return model;
        }
    }
    if !config.openai.api_key.trim().is_empty() || !config.openai.model.trim().is_empty() {
        return model_from_openai(&config.openai);
    }
    ModelSpec::new("echo", "echo")
}

fn model_from_openai(config: &OpenAiConfig) -> ModelSpec {
    let provider = normalized_provider(&config.provider);
    ModelSpec {
        provider,
        model: if config.model.trim().is_empty() {
            "gpt-4.1-mini".into()
        } else {
            config.model.trim().to_owned()
        },
        base_url: non_empty(&config.base_url),
        api_key: non_empty(&config.api_key),
        max_tokens: config.max_completion_tokens,
        headers: config.headers.clone(),
        ..ModelSpec::new("", "")
    }
}

fn normalized_provider(provider: &str) -> String {
    match provider.trim().to_ascii_lowercase().as_str() {
        "" | "openai_compatible" | "openai" => "openai".into(),
        "claude" | "anthropic" => "anthropic".into(),
        "deepseek" => "deepseek".into(),
        "echo" => "echo".into(),
        other => other.into(),
    }
}

fn non_empty(value: &str) -> Option<String> {
    if value.trim().is_empty() {
        None
    } else {
        Some(value.trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use agent_core::{RunEvent, ToolCall, ToolResult};
    use serde_json::json;

    use super::persist_runtime_tool_event;
    use crate::db::Database;

    #[tokio::test]
    async fn persists_runtime_tool_lifecycle_for_monitoring_and_query_tool() {
        let temp = tempfile::tempdir().expect("tempdir");
        let database = Database::connect(temp.path().join("runtime.db"))
            .await
            .expect("database");
        let mut calls = HashMap::new();
        let mut running = Vec::new();
        let call = ToolCall {
            id: "call-1".into(),
            name: "recipe_echo".into(),
            arguments: json!({ "text": "persisted-result" }),
            provider_id: None,
        };
        let result = ToolResult {
            content: "persisted-result".into(),
            execution_id: Some("run-1:call-1".into()),
            ..ToolResult::ok("")
        };

        persist_runtime_tool_event(
            &database,
            "owner-1",
            "conversation-1",
            &RunEvent::ToolCallRequested { call },
            &mut calls,
            &mut running,
        )
        .await;
        persist_runtime_tool_event(
            &database,
            "owner-1",
            "conversation-1",
            &RunEvent::ToolExecutionStarted {
                call_id: "call-1".into(),
                execution_id: "run-1:call-1".into(),
                name: "recipe_echo".into(),
            },
            &mut calls,
            &mut running,
        )
        .await;
        let started = sqlx::query_scalar::<_, String>(
            "SELECT status FROM tool_executions WHERE id = 'run-1:call-1'",
        )
        .fetch_one(database.pool())
        .await
        .expect("started row");
        assert_eq!(started, "running");

        persist_runtime_tool_event(
            &database,
            "owner-1",
            "conversation-1",
            &RunEvent::ToolExecutionFinished {
                call_id: "call-1".into(),
                result,
            },
            &mut calls,
            &mut running,
        )
        .await;

        let (executions, total) = database
            .list_tool_executions("owner-1", "all", "", "", 10, 0)
            .await
            .expect("list tool executions");
        assert_eq!(total, 1);
        assert_eq!(executions[0].id, "run-1:call-1");
        assert_eq!(executions[0].status, "completed");
        assert_eq!(
            executions[0].result,
            Some(serde_json::Value::String("persisted-result".into()))
        );
        assert_eq!(executions[0].arguments, json!({ "text": "persisted-result" }));
        assert!(running.is_empty());

        let approval_call = ToolCall {
            id: "call-2".into(),
            name: "write_file".into(),
            arguments: json!({ "path": "evidence.txt" }),
            provider_id: None,
        };
        persist_runtime_tool_event(
            &database,
            "owner-1",
            "conversation-1",
            &RunEvent::ToolApprovalRequested {
                execution_id: "run-1:call-2".into(),
                call: approval_call,
            },
            &mut calls,
            &mut running,
        )
        .await;
        let pending = database
            .get_hitl_interrupt("run-1:call-2")
            .await
            .expect("read interrupt")
            .expect("pending interrupt");
        assert_eq!(pending.status, "pending");
        assert_eq!(pending.tool_name, "write_file");

        persist_runtime_tool_event(
            &database,
            "owner-1",
            "conversation-1",
            &RunEvent::ToolApprovalResolved {
                execution_id: "run-1:call-2".into(),
                approved: true,
                reason: Some("reviewed".into()),
            },
            &mut calls,
            &mut running,
        )
        .await;
        let resolved = database
            .get_hitl_interrupt("run-1:call-2")
            .await
            .expect("read interrupt")
            .expect("resolved interrupt");
        assert_eq!(resolved.status, "decided");
        assert_eq!(resolved.decision, "approve");
    }
}
