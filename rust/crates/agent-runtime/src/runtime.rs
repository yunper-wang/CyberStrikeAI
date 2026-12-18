use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_core::{
    ApprovalDecision, ContentPart, Message, RunEvent, RunRequest, RuntimeError, StopReason,
    ToolCall, ToolContext, ToolResult, ToolSpec, Usage,
};
use agent_provider::{
    ModelProvider, ModelRequest, ModelStreamEvent, ToolCallDelta,
};
use agent_session::SessionStore;
use agent_tools::{
    validate_arguments, validate_output, BeginExecution, NoApprovalPolicy, ToolApprovalPolicy,
    ToolExecutionStore, ToolRegistry,
};
use futures_util::future::join_all;
use futures_util::StreamExt;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::{RunCommand, RunControl, RunHandle, RunOutcome};
use crate::ContextCompactor;
use crate::virtual_tools::{
    CODEMODE_NAME, CodemodeCall, TOOL_SEARCH_NAME, codemode_spec, parse_codemode_calls,
    search_enabled, search_tools, tool_search_spec, visible_tools,
};

#[derive(Clone)]
pub struct AgentRuntime {
    provider: Arc<dyn ModelProvider>,
    tools: Arc<ToolRegistry>,
    sessions: Arc<dyn SessionStore>,
    approval_policy: Arc<dyn ToolApprovalPolicy>,
    approval_timeout: Option<Duration>,
    compactor: Option<Arc<dyn ContextCompactor>>,
    execution_store: Option<Arc<dyn ToolExecutionStore>>,
    conversation_locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

impl AgentRuntime {
    pub fn new(
        provider: Arc<dyn ModelProvider>,
        tools: Arc<ToolRegistry>,
        sessions: Arc<dyn SessionStore>,
    ) -> Self {
        Self {
            provider,
            tools,
            sessions,
            approval_policy: Arc::new(NoApprovalPolicy),
            approval_timeout: None,
            compactor: None,
            execution_store: None,
            conversation_locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_approval_policy(mut self, policy: impl ToolApprovalPolicy + 'static) -> Self {
        self.approval_policy = Arc::new(policy);
        self
    }

    pub fn with_execution_store(mut self, store: Arc<dyn ToolExecutionStore>) -> Self {
        self.execution_store = Some(store);
        self
    }

    pub fn with_approval_timeout(mut self, timeout: Duration) -> Self {
        self.approval_timeout = Some(timeout);
        self
    }

    pub fn with_compactor(mut self, compactor: impl ContextCompactor + 'static) -> Self {
        self.compactor = Some(Arc::new(compactor));
        self
    }

    pub fn start(&self, request: RunRequest) -> RunHandle {
        let (event_tx, event_rx) = mpsc::channel(256);
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let control = RunControl {
            command_tx,
            cancel: cancel.clone(),
        };

        let runtime = self.clone();
        let join: JoinHandle<Result<RunOutcome, RuntimeError>> = tokio::spawn(async move {
            let result = runtime
                .run(request, command_rx, cancel, event_tx.clone())
                .await;
            if let Err(error) = &result {
                let _ = event_tx
                    .send(RunEvent::RunFailed {
                        error: error.to_string(),
                    })
                    .await;
            }
            result
        });

        RunHandle {
            events: event_rx,
            control,
            join,
        }
    }

    async fn run(
        &self,
        request: RunRequest,
        mut commands: mpsc::UnboundedReceiver<RunCommand>,
        cancel: CancellationToken,
        events: mpsc::Sender<RunEvent>,
    ) -> Result<RunOutcome, RuntimeError> {
        if request.run_id.trim().is_empty() {
            return Err(RuntimeError::InvalidRequest(
                "run_id must not be empty".into(),
            ));
        }
        if request.conversation_id.trim().is_empty() {
            return Err(RuntimeError::InvalidRequest(
                "conversation_id must not be empty".into(),
            ));
        }
        if request.model.model.trim().is_empty() {
            return Err(RuntimeError::InvalidRequest(
                "model.model must not be empty".into(),
            ));
        }

        let _guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return self.finish(
                    &events,
                    request.history.clone(),
                    Usage::default(),
                    StopReason::Cancelled,
                    String::new(),
                    0,
                ).await;
            }
            guard = self.lock_conversation(&request.conversation_id) => guard,
        };

        self.emit(
            &events,
            RunEvent::RunStarted {
                run_id: request.run_id.clone(),
            },
        )
        .await?;

        let mut transcript = if request.history.is_empty() {
            self.sessions
                .load(&request.conversation_id)
                .await
                .map_err(|error| RuntimeError::Session(error.to_string()))?
        } else {
            request.history.clone()
        };

        transcript.push(request.user_message.clone());
        let mut used_call_ids: HashSet<String> = HashSet::new();
        self.sessions
            .append(
                &request.conversation_id,
                std::slice::from_ref(&request.user_message),
            )
            .await
            .map_err(|error| RuntimeError::Session(error.to_string()))?;

        let max_turns = request.max_turns.max(1);
        let mut usage = Usage::default();
        let mut pending_steering = Vec::new();
        let mut pending_approvals: HashMap<String, ApprovalDecision> = HashMap::new();
        let mut last_response = String::new();
        let search_is_enabled = search_enabled(&request);
        let mut active_tools = if search_is_enabled {
            request.always_visible_tools.iter().cloned().collect()
        } else {
            request
                .tools
                .iter()
                .map(|tool| tool.name.clone())
                .collect()
        };

        for turn in 1..=max_turns {
            drain_commands(
                &mut commands,
                &mut pending_steering,
                &mut pending_approvals,
                &cancel,
            );
            if cancel.is_cancelled() {
                return self
                    .finish(
                        &events,
                        transcript,
                        usage,
                        StopReason::Cancelled,
                        last_response,
                        turn - 1,
                    )
                    .await;
            }

            if !pending_steering.is_empty() {
                let messages = std::mem::take(&mut pending_steering);
                self.sessions
                    .append(&request.conversation_id, &messages)
                    .await
                    .map_err(|error| RuntimeError::Session(error.to_string()))?;
                transcript.extend(messages);
            }

            self.emit(&events, RunEvent::TurnStarted { turn }).await?;

            let context_messages = if let Some(compactor) = &self.compactor {
                let compacted = {
                    let future = compactor.compact(&transcript, cancel.clone());
                    tokio::pin!(future);
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => None,
                        result = &mut future => Some(result?),
                    }
                };
                let Some(compacted) = compacted else {
                    return self
                        .finish(
                            &events,
                            transcript,
                            usage,
                            StopReason::Cancelled,
                            last_response,
                            turn - 1,
                        )
                        .await;
                };
                if compacted.dropped_messages > 0 {
                    self.emit(
                        &events,
                        RunEvent::ContextCompacted {
                            original_messages: transcript.len(),
                            compacted_messages: compacted.messages.len(),
                            summary: compacted.summary,
                        },
                    )
                    .await?;
                }
                compacted.messages
            } else {
                transcript.clone()
            };

            let model_request = ModelRequest {
                model: request.model.clone(),
                system_prompt: request.system_prompt.clone(),
                messages: context_messages,
                tools: visible_tools(&request, &active_tools),
            };

            let stream = {
                let future = self.provider.stream(model_request, cancel.clone());
                tokio::pin!(future);
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        return self.finish(
                            &events,
                            transcript,
                            usage,
                            StopReason::Cancelled,
                            last_response,
                            turn - 1,
                        ).await;
                    }
                    result = &mut future => result.map_err(|error| RuntimeError::Provider(error.to_string()))?,
                }
            };

