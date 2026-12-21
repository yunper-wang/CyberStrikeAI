use super::*;

pub(super) fn parse_cron_expression(expression: &str) -> Result<CronSchedule, ApiError> {
    CronSchedule::parse(expression)
        .map_err(|error| ApiError::BadRequest(format!("invalid cron expression: {error}")))
}

pub(super) fn format_schedule_time(time: chrono::DateTime<Utc>) -> String {
    time.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}

pub(super) fn compute_next_run_at(expression: &str) -> Result<String, ApiError> {
    let schedule = parse_cron_expression(expression)?;
    let next = schedule
        .next_after(Utc::now())
        .map_err(|error| ApiError::BadRequest(format!("invalid cron expression: {error}")))?;
    Ok(format_schedule_time(next))
}

pub(super) fn parse_stored_schedule_time(value: &str) -> Option<chrono::DateTime<Utc>> {
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(value) {
        return Some(parsed.with_timezone(&Utc));
    }
    chrono::NaiveDateTime::parse_from_str(value.trim(), "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|naive| naive.and_utc())
}

pub fn start_batch_scheduler(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(20));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            run_batch_scheduler_tick(&state).await;
        }
    });
}

pub async fn run_batch_scheduler_tick(state: &AppState) {
    let Ok(queues) = state.db.cron_scheduled_batch_queues().await else {
        return;
    };
    let now = Utc::now();
    for queue in queues {
        let expression = queue.cron_expr.trim();
        if expression.is_empty() {
            let _ = state
                .db
                .set_batch_queue_schedule_error(&queue.id, "cron expression is empty")
                .await;
            continue;
        }
        let Some(next) = queue
            .next_run_at
            .as_deref()
            .and_then(parse_stored_schedule_time)
        else {
            match compute_next_run_at(expression) {
                Ok(value) => {
                    let _ = state
                        .db
                        .refresh_batch_queue_next_run(&queue.id, &value)
                        .await;
                }
                Err(error) => {
                    let _ = state
                        .db
                        .set_batch_queue_schedule_error(&queue.id, &error.to_string())
                        .await;
                }
            }
            continue;
        };
        if next > now {
            continue;
        }
        let next_run_at = match compute_next_run_at(expression) {
            Ok(value) => value,
            Err(error) => {
                let _ = state
                    .db
                    .set_batch_queue_schedule_error(&queue.id, &error.to_string())
                    .await;
                continue;
            }
        };
        match state
            .db
            .claim_scheduled_batch_queue_run(&queue.id, &next_run_at)
            .await
        {
            Ok(Some(owner)) => spawn_batch_queue_worker(state.clone(), queue.id.clone(), owner),
            Ok(None) => {
                if let Ok(Some(latest)) = state.db.get_batch_queue(&queue.id).await
                    && latest.schedule_mode == "cron"
                    && latest.schedule_enabled
                    && !matches!(latest.status.as_str(), "running" | "paused" | "cancelled")
                {
                    let _ = state
                        .db
                        .set_batch_queue_schedule_error(
                            &queue.id,
                            "failed to claim scheduled batch queue run",
                        )
                        .await;
                }
            }
            Err(error) => {
                let _ = state
                    .db
                    .set_batch_queue_schedule_error(&queue.id, &error.to_string())
                    .await;
            }
        }
    }
}

pub(super) async fn batch_queue_owner(state: &AppState, queue_id: &str) -> Result<String, ApiError> {
    sqlx::query_scalar::<_, Option<String>>(
        "SELECT owner_user_id FROM batch_task_queues WHERE id = ?",
    )
    .bind(queue_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .flatten()
    .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))
}

pub(super) async fn ensure_batch_access(
    state: &AppState,
    session: &Session,
    queue_id: &str,
) -> Result<(), ApiError> {
    if state.db.get_batch_queue(queue_id).await?.is_none() {
        return Err(ApiError::NotFound("batch queue not found".into()));
    }
    if state
        .db
        .batch_queue_access(queue_id, &session.user.id, &session.scope)
        .await?
    {
        Ok(())
    } else {
        Err(ApiError::Forbidden("batch queue access denied".into()))
    }
}

