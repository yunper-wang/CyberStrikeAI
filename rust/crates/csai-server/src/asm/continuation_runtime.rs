use super::*;

pub(super) async fn prepare_continuation_prompt(
    state: &AppState,
    item: &AsmContinuation,
) -> Result<Option<(String, String)>, ApiError> {
    let consumed = continuation_task_set(&item.consumed_task_ids_json);
    let mut tasks = Vec::new();
    let mut sync_states = Vec::new();
    for task_id in continuation_task_ids(&item.task_ids_json) {
        if consumed.contains(&task_id) {
            continue;
        }
        let Some(task) = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
            .bind(&task_id)
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
        else {
            continue;
        };
        let view = result_sync_view(state, &task).await?;
        sync_states.push(view["status"].as_str().unwrap_or("pending").to_owned());
        tasks.push(task);
    }
    if tasks.is_empty() {
        return Ok(None);
    }
    let sync_status = sync_states.join(",");
    let template = if item.agent_was_running {
        &item.running_prompt
    } else {
        &item.idle_prompt
    };
    Ok(Some((
        render_continuation_prompt(template, &tasks, &sync_status),
        sync_status,
    )))
}

pub(super) async fn continuation_is_ready(
    state: &AppState,
    item: &AsmContinuation,
) -> Result<(bool, bool, Vec<sqlx::sqlite::SqliteRow>, String), ApiError> {
    let mut tasks = Vec::new();
    let mut sync_states = Vec::new();
    for task_id in continuation_task_ids(&item.task_ids_json) {
        let Some(task) = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
            .bind(&task_id)
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
        else {
            return Ok((false, false, tasks, String::new()));
        };
        let status: String = task.get("status");
        match status.as_str() {
            "failed" | "stopped" => {
                return Ok((false, true, tasks, status));
            }
            "completed" => {
                let view = result_sync_view(state, &task).await?;
                let sync_status = view["status"].as_str().unwrap_or("pending");
                if matches!(sync_status, "pending" | "waiting" | "syncing") {
                    return Ok((false, false, tasks, String::new()));
                }
                let (caching, _) = screenshot_sync_state(state, &task_id).await?;
                if caching {
                    return Ok((false, false, tasks, String::new()));
                }
                sync_states.push(sync_status.to_owned());
            }
            _ => return Ok((false, false, tasks, String::new())),
        }
        tasks.push(task);
    }
    Ok((!tasks.is_empty(), false, tasks, sync_states.join(",")))
}

pub(super) async fn fail_or_retry_continuation(
    state: &AppState,
    item: &mut AsmContinuation,
    error: &str,
) -> Result<(), ApiError> {
    item.last_error = truncate_chars(error, 2000);
    if item.attempts >= 5 {
        item.status = "failed".into();
        item.completed_at = Some(now());
    } else {
        item.status = "retry".into();
    }
    update_continuation(state, item).await
}

pub(super) async fn deliver_continuation(state: AppState, id: String) {
    let outcome = deliver_continuation_inner(&state, &id).await;
    if let Err(error) = outcome
        && let Ok(Some(mut current)) = get_continuation(&state, &id).await
        && !matches!(
            current.status.as_str(),
            "user_stopped" | "agent_consumed" | "completed"
        )
    {
        let _ = fail_or_retry_continuation(&state, &mut current, &error.to_string()).await;
    }
    if let Ok(mut jobs) = state.asm_runtime.continuation_delivery_jobs.lock() {
        jobs.remove(&id);
    }
}

pub(super) async fn deliver_continuation_inner(state: &AppState, id: &str) -> Result<(), ApiError> {
    let (mut item, claimed) = claim_continuation_for_delivery(state, id).await?;
    if !claimed {
        return Ok(());
    }
    if item.status == "retry" && item.attempts >= 5 {
        item.status = "failed".into();
        item.completed_at = Some(now());
        return update_continuation(state, &item).await;
    }
    let Some((prompt, _)) = prepare_continuation_prompt(state, &item).await? else {
        item.status = "completed".into();
        item.completed_at = Some(now());
        return update_continuation(state, &item).await;
    };
    if item.delivery_mode == DELIVERY_NEXT_CHECKPOINT
        && item.agent_was_running
        && state
            .runtime
            .conversation_runtime_state(&item.conversation_id)
            .0
        && state
            .runtime
            .steer_conversation(&item.conversation_id, &prompt)
    {
        item.status = "completed".into();
        item.completed_at = Some(now());
        item.last_error.clear();
        return update_continuation(state, &item).await;
    }
    let orchestration = state
        .db
        .get_conversation(&item.conversation_id, false)
        .await
        .ok()
        .flatten()
        .and_then(|conversation| match conversation.agent_mode.trim() {
            "deep" => Some("deep".to_owned()),
            "plan_execute" => Some("plan_execute".to_owned()),
            "supervisor" => Some("supervisor".to_owned()),
            _ => None,
        });
    let request = crate::runtime::ChatRequest {
        conversation_id: Some(item.conversation_id.clone()),
        message: prompt,
        orchestration,
        ..Default::default()
    };
    let started = state
        .runtime
        .start_chat(&item.owner_user_id, request)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    match started.entry.wait_completion().await {
        crate::runtime::RunCompletion::Completed(_) => {
            if let Some(latest) = get_continuation(state, &item.id).await?
                && matches!(
                    latest.status.as_str(),
                    "user_stopped" | "agent_consumed" | "completed"
                )
            {
                return Ok(());
            }
            item.status = "completed".into();
            item.completed_at = Some(now());
            item.last_error.clear();
            update_continuation(state, &item).await
        }
        crate::runtime::RunCompletion::Failed(error) => {
            fail_or_retry_continuation(state, &mut item, &error).await
        }
        crate::runtime::RunCompletion::TimedOut => {
            fail_or_retry_continuation(state, &mut item, "ASM 续跑超时").await
        }
    }
}