            let mut text = String::new();
            let mut thinking = String::new();
            let mut accumulator = ToolCallAccumulator::default();
            let mut stop_reason = None;
            let mut interrupted = false;
            let mut commands_open = true;
            let mut stream = stream;

            loop {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        interrupted = true;
                        break;
                    }
                    command = commands.recv(), if commands_open => {
                        match command {
                            Some(RunCommand::Steer(message)) => pending_steering.push(message),
                            Some(RunCommand::Cancel) => {
                                cancel.cancel();
                                interrupted = true;
                                break;
                            }
                            Some(RunCommand::Approval {
                                execution_id,
                                decision,
                            }) => {
                                pending_approvals.insert(execution_id, decision);
                            }
                            None => commands_open = false,
                        }
                    }
                    item = stream.next() => {
                        match item {
                            None => break,
                            Some(Err(error)) => {
                                return Err(RuntimeError::Provider(error.to_string()));
                            }
                            Some(Ok(ModelStreamEvent::TextDelta(delta))) => {
                                text.push_str(&delta);
                                self.emit(
                                    &events,
                                    RunEvent::TextDelta {
                                        turn,
                                        text: delta,
                                    },
                                )
                                .await?;
                            }
                            Some(Ok(ModelStreamEvent::ThinkingDelta(delta))) => {
                                thinking.push_str(&delta);
                                self.emit(
                                    &events,
                                    RunEvent::ThinkingDelta {
                                        turn,
                                        text: delta,
                                    },
                                )
                                .await?;
                            }
                            Some(Ok(ModelStreamEvent::ToolCallDelta(delta))) => {
                                accumulator.push(delta);
                            }
                            Some(Ok(ModelStreamEvent::Usage(current))) => {
                                usage.add(&current);
                                self.emit(&events, RunEvent::Usage { usage }).await?;
                            }
                            Some(Ok(ModelStreamEvent::Finished {
                                stop_reason: reason,
                                usage: current_usage,
                            })) => {
                                if let Some(current) = current_usage {
                                    usage.add(&current);
                                    self.emit(&events, RunEvent::Usage { usage }).await?;
                                }
                                stop_reason = Some(reason);
                            }
                        }
                    }
                }
            }

            if interrupted {
                return self
                    .finish(
                        &events,
                        transcript,
                        usage,
                        StopReason::Cancelled,
                        text,
                        turn,
                    )
                    .await;
            }

            let Some(model_stop_reason) = stop_reason else {
                return Err(RuntimeError::Provider(
                    "model stream ended before a finish event".into(),
                ));
            };

            let mut drafts = accumulator.finish(turn);
            for (index, draft) in drafts.iter_mut().enumerate() {
                if draft.call.id.trim().is_empty() || used_call_ids.contains(&draft.call.id) {
                    let mut candidate = format!("{}:turn-{}-{}", request.run_id, turn, index);
                    let mut suffix = 1;
                    while used_call_ids.contains(&candidate) {
                        suffix += 1;
                        candidate = format!("{}:turn-{}-{}-{}", request.run_id, turn, index, suffix);
                    }
                    draft.call.id = candidate;
                }
                used_call_ids.insert(draft.call.id.clone());
            }
            let tool_calls: Vec<ToolCall> =
                drafts.iter().map(|draft| draft.call.clone()).collect();

            let mut content = Vec::new();
            if !thinking.is_empty() {
                content.push(ContentPart::Thinking {
                    text: thinking.clone(),
                });
            }
            if !text.is_empty() {
                content.push(ContentPart::Text { text: text.clone() });
            }

            let assistant = Message::assistant(content, tool_calls);
            transcript.push(assistant.clone());
            self.sessions
                .append(
                    &request.conversation_id,
                    std::slice::from_ref(&assistant),
                )
                .await
                .map_err(|error| RuntimeError::Session(error.to_string()))?;

            last_response = text.clone();

            if drafts.is_empty() {
                self.emit(
                    &events,
                    RunEvent::TurnFinished {
                        turn,
                        stop_reason: model_stop_reason.clone(),
                    },
                )
                .await?;
                return self
                    .finish(
                        &events,
                        transcript,
                        usage,
                        model_stop_reason,
                        text,
                        turn,
                    )
                    .await;
            }

            if request.generate_only {
                self.emit(
                    &events,
                    RunEvent::TurnFinished {
                        turn,
                        stop_reason: model_stop_reason.clone(),
                    },
                )
                .await?;
                return self
                    .finish(
                        &events,
                        transcript,
                        usage,
                        model_stop_reason,
                        text,
                        turn,
                    )
                    .await;
            }

            self.emit(
                &events,
                RunEvent::TurnFinished {
                    turn,
                    stop_reason: StopReason::ToolCalls,
                },
            )
            .await?;

            let execution_ids: Vec<String> = drafts
                .iter()
                .map(|draft| format!("{}:{}", request.run_id, draft.call.id))
                .collect();

            for draft in &drafts {
                self.emit(
                    &events,
                    RunEvent::ToolCallRequested {
                        call: draft.call.clone(),
                    },
                )
                .await?;
            }

            let mut results: Vec<Option<ToolResult>> = vec![None; drafts.len()];
            let mut reused = vec![false; drafts.len()];
            let mut to_execute: Vec<(usize, ToolCall, ToolContext, ExecutionKind)> = Vec::new();
            let mut cancelled_while_waiting = false;

            for (index, (draft, execution_id)) in
                drafts.iter().zip(execution_ids.iter()).enumerate()
            {
                let mut execution_kind = ExecutionKind::Direct;
                let mut result = if let Some(argument_error) = &draft.argument_error {
                    Some(ToolResult {
                        content: format!("invalid tool arguments: {argument_error}"),
                        is_error: true,
                        execution_id: Some(execution_id.clone()),
                        structured: None,
                        terminate: false,
                    })
                } else if search_is_enabled && draft.call.name == TOOL_SEARCH_NAME {
                    validate_arguments(&tool_search_spec(), &draft.call.arguments).map_or_else(
                        |error| {
                            Some(ToolResult {
                                content: format!("invalid tool arguments: {error}"),
                                is_error: true,
                                execution_id: Some(execution_id.clone()),
                                structured: None,
                                terminate: false,
                            })
                        },
                        |_| {
                            let query = draft
                                .call
                                .arguments
                                .get("query")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or_default();
                            let found = search_tools(&request, query);
                            active_tools
                                .extend(found.iter().map(|tool| tool.name.clone()));
                            Some(ToolResult {
                                content: serde_json::json!({ "tools": found }).to_string(),
                                is_error: false,
                                execution_id: None,
                                structured: Some(serde_json::json!({ "tools": found })),
                                terminate: false,
                            })
                        },
                    )
                } else if request.codemode && draft.call.name == CODEMODE_NAME {
                    match validate_arguments(&codemode_spec(), &draft.call.arguments)
                        .map_err(|error| error.to_string())
                        .and_then(|_| parse_codemode_calls(&draft.call.arguments))
                    {
                        Ok(calls) => {
                            execution_kind = ExecutionKind::Codemode(calls);
                            None
                        }
                        Err(error) => Some(ToolResult {
                            content: format!("invalid codemode arguments: {error}"),
                            is_error: true,
                            execution_id: Some(execution_id.clone()),
                            structured: None,
                            terminate: false,
                        }),
                    }
                } else if !self.tools.can_execute(&draft.call.name) {
                    Some(ToolResult {
                        content: format!("unknown tool: {}", draft.call.name),
                        is_error: true,
                        execution_id: Some(execution_id.clone()),
                        structured: None,
                        terminate: false,
                    })
                } else if let Some(spec) = request
                    .tools
                    .iter()
                    .find(|spec| spec.name == draft.call.name)
                {
                    match validate_arguments(spec, &draft.call.arguments) {
                        Ok(()) => None,
                        Err(error) => Some(ToolResult {
                            content: format!("invalid tool arguments: {error}"),
                            is_error: true,
                            execution_id: Some(execution_id.clone()),
                            structured: None,
                            terminate: false,
                        }),
                    }
                } else {
                    None
                };

                if result.is_none() && self.approval_policy.requires_approval(&draft.call) {
                    self.emit(
                        &events,
                        RunEvent::ToolApprovalRequested {
                            execution_id: execution_id.clone(),
                            call: draft.call.clone(),
                        },
                    )
                    .await?;

                    let Some(decision) = self
                        .wait_for_approval(
                            &mut commands,
                            &cancel,
                            execution_id,
                            &mut pending_approvals,
                            &mut pending_steering,
                        )
                        .await?
                    else {
                        cancelled_while_waiting = true;
                        break;
                    };

                    self.emit(
                        &events,
                        RunEvent::ToolApprovalResolved {
                            execution_id: execution_id.clone(),
                            approved: decision.approved,
                            reason: decision.reason.clone(),
                        },
                    )
                    .await?;

                    if !decision.approved {
                        let reason = decision
                            .reason
                            .unwrap_or_else(|| "no reason provided".to_string());
                        result = Some(ToolResult {
                            content: format!("tool approval denied: {reason}"),
                            is_error: true,
                            execution_id: Some(execution_id.clone()),
                            structured: None,
                            terminate: false,
                        });
                    }
                }

                if let Some(existing) = result {
                    results[index] = Some(existing);
                    continue;
                }

                if let Some(store) = &self.execution_store {
                    match store
                        .begin(execution_id)
                        .await
                        .map_err(|error| RuntimeError::Internal(error.to_string()))?
                    {
                        BeginExecution::Execute => {}
                        BeginExecution::Reuse(mut completed) => {
                            if completed.execution_id.is_none() {
                                completed.execution_id = Some(execution_id.clone());
                            }
                            if matches!(&execution_kind, ExecutionKind::Direct)
                                && let Some(spec) = request
                                    .tools
                                    .iter()
                                    .find(|spec| spec.name == draft.call.name)
                            {
                                completed = validate_tool_output(spec, completed);
                            }
                            reused[index] = true;
                            self.emit(
                                &events,
                                RunEvent::ToolExecutionReused {
                                    call_id: draft.call.id.clone(),
                                    result: completed.clone(),
                                },
                            )
                            .await?;
                            results[index] = Some(completed);
                            continue;
                        }
                        BeginExecution::Uncertain => {
                            results[index] = Some(ToolResult {
                                content: format!(
                                    "tool execution outcome is uncertain for {execution_id}; verify before retrying"
                                ),
                                is_error: true,
                                execution_id: Some(execution_id.clone()),
                                structured: None,
                                terminate: false,
                            });
                            continue;
                        }
                    }
                }

                let context = ToolContext {
                    run_id: request.run_id.clone(),
                    conversation_id: request.conversation_id.clone(),
                    call_id: draft.call.id.clone(),
                    execution_id: execution_id.clone(),
                    cancel: cancel.clone(),
                };
                to_execute.push((index, draft.call.clone(), context, execution_kind));
            }

            if cancelled_while_waiting {
                for (index, draft) in drafts.iter().enumerate() {
                    let result = results[index].clone().unwrap_or_else(|| ToolResult {
                        content: "tool execution cancelled before approval".into(),
                        is_error: true,
                        execution_id: Some(execution_ids[index].clone()),
                        structured: None,
                        terminate: false,
                    });
                    let message = tool_result_message(&draft.call, &result);
                    transcript.push(message.clone());
                    self.sessions
                        .append(
                            &request.conversation_id,
                            std::slice::from_ref(&message),
                        )
                        .await
                        .map_err(|error| RuntimeError::Session(error.to_string()))?;
                }
                return self
                    .finish(
                        &events,
                        transcript,
                        usage,
                        StopReason::Cancelled,
                        last_response,
                        turn,
                    )
                    .await;
            }

            for (_, call, context, _) in &to_execute {
                self.emit(
                    &events,
                    RunEvent::ToolExecutionStarted {
                        call_id: call.id.clone(),
                        execution_id: context.execution_id.clone(),
                        name: call.name.clone(),
                    },
                )
                .await?;
            }

            let tools = self.tools.clone();
            let available_tools = request.tools.clone();
            let executions = to_execute.iter().map(|(_, call, context, kind)| {
                let tools = tools.clone();
                let available_tools = available_tools.clone();
                let call = call.clone();
                let context = context.clone();
                let kind = kind.clone();
                async move {
                    match kind {
                        ExecutionKind::Direct => tools.execute(call, context).await,
                        ExecutionKind::Codemode(calls) => {
                            execute_codemode(tools, available_tools, calls, context).await
                        }
                    }
                }
            });
            let executed_results = {
                let batch = join_all(executions);
                tokio::pin!(batch);
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => None,
                    results = &mut batch => Some(results),
                }
            };

            if let Some(executed_results) = executed_results {
                for ((index, call, context, kind), mut result) in
                    to_execute.into_iter().zip(executed_results)
                {
                    if matches!(kind, ExecutionKind::Direct)
                        && let Some(spec) = request.tools.iter().find(|spec| spec.name == call.name)
                    {
                        result = validate_tool_output(spec, result);
                    }
                    if result.execution_id.is_none() {
                        result.execution_id = Some(context.execution_id.clone());
                    }
                    if let Some(store) = &self.execution_store {
                        store
                            .complete(&context.execution_id, &result)
                            .await
                            .map_err(|error| RuntimeError::Internal(error.to_string()))?;
                    }
                    results[index] = Some(result);
                }
            } else {
                for (index, _, context, _) in to_execute {
                    if let Some(store) = &self.execution_store {
                        store
                            .mark_uncertain(&context.execution_id)
                            .await
                            .map_err(|error| RuntimeError::Internal(error.to_string()))?;
                    }
                    results[index] = Some(ToolResult {
                        content: format!(
                            "tool execution outcome is uncertain for {}; verify before retrying",
                            context.execution_id
                        ),
                        is_error: true,
                        execution_id: Some(context.execution_id),
                        structured: None,
                        terminate: false,
                    });
                }
            }

            if cancel.is_cancelled() {
                for (index, draft) in drafts.iter().enumerate() {
                    let result = results[index].clone().unwrap_or_else(|| ToolResult {
                        content: "tool execution cancelled".into(),
                        is_error: true,
                        execution_id: Some(execution_ids[index].clone()),
                        structured: None,
                        terminate: false,
                    });
                    let message = tool_result_message(&draft.call, &result);
                    transcript.push(message.clone());
                    self.sessions
                        .append(
                            &request.conversation_id,
                            std::slice::from_ref(&message),
                        )
                        .await
                        .map_err(|error| RuntimeError::Session(error.to_string()))?;
                }
                return self
                    .finish(
                        &events,
                        transcript,
                        usage,
                        StopReason::Cancelled,
                        last_response,
                        turn,
                    )
                    .await;
            }

            let mut should_terminate = false;
            for (index, draft) in drafts.iter().enumerate() {
                let result = results[index]
                    .as_ref()
                    .expect("every tool call must have a result");
                if !reused[index] {
                    self.emit(
                        &events,
                        RunEvent::ToolExecutionFinished {
                            call_id: draft.call.id.clone(),
                            result: result.clone(),
                        },
                    )
                    .await?;
                }
                should_terminate |= result.terminate;
                let message = tool_result_message(&draft.call, result);
                transcript.push(message.clone());
                self.sessions
                    .append(
                        &request.conversation_id,
                        std::slice::from_ref(&message),
                    )
                    .await
                    .map_err(|error| RuntimeError::Session(error.to_string()))?;
            }

            if should_terminate {
                return self
                    .finish(
                        &events,
                        transcript,
                        usage,
                        StopReason::EndTurn,
                        last_response,
                        turn,
                    )
                    .await;
            }

            if turn == max_turns {
                return self
                    .finish(
                        &events,
                        transcript,
                        usage,
                        StopReason::MaxTurns,
                        last_response,
                        turn,
                    )
                    .await;
            }

        }

        self.finish(
            &events,
            transcript,
            usage,
            StopReason::MaxTurns,
            last_response,
            max_turns,
        )
        .await
    }

    async fn finish(
        &self,
        events: &mpsc::Sender<RunEvent>,
        history: Vec<Message>,
        usage: Usage,
        stop_reason: StopReason,
        response: String,
        turns: u32,
    ) -> Result<RunOutcome, RuntimeError> {
        self.emit(
            events,
            RunEvent::RunFinished {
                response: response.clone(),
                history: history.clone(),
                usage,
                stop_reason: stop_reason.clone(),
            },
        )
        .await?;

        Ok(RunOutcome {
            response,
            history,
            usage,
            stop_reason,
            turns,
        })
    }

    async fn emit(
        &self,
        events: &mpsc::Sender<RunEvent>,
        event: RunEvent,
    ) -> Result<(), RuntimeError> {
        events
            .send(event)
            .await
            .map_err(|_| RuntimeError::Internal("event receiver dropped".into()))
    }

    async fn lock_conversation(
        &self,
        conversation_id: &str,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self
                .conversation_locks
                .lock()
                .expect("conversation lock mutex poisoned");
            locks
                .entry(conversation_id.to_owned())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        lock.lock_owned().await
    }

    async fn wait_for_approval(
        &self,
        commands: &mut mpsc::UnboundedReceiver<RunCommand>,
        cancel: &CancellationToken,
        execution_id: &str,
        pending_approvals: &mut HashMap<String, ApprovalDecision>,
        pending_steering: &mut Vec<Message>,
    ) -> Result<Option<ApprovalDecision>, RuntimeError> {
        if let Some(timeout) = self.approval_timeout {
            match tokio::time::timeout(
                timeout,
                self.wait_for_approval_inner(
                    commands,
                    cancel,
                    execution_id,
                    pending_approvals,
                    pending_steering,
                ),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => Ok(Some(ApprovalDecision::denied(format!(
                    "approval timed out after {} ms",
                    timeout.as_millis()
                )))),
            }
        } else {
            self.wait_for_approval_inner(
                commands,
                cancel,
                execution_id,
                pending_approvals,
                pending_steering,
            )
            .await
        }
    }

    async fn wait_for_approval_inner(
        &self,
        commands: &mut mpsc::UnboundedReceiver<RunCommand>,
        cancel: &CancellationToken,
        execution_id: &str,
        pending_approvals: &mut HashMap<String, ApprovalDecision>,
        pending_steering: &mut Vec<Message>,
    ) -> Result<Option<ApprovalDecision>, RuntimeError> {
        if let Some(decision) = pending_approvals.remove(execution_id) {
            return Ok(Some(decision));
        }

        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(None),
                command = commands.recv() => {
                    match command {
                        Some(RunCommand::Approval {
                            execution_id: resolved_id,
                            decision,
                        }) => {
                            if resolved_id == execution_id {
                                return Ok(Some(decision));
                            }
                            pending_approvals.insert(resolved_id, decision);
                        }
                        Some(RunCommand::Steer(message)) => pending_steering.push(message),
                        Some(RunCommand::Cancel) => {
                            cancel.cancel();
                            return Ok(None);
                        }
                        None => {
                            return Err(RuntimeError::Internal(
                                "control channel closed while waiting for tool approval".into(),
                            ));
                        }
                    }
                }
            }
        }
    }
}