pub(super) fn batch_hitl_request(policy: &str) -> Result<Option<ChatHitlRequest>, String> {
    match policy.trim() {
        "" => Ok(None),
        "off" => Ok(Some(ChatHitlRequest {
            enabled: Some(false),
            mode: Some("off".into()),
            ..Default::default()
        })),
        "human" => Ok(Some(ChatHitlRequest {
            enabled: Some(true),
            mode: Some("approval".into()),
            reviewer: Some("human".into()),
            ..Default::default()
        })),
        "audit_agent" => Ok(Some(ChatHitlRequest {
            enabled: Some(true),
            mode: Some("approval".into()),
            reviewer: Some("audit_agent".into()),
            ..Default::default()
        })),
        "review_edit" => Ok(Some(ChatHitlRequest {
            enabled: Some(true),
            mode: Some("review_edit".into()),
            reviewer: Some("audit_agent".into()),
            ..Default::default()
        })),
        other => Err(format!("不支持的队列审批设置: {other}")),
    }
}

pub(super) fn batch_queue_orchestration(state: &AppState, agent_mode: &str) -> Option<String> {
    let document = state.config_document.read().ok()?;
    let multi_agent = document.get("multi_agent")?;
    let enabled = multi_agent
        .get("enabled")
        .and_then(serde_yaml::Value::as_bool)
        .unwrap_or(false);
    if !enabled {
        return None;
    }
    let batch_default = multi_agent
        .get("batch_use_multi_agent")
        .and_then(serde_yaml::Value::as_bool)
        .unwrap_or(false);
    let mode = agent_mode.trim().to_ascii_lowercase();
    let normalized = match mode.as_str() {
        "deep" => "deep",
        "plan_execute" | "plan-execute" | "planexecute" | "pe" => "plan_execute",
        "supervisor" | "super" | "sv" => "supervisor",
        "multi" => "deep",
        _ => {
            if mode.is_empty() && batch_default {
                "deep"
            } else {
                return None;
            }
        }
    };
    Some(normalized.to_owned())
}

pub(super) async fn batch_collection_context(
    state: &AppState,
    queue: &BatchQueue,
    owner_user_id: &str,
    owner_scope: &str,
) -> Result<String, String> {
    let collection_id = queue.collection_id.trim();
    if collection_id.is_empty() {
        return Ok(String::new());
    }
    let row = sqlx::query(
        r#"
        SELECT c.id, c.project_id, c.name,
               (SELECT COUNT(*) FROM asset_collection_members m WHERE m.collection_id = c.id) AS member_count
        FROM asset_collections c WHERE c.id = ?
        "#,
    )
    .bind(collection_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(|error| format!("failed to load asset collection: {error}"))?
    .ok_or_else(|| "资产集合无法确认".to_owned())?;
    let project_id: String = row.get("project_id");
    if project_id != queue.project_id.trim() {
        return Err("资产集合无法确认：资产集合不属于所选项目".into());
    }
    let member_count: i64 = row.get("member_count");
    if member_count > 5000 {
        return Err("资产集合超过 5000 个成员，请先缩小范围".into());
    }
    let name: String = row.get("name");
    let visible: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*)
        FROM assets a
        JOIN asset_collection_members m ON m.asset_id = a.id
        WHERE m.collection_id = ?
          AND (? = 'all'
               OR COALESCE(a.owner_user_id, '') = ?
               OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra
                          WHERE ra.user_id = ? AND ra.resource_type = 'asset'
                            AND ra.resource_id = a.id)
               OR (COALESCE(a.project_id, '') != ''
                   AND (EXISTS (SELECT 1 FROM projects p
                                WHERE p.id = a.project_id AND p.owner_user_id = ?)
                        OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa
                                   WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                     AND pa.resource_id = a.project_id))))
        "#,
    )
    .bind(collection_id)
    .bind(owner_scope)
    .bind(owner_user_id)
    .bind(owner_user_id)
    .bind(owner_user_id)
    .bind(owner_user_id)
    .fetch_one(state.db.pool())
    .await
    .map_err(|error| format!("failed to count visible assets: {error}"))?;
    Ok(format!(
        "本次只使用资产库中已保存的检索结果「{name}」（{collection_id}），可见 {visible} 个资产。未保存检索结果时，范围是该项目的全部资产。"
    ))
}

