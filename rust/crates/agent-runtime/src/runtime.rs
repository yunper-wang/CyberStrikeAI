use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use agent_core::{
    ContentPart, Message, RunEvent, RunRequest, RuntimeError, StopReason, ToolCall,
    ToolContext, ToolResult, Usage,
};
use agent_provider::{
    ModelProvider, ModelRequest, ModelStreamEvent, ToolCallDelta,
};
use agent_session::SessionStore;
use agent_tools::ToolRegistry;
use futures_util::future::join_all;
use futures_util::StreamExt;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::{RunCommand, RunControl, RunHandle, RunOutcome};

#[derive(Clone)]
pub struct AgentRuntime {
    provider: Arc<dyn ModelProvider>,
    tools: Arc<ToolRegistry>,
    sessions: Arc<dyn SessionStore>,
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
            conversation_locks: Arc::new(Mutex::new(HashMap::new())),
        }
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
        let mut last_response = String::new();

        for turn in 1..=max_turns {
            drain_commands(&mut commands, &mut pending_steering, &cancel);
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

            let model_request = ModelRequest {
                model: request.model.clone(),
                system_prompt: request.system_prompt.clone(),
                messages: transcript.clone(),
                tools: request.tools.clone(),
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

            let drafts = accumulator.finish(turn);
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

            for (draft, execution_id) in drafts.iter().zip(execution_ids.iter()) {
                self.emit(
                    &events,
                    RunEvent::ToolCallRequested {
                        call: draft.call.clone(),
                    },
                )
                .await?;
                self.emit(
                    &events,
                    RunEvent::ToolExecutionStarted {
                        call_id: draft.call.id.clone(),
                        execution_id: execution_id.clone(),
                        name: draft.call.name.clone(),
                    },
                )
                .await?;
            }

            let tools = self.tools.clone();
            let mut executions = Vec::with_capacity(drafts.len());
            for (draft, execution_id) in drafts.iter().zip(execution_ids.iter()) {
                let tools = tools.clone();
                let call = draft.call.clone();
                let argument_error = draft.argument_error.clone();
                let context = ToolContext {
                    run_id: request.run_id.clone(),
                    conversation_id: request.conversation_id.clone(),
                    call_id: draft.call.id.clone(),
                    execution_id: execution_id.clone(),
                    cancel: cancel.clone(),
                };
                executions.push(async move {
                    if let Some(error) = argument_error {
                        return ToolResult {
                            content: format!("invalid tool arguments: {error}"),
                            is_error: true,
                            execution_id: Some(context.execution_id.clone()),
                            structured: None,
                            terminate: false,
                        };
                    }
                    let mut result = tools.execute(call, context.clone()).await;
                    if result.execution_id.is_none() {
                        result.execution_id = Some(context.execution_id);
                    }
                    result
                });
            }

            let results = join_all(executions).await;

            for (draft, result) in drafts.iter().zip(results.iter()) {
                self.emit(
                    &events,
                    RunEvent::ToolExecutionFinished {
                        call_id: draft.call.id.clone(),
                        result: result.clone(),
                    },
                )
                .await?;
            }

            if cancel.is_cancelled() {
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
            for (draft, result) in drafts.iter().zip(results.iter()) {
                should_terminate |= result.terminate;
                let message = Message::tool(
                    draft.call.id.clone(),
                    draft.call.name.clone(),
                    result.content.clone(),
                    result.is_error,
                );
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
}

fn drain_commands(
    commands: &mut mpsc::UnboundedReceiver<RunCommand>,
    pending_steering: &mut Vec<Message>,
    cancel: &CancellationToken,
) {
    loop {
        match commands.try_recv() {
            Ok(RunCommand::Steer(message)) => pending_steering.push(message),
            Ok(RunCommand::Cancel) => cancel.cancel(),
            Err(
                tokio::sync::mpsc::error::TryRecvError::Empty
                | tokio::sync::mpsc::error::TryRecvError::Disconnected,
            ) => break,
        }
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