fn drain_commands(
    commands: &mut mpsc::UnboundedReceiver<RunCommand>,
    pending_steering: &mut Vec<Message>,
    pending_approvals: &mut HashMap<String, ApprovalDecision>,
    cancel: &CancellationToken,
) {
    loop {
        match commands.try_recv() {
            Ok(RunCommand::Steer(message)) => pending_steering.push(message),
            Ok(RunCommand::Cancel) => cancel.cancel(),
            Ok(RunCommand::Approval {
                execution_id,
                decision,
            }) => {
                pending_approvals.insert(execution_id, decision);
            }
            Err(
                tokio::sync::mpsc::error::TryRecvError::Empty
                | tokio::sync::mpsc::error::TryRecvError::Disconnected,
            ) => break,
        }
    }
}

#[derive(Clone)]
enum ExecutionKind {
    Direct,
    Codemode(Vec<CodemodeCall>),
}

fn tool_result_message(call: &ToolCall, result: &ToolResult) -> Message {
    let content = if result.content.is_empty() {
        result
            .structured
            .as_ref()
            .map(serde_json::Value::to_string)
            .unwrap_or_default()
    } else {
        result.content.clone()
    };
    Message::tool(
        call.id.clone(),
        call.name.clone(),
        content,
        result.is_error,
    )
}