pub(super) fn batch_terminal_summary(tasks: &[BatchTask]) -> String {
    let mut last_failure = String::new();
    let mut blocked = 0usize;
    let mut reasons = Vec::new();
    for task in tasks {
        match task.status.as_str() {
            "blocked" => {
                blocked += 1;
                let reason = if task.error.trim().is_empty() {
                    "资产集合无法确认"
                } else {
                    task.error.trim()
                };
                if !reasons.iter().any(|existing| existing == reason) {
                    reasons.push(reason.to_owned());
                }
            }
            "failed" if !task.error.trim().is_empty() => {
                last_failure = task.error.trim().to_owned();
            }
            _ => {}
        }
    }
    let mut parts = Vec::new();
    if !last_failure.is_empty() {
        parts.push(last_failure);
    }
    if blocked > 0 {
        parts.push(format!("受阻 {blocked} 项：{}", reasons.join("；")));
    }
    parts.join("；")
}

pub(super) fn spawn_batch_queue_worker(state: AppState, queue_id: String, owner_user_id: String) {
    tokio::spawn(async move {
        loop {
            let Ok(Some(queue)) = state.db.get_batch_queue(&queue_id).await else {
                return;
            };
            if queue.status != "running" {
                return;
            }
            let owner = match state.db.find_user_for_auth_by_id(&owner_user_id).await {
                Ok(Some(user)) if user.enabled => user,
                _ => {
                    let reason = "队列所有者不存在或已禁用".to_owned();
                    let _ = state
                        .db
                        .fail_pending_batch_tasks(&queue_id, "failed", &reason)
                        .await;
                    let _ = state
                        .db
                        .finish_batch_queue(&queue_id, "completed", &reason)
                        .await;
                    return;
                }
            };
            let Ok(tasks) = state
                .db
                .pending_batch_tasks(&queue_id, queue.concurrency)
                .await
            else {
                let _ = state
                    .db
                    .finish_batch_queue(&queue_id, "failed", "failed to load pending tasks")
                    .await;
                return;
            };
            if tasks.is_empty() {
                let summary = state
                    .db
                    .get_batch_queue(&queue_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|current| batch_terminal_summary(&current.tasks))
                    .unwrap_or_default();
                let _ = state
                    .db
                    .finish_batch_queue(&queue_id, "completed", &summary)
                    .await;
                return;
            }
            let hitl = match batch_hitl_request(&queue.hitl_policy) {
                Ok(value) => value,
                Err(error) => {
                    let _ = state
                        .db
                        .fail_pending_batch_tasks(&queue_id, "failed", &error)
                        .await;
                    let _ = state
                        .db
                        .finish_batch_queue(&queue_id, "completed", &error)
                        .await;
                    return;
                }
            };
            let orchestration = batch_queue_orchestration(&state, &queue.agent_mode);
            let collection_note = match batch_collection_context(
                &state,
                &queue,
                &owner_user_id,
                &owner.scope,
            )
            .await
            {
                Ok(note) => note,
                Err(reason) => {
                    let _ = state
                        .db
                        .fail_pending_batch_tasks(&queue_id, "blocked", &reason)
                        .await;
                    let _ = state
                        .db
                        .finish_batch_queue(&queue_id, "completed", &reason)
                        .await;
                    return;
                }
            };
            let role = {
                let value = queue.role.trim();
                if value.is_empty() || value == "默认" || !state.runtime.role_available(value) {
                    None
                } else {
                    Some(value.to_owned())
                }
            };
            let project_id = {
                let value = queue.project_id.trim();
                (!value.is_empty()).then(|| value.to_owned())
            };
            let mut jobs = tokio::task::JoinSet::new();
            for task in tasks {
                if !state
                    .db
                    .mark_batch_task_running(&task.id)
                    .await
                    .unwrap_or(false)
                {
                    continue;
                }
                let runtime = state.runtime.clone();
                let database = state.db.clone();
                let owner_id = owner_user_id.clone();
                let message = if collection_note.is_empty() {
                    task.message.clone()
                } else {
                    format!("{collection_note}\n\n{}", task.message)
                };
                let request = ChatRequest {
                    conversation_id: None,
                    message,
                    model: None,
                    project_id: project_id.clone(),
                    role: role.clone(),
                    hitl: hitl.clone(),
                    orchestration: orchestration.clone(),
                    ..Default::default()
                };
                jobs.spawn(async move {
                    let started = runtime.start_chat(&owner_id, request).await;
                    let (status, conversation_id, result, error) = match started {
                        Ok(started) => {
                            let conversation_id = started.conversation_id.clone();
                            match started.entry.wait_completion().await {
                                RunCompletion::Completed(response) => (
                                    "completed",
                                    conversation_id,
                                    response.assistant_message.content,
                                    String::new(),
                                ),
                                RunCompletion::Failed(error) => {
                                    ("failed", conversation_id, String::new(), error)
                                }
                                RunCompletion::TimedOut => (
                                    "failed",
                                    conversation_id,
                                    String::new(),
                                    "runtime timed out".into(),
                                ),
                            }
                        }
                        Err(error) => ("failed", String::new(), String::new(), error.to_string()),
                    };
                    let _ = database
                        .complete_batch_task(&task.id, status, &conversation_id, &result, &error)
                        .await;
                });
            }
            while jobs.join_next().await.is_some() {}
        }
    });
}

