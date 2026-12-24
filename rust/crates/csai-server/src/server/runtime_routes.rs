use std::time::Duration;

use super::*;

/// SSE keepalive cadence. Without it, long silent phases (model thinking,
/// tool execution) leave the stream idle until the frontend's 90s idle
/// timeout disconnects while the run keeps going in the background.
pub(super) const SSE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);

pub(super) fn heartbeat_event() -> Value {
    json!({
        "type": "heartbeat",
        "message": "",
        "data": {},
    })
}

pub(super) fn sse_heartbeat_frame() -> Vec<u8> {
    sse_frame(&heartbeat_event())
}

/// Map raw run events to the stream-event shape the chat UI consumes, so
/// run-status polling can replay progress after an SSE disconnect.
/// Stateful RunEvent -> stream-event mapper. Tool results only carry a
/// call id in `RunEvent`, so the mapper remembers call id -> tool name
/// from `tool_call`/`tool_execution_started` events; without it live
/// `tool_result` events reached the UI with no `toolName`.
#[derive(Default)]
pub(super) struct StreamEventMapper {
    accumulated: String,
    tool_names: std::collections::HashMap<String, String>,
}

impl StreamEventMapper {
    pub(super) fn map(&mut self, event: &agent_core::RunEvent) -> Value {
        run_event_to_stream_event_mapped(event, &mut self.accumulated, &mut self.tool_names)
    }
}

pub(super) fn stream_events_from_history(history: &[agent_core::RunEvent]) -> Vec<Value> {
    let mut mapper = StreamEventMapper::default();
    history.iter().map(|event| mapper.map(event)).collect()
}

/// Same mapping for persisted raw events (JSON values from the database).
pub(super) fn stream_events_from_persisted(events: &[Value]) -> Vec<Value> {
    let mut mapper = StreamEventMapper::default();
    events
        .iter()
        .filter_map(|value| {
            serde_json::from_value::<agent_core::RunEvent>(value.clone())
                .ok()
                .map(|event| mapper.map(&event))
        })
        .collect()
}