fn validate_tool_output(spec: &ToolSpec, mut result: ToolResult) -> ToolResult {
    if result.is_error {
        return result;
    }
    let Some(schema) = spec.output_schema.as_ref() else {
        return result;
    };
    let output = result.structured.clone().or_else(|| {
        serde_json::from_str::<serde_json::Value>(&result.content).ok()
    });
    let error = match output {
        None => Some("expected structured output or JSON content".to_string()),
        Some(output) => validate_output(schema, &output)
            .err()
            .map(|error| error.to_string()),
    };
    if let Some(error) = error {
        result.content = format!("invalid tool output: {error}");
        result.is_error = true;
        result.structured = None;
        result.terminate = false;
    }
    result
}

async fn execute_codemode(
    tools: Arc<ToolRegistry>,
    available_tools: Vec<ToolSpec>,
    calls: Vec<CodemodeCall>,
    context: ToolContext,
) -> ToolResult {
    let mut outputs = Vec::with_capacity(calls.len());

    for (index, call) in calls.into_iter().enumerate() {
        let execution_id = format!("{}:cm:{index}", context.execution_id);
        let tool_call_id = format!("{}:cm:{index}", context.call_id);
        let output = if context.cancel.is_cancelled() {
            serde_json::json!({
                "tool": call.tool,
                "is_error": true,
                "content": "tool execution cancelled",
                "execution_id": execution_id
            })
        } else {
            match available_tools.iter().find(|spec| spec.name == call.tool) {
                None => serde_json::json!({
                    "tool": call.tool,
                    "is_error": true,
                    "content": format!("unknown tool: {}", call.tool),
                    "execution_id": execution_id
                }),
                Some(spec) => match validate_arguments(spec, &call.arguments) {
                    Err(error) => serde_json::json!({
                        "tool": call.tool,
                        "is_error": true,
                        "content": format!("invalid tool arguments: {error}"),
                        "execution_id": execution_id
                    }),
                    Ok(()) => {
                        let result = tools
                            .execute(
                                ToolCall {
                                    id: tool_call_id,
                                    name: call.tool.clone(),
                                    arguments: call.arguments,
                                },
                                ToolContext {
                                    execution_id: execution_id.clone(),
                                    ..context.clone()
                                },
                            )
                            .await;
                        let result = validate_tool_output(spec, result);
                        serde_json::json!({
                            "tool": call.tool,
                            "is_error": result.is_error,
                            "content": result.content,
                            "execution_id": execution_id
                        })
                    }
                },
            }
        };
        outputs.push(output);
    }

    let structured = serde_json::json!({ "results": outputs });
    ToolResult {
        content: structured.to_string(),
        is_error: false,
        execution_id: None,
        structured: Some(structured),
        terminate: false,
    }
}