pub(super) fn batch_tool_string(arguments: &Value, key: &str) -> String {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned()
}

pub(super) fn batch_tool_optional_string(arguments: &Value, key: &str) -> Option<String> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub(crate) async fn execute_batch_tool(
    state: &AppState,
    session: Session,
    name: &str,
    arguments: &Value,
    bound_project: Option<&str>,
) -> Result<Value, ApiError> {
    let authenticated = Authenticated(session);
    let state_for_call = state.clone();
    let queue_id = || -> Result<String, ApiError> {
        let id = batch_tool_string(arguments, "queue_id");
        if id.is_empty() {
            Err(ApiError::BadRequest("queue_id is required".into()))
        } else {
            Ok(id)
        }
    };
    let bound = bound_project.unwrap_or_default().trim();
    let requested_project = batch_tool_string(arguments, "project_id");
    if !bound.is_empty() && !requested_project.is_empty() && requested_project != bound {
        return Err(ApiError::BadRequest(
            "requested project is outside the current conversation project".into(),
        ));
    }
    let effective_project = if !bound.is_empty() {
        bound.to_owned()
    } else {
        requested_project
    };
    match name {
        "batch_task_list" => {
            require(&authenticated.0, "tasks:read")?;
            let page = arguments.get("page").and_then(Value::as_i64).unwrap_or(0);
            let page_size = arguments
                .get("page_size")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let query = BatchQueueQuery {
                limit: arguments.get("limit").and_then(Value::as_i64),
                offset: arguments.get("offset").and_then(Value::as_i64),
                page: (page > 0).then_some(page),
                page_size: (page_size > 0).then_some(page_size),
                status: batch_tool_optional_string(arguments, "status"),
                keyword: batch_tool_optional_string(arguments, "keyword"),
            };
            list_batch_queues(State(state_for_call), authenticated, Query(query))
                .await
                .map(|response| response.0)
        }
        "batch_task_get" => {
            require(&authenticated.0, "tasks:read")?;
            let id = queue_id()?;
            get_batch_queue(State(state_for_call), authenticated, Path(id))
                .await
                .map(|response| response.0)
        }
        "batch_task_create" => {
            require(&authenticated.0, "tasks:write")?;
            let mut tasks = arguments
                .get("tasks")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let tasks_text = batch_tool_string(arguments, "tasks_text");
            if !tasks_text.is_empty() {
                tasks.extend(
                    tasks_text
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .map(str::to_owned),
                );
            }
            let request = BatchQueueRequest {
                title: batch_tool_string(arguments, "title"),
                role: batch_tool_string(arguments, "role"),
                agent_mode: batch_tool_string(arguments, "agent_mode"),
                hitl_policy: batch_tool_string(arguments, "hitl_policy"),
                schedule_mode: batch_tool_string(arguments, "schedule_mode"),
                cron_expr: batch_tool_string(arguments, "cron_expr"),
                project_id: effective_project,
                collection_id: batch_tool_string(arguments, "collection_id"),
                tasks,
                concurrency: arguments.get("concurrency").and_then(Value::as_i64),
                execute_now: arguments
                    .get("execute_now")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            };
            create_batch_queue(State(state_for_call), authenticated, Json(request))
                .await
                .map(|response| response.0)
        }
        "batch_task_start" => {
            require(&authenticated.0, "tasks:write")?;
            let id = queue_id()?;
            start_batch_queue(State(state_for_call), authenticated, Path(id))
                .await
                .map(|response| response.0)
        }
        "batch_task_rerun" => {
            require(&authenticated.0, "tasks:write")?;
            let id = queue_id()?;
            rerun_batch_queue(State(state_for_call), authenticated, Path(id))
                .await
                .map(|response| response.0)
        }
        "batch_task_pause" => {
            require(&authenticated.0, "tasks:write")?;
            let id = queue_id()?;
            pause_batch_queue(State(state_for_call), authenticated, Path(id))
                .await
                .map(|response| response.0)
        }
        "batch_task_delete" => {
            require(&authenticated.0, "tasks:delete")?;
            let id = queue_id()?;
            delete_batch_queue(State(state_for_call), authenticated, Path(id))
                .await
                .map(|response| response.0)
        }
        "batch_task_update_metadata" => {
            require(&authenticated.0, "tasks:write")?;
            let id = queue_id()?;
            let payload = UpdateBatchQueueRequest {
                hitl_policy: batch_tool_optional_string(arguments, "hitl_policy"),
                title: batch_tool_optional_string(arguments, "title"),
                role: batch_tool_optional_string(arguments, "role"),
                agent_mode: batch_tool_optional_string(arguments, "agent_mode"),
                concurrency: arguments.get("concurrency").and_then(Value::as_i64),
            };
            update_batch_queue_metadata(
                State(state_for_call),
                authenticated,
                Path(id),
                Json(payload),
            )
            .await
            .map(|response| response.0)
        }
        "batch_task_update_schedule" => {
            require(&authenticated.0, "tasks:write")?;
            let id = queue_id()?;
            let payload = UpdateBatchScheduleRequest {
                schedule_mode: batch_tool_string(arguments, "schedule_mode"),
                cron_expr: batch_tool_string(arguments, "cron_expr"),
                schedule_enabled: arguments.get("schedule_enabled").and_then(Value::as_bool),
            };
            update_batch_queue_schedule(
                State(state_for_call),
                authenticated,
                Path(id),
                Json(payload),
            )
            .await
            .map(|response| response.0)
        }
        "batch_task_schedule_enabled" => {
            require(&authenticated.0, "tasks:write")?;
            let id = queue_id()?;
            let enabled = arguments
                .get("schedule_enabled")
                .and_then(Value::as_bool)
                .ok_or_else(|| ApiError::BadRequest("schedule_enabled is required".into()))?;
            set_batch_queue_schedule_enabled(
                State(state_for_call),
                authenticated,
                Path(id),
                Json(SetBatchScheduleEnabledRequest {
                    schedule_enabled: enabled,
                }),
            )
            .await
            .map(|response| response.0)
        }
        "batch_task_add_task" => {
            require(&authenticated.0, "tasks:write")?;
            let id = queue_id()?;
            let message = batch_tool_string(arguments, "message");
            if message.is_empty() {
                return Err(ApiError::BadRequest("message is required".into()));
            }
            add_batch_task(
                State(state_for_call),
                authenticated,
                Path(id),
                Json(BatchTaskMessageRequest { message }),
            )
            .await
            .map(|response| response.0)
        }
        "batch_task_update_task" => {
            require(&authenticated.0, "tasks:write")?;
            let id = queue_id()?;
            let task_id = batch_tool_string(arguments, "task_id");
            if task_id.is_empty() {
                return Err(ApiError::BadRequest("task_id is required".into()));
            }
            let message = batch_tool_string(arguments, "message");
            if message.is_empty() {
                return Err(ApiError::BadRequest("message is required".into()));
            }
            update_batch_task(
                State(state_for_call),
                authenticated,
                Path((id, task_id)),
                Json(BatchTaskMessageRequest { message }),
            )
            .await
            .map(|response| response.0)
        }
        "batch_task_remove_task" => {
            require(&authenticated.0, "tasks:delete")?;
            let id = queue_id()?;
            let task_id = batch_tool_string(arguments, "task_id");
            if task_id.is_empty() {
                return Err(ApiError::BadRequest("task_id is required".into()));
            }
            delete_batch_task(State(state_for_call), authenticated, Path((id, task_id)))
                .await
                .map(|response| response.0)
        }
        _ => Err(ApiError::BadRequest(format!(
            "unsupported batch tool: {name}"
        ))),
    }
}