pub(super) async fn runtime_run_status(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(run_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let Some(entry) = state.runtime.run(&run_id) else {
        let record = state
            .db
            .get_agent_run(&run_id)
            .await?
            .ok_or_else(|| ApiError::NotFound("run not found".into()))?;
        ensure_conversation_access(&state, &authenticated.0, &record.conversation_id).await?;
        let events = state.db.list_agent_run_events(&run_id).await?;
        return Ok(Json(persisted_run_response(&record, events)));
    };
    ensure_conversation_access(&state, &authenticated.0, entry.conversation_id()).await?;
    let events = entry.history();
    let mut response = json!({
        "runId": run_id,
        "conversationId": entry.conversation_id(),
        "status": "running",
        "streamEvents": stream_events_from_history(&events),
        "events": events,
    });
    if let Some(completion) = entry.completion() {
        match completion {
            RunCompletion::Completed(completed) => {
                // A cancelled run finishes with a (partial) response but
                // must not report status=completed.
                response["status"] = json!(if completed.stop_reason
                    == agent_core::StopReason::Cancelled
                {
                    "cancelled"
                } else {
                    "completed"
                });
                response["response"] = json!(&*completed);
            }
            RunCompletion::Failed(error) => {
                response["status"] = json!("failed");
                response["error"] = json!(error);
            }
            RunCompletion::TimedOut => {
                response["status"] = json!("timeout");
            }
        }
    }
    Ok(Json(response))
}

pub(super) fn persisted_run_response(record: &AgentRunRecord, events: Vec<Value>) -> Value {
    let mut response = json!({
        "runId": record.run_id,
        "conversationId": record.conversation_id,
        "status": record.status,
        "streamEvents": stream_events_from_persisted(&events),
        "events": events,
    });
    match record.status.as_str() {
        "completed" | "cancelled" => {
            if let Some(completed) = record.result.get("response") {
                response["response"] = completed.clone();
            }
        }
        "failed" | "timeout" | "interrupted" => {
            let error = record
                .result
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("run did not complete");
            response["error"] = json!(error);
        }
        _ => {}
    }
    response
}

pub(super) fn persisted_terminal_event(record: &AgentRunRecord) -> Value {
    match record.status.as_str() {
        "completed" => json!({
            "type": "completed",
            "run_id": record.run_id,
            "response": record.result.get("response").cloned().unwrap_or(Value::Null),
        }),
        "cancelled" => json!({
            "type": "cancelled",
            "run_id": record.run_id,
            "response": record.result.get("response").cloned().unwrap_or(Value::Null),
        }),
        "timeout" => json!({
            "type": "timed_out",
            "run_id": record.run_id,
        }),
        "failed" | "interrupted" => json!({
            "type": "failed",
            "run_id": record.run_id,
            "error": record
                .result
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("run did not complete"),
        }),
        _ => json!({
            "type": "failed",
            "run_id": record.run_id,
            "error": "run is not active in this server",
        }),
    }
}

pub(super) async fn set_conversation_pinned(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<SetPinnedRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:write")?;
    ensure_conversation_access(&state, &authenticated.0, &id).await?;
    if !state.db.set_pinned(&id, payload.pinned).await? {
        return Err(ApiError::NotFound("conversation not found".into()));
    }
    Ok(Json(json!({ "message": "更新成功" })))
}

pub(super) async fn set_conversation_project(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<SetProjectRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:write")?;
    ensure_conversation_access(&state, &authenticated.0, &id).await?;
    let project_id = payload.project_id.trim();
    ensure_project_access(&state, &authenticated.0, project_id).await?;
    if !state.db.set_project(&id, project_id).await? {
        return Err(ApiError::NotFound("conversation not found".into()));
    }
    Ok(Json(json!({ "success": true, "projectId": project_id })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RuntimeEvidenceQuery {
    mission_id: Option<String>,
    run_id: Option<String>,
    conversation_id: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RuntimeMissionQuery {
    limit: Option<usize>,
}

pub(super) async fn runtime_missions(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<RuntimeMissionQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "agent:execute")?;
    let missions = state
        .runtime
        .list_missions(&authenticated.0.user.id, query.limit.unwrap_or(100))
        .await?;
    Ok(Json(json!({
        "count": missions.len(),
        "missions": missions,
    })))
}

pub(super) async fn runtime_mission_run(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<MissionRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "agent:execute")?;
    let result = state
        .runtime
        .run_mission(&authenticated.0.user.id, payload)
        .await?;
    Ok(Json(json!({ "mission": result })))
}

pub(super) async fn runtime_mission_status(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(mission_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "agent:execute")?;
    let checkpoint = state
        .runtime
        .mission_status(&authenticated.0.user.id, &mission_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("mission not found".into()))?;
    Ok(Json(json!({ "mission": checkpoint })))
}

pub(super) async fn runtime_evidence_list(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<RuntimeEvidenceQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let mission_id = query
        .mission_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let run_id = query
        .run_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let conversation_id = query
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if mission_id.is_some() && (run_id.is_some() || conversation_id.is_some()) {
        return Err(ApiError::BadRequest(
            "missionId cannot be combined with runId or conversationId".into(),
        ));
    }
    if let Some(mission_id) = mission_id {
        let evidence = state
            .runtime
            .evidence_for_mission(
                &authenticated.0.user.id,
                mission_id,
                query.limit.unwrap_or(100),
            )
            .await?
            .ok_or_else(|| ApiError::NotFound("mission not found".into()))?;
        return Ok(Json(json!({
            "missionId": mission_id,
            "count": evidence.len(),
            "evidence": evidence,
        })));
    }
    if run_id.is_none() && conversation_id.is_none() {
        return Err(ApiError::BadRequest(
            "missionId, runId, or conversationId is required".into(),
        ));
    }
    let access_conversation_id = if let Some(conversation_id) = conversation_id {
        conversation_id.to_owned()
    } else if let Some(run_id) = run_id {
        let record = state
            .db
            .get_agent_run(run_id)
            .await?
            .ok_or_else(|| ApiError::NotFound("run not found".into()))?;
        record.conversation_id
    } else {
        unreachable!("validated above");
    };
    ensure_conversation_access(&state, &authenticated.0, &access_conversation_id).await?;
    let evidence = state
        .runtime
        .evidence(run_id, conversation_id, query.limit.unwrap_or(100))
        .await?;
    Ok(Json(json!({
        "runId": run_id,
        "conversationId": conversation_id.unwrap_or(&access_conversation_id),
        "count": evidence.len(),
        "evidence": evidence,
    })))
}

pub(super) async fn prepare_runtime_chat_request(
    state: &AppState,
    authenticated: &Authenticated,
    payload: &mut ChatRequest,
) -> Result<(), ApiError> {
    if payload.hitl.is_some() || payload.require_human_approval.is_some() {
        require(&authenticated.0, "hitl:write")?;
    }
    for attachment in &mut payload.attachments {
        attachment.server_path = crate::chat_uploads::authorize_chat_attachment(
            state,
            authenticated,
            &attachment.server_path,
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn runtime_chat(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(mut payload): Json<ChatRequest>,
) -> Result<Json<ChatResponse>, ApiError> {
    require(&authenticated.0, "agent:execute")?;
    require(&authenticated.0, "chat:write")?;
    if let Some(conversation_id) = payload.conversation_id.as_deref()
        && !conversation_id.is_empty()
    {
        ensure_conversation_access(&state, &authenticated.0, conversation_id).await?;
    }
    prepare_runtime_chat_request(&state, &authenticated, &mut payload).await?;
    let response = state
        .runtime
        .chat(&authenticated.0.user.id, payload)
        .await?;
    Ok(Json(response))
}

pub(super) fn sse_frame(value: &Value) -> Vec<u8> {
    let payload = serde_json::to_string(value)
        .unwrap_or_else(|_| r#"{"type":"error","message":"failed to encode stream event"}"#.into());
    format!("data: {payload}\n\n").into_bytes()
}

#[cfg(test)]
#[cfg(test)]
pub(super) fn run_event_to_stream_event(
    event: &agent_core::RunEvent,
    accumulated: &mut String,
) -> Value {
    run_event_to_stream_event_mapped(event, accumulated, &mut std::collections::HashMap::new())
}

fn run_event_to_stream_event_mapped(
    event: &agent_core::RunEvent,
    accumulated: &mut String,
    tool_names: &mut std::collections::HashMap<String, String>,
) -> Value {
    match event {
        agent_core::RunEvent::RunStarted { run_id } => json!({
            "type": "progress",
            "message": "任务已开始，正在思考…",
            "data": {"runId": run_id, "stage": "run_started"},
        }),
        agent_core::RunEvent::TurnStarted { turn } => json!({
            "type": "progress",
            "message": if *turn <= 1 {
                "正在思考…".to_owned()
            } else {
                format!("第 {turn} 轮：正在思考…")
            },
            "data": {"turn": turn, "stage": "turn_started"},
        }),
        agent_core::RunEvent::ToolCallDeltaStarted { turn, name } => json!({
            "type": "progress",
            "message": match name {
                Some(name) => format!("正在生成工具调用 {name}…"),
                None => "正在生成工具调用…".to_owned(),
            },
            "data": {"turn": turn, "toolName": name, "stage": "tool_call_delta"},
        }),
        agent_core::RunEvent::SegmentWrapupStart { max_turns } => json!({
            "type": "progress",
            "message": "正在收尾汇总…",
            "data": {"maxTurns": max_turns, "stage": "segment_wrapup"},
        }),
        agent_core::RunEvent::TurnFinished { turn, .. } => json!({
            "type": "progress",
            "message": "本轮执行完成，整理结果…",
            "data": {"turn": turn, "stage": "turn_finished"},
        }),
        agent_core::RunEvent::RunFinished { stop_reason, .. } => json!({
            "type": "progress",
            "message": "正在整理回复…",
            "data": {"stopReason": stop_reason, "stage": "run_finished"},
        }),
        agent_core::RunEvent::TextDelta { text, .. } => {
            accumulated.push_str(text);
            json!({
                "type": "response_delta",
                "message": text,
                "data": {"accumulated": accumulated},
            })
        }
        agent_core::RunEvent::ThinkingDelta { text, .. } => json!({
            "type": "thinking_stream_delta",
            "message": text,
            "data": {"text": text},
        }),
        agent_core::RunEvent::ToolCallRequested { call } => {
            tool_names.insert(call.id.clone(), call.name.clone());
            json!({
            "type": "tool_call",
            "message": format!("calling {}", call.name),
            "data": {
                "toolName": call.name,
                "arguments": call.arguments,
                "toolCallId": call.id,
            }})
        }
        agent_core::RunEvent::ToolApprovalRequested { execution_id, call } => {
            tool_names.insert(call.id.clone(), call.name.clone());
            json!({
            "type": "hitl_interrupt",
            "message": format!("approval required for {}", call.name),
            "data": {
                "executionId": execution_id,
                "toolName": call.name,
                "arguments": call.arguments,
                "toolCallId": call.id,
            }})
        }
        agent_core::RunEvent::ToolApprovalResolved {
            execution_id,
            approved,
            reason,
        } => json!({
            "type": if *approved { "hitl_resumed" } else { "hitl_rejected" },
            "message": reason.clone().unwrap_or_default(),
            "data": {"executionId": execution_id, "approved": approved},
        }),
        agent_core::RunEvent::ToolExecutionStarted {
            call_id,
            execution_id,
            name,
        } => {
            tool_names.insert(call_id.clone(), name.clone());
            json!({
            "type": "progress",
            "message": format!("executing {name}"),
            "data": {
                "toolName": name,
                "toolCallId": call_id,
                "executionId": execution_id,
            }})
        }
        agent_core::RunEvent::ToolProgress {
            call_id,
            execution_id,
            tool_name,
            message,
        } => json!({
            "type": "progress",
            "message": message,
            "data": {
                "toolName": tool_name,
                "toolCallId": call_id,
                "executionId": execution_id,
                "progress": true,
            },
        }),
        agent_core::RunEvent::ToolExecutionReused { call_id, result } => json!({
            "type": "tool_result",
            "message": result.content,
            "data": {
                "toolName": tool_names.get(call_id).cloned().unwrap_or_default(),
                "toolCallId": call_id,
                "isError": result.is_error,
                "reused": true,
            },
        }),
        agent_core::RunEvent::ToolExecutionFinished { call_id, result } => json!({
            "type": "tool_result",
            "message": result.content,
            "data": {
                "toolName": tool_names.get(call_id).cloned().unwrap_or_default(),
                "toolCallId": call_id,
                "isError": result.is_error,
                "reused": false,
            },
        }),
        agent_core::RunEvent::ModelRetry {
            attempt,
            max_attempts,
            delay_ms,
            error,
        } => json!({
            "type": "progress",
            "message": format!("model retry {attempt}/{max_attempts}"),
            "data": {
                "attempt": attempt,
                "maxAttempts": max_attempts,
                "delayMs": delay_ms,
                "error": error,
            },
        }),
        agent_core::RunEvent::ModelFailover {
            from_model,
            to_model,
            reason,
            ..
        } => json!({
            "type": "progress",
            "message": format!("switching model from {from_model} to {to_model}"),
            "data": {
                "fromModel": from_model,
                "toModel": to_model,
                "reason": reason,
            },
        }),
        agent_core::RunEvent::ContextCompacted {
            original_messages,
            compacted_messages,
            ..
        } => json!({
            "type": "progress",
            "message": "context compacted",
            "data": {
                "originalMessages": original_messages,
                "compactedMessages": compacted_messages,
            },
        }),
        agent_core::RunEvent::StepBudgetWarning { remaining_turns } => json!({
            "type": "progress",
            "message": if *remaining_turns == 0 {
                "step budget exhausted; requesting final answer".to_owned()
            } else {
                format!("{remaining_turns} tool iteration(s) remaining")
            },
            "data": {"remainingTurns": remaining_turns},
        }),
        agent_core::RunEvent::EvidenceRecorded {
            evidence_id,
            execution_id,
            tool_name,
            is_error,
        } => json!({
            "type": "progress",
            "message": format!("evidence recorded for {tool_name}"),
            "data": {
                "evidenceId": evidence_id,
                "executionId": execution_id,
                "toolName": tool_name,
                "isError": is_error,
            },
        }),
        agent_core::RunEvent::Usage { usage } => json!({
            "type": "usage",
            "message": "",
            "data": usage,
        }),
        agent_core::RunEvent::RunFailed { error } => json!({
            "type": "progress",
            "message": error,
            "data": {"error": error},
        }),
    }
}

pub(super) async fn runtime_stream(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(mut payload): Json<ChatRequest>,
) -> Result<Response, ApiError> {
    require(&authenticated.0, "agent:execute")?;
    require(&authenticated.0, "chat:write")?;
    if let Some(conversation_id) = payload.conversation_id.as_deref()
        && !conversation_id.is_empty()
    {
        ensure_conversation_access(&state, &authenticated.0, conversation_id).await?;
    }
    prepare_runtime_chat_request(&state, &authenticated, &mut payload).await?;
    let started = state
        .runtime
        .start_chat(&authenticated.0.user.id, payload)
        .await?;
    let run_id = started.run_id.clone();
    let conversation_id = started.conversation_id.clone();
    let entry = started.entry;
    let mut revision_receiver = entry.revision_receiver();
    let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Vec<u8>, Infallible>>(128);
    tokio::spawn(async move {
        let _ = sender
            .send(Ok(sse_frame(&json!({
                "type": "conversation",
                "message": "",
                "data": {
                    "conversationId": conversation_id,
                    "runId": run_id,
                },
            }))))
            .await;
        let mut sent = 0usize;
        let mut mapper = StreamEventMapper::default();
        loop {
            revision_receiver.borrow_and_update();
            let (history, total) = entry.history_from(sent);
            for event in &history {
                let stream_event = mapper.map(event);
                if sender.send(Ok(sse_frame(&stream_event))).await.is_err() {
                    return;
                }
            }
            sent = total;
            if let Some(completion) = entry.completion() {
                match completion {
                    RunCompletion::Completed(response) => {
                        let cancelled = response.stop_reason == agent_core::StopReason::Cancelled;
                        let response_event = json!({
                            "type": "response",
                            "message": response.assistant_message.content,
                            "data": {
                                "conversationId": response.conversation_id,
                                "runId": response.run_id,
                                "messageId": response.assistant_message.id,
                                "finalized": true,
                                "stopReason": response.stop_reason,
                                "usage": response.usage,
                                "response": response,
                            },
                        });
                        let _ = sender.send(Ok(sse_frame(&response_event))).await;
                        if cancelled {
                            let cancelled_event = json!({
                                "type": "cancelled",
                                "message": "已停止生成",
                                "data": {
                                    "conversationId": response.conversation_id,
                                    "runId": response.run_id,
                                    "messageId": response.assistant_message.id,
                                    "content": response.assistant_message.content,
                                    "status": "cancelled",
                                },
                            });
                            let _ = sender.send(Ok(sse_frame(&cancelled_event))).await;
                        }
                        let done = json!({
                            "type": "done",
                            "message": "",
                            "data": {
                                "conversationId": response.conversation_id,
                                "runId": response.run_id,
                                "status": if cancelled { "cancelled" } else { "completed" },
                            },
                        });
                        let _ = sender.send(Ok(sse_frame(&done))).await;
                    }
                    RunCompletion::Failed(error) => {
                        let error_event = json!({
                            "type": "error",
                            "message": error,
                            "data": {
                                "conversationId": conversation_id,
                                "runId": run_id,
                            },
                        });
                        let _ = sender.send(Ok(sse_frame(&error_event))).await;
                        let done = json!({
                            "type": "done",
                            "message": "",
                            "data": {
                                "conversationId": conversation_id,
                                "runId": run_id,
                                "status": "failed",
                            },
                        });
                        let _ = sender.send(Ok(sse_frame(&done))).await;
                    }
                    RunCompletion::TimedOut => {
                        let error_event = json!({
                            "type": "timeout",
                            "message": "runtime timed out",
                            "data": {
                                "conversationId": conversation_id,
                                "runId": run_id,
                            },
                        });
                        let _ = sender.send(Ok(sse_frame(&error_event))).await;
                        let done = json!({
                            "type": "done",
                            "message": "",
                            "data": {
                                "conversationId": conversation_id,
                                "runId": run_id,
                                "status": "timeout",
                            },
                        });
                        let _ = sender.send(Ok(sse_frame(&done))).await;
                    }
                }
                return;
            }
            if sender.is_closed() {
                return;
            }
            // Wait for the next event, but emit a heartbeat frame every
            // SSE_HEARTBEAT_INTERVAL so silent phases neither look frozen
            // nor trip the frontend idle timeout / proxy timeouts.
            let mut heartbeat = tokio::time::interval(SSE_HEARTBEAT_INTERVAL);
            heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            heartbeat.tick().await; // consume the immediate first tick
            loop {
                tokio::select! {
                    changed = revision_receiver.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        break;
                    }
                    _ = heartbeat.tick() => {
                        if sender.send(Ok(sse_heartbeat_frame())).await.is_err() {
                            return;
                        }
                    }
                }
            }
        }
    });
    let stream = ReceiverStream::new(receiver);
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header("cache-control", "no-cache")
        .header("connection", "keep-alive")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(stream))
        .map_err(|error| ApiError::Internal(error.to_string()))
}

pub(super) async fn runtime_tools(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    Ok(Json(json!({
        "tools": state.runtime.all_tool_specs().await,
    })))
}

pub(super) async fn start_runtime_run(
    State(state): State<AppState>,
    authenticated: Authenticated,
    headers: HeaderMap,
    Json(mut payload): Json<ChatRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require(&authenticated.0, "agent:execute")?;
    require(&authenticated.0, "chat:write")?;
    // Required by the async conversation API contract (docs and the Go
    // implementation both reject a missing key): without it a retried
    // submission cannot be recognized as a replay.
    let idempotency_key = headers
        .get("idempotency-key")
        .map(|value| {
            value
                .to_str()
                .map(|value| value.trim().to_owned())
                .map_err(|_| ApiError::BadRequest("Idempotency-Key must be valid UTF-8".into()))
        })
        .transpose()?
        .filter(|key| !key.is_empty() && key.len() <= 200)
        .ok_or_else(|| ApiError::BadRequest("Idempotency-Key must contain 1-200 bytes".into()))?;
    if let Some(conversation_id) = payload.conversation_id.as_deref()
        && !conversation_id.is_empty()
    {
        ensure_conversation_access(&state, &authenticated.0, conversation_id).await?;
    }
    prepare_runtime_chat_request(&state, &authenticated, &mut payload).await?;
    match state
        .runtime
        .start_chat_idempotent(
            &authenticated.0.user.id,
            payload,
            Some(idempotency_key.as_str()),
        )
        .await?
    {
        StartChatOutcome::Started(started) => Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "runId": started.run_id,
                "conversationId": started.conversation_id,
                "userMessage": started.user_message,
                "status": "running",
                "statusUrl": format!("/api/agent/runs/{}", started.run_id),
            })),
        )),
        StartChatOutcome::Existing(record) => Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "runId": record.run_id,
                "conversationId": record.conversation_id,
                "assistantMessageId": record.assistant_message_id,
                "status": record.status,
                "statusUrl": format!("/api/agent/runs/{}", record.run_id),
            })),
        )),
    }
}

