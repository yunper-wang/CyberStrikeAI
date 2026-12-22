use std::collections::HashMap;
use std::sync::Mutex;

use futures_util::future::join_all;
use serde_json::{Value, json};
use sqlx::Row;
use tokio::sync::watch;

use crate::db::DatabaseError;
use crate::runtime::{ChatRequest, RunCompletion};
use crate::server::{ApiError, AppState};

#[derive(Default)]
pub struct DeepAssessmentRuntime {
    workers: Mutex<HashMap<String, watch::Sender<String>>>,
}

pub(crate) fn signal_worker(state: &AppState, task_id: &str, signal: &str) {
    if let Ok(manager) = state.deep_assessment_runtime.workers.lock()
        && let Some(sender) = manager.get(task_id)
    {
        let _ = sender.send(signal.to_owned());
    }
}

pub(crate) fn spawn_worker(state: AppState, task_id: String) {
    let Ok(mut workers) = state.deep_assessment_runtime.workers.lock() else {
        return;
    };
    if workers.contains_key(&task_id) {
        return;
    }
    let (sender, receiver) = watch::channel("running".to_owned());
    workers.insert(task_id.clone(), sender);
    drop(workers);
    tokio::spawn(async move {
        let result = run_worker(state.clone(), &task_id, receiver).await;
        if let Err(error) = result {
            let _ = mark_runtime_error(&state, &task_id, &error.to_string()).await;
        }
        if let Ok(mut manager) = state.deep_assessment_runtime.workers.lock() {
            manager.remove(&task_id);
        }
    });
}

pub(crate) async fn resume_running_tasks(state: &AppState) {
    if let Err(error) = recover_interrupted_tasks(state).await {
        eprintln!("csai-server: deep assessment recovery failed: {error}");
    }
}

const RESTART_INTERRUPTION: &str =
    "server restarted before this execution completed; review the receipt before retrying";