pub(super) async fn reconcile_continuations(state: &AppState) -> Result<(), ApiError> {
    let stale_before = (Utc::now() - chrono::Duration::hours(5))
        .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    let _ = recover_stale_continuations(state, &stale_before).await?;
    for mut item in list_pending_continuations(state, 50).await? {
        if state
            .asm_runtime
            .continuation_delivery_jobs
            .lock()
            .map(|jobs| jobs.contains(&item.id))
            .unwrap_or(false)
        {
            continue;
        }
        let (ready, cancelled, _tasks, reason) = continuation_is_ready(state, &item).await?;
        if cancelled {
            item.status = "cancelled".into();
            item.completed_at = Some(now());
            item.last_error = format!("ASM 任务未正常完成: {reason}");
            let _ = update_continuation(state, &item).await;
            continue;
        }
        if !ready {
            continue;
        }
        if item.status == "waiting" {
            item.status = "ready".into();
            item.ready_at = Some(now());
            let (running, started_at) = state
                .runtime
                .conversation_runtime_state(&item.conversation_id);
            item.agent_was_running = running;
            if running {
                item.agent_started_at = started_at;
            }
            if item.behavior == CONTINUATION_NOTIFY_ONLY {
                item.status = "completed".into();
                item.completed_at = Some(now());
            }
            update_continuation(state, &item).await?;
            if item.status == "completed" {
                continue;
            }
        }
        if item.behavior == CONTINUATION_NOTIFY_ONLY {
            item.status = "completed".into();
            item.completed_at = Some(now());
            let _ = update_continuation(state, &item).await;
            continue;
        }
        if item.status != "queued" {
            item.status = "queued".into();
            item.last_error.clear();
            update_continuation(state, &item).await?;
        }
        let (running, _) = state
            .runtime
            .conversation_runtime_state(&item.conversation_id);
        if running && item.delivery_mode != DELIVERY_NEXT_CHECKPOINT {
            continue;
        }
        let id = item.id.clone();
        let inserted = state
            .asm_runtime
            .continuation_delivery_jobs
            .lock()
            .map(|mut jobs| jobs.insert(id.clone()))
            .unwrap_or(false);
        if !inserted {
            continue;
        }
        let state_for_task = state.clone();
        tokio::spawn(async move {
            deliver_continuation(state_for_task, id).await;
        });
    }
    Ok(())
}

pub async fn reconcile_asm_once(state: &AppState) {
    for status in ["submitted", "running"] {
        let rows = sqlx::query(&format!(
            "{TASK_SELECT} WHERE status = ? ORDER BY created_at ASC LIMIT 100"
        ))
        .bind(status)
        .fetch_all(state.db.pool())
        .await
        .unwrap_or_default();
        for row in rows {
            let _ = refresh_task_from_upstream(state, &row).await;
        }
    }
    let completed = sqlx::query(&format!(
        "{TASK_SELECT} WHERE status = 'completed' ORDER BY updated_at ASC LIMIT 200"
    ))
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    for row in completed {
        let view = result_sync_view(state, &row)
            .await
            .unwrap_or_else(|_| json!({}));
        if matches!(view["status"].as_str(), Some("pending" | "waiting")) {
            let _ = sync_task_results_impl(state, &row, true).await;
        }
        let task_id: String = row.get("id");
        let (caching, _) = screenshot_sync_state(state, &task_id)
            .await
            .unwrap_or((false, String::new()));
        if caching {
            let _ = sync_task_screenshots_impl(state, &row).await;
        }
    }
    let _ = reconcile_continuations(state).await;
}

pub fn start_background_worker(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        let stale_before = (Utc::now() - chrono::Duration::minutes(1))
            .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
        let _ = recover_stale_continuations(&state, &stale_before).await;
        let mut interval = tokio::time::interval(Duration::from_secs(10));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tokio::time::sleep(Duration::from_secs(2)).await;
        loop {
            interval.tick().await;
            reconcile_asm_once(&state).await;
        }
    });
}