#[derive(Default)]
struct ToolCallAccumulator {
    slots: BTreeMap<usize, PartialToolCall>,
}

#[derive(Default)]
struct PartialToolCall {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

struct ToolCallDraft {
    call: ToolCall,
    argument_error: Option<String>,
}

impl ToolCallAccumulator {
    fn push(&mut self, delta: ToolCallDelta) {
        let slot = self.slots.entry(delta.index).or_default();
        if let Some(id) = delta.id.filter(|value| !value.trim().is_empty()) {
            slot.id = Some(id);
        }
        if let Some(name) = delta.name.filter(|value| !value.trim().is_empty()) {
            slot.name = Some(name);
        }
        slot.arguments.push_str(&delta.arguments_delta);
    }

    fn finish(self, turn: u32) -> Vec<ToolCallDraft> {
        self.slots
            .into_iter()
            .map(|(index, slot)| {
                let id = slot
                    .id
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| format!("call_{turn}_{index}"));
                let name = slot.name.unwrap_or_default();
                let raw = slot.arguments.trim();

                let (arguments, argument_error) = if raw.is_empty() {
                    (serde_json::json!({}), None)
                } else {
                    match serde_json::from_str(raw) {
                        Ok(value) => (value, None),
                        Err(error) => (
                            serde_json::Value::Null,
                            Some(format!("invalid JSON arguments: {error}")),
                        ),
                    }
                };

                ToolCallDraft {
                    call: ToolCall {
                        id,
                        name,
                        arguments,
                    },
                    argument_error,
                }
            })
            .collect()
    }
}