pub(super) async fn runtime_run_events(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(run_id): Path<String>,
) -> Result<Response, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let Some(entry) = state.runtime.run(&run_id) else {
        let record = state
            .db
            .get_agent_run(&run_id)
            .await?
            .ok_or_else(|| ApiError::NotFound("run not found".into()))?;
        ensure_conversation_access(&state, &authenticated.0, &record.conversation_id).await?;
        let events = state.db.list_agent_run_events(&run_id).await?;
        let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Vec<u8>, Infallible>>(128);
        tokio::spawn(async move {
            for event in events {
                let line = json!({
                    "type": "event",
                    "run_id": run_id,
                    "event": event,
                });
                if sender
                    .send(Ok(format!("{line}\n").into_bytes()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            let terminal = persisted_terminal_event(&record);
            let _ = sender.send(Ok(format!("{terminal}\n").into_bytes())).await;
        });
        let stream = ReceiverStream::new(receiver);
        return Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/x-ndjson")
            .header("cache-control", "no-cache")
            .body(Body::from_stream(stream))
            .map_err(|error| ApiError::Internal(error.to_string()));
    };
    ensure_conversation_access(&state, &authenticated.0, entry.conversation_id()).await?;
    let mut revision_receiver = entry.revision_receiver();
    let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Vec<u8>, Infallible>>(128);
    tokio::spawn(async move {
        let mut sent = 0usize;
        loop {
            revision_receiver.borrow_and_update();
            let (history, total) = entry.history_from(sent);
            for event in &history {
                let Ok(line) = serde_json::to_string(&json!({
                    "type": "event",
                    "run_id": run_id,
                    "event": event,
                })) else {
                    continue;
                };
                if sender
                    .send(Ok(format!("{line}\n").into_bytes()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            sent = total;
            if let Some(completion) = entry.completion() {
                let terminal = match completion {
                    RunCompletion::Completed(response) => json!({
                        "type": if response.stop_reason
                            == agent_core::StopReason::Cancelled
                        {
                            "cancelled"
                        } else {
                            "completed"
                        },
                        "run_id": run_id,
                        "response": response,
                    }),
                    RunCompletion::Failed(error) => json!({
                        "type": "failed",
                        "run_id": run_id,
                        "error": error,
                    }),
                    RunCompletion::TimedOut => json!({
                        "type": "timed_out",
                        "run_id": run_id,
                    }),
                };
                let _ = sender.send(Ok(format!("{terminal}\n").into_bytes())).await;
                return;
            }
            if sender.is_closed() {
                return;
            }
            let mut heartbeat = tokio::time::interval(SSE_HEARTBEAT_INTERVAL);
            heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            heartbeat.tick().await; // consume the immediate first tick
            loop {
                tokio::select! {
                    changed = revision_receiver.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        break;
                    }
                    _ = heartbeat.tick() => {
                        let line = json!({"type": "heartbeat", "run_id": run_id});
                        if sender
                            .send(Ok(format!("{line}\n").into_bytes()))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            }
        }
    });
    let stream = ReceiverStream::new(receiver);
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "application/x-ndjson")
        .header("cache-control", "no-cache")
        .body(Body::from_stream(stream))
        .map_err(|error| ApiError::Internal(error.to_string()))
}

pub(super) async fn runtime_run_control(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(run_id): Path<String>,
    Json(payload): Json<RunControlRequest>,
) -> Result<StatusCode, ApiError> {
    require(&authenticated.0, "agent:execute")?;
    let Some(entry) = state.runtime.run(&run_id) else {
        if let Some(record) = state.db.get_agent_run(&run_id).await? {
            ensure_conversation_access(&state, &authenticated.0, &record.conversation_id).await?;
            return Err(ApiError::Conflict("run is no longer active".into()));
        }
        return Err(ApiError::NotFound("run not found".into()));
    };
    ensure_conversation_access(&state, &authenticated.0, entry.conversation_id()).await?;
    let accepted = match payload.action.as_str() {
        "cancel" => entry.cancel(),
        "steer" => {
            let text = payload.text.unwrap_or_default();
            if text.trim().is_empty() {
                return Err(ApiError::BadRequest("steer requires text".into()));
            }
            entry.steer(text)
        }
        "approve" => {
            let execution_id = valid_execution_id(payload.execution_id)?;
            entry.approve(execution_id)
        }
        "deny" => {
            let execution_id = valid_execution_id(payload.execution_id)?;
            entry.deny(
                execution_id,
                payload
                    .reason
                    .filter(|reason| !reason.trim().is_empty())
                    .unwrap_or_else(|| "denied".into()),
            )
        }
        action => {
            return Err(ApiError::BadRequest(format!(
                "unsupported control action: {action}"
            )));
        }
    };
    if accepted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::Conflict(
            "run is no longer accepting control".into(),
        ))
    }
}

pub(super) fn valid_execution_id(execution_id: Option<String>) -> Result<String, ApiError> {
    execution_id
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ApiError::BadRequest("executionId is required".into()))
}

pub(super) async fn ensure_conversation_access(
    state: &AppState,
    session: &Session,
    id: &str,
) -> Result<(), ApiError> {
    crate::access::ensure_conversation_access(
        state,
        session,
        id,
        None,
        crate::access::MissingResource::Reject,
    )
    .await
}

pub(super) async fn ensure_project_access(
    state: &AppState,
    session: &Session,
    project_id: &str,
) -> Result<(), ApiError> {
    crate::access::ensure_project_access(
        state,
        session,
        project_id,
        None,
        crate::access::MissingResource::RejectIfPresent,
    )
    .await
}

pub(super) fn require(session: &Session, permission: &str) -> Result<(), ApiError> {
    ensure_permission(session, permission)
}

#[cfg(test)]
mod progress_stream_tests {
    use super::*;

    #[test]
    fn heartbeat_frame_matches_frontend_shape() {
        let frame = String::from_utf8(sse_heartbeat_frame()).unwrap();
        assert!(frame.starts_with("data: "), "{frame}");
        assert!(frame.ends_with("\n\n"), "{frame}");
        let payload: Value =
            serde_json::from_str(frame.trim_start_matches("data: ").trim()).unwrap();
        assert_eq!(payload["type"], "heartbeat");
        assert_eq!(SSE_HEARTBEAT_INTERVAL, Duration::from_secs(10));
    }

    #[test]
    fn stage_events_have_progress_copy() {
        let mut accumulated = String::new();
        let started = run_event_to_stream_event(
            &agent_core::RunEvent::RunStarted {
                run_id: "run-1".into(),
            },
            &mut accumulated,
        );
        assert_eq!(started["type"], "progress");
        assert!(started["message"].as_str().unwrap().contains("正在思考"));
        assert_eq!(started["data"]["stage"], "run_started");

        let turn = run_event_to_stream_event(
            &agent_core::RunEvent::TurnStarted { turn: 3 },
            &mut accumulated,
        );
        assert_eq!(turn["message"], "第 3 轮：正在思考…");
        assert_eq!(turn["data"]["turn"], 3);

        let delta = run_event_to_stream_event(
            &agent_core::RunEvent::ToolCallDeltaStarted {
                turn: 3,
                name: Some("execute".into()),
            },
            &mut accumulated,
        );
        assert_eq!(delta["message"], "正在生成工具调用 execute…");
        assert_eq!(delta["data"]["stage"], "tool_call_delta");
    }

    #[test]
    fn stream_events_replay_from_history_and_persisted() {
        let history = vec![
            agent_core::RunEvent::TurnStarted { turn: 1 },
            agent_core::RunEvent::TextDelta {
                turn: 1,
                text: "hi".into(),
            },
            agent_core::RunEvent::ToolProgress {
                call_id: "call-1".into(),
                execution_id: "exec-1".into(),
                tool_name: "execute".into(),
                message: "executing execute，已用 15s".into(),
            },
        ];
        let mapped = stream_events_from_history(&history);
        assert_eq!(mapped.len(), 3);
        assert_eq!(mapped[1]["type"], "response_delta");
        assert_eq!(mapped[1]["data"]["accumulated"], "hi");
        assert_eq!(mapped[2]["message"], "executing execute，已用 15s");

        let persisted: Vec<Value> = history
            .iter()
            .map(|event| serde_json::to_value(event).unwrap())
            .collect();
        let remapped = stream_events_from_persisted(&persisted);
        assert_eq!(remapped, mapped);
    }
}

#[cfg(test)]
mod cancelled_terminal_tests {
    use super::*;

    #[test]
    fn tool_result_carries_tool_name_from_call() {
        let history = vec![
            agent_core::RunEvent::ToolCallRequested {
                call: agent_core::ToolCall {
                    id: "call-1".into(),
                    name: "echo".into(),
                    arguments: json!({}),
                    provider_id: None,
                },
            },
            agent_core::RunEvent::ToolExecutionFinished {
                call_id: "call-1".into(),
                result: agent_core::ToolResult::ok("hi"),
            },
        ];
        let mapped = stream_events_from_history(&history);
        assert_eq!(mapped[1]["type"], "tool_result");
        assert_eq!(mapped[1]["data"]["toolName"], "echo");
        assert_eq!(mapped[1]["data"]["toolCallId"], "call-1");
    }

    #[test]
    fn persisted_cancelled_run_reports_cancelled_not_completed() {
        let record = AgentRunRecord {
            run_id: "run-1".into(),
            user_id: "u1".into(),
            idempotency_key: String::new(),
            fingerprint: String::new(),
            conversation_id: "conv-1".into(),
            assistant_message_id: "msg-1".into(),
            status: "cancelled".into(),
            result: json!({ "response": { "assistant_message": { "content": "partial" } } }),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let terminal = persisted_terminal_event(&record);
        assert_eq!(terminal["type"], "cancelled");
        let response = persisted_run_response(&record, Vec::new());
        assert_eq!(response["status"], "cancelled");
        assert!(response.get("response").is_some());
    }
}