pub(super) async fn validate_batch_collection(
    state: &AppState,
    project_id: &str,
    collection_id: &str,
) -> Result<(), ApiError> {
    let row = sqlx::query(
        r#"
        SELECT c.project_id,
               (SELECT COUNT(*) FROM asset_collection_members m WHERE m.collection_id = c.id) AS member_count
        FROM asset_collections c WHERE c.id = ?
        "#,
    )
    .bind(collection_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::BadRequest("asset collection not found".into()))?;
    let collection_project: String = row.get("project_id");
    if collection_project != project_id {
        return Err(ApiError::BadRequest(
            "asset collection does not belong to the selected project".into(),
        ));
    }
    let member_count: i64 = row.get("member_count");
    if member_count > 5000 {
        return Err(ApiError::BadRequest(
            "asset collection exceeds 5000 members".into(),
        ));
    }
    Ok(())
}

pub(super) async fn advance_cron_schedule_after_start(state: &AppState, queue_id: &str) {
    let Ok(Some(queue)) = state.db.get_batch_queue(queue_id).await else {
        return;
    };
    if queue.schedule_mode != "cron" {
        return;
    }
    if let Ok(next) = compute_next_run_at(queue.cron_expr.trim()) {
        let _ = state.db.refresh_batch_queue_next_run(queue_id, &next).await;
    }
}