async fn recover_interrupted_tasks(state: &AppState) -> Result<(), ApiError> {
    let rows = sqlx::query(
        "SELECT id FROM deep_assessments WHERE status IN ('running', 'pausing', 'cancelling', 'recovering')",
    )
    .fetch_all(state.db.pool())
    .await?;
    let mut first_error = None;
    for row in rows {
        let task_id: String = row.get("id");
        if let Err(error) = recover_interrupted_task(state, &task_id).await {
            eprintln!(
                "csai-server: deep assessment recovery failed for {task_id}: {error}"
            );
            if first_error.is_none() {
                first_error = Some(error);
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

async fn recover_interrupted_task(state: &AppState, task_id: &str) -> Result<(), ApiError> {
    loop {
        let Some((_, status, mut task)) = load_task(state, task_id).await? else {
            return Ok(());
        };
        if !matches!(
            status.as_str(),
            "running" | "pausing" | "cancelling" | "recovering"
        ) {
            return Ok(());
        }
        let expected = task["revision"].as_i64().unwrap_or_default();
        let mut interrupted_steps = 0_i64;
        if let Some(steps) = task["steps"].as_array_mut() {
            for step in steps.iter_mut() {
                if step["status"].as_str() != Some("running") {
                    continue;
                }
                step["status"] = json!("interrupted");
                step["run_token"] = Value::Null;
                step["summary"] = json!(RESTART_INTERRUPTION);
                let attempts = step["attempts"].as_i64().unwrap_or_default();
                step["attempts"] = json!(attempts + 1);
                interrupted_steps += 1;
            }
        }
        let next_status = if status == "cancelling" {
            "cancelled"
        } else {
            "paused"
        };
        task["status"] = json!(next_status);
        task["restart_pending"] = json!(false);
        task["next_wake"] = Value::Null;
        task["run_started_at"] = Value::Null;
        task["summary"] = json!(if next_status == "cancelled" {
            "服务重启期间取消请求已生效。"
        } else if interrupted_steps > 0 {
            "服务重启导致执行中的步骤中断，请核对回执后重试或解除阻塞；未自动重试以避免重复副作用。"
        } else {
            "服务重启导致运行中的测评中断，请核对状态后继续。"
        });
        task["revision"] = json!(expected + 1);
        task["updated_at"] = json!(crate::db::sqlite_time_now());
        sqlx::query(
            "UPDATE deep_assessment_calls SET status = 'interrupted', result = ?, updated_at = ? WHERE task_id = ? AND status = 'running'",
        )
        .bind(RESTART_INTERRUPTION)
        .bind(crate::db::sqlite_time_now())
        .bind(task_id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if !persist_task_cas(state, task_id, expected, &task).await? {
            continue;
        }
        add_event(
            state,
            task_id,
            "",
            if next_status == "cancelled" {
                "cancelled"
            } else {
                "interrupted"
            },
            RESTART_INTERRUPTION,
        )
        .await?;
        return Ok(());
    }
}

async fn mark_runtime_error(
    state: &AppState,
    task_id: &str,
    message: &str,
) -> Result<(), ApiError> {
    loop {
        let Some((_, status, mut task)) = load_task(state, task_id).await? else {
            return Ok(());
        };
        if !matches!(status.as_str(), "running" | "pausing" | "recovering") {
            return Ok(());
        }
        task["status"] = json!("failed");
        task["last_error"] = json!(message.chars().take(4000).collect::<String>());
        let expected = task["revision"].as_i64().unwrap_or_default();
        task["revision"] = json!(expected + 1);
        task["updated_at"] = json!(crate::db::sqlite_time_now());
        if persist_task_cas(state, task_id, expected, &task).await? {
            let _ = add_event(state, task_id, "", "failed", message).await;
            return Ok(());
        }
    }
}

async fn add_event(
    state: &AppState,
    task_id: &str,
    step_id: &str,
    kind: &str,
    message: &str,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO deep_assessment_events (task_id, step_id, kind, message, created_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(task_id)
    .bind(step_id)
    .bind(kind)
    .bind(message.chars().take(16_000).collect::<String>())
    .bind(crate::db::sqlite_time_now())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(())
}

async fn load_task(
    state: &AppState,
    task_id: &str,
) -> Result<Option<(String, String, Value)>, ApiError> {
    let row =
        sqlx::query("SELECT owner_user_id, status, payload FROM deep_assessments WHERE id = ?")
            .bind(task_id)
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let mut payload: Value =
        serde_json::from_str(&row.get::<String, _>("payload")).unwrap_or_else(|_| json!({}));
    if !payload.is_object() {
        payload = json!({});
    }
    payload["id"] = json!(task_id);
    payload["status"] = json!(row.get::<String, _>("status"));
    Ok(Some((
        row.get::<String, _>("owner_user_id"),
        row.get::<String, _>("status"),
        payload,
    )))
}

pub(crate) async fn persist_task_cas(
    state: &AppState,
    task_id: &str,
    expected_revision: i64,
    task: &Value,
) -> Result<bool, ApiError> {
    let status = task["status"].as_str().unwrap_or("running");
    let result = sqlx::query(
        "UPDATE deep_assessments SET status = ?, payload = ?, updated_at = ? \
         WHERE id = ? AND COALESCE(json_extract(payload, '$.revision'), 0) = ?",
    )
    .bind(status)
    .bind(task.to_string())
    .bind(crate::db::sqlite_time_now())
    .bind(task_id)
    .bind(expected_revision)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(result.rows_affected() == 1)
}

async fn save_task_cas(
    state: &AppState,
    task_id: &str,
    task: &mut Value,
) -> Result<bool, ApiError> {
    let expected = task["revision"].as_i64().unwrap_or_default();
    task["revision"] = json!(expected + 1);
    task["updated_at"] = json!(crate::db::sqlite_time_now());
    persist_task_cas(state, task_id, expected, task).await
}

fn criteria_lines(task: &Value) -> Vec<String> {
    let objective = task["objective"].as_str().unwrap_or_default().trim();
    let criteria = task["criteria"].as_str().unwrap_or_default().trim();
    if criteria.is_empty() || criteria == objective {
        return vec![objective.to_owned()];
    }
    criteria
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn ensure_steps(task: &mut Value) {
    let has_steps = task["steps"]
        .as_array()
        .is_some_and(|steps| !steps.is_empty());
    if has_steps {
        return;
    }
    let steps = criteria_lines(task)
        .into_iter()
        .enumerate()
        .map(|(index, criterion)| {
            json!({
                "id": format!("step-{}", index + 1),
                "title": criterion.chars().take(120).collect::<String>(),
                "instruction": criterion,
                "depends_on": [],
                "status": "pending",
                "attempts": 0,
                "summary": "",
                "evidence": [],
                "guidance": [],
            })
        })
        .collect::<Vec<_>>();
    task["steps"] = json!(steps);
}

fn dependency_complete(task: &Value, dependency: &str) -> bool {
    task["steps"]
        .as_array()
        .and_then(|steps| {
            steps
                .iter()
                .find(|step| step["id"].as_str() == Some(dependency))
        })
        .is_some_and(|step| step["status"].as_str() == Some("completed"))
}

fn ready_steps(task: &Value, limit: usize) -> Vec<String> {
    let mut steps = task["steps"].as_array().cloned().unwrap_or_default();
    steps.sort_by(|left, right| {
        let left_prio = left["priority"].as_i64().unwrap_or(100);
        let right_prio = right["priority"].as_i64().unwrap_or(100);
        left_prio.cmp(&right_prio)
    });
    steps
        .into_iter()
        .filter(|step| step["status"].as_str().unwrap_or("pending") == "pending")
        .filter(|step| !step["user_paused"].as_bool().unwrap_or(false))
        .filter(|step| {
            step["depends_on"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .all(|dependency| dependency_complete(task, dependency))
        })
        .filter_map(|step| step["id"].as_str().map(str::to_owned))
        .take(limit)
        .collect()
}

fn deadlock_reason(task: &Value) -> Option<String> {
    let steps = task["steps"].as_array()?;
    let pending = steps
        .iter()
        .filter(|step| step["status"].as_str().unwrap_or("pending") == "pending")
        .filter(|step| !step["user_paused"].as_bool().unwrap_or(false))
        .collect::<Vec<_>>();
    if pending.is_empty() {
        return None;
    }
    for step in &pending {
        for dependency in step["depends_on"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let status = steps
                .iter()
                .find(|candidate| candidate["id"].as_str() == Some(dependency))
                .and_then(|candidate| candidate["status"].as_str());
            if status.is_none()
                || matches!(
                    status,
                    Some("failed" | "blocked" | "cancelled" | "interrupted" | "retired")
                )
            {
                return Some(format!(
                    "step {} is blocked by dependency {}",
                    step["id"].as_str().unwrap_or("unknown"),
                    dependency
                ));
            }
        }
    }
    Some("pending steps form a dependency cycle or have no runnable dependency path".into())
}

struct StepOutcome {
    id: String,
    run_token: String,
    status: String,
    summary: String,
    conversation_id: String,
    error: String,
}

fn step_prompt(task: &Value, step: &Value, user_id: &str) -> String {
    let guidance = task["guidance"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|line| format!("- {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let completed = task["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["status"].as_str() == Some("completed"))
        .filter_map(|item| {
            let title = item["title"].as_str().unwrap_or_default();
            let summary = item["summary"].as_str().unwrap_or_default();
            (!summary.trim().is_empty()).then(|| format!("- {title}: {summary}"))
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Deep assessment worker execution.\nAssessment ID: {}\nExecutor user: {user_id}\nObjective: {}\nScope: {}\nAcceptance criteria:\n{}\n\nPrevious completed work:\n{}\n\nUser guidance:\n{}\n\nCurrent step {}: {}\nInstruction: {}\n\nUse the assessment tools to persist observed/inferred facts, coverage, endpoints, findings and acceptance evidence before returning. Do not invent evidence or claim unverified results.",
        task["id"].as_str().unwrap_or_default(),
        task["objective"].as_str().unwrap_or_default(),
        task["scope"].as_str().unwrap_or_default(),
        criteria_lines(task)
            .into_iter()
            .enumerate()
            .map(|(index, line)| format!("{}. {line}", index + 1))
            .collect::<Vec<_>>()
            .join("\n"),
        if completed.is_empty() {
            "- none"
        } else {
            &completed
        },
        if guidance.is_empty() {
            "- none"
        } else {
            &guidance
        },
        step["id"].as_str().unwrap_or_default(),
        step["title"].as_str().unwrap_or_default(),
        step["instruction"].as_str().unwrap_or_default(),
    )
}

async fn execute_step(
    state: &AppState,
    task_id: &str,
    owner: &str,
    task: &Value,
    step: &Value,
    run_token: String,
    mut signals: watch::Receiver<String>,
) -> StepOutcome {
    let step_id = step["id"].as_str().unwrap_or_default().to_owned();
    let call_id = format!("assessment-call-{}", uuid::Uuid::new_v4().simple());
    let prompt = step_prompt(task, step, owner);
    let _ = sqlx::query(
        "INSERT INTO deep_assessment_calls (id, task_id, step_id, tool, arguments, status, updated_at) VALUES (?, ?, ?, 'agent_step', ?, 'running', ?)",
    )
    .bind(&call_id)
    .bind(task_id)
    .bind(&step_id)
    .bind(json!({"prompt": prompt.chars().take(16_000).collect::<String>()}).to_string())
    .bind(crate::db::sqlite_time_now())
    .execute(state.db.pool())
    .await;
    let conversation_id = step["conversation_id"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let request = ChatRequest {
        conversation_id,
        message: prompt,
        model: task["model"]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        project_id: task["project_id"]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        ..Default::default()
    };
    let started = match state.runtime.start_chat(owner, request).await {
        Ok(started) => started,
        Err(error) => {
            let error = error.to_string();
            let _ = sqlx::query(
                "UPDATE deep_assessment_calls SET status = 'failed', result = ?, updated_at = ? WHERE id = ?",
            )
            .bind(error.chars().take(16_000).collect::<String>())
            .bind(crate::db::sqlite_time_now())
            .bind(&call_id)
            .execute(state.db.pool())
            .await;
            return StepOutcome {
                id: step_id,
                run_token,
                status: "failed".into(),
                summary: String::new(),
                conversation_id: String::new(),
                error,
            };
        }
    };
    let signal = tokio::select! {
        completion = started.entry.wait_completion() => {
            match completion {
                RunCompletion::Completed(response) => {
                    let summary = response.assistant_message.content.clone();
                    let conversation_id = response.conversation_id.clone();
                    let _ = sqlx::query(
                        "UPDATE deep_assessment_calls SET status = 'completed', result = ?, execution_id = ?, updated_at = ? WHERE id = ?",
                    )
                    .bind(summary.chars().take(16_000).collect::<String>())
                    .bind(&started.run_id)
                    .bind(crate::db::sqlite_time_now())
                    .bind(&call_id)
                    .execute(state.db.pool())
                    .await;
                    let _ = sqlx::query(
                        "INSERT OR REPLACE INTO deep_assessment_sessions (task_id, step_id, conversation_id) VALUES (?, ?, ?)",
                    )
                    .bind(task_id)
                    .bind(&step_id)
                    .bind(&conversation_id)
                    .execute(state.db.pool())
                    .await;
                    return StepOutcome {
                        id: step_id,
                        run_token,
                        status: "completed".into(),
                        summary: summary.chars().take(4000).collect(),
                        conversation_id,
                        error: String::new(),
                    };
                }
                RunCompletion::Failed(error) => {
                    let _ = sqlx::query(
                        "UPDATE deep_assessment_calls SET status = 'failed', result = ?, execution_id = ?, updated_at = ? WHERE id = ?",
                    )
                    .bind(error.chars().take(16_000).collect::<String>())
                    .bind(&started.run_id)
                    .bind(crate::db::sqlite_time_now())
                    .bind(&call_id)
                    .execute(state.db.pool())
                    .await;
                    return StepOutcome {
                        id: step_id,
                        run_token,
                        status: "failed".into(),
                        summary: String::new(),
                        conversation_id: started.conversation_id,
                        error,
                    };
                }
                RunCompletion::TimedOut => {
                    started.entry.cancel();
                    return StepOutcome {
                        id: step_id,
                        run_token,
                        status: "interrupted".into(),
                        summary: String::new(),
                        conversation_id: started.conversation_id,
                        error: "agent run timed out".into(),
                    };
                }
            }
        }
        changed = signals.changed() => {
            if changed.is_err() || signals.borrow().as_str() == "cancel" {
                started.entry.cancel();
                "cancel"
            } else if signals.borrow().as_str() == "pause" {
                started.entry.cancel();
                "pause"
            } else {
                started.entry.cancel();
                "cancel"
            }
        }
    };
    let _ = sqlx::query(
        "UPDATE deep_assessment_calls SET status = 'interrupted', result = ?, execution_id = ?, updated_at = ? WHERE id = ?",
    )
    .bind(format!("worker {signal}"))
    .bind(&started.run_id)
    .bind(crate::db::sqlite_time_now())
    .bind(&call_id)
    .execute(state.db.pool())
    .await;
    StepOutcome {
        id: step_id,
        run_token,
        status: "interrupted".into(),
        summary: String::new(),
        conversation_id: started.conversation_id,
        error: format!("worker {signal}"),
    }
}

fn apply_step_outcome(task: &mut Value, outcome: &StepOutcome) -> bool {
    let Some(steps) = task["steps"].as_array_mut() else {
        return false;
    };
    let Some(step) = steps
        .iter_mut()
        .find(|step| step["id"].as_str() == Some(outcome.id.as_str()))
    else {
        return false;
    };
    if step["run_token"].as_str() != Some(outcome.run_token.as_str()) {
        return false;
    }
    step["run_token"] = Value::Null;
    let attempts = step["attempts"].as_i64().unwrap_or_default() + 1;
    step["attempts"] = json!(attempts);
    if !outcome.conversation_id.is_empty() {
        step["conversation_id"] = json!(outcome.conversation_id);
    }
    if step["user_paused"].as_bool().unwrap_or(false) {
        return true;
    }
    if outcome.status == "completed" {
        step["status"] = json!("completed");
        step["summary"] = json!(outcome.summary);
        step["last_progress"] = json!(crate::db::sqlite_time_now());
    } else {
        step["status"] = json!(outcome.status);
        step["summary"] = json!(outcome.error);
    }
    true
}

async fn acceptance_blocking_reason(
    state: &AppState,
    task_id: &str,
    task: &Value,
) -> Result<Option<String>, ApiError> {
    let missing = crate::deep_assessment::discipline_from_task(task).missing_acceptance();
    if !missing.is_empty() {
        return Ok(Some(format!(
            "目标验收未达成（缺 {} 条：{}），未标记完成；逐条勾选达成并填写证据说明后可标记完成",
            missing.len(),
            missing.join("；")
        )));
    }
    if task["acceptance_mode"].as_str() == Some("per_item") {
        let criteria = criteria_lines(task);
        for (index, criterion) in criteria.iter().enumerate() {
            let row = sqlx::query(
                "SELECT mapping FROM deep_assessment_acceptance WHERE task_id = ? AND criterion = ?",
            )
            .bind(task_id)
            .bind((index + 1) as i64)
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            let Some(row) = row else {
                return Ok(Some(format!(
                    "acceptance criterion {} has no evidence mapping: {}",
                    index + 1,
                    criterion
                )));
            };
            let mapping: Value = serde_json::from_str(&row.get::<String, _>("mapping"))
                .unwrap_or_else(|_| json!({}));
            let has_facts = mapping["fact_ids"]
                .as_array()
                .is_some_and(|items| !items.is_empty());
            let has_receipts = mapping["receipt_ids"]
                .as_array()
                .is_some_and(|items| !items.is_empty());
            if mapping["needs_review"].as_bool().unwrap_or(false) || (!has_facts && !has_receipts) {
                return Ok(Some(format!(
                    "acceptance criterion {} still lacks verified evidence",
                    index + 1
                )));
            }
        }
    }
    let goals = sqlx::query(
        "SELECT goal_id, risk_class FROM deep_assessment_goals WHERE task_id = ? AND trim(risk_class) <> ''",
    )
    .bind(task_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    for goal in goals {
        let risk = goal.get::<String, _>("risk_class");
        let valid: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM deep_assessment_coverage WHERE task_id = ? AND lower(risk_area) = lower(?) AND outcome IN ('reported', 'no_issue_found', 'ruled_out', 'not_applicable') AND (outcome NOT IN ('ruled_out', 'not_applicable') OR trim(reason) <> '')",
        )
        .bind(task_id)
        .bind(&risk)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if valid == 0 {
            return Ok(Some(format!(
                "required risk class {} has no completed coverage record",
                risk
            )));
        }
    }
    Ok(None)
}

async fn run_worker(
    state: AppState,
    task_id: &str,
    signals: watch::Receiver<String>,
) -> Result<(), ApiError> {
    let max_rounds = loop {
        let Some((_, status, mut task)) = load_task(&state, task_id).await? else {
            return Ok(());
        };
        if status != "running" {
            return Ok(());
        }
        ensure_steps(&mut task);
        let expected = task["revision"].as_i64().unwrap_or_default();
        task["status"] = json!("running");
        task["run_started_at"] = task
            .get("run_started_at")
            .cloned()
            .filter(|value| !value.is_null())
            .unwrap_or_else(|| json!(crate::db::sqlite_time_now()));
        task["revision"] = json!(expected + 1);
        task["updated_at"] = json!(crate::db::sqlite_time_now());
        if persist_task_cas(&state, task_id, expected, &task).await? {
            add_event(
                &state,
                task_id,
                "",
                "started",
                "deep assessment worker started",
            )
            .await?;
            break task["max_rounds"].as_i64().unwrap_or(20).clamp(1, 100);
        }
    };
    loop {
        let signal_text = signals.borrow().as_str().to_owned();
        if signal_text == "pause" || signal_text == "cancel" {
            let Some((_, status, mut stopped_task)) = load_task(&state, task_id).await? else {
                return Ok(());
            };
            if !matches!(
                status.as_str(),
                "running" | "pausing" | "recovering" | "cancelling"
            ) {
                return Ok(());
            }
            stopped_task["status"] = json!(if signal_text == "cancel" {
                "cancelled"
            } else {
                "paused"
            });
            let expected = stopped_task["revision"].as_i64().unwrap_or_default();
            stopped_task["revision"] = json!(expected + 1);
            stopped_task["updated_at"] = json!(crate::db::sqlite_time_now());
            if !persist_task_cas(&state, task_id, expected, &stopped_task).await? {
                continue;
            }
            add_event(
                &state,
                task_id,
                "",
                if signal_text == "cancel" {
                    "cancelled"
                } else {
                    "paused"
                },
                if signal_text == "cancel" {
                    "deep assessment cancelled by operator"
                } else {
                    "deep assessment paused by operator"
                },
            )
            .await?;
            return Ok(());
        }
        let Some((owner, current_status, mut current_task)) = load_task(&state, task_id).await?
        else {
            return Ok(());
        };
        if current_status != "running" {
            return Ok(());
        }
        if let Err(error) = crate::deep_assessment::ensure_assessment_can_run(&current_task) {
            current_task["status"] = json!("paused");
            current_task["question"] = json!(error.to_string());
            current_task["summary"] = json!(error.to_string());
            if !save_task_cas(&state, task_id, &mut current_task).await? {
                continue;
            }
            add_event(&state, task_id, "", "paused", &error.to_string()).await?;
            return Ok(());
        }
        ensure_steps(&mut current_task);
        let concurrency = current_task["concurrency"]
            .as_i64()
            .unwrap_or(2)
            .clamp(1, 16) as usize;
        let ready = ready_steps(&current_task, concurrency);
        if ready.is_empty() {
            let open_pending = current_task["steps"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|step| {
                    matches!(
                        step["status"].as_str().unwrap_or("pending"),
                        "pending" | "running"
                    )
                });
            if open_pending {
                let runnable_pending =
                    current_task["steps"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|step| {
                            step["status"].as_str().unwrap_or("pending") == "pending"
                                && !step["user_paused"].as_bool().unwrap_or(false)
                        });
                if !runnable_pending {
                    current_task["status"] = json!("paused");
                    if !save_task_cas(&state, task_id, &mut current_task).await? {
                        continue;
                    }
                    add_event(
                        &state,
                        task_id,
                        "",
                        "paused",
                        "all pending assessment intents are manually paused",
                    )
                    .await?;
                    return Ok(());
                }
                let reason = deadlock_reason(&current_task)
                    .unwrap_or_else(|| "no runnable assessment steps remain".into());
                current_task["status"] = json!("blocked");
                current_task["question"] = json!(reason);
                if !save_task_cas(&state, task_id, &mut current_task).await? {
                    continue;
                }
                add_event(&state, task_id, "", "blocked", &reason).await?;
                return Ok(());
            }
            if let Some(reason) = acceptance_blocking_reason(&state, task_id, &current_task).await?
            {
                current_task["status"] = json!("blocked");
                current_task["question"] = json!(reason);
                if !save_task_cas(&state, task_id, &mut current_task).await? {
                    continue;
                }
                add_event(&state, task_id, "", "blocked", &reason).await?;
                return Ok(());
            }
            current_task["status"] = json!("completed");
            current_task["summary"] = json!(
                current_task
                    .get("summary")
                    .and_then(Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(
                        || "all acceptance steps completed with verified evidence".into()
                    )
            );
            if !save_task_cas(&state, task_id, &mut current_task).await? {
                continue;
            }
            add_event(
                &state,
                task_id,
                "",
                "completed",
                "deep assessment completed",
            )
            .await?;
            return Ok(());
        }
        let rounds = current_task["rounds"].as_i64().unwrap_or_default();
        if rounds >= max_rounds {
            let reason = format!("maximum rounds ({max_rounds}) reached before completion");
            current_task["status"] = json!("stopped_no_yield");
            current_task["question"] = json!(reason);
            if !save_task_cas(&state, task_id, &mut current_task).await? {
                continue;
            }
            add_event(&state, task_id, "", "stopped_no_yield", &reason).await?;
            return Ok(());
        }
        let mut run_tokens = HashMap::new();
        for step_id in &ready {
            let run_token = uuid::Uuid::new_v4().to_string();
            if let Some(steps) = current_task["steps"].as_array_mut()
                && let Some(step) = steps
                    .iter_mut()
                    .find(|step| step["id"].as_str() == Some(step_id.as_str()))
            {
                step["status"] = json!("running");
                step["run_token"] = json!(run_token.clone());
                step["last_progress"] = json!(crate::db::sqlite_time_now());
            }
            run_tokens.insert(step_id.clone(), run_token);
        }
        current_task["rounds"] = json!(rounds + 1);
        if !save_task_cas(&state, task_id, &mut current_task).await? {
            continue;
        }
        for step_id in &ready {
            add_event(
                &state,
                task_id,
                step_id,
                "step_started",
                "worker step started",
            )
            .await?;
        }
        let futures = ready.iter().filter_map(|step_id| {
            let run_token = run_tokens.get(step_id)?.clone();
            current_task["steps"]
                .as_array()
                .and_then(|steps| {
                    steps
                        .iter()
                        .find(|step| step["id"].as_str() == Some(step_id.as_str()))
                })
                .map(|step| {
                    execute_step(
                        &state,
                        task_id,
                        &owner,
                        &current_task,
                        step,
                        run_token,
                        signals.clone(),
                    )
                })
        });
        let outcomes = join_all(futures).await;
        let applied = loop {
            let Some((_, _, mut next_task)) = load_task(&state, task_id).await? else {
                return Ok(());
            };
            let mut applied = Vec::new();
            for (index, outcome) in outcomes.iter().enumerate() {
                if apply_step_outcome(&mut next_task, outcome) {
                    applied.push(index);
                }
            }
            let signal = signals.borrow().as_str().to_owned();
            let status = next_task["status"].as_str().unwrap_or_default().to_owned();
            let mut changed = !applied.is_empty();
            if signal == "cancel"
                && matches!(
                    status.as_str(),
                    "running" | "pausing" | "recovering" | "cancelling"
                )
            {
                next_task["status"] = json!("cancelled");
                changed = true;
            } else if signal == "pause"
                && matches!(status.as_str(), "running" | "pausing" | "recovering")
            {
                next_task["status"] = json!("paused");
                changed = true;
            } else if status == "running"
                && next_task["steps"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|step| step["status"].as_str() == Some("failed"))
            {
                next_task["status"] = json!("blocked");
                next_task["question"] = json!("one or more assessment steps failed");
                changed = true;
            }
            if !changed || save_task_cas(&state, task_id, &mut next_task).await? {
                break applied;
            }
        };
        for index in applied {
            let outcome = &outcomes[index];
            add_event(
                &state,
                task_id,
                &outcome.id,
                if outcome.status == "completed" {
                    "step_completed"
                } else {
                    "step_failed"
                },
                if outcome.error.is_empty() {
                    &outcome.summary
                } else {
                    &outcome.error
                },
            )
            .await?;
        }
        let Some((_, latest_status, _)) = load_task(&state, task_id).await? else {
            return Ok(());
        };
        if latest_status != "running" {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    async fn test_state() -> (tempfile::TempDir, AppState) {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut config = AppConfig {
            version: "test".into(),
            ..AppConfig::default()
        };
        config.database.path = temp.path().join("conversations.db").display().to_string();
        config.agent.workspace_root_dir = temp.path().join("workspace").display().to_string();
        config.server.static_dir = temp.path().join("static").display().to_string();
        let tools = temp.path().join("tools");
        std::fs::create_dir_all(&tools).expect("tools dir");
        config.security.tools_dir = tools.display().to_string();
        let state = AppState::new(config).await.expect("app state");
        (temp, state)
    }

    #[tokio::test]
    async fn persist_task_cas_rejects_stale_revisions() {
        let (_temp, state) = test_state().await;
        let now = crate::db::sqlite_time_now();
        let mut task = json!({
            "id": "assessment-1",
            "status": "draft",
            "revision": 0,
            "steps": [],
        });
        sqlx::query(
            "INSERT INTO deep_assessments (id, owner_user_id, project_id, name, status, payload, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind("assessment-1")
        .bind("owner")
        .bind("")
        .bind("Assessment")
        .bind("draft")
        .bind(task.to_string())
        .bind(&now)
        .execute(state.db.pool())
        .await
        .expect("insert assessment");

        assert!(save_task_cas(&state, "assessment-1", &mut task).await.unwrap());
        let mut stale = task.clone();
        stale["status"] = json!("stale");
        stale["revision"] = json!(2);
        assert!(
            !persist_task_cas(&state, "assessment-1", 0, &stale)
                .await
                .unwrap()
        );
        let stored: (String, String) =
            sqlx::query_as("SELECT status, payload FROM deep_assessments WHERE id = ?")
                .bind("assessment-1")
                .fetch_one(state.db.pool())
                .await
                .unwrap();
        assert_eq!(stored.0, "draft");
        let payload: Value = serde_json::from_str(&stored.1).unwrap();
        assert_eq!(payload["revision"], 1);
        assert_eq!(payload["status"], "draft");
    }

    #[test]
    fn step_outcomes_require_the_current_run_token() {
        let outcome = StepOutcome {
            id: "step-1".into(),
            run_token: "run-a".into(),
            status: "completed".into(),
            summary: "done".into(),
            conversation_id: "conversation-1".into(),
            error: String::new(),
        };
        let mut current = json!({
            "steps": [{
                "id": "step-1",
                "status": "running",
                "run_token": "run-a",
                "attempts": 0,
            }],
        });
        assert!(apply_step_outcome(&mut current, &outcome));
        assert_eq!(current["steps"][0]["status"], "completed");
        assert!(current["steps"][0]["run_token"].is_null());
        assert_eq!(current["steps"][0]["attempts"], 1);

        let mut replaced = json!({
            "steps": [{
                "id": "step-1",
                "status": "running",
                "run_token": "run-b",
                "attempts": 0,
            }],
        });
        assert!(!apply_step_outcome(&mut replaced, &outcome));
        assert_eq!(replaced["steps"][0]["status"], "running");
        assert_eq!(replaced["steps"][0]["attempts"], 0);
    }

    #[tokio::test]
    async fn restart_recovery_interrupts_running_steps_and_finalizes_pending_stops() {
        let (_temp, state) = test_state().await;
        let now = crate::db::sqlite_time_now();
        let running = json!({
            "id": "assessment-running",
            "status": "running",
            "revision": 0,
            "steps": [
                {
                    "id": "step-1",
                    "status": "running",
                    "run_token": "old-run-token",
                    "attempts": 0
                },
                {
                    "id": "step-2",
                    "status": "pending",
                    "depends_on": ["step-1"],
                    "attempts": 0
                }
            ]
        });
        let cancelling = json!({
            "id": "assessment-cancelling",
            "status": "cancelling",
            "revision": 0,
            "steps": [{
                "id": "step-1",
                "status": "running",
                "run_token": "old-run-token",
                "attempts": 0
            }]
        });
        for (id, status, payload) in [
            ("assessment-running", "running", running),
            ("assessment-cancelling", "cancelling", cancelling),
        ] {
            sqlx::query(
                "INSERT INTO deep_assessments (id, owner_user_id, project_id, name, status, payload, updated_at) VALUES (?, 'owner', '', ?, ?, ?, ?)",
            )
            .bind(id)
            .bind(id)
            .bind(status)
            .bind(payload.to_string())
            .bind(&now)
            .execute(state.db.pool())
            .await
            .expect("insert assessment");
            sqlx::query(
                "INSERT INTO deep_assessment_calls (id, task_id, step_id, tool, arguments, status, updated_at) VALUES (?, ?, 'step-1', 'agent_step', '{}', 'running', ?)",
            )
            .bind(format!("call-{id}"))
            .bind(id)
            .bind(&now)
            .execute(state.db.pool())
            .await
            .expect("insert call");
        }

        recover_interrupted_tasks(&state)
            .await
            .expect("recover assessments");

        let (status, payload): (String, String) =
            sqlx::query_as("SELECT status, payload FROM deep_assessments WHERE id = 'assessment-running'")
                .fetch_one(state.db.pool())
                .await
                .expect("load running assessment");
        assert_eq!(status, "paused");
        let payload: Value = serde_json::from_str(&payload).expect("payload");
        assert_eq!(payload["steps"][0]["status"], "interrupted");
        assert!(payload["steps"][0]["run_token"].is_null());
        assert_eq!(payload["steps"][0]["attempts"], 1);
        assert_eq!(payload["steps"][1]["status"], "pending");
        assert_eq!(payload["revision"], 1);
        let call_status: String = sqlx::query_scalar(
            "SELECT status FROM deep_assessment_calls WHERE task_id = 'assessment-running'",
        )
        .fetch_one(state.db.pool())
        .await
        .expect("call status");
        assert_eq!(call_status, "interrupted");

        let status: String =
            sqlx::query_scalar("SELECT status FROM deep_assessments WHERE id = 'assessment-cancelling'")
                .fetch_one(state.db.pool())
                .await
                .expect("load cancelling assessment");
        assert_eq!(status, "cancelled");

        recover_interrupted_tasks(&state)
            .await
            .expect("idempotent recovery");
        let revision: i64 = sqlx::query_scalar(
            "SELECT COALESCE(json_extract(payload, '$.revision'), 0) FROM deep_assessments WHERE id = 'assessment-running'",
        )
        .fetch_one(state.db.pool())
        .await
        .expect("revision");
        assert_eq!(revision, 1);
    }
}