pub(super) async fn create_batch_queue(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<BatchQueueRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    let tasks = payload
        .tasks
        .into_iter()
        .filter(|message| !message.trim().is_empty())
        .collect::<Vec<_>>();
    if tasks.is_empty() {
        return Err(ApiError::BadRequest("task list must not be empty".into()));
    }
    if payload.title.chars().count() > 200 || payload.role.chars().count() > 100 {
        return Err(ApiError::BadRequest(
            "queue title or role is too long".into(),
        ));
    }
    batch_hitl_request(&payload.hitl_policy).map_err(ApiError::BadRequest)?;
    let project_id = payload.project_id.trim();
    if !project_id.is_empty() && state.db.get_project(project_id).await?.is_none() {
        return Err(ApiError::BadRequest("project not found".into()));
    }
    ensure_project_access(&state, &authenticated.0, project_id).await?;
    let collection_id = payload.collection_id.trim();
    if !collection_id.is_empty() {
        validate_batch_collection(&state, project_id, collection_id).await?;
    }
    let schedule_mode = if payload.schedule_mode.eq_ignore_ascii_case("cron") {
        "cron".to_owned()
    } else {
        "manual".to_owned()
    };
    let cron_expr = payload.cron_expr.trim().to_owned();
    let next_run_at = if schedule_mode == "cron" {
        if cron_expr.is_empty() {
            return Err(ApiError::BadRequest(
                "cron expression is required for cron schedules".into(),
            ));
        }
        Some(compute_next_run_at(&cron_expr)?)
    } else {
        None
    };
    let queue = state
        .db
        .create_batch_queue(&NewBatchQueue {
            title: payload.title.trim().to_owned(),
            role: payload.role.trim().to_owned(),
            hitl_policy: payload.hitl_policy.trim().to_owned(),
            agent_mode: if payload.agent_mode.trim().is_empty() {
                "single".into()
            } else {
                payload.agent_mode.trim().to_owned()
            },
            schedule_mode,
            cron_expr,
            next_run_at,
            project_id: project_id.to_owned(),
            collection_id: collection_id.to_owned(),
            concurrency: payload.concurrency.unwrap_or(1).clamp(1, 8),
            owner_user_id: authenticated.0.user.id.clone(),
            tasks,
        })
        .await?;
    let mut started = false;
    if payload.execute_now {
        started = state.db.begin_batch_queue(&queue.id).await?;
        if started {
            spawn_batch_queue_worker(state.clone(), queue.id.clone(), authenticated.0.user.id);
        }
    }
    let queue = state.db.get_batch_queue(&queue.id).await?.unwrap_or(queue);
    Ok(Json(json!({
        "queueId": queue.id,
        "queue": queue,
        "started": started,
    })))
}

pub(super) async fn list_batch_queues(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<BatchQueueQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:read")?;
    let mut limit = query.limit.unwrap_or(10).clamp(1, 100);
    let mut offset = query.offset.unwrap_or(0).clamp(0, 100_000);
    if let Some(page) = query.page.filter(|page| *page > 0) {
        offset = (page - 1).saturating_mul(limit);
    }
    if let Some(requested) = query.page_size {
        limit = requested.clamp(1, 100);
    }
    let filter = BatchQueueFilter {
        status: query.status.unwrap_or_else(|| "all".into()),
        keyword: query.keyword.unwrap_or_default(),
    };
    let (queues, total) = state
        .db
        .list_batch_queues(
            &filter,
            &authenticated.0.user.id,
            &authenticated.0.scope,
            limit,
            offset,
        )
        .await?;
    Ok(Json(json!({
        "queues": queues,
        "total": total,
        "page": offset / limit + 1,
        "page_size": limit,
        "total_pages": ((total + limit - 1) / limit).max(1),
    })))
}

pub(super) async fn get_batch_queue(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:read")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    Ok(Json(json!({ "queue": queue })))
}

pub(super) async fn start_batch_queue(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    let owner = batch_queue_owner(&state, &queue_id).await?;
    if !state.db.begin_batch_queue(&queue_id).await? {
        return Err(ApiError::Conflict("batch queue is already running".into()));
    }
    advance_cron_schedule_after_start(&state, &queue_id).await;
    spawn_batch_queue_worker(state.clone(), queue_id.clone(), owner);
    Ok(Json(json!({
        "message": "批量任务已开始执行",
        "queueId": queue_id,
    })))
}

pub(super) async fn rerun_batch_queue(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    if !state.db.reset_batch_queue(&queue_id).await? {
        return Err(ApiError::Conflict(
            "only completed or cancelled queues can be rerun".into(),
        ));
    }
    let owner = batch_queue_owner(&state, &queue_id).await?;
    state.db.begin_batch_queue(&queue_id).await?;
    advance_cron_schedule_after_start(&state, &queue_id).await;
    spawn_batch_queue_worker(state.clone(), queue_id.clone(), owner);
    Ok(Json(json!({
        "message": "批量任务已重新开始执行",
        "queueId": queue_id,
    })))
}

pub(super) async fn pause_batch_queue(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    if !state.db.pause_batch_queue(&queue_id).await? {
        return Err(ApiError::Conflict(
            "batch queue cannot be paused in its current state".into(),
        ));
    }
    Ok(Json(json!({ "message": "批量任务已暂停" })))
}

pub(super) async fn update_batch_queue_metadata(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
    Json(payload): Json<UpdateBatchQueueRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    let title = payload.title.unwrap_or(queue.title);
    let role = payload.role.unwrap_or(queue.role);
    let agent_mode = payload.agent_mode.unwrap_or(queue.agent_mode);
    if let Some(policy) = payload.hitl_policy.as_deref() {
        batch_hitl_request(policy).map_err(ApiError::BadRequest)?;
    }
    let concurrency = payload.concurrency.unwrap_or(queue.concurrency).clamp(1, 8);
    state
        .db
        .update_batch_queue_metadata(
            &queue_id,
            title.trim(),
            role.trim(),
            agent_mode.trim(),
            concurrency,
            payload.hitl_policy.as_deref(),
        )
        .await?;
    let updated = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    Ok(Json(json!({ "queue": updated })))
}

pub(super) async fn update_batch_queue_schedule(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
    Json(payload): Json<UpdateBatchScheduleRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    if queue.status == "running" {
        return Err(ApiError::Conflict(
            "cannot update schedule while queue is running".into(),
        ));
    }
    let schedule_mode = if payload.schedule_mode.eq_ignore_ascii_case("cron") {
        "cron"
    } else {
        "manual"
    };
    let cron_expr = payload.cron_expr.trim();
    let next_run_at = if schedule_mode == "cron" {
        if cron_expr.is_empty() {
            return Err(ApiError::BadRequest(
                "cron expression is required for cron schedules".into(),
            ));
        }
        Some(compute_next_run_at(cron_expr)?)
    } else {
        None
    };
    let enabled = payload
        .schedule_enabled
        .or_else(|| (schedule_mode == "cron" && queue.schedule_mode != "cron").then_some(true));
    state
        .db
        .update_batch_queue_schedule(
            &queue_id,
            schedule_mode,
            cron_expr,
            next_run_at.as_deref(),
            enabled,
        )
        .await?;
    let updated = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    Ok(Json(json!({ "queue": updated })))
}

pub(super) async fn set_batch_queue_schedule_enabled(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
    Json(payload): Json<SetBatchScheduleEnabledRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    let existing = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    if payload.schedule_enabled
        && existing.schedule_mode == "cron"
        && !existing.cron_expr.trim().is_empty()
    {
        let needs_refresh = existing
            .next_run_at
            .as_deref()
            .and_then(parse_stored_schedule_time)
            .map(|next| next <= Utc::now())
            .unwrap_or(true);
        if needs_refresh {
            let next = compute_next_run_at(existing.cron_expr.trim())?;
            state
                .db
                .refresh_batch_queue_next_run(&queue_id, &next)
                .await?;
        }
    }
    state
        .db
        .set_batch_queue_schedule_enabled(&queue_id, payload.schedule_enabled)
        .await?;
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    Ok(Json(json!({ "queue": queue })))
}

pub(super) async fn delete_batch_queue(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:delete")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    if !state.db.delete_batch_queue(&queue_id).await? {
        return Err(ApiError::NotFound("batch queue not found".into()));
    }
    Ok(Json(json!({ "message": "批量任务队列已删除" })))
}

pub(super) async fn add_batch_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
    Json(payload): Json<BatchTaskMessageRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    let task = state
        .db
        .add_batch_task(&queue_id, payload.message.trim())
        .await?;
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    Ok(Json(json!({
        "message": "任务已添加",
        "task": task,
        "queue": queue,
    })))
}

pub(super) async fn update_batch_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((queue_id, task_id)): Path<(String, String)>,
    Json(payload): Json<BatchTaskMessageRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    if !state
        .db
        .update_batch_task_message(&queue_id, &task_id, payload.message.trim())
        .await?
    {
        return Err(ApiError::NotFound(
            "batch task not found or currently running".into(),
        ));
    }
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    Ok(Json(json!({ "message": "任务已更新", "queue": queue })))
}

pub(super) async fn delete_batch_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((queue_id, task_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:delete")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    if !state.db.delete_batch_task(&queue_id, &task_id).await? {
        return Err(ApiError::NotFound(
            "batch task not found or currently running".into(),
        ));
    }
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    Ok(Json(json!({ "message": "任务已删除", "queue": queue })))
}

pub(super) async fn run_single_batch_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((queue_id, task_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    if queue.status == "running" {
        return Err(ApiError::Conflict(
            "cannot run a single task while the queue is running".into(),
        ));
    }
    if !state.db.reset_batch_task(&queue_id, &task_id).await? {
        return Err(ApiError::NotFound("batch task not found".into()));
    }
    let task = queue
        .tasks
        .into_iter()
        .find(|task| task.id == task_id)
        .ok_or_else(|| ApiError::NotFound("batch task not found".into()))?;
    let owner = batch_queue_owner(&state, &queue_id).await?;
    let state_for_worker = state.clone();
    tokio::spawn(async move {
        if state_for_worker
            .db
            .mark_batch_task_running(&task.id)
            .await
            .unwrap_or(false)
        {
            let started = state_for_worker
                .runtime
                .start_chat(
                    &owner,
                    ChatRequest {
                        conversation_id: None,
                        message: task.message.clone(),
                        model: None,
                        ..Default::default()
                    },
                )
                .await;
            let (status, conversation_id, result, error) = match started {
                Ok(started) => {
                    let conversation_id = started.conversation_id.clone();
                    match started.entry.wait_completion().await {
                        RunCompletion::Completed(response) => (
                            "completed",
                            conversation_id,
                            response.assistant_message.content,
                            String::new(),
                        ),
                        RunCompletion::Failed(error) => {
                            ("failed", conversation_id, String::new(), error)
                        }
                        RunCompletion::TimedOut => (
                            "failed",
                            conversation_id,
                            String::new(),
                            "runtime timed out".into(),
                        ),
                    }
                }
                Err(error) => ("failed", String::new(), String::new(), error.to_string()),
            };
            let _ = state_for_worker
                .db
                .complete_batch_task(&task.id, status, &conversation_id, &result, &error)
                .await;
            let _ = state_for_worker.db.pause_batch_queue(&queue_id).await;
        }
    });
    Ok(Json(json!({
        "message": "已开始单条执行",
        "autoStarted": true,
    })))
}

