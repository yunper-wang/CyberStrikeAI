use axum::Json;
use axum::extract::{Query, State};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

use crate::db::DatabaseError;
use crate::server::{ApiError, AppState, Authenticated};

const READ_LIMIT: i64 = 150;

#[derive(Debug, Deserialize, Default)]
pub struct NotificationQuery {
    since: Option<String>,
    limit: Option<usize>,
    lang: Option<String>,
}

fn parse_since(raw: Option<&str>) -> i64 {
    let raw = raw.unwrap_or_default().trim();
    if let Ok(value) = raw.parse::<i64>()
        && value > 0
    {
        return value;
    }
    if let Ok(value) = DateTime::parse_from_rfc3339(raw) {
        return value.timestamp_millis();
    }
    (Utc::now() - Duration::hours(24)).timestamp_millis()
}

fn timestamp_from_unix(seconds: i64) -> String {
    DateTime::<Utc>::from_timestamp(seconds, 0)
        .map(|value| value.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_else(|| Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

fn text(english: bool, chinese: &str, english_text: &str) -> String {
    if english {
        english_text.to_owned()
    } else {
        chinese.to_owned()
    }
}

fn level_for_severity(severity: &str) -> &'static str {
    match severity.trim().to_ascii_lowercase().as_str() {
        "critical" | "high" => "p0",
        "medium" => "p1",
        _ => "p2",
    }
}

async fn conversation_access(
    state: &AppState,
    authenticated: &Authenticated,
    conversation_id: &str,
) -> Result<bool, ApiError> {
    if authenticated.0.scope == "all" {
        return Ok(true);
    }
    if conversation_id.trim().is_empty() {
        return Ok(false);
    }
    match crate::access::ensure_conversation_access(
        state,
        &authenticated.0,
        conversation_id,
        None,
        crate::access::MissingResource::Allow,
    )
    .await
    {
        Ok(()) => Ok(true),
        Err(ApiError::Forbidden(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn can_access_vulnerability(
    state: &AppState,
    authenticated: &Authenticated,
    owner_user_id: &str,
    project_id: &str,
    conversation_id: &str,
) -> Result<bool, ApiError> {
    if authenticated.0.scope == "all" {
        return Ok(true);
    }
    if owner_user_id == authenticated.0.user.id {
        return Ok(true);
    }
    if !project_id.is_empty() {
        match crate::access::ensure_project_access(
            state,
            &authenticated.0,
            project_id,
            None,
            crate::access::MissingResource::Allow,
        )
        .await
        {
            Ok(()) => return Ok(true),
            Err(ApiError::Forbidden(_)) => {}
            Err(error) => return Err(error),
        }
    }
    conversation_access(state, authenticated, conversation_id).await
}

async fn read_event_ids(
    state: &AppState,
    user_id: &str,
) -> Result<std::collections::HashSet<String>, ApiError> {
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT event_id FROM notification_reads_by_user WHERE user_id = ?",
    )
    .bind(user_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(rows.into_iter().collect())
}

pub async fn notification_summary(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<NotificationQuery>,
) -> Result<Json<Value>, ApiError> {
    let english = query
        .lang
        .as_deref()
        .is_some_and(|language| language.trim().to_ascii_lowercase().starts_with("en"));
    let since_ms = parse_since(query.since.as_deref());
    let since_sec = (since_ms / 1000).saturating_sub(1);
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let read_ids = read_event_ids(&state, &authenticated.0.user.id).await?;
    let mut items = Vec::<Value>::new();
    let mut counts = serde_json::Map::new();
    let mut hitl_count = 0_usize;
    let mut failed_executions = 0_usize;
    let mut c2_online = 0_usize;

    if authenticated.0.has_permission("hitl:read") {
        let rows = sqlx::query(
            r#"
            SELECT id, conversation_id, tool_name,
                   COALESCE(CAST(strftime('%s', created_at) AS INTEGER), 0) AS created_sec
            FROM hitl_interrupts
            WHERE status = 'pending'
            ORDER BY created_at DESC
            LIMIT ?
            "#,
        )
        .bind(limit as i64)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        for row in rows {
            let conversation_id: String = row.get("conversation_id");
            if !conversation_access(&state, &authenticated, &conversation_id).await? {
                continue;
            }
            let tool_name: String = row.get("tool_name");
            let id: String = row.get("id");
            let desc = if tool_name.trim().is_empty() {
                text(
                    english,
                    &format!("会话 {conversation_id} 的审批中断待处理"),
                    &format!("Conversation {conversation_id} has pending HITL approval"),
                )
            } else {
                text(
                    english,
                    &format!("工具 {tool_name} 等待审批"),
                    &format!("Tool {tool_name} is waiting for approval"),
                )
            };
            items.push(json!({
                "id": format!("hitl:{id}"),
                "level": "p0",
                "type": "hitl_pending",
                "title": text(english, "HITL 待审批", "HITL Pending Approval"),
                "desc": desc,
                "ts": timestamp_from_unix(row.get("created_sec")),
                "count": 1,
                "actionable": true,
                "read": false,
                "conversationId": conversation_id,
                "interruptId": id,
            }));
            hitl_count += 1;
        }
    }

    let (mut critical, mut high, mut medium, mut low, mut info) = (0_usize, 0, 0, 0, 0);
    if authenticated.0.has_permission("vulnerability:read") {
        let rows = sqlx::query(
            r#"
            SELECT id, title, severity, COALESCE(conversation_id, '') AS conversation_id,
                   COALESCE(project_id, '') AS project_id,
                   COALESCE(owner_user_id, '') AS owner_user_id,
                   COALESCE(CAST(strftime('%s', created_at) AS INTEGER), 0) AS created_sec
            FROM vulnerabilities
            WHERE CAST(strftime('%s', created_at) AS INTEGER) > ?
            ORDER BY created_at DESC LIMIT ?
            "#,
        )
        .bind(since_sec)
        .bind(limit as i64)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        for row in rows {
            if !can_access_vulnerability(
                &state,
                &authenticated,
                &row.get::<String, _>("owner_user_id"),
                &row.get::<String, _>("project_id"),
                &row.get::<String, _>("conversation_id"),
            )
            .await?
            {
                continue;
            }
            let severity = row.get::<String, _>("severity");
            match severity.to_ascii_lowercase().as_str() {
                "critical" => critical += 1,
                "high" => high += 1,
                "medium" => medium += 1,
                "low" => low += 1,
                _ => info += 1,
            }
            let id: String = row.get("id");
            items.push(json!({
                "id": format!("vuln:{id}"),
                "level": level_for_severity(&severity),
                "type": "vulnerability",
                "title": row.get::<String, _>("title"),
                "desc": text(english, &format!("发现 {severity} 级别漏洞"), &format!("New {severity} severity vulnerability")),
                "ts": timestamp_from_unix(row.get("created_sec")),
                "count": 1,
                "actionable": false,
                "read": read_ids.contains(&format!("vuln:{id}")),
                "conversationId": row.get::<String, _>("conversation_id"),
                "vulnerabilityId": id,
            }));
        }
    }

    let rows = sqlx::query(
        r#"
        SELECT id, tool_name, COALESCE(conversation_id, '') AS conversation_id,
               COALESCE(owner_user_id, '') AS owner_user_id,
               COALESCE(CAST(strftime('%s', start_time) AS INTEGER), 0) AS created_sec
        FROM tool_executions
        WHERE status = 'failed' AND CAST(strftime('%s', start_time) AS INTEGER) > ?
        ORDER BY start_time DESC LIMIT ?
        "#,
    )
    .bind(since_sec)
    .bind(limit as i64)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    for row in rows {
        let conversation_id: String = row.get("conversation_id");
        if authenticated.0.scope != "all"
            && row.get::<String, _>("owner_user_id") != authenticated.0.user.id
            && !conversation_access(&state, &authenticated, &conversation_id).await?
        {
            continue;
        }
        let id: String = row.get("id");
        let tool_name: String = row.get("tool_name");
        items.push(json!({
            "id": format!("exec_failed:{id}"),
            "level": "p0",
            "type": "task_failed",
            "title": text(english, "任务执行失败", "Task Execution Failed"),
            "desc": text(english, &format!("工具 {tool_name} 执行失败"), &format!("Tool {tool_name} execution failed")),
            "ts": timestamp_from_unix(row.get("created_sec")),
            "count": 1,
            "actionable": false,
            "read": read_ids.contains(&format!("exec_failed:{id}")),
            "conversationId": conversation_id,
            "executionId": id,
        }));
        failed_executions += 1;
    }

    if authenticated.0.has_permission("c2:read") {
        let rows = sqlx::query(
            r#"
            SELECT id, COALESCE(session_id, '') AS session_id, message,
                   COALESCE(CAST(strftime('%s', created_at) AS INTEGER), 0) AS created_sec
            FROM c2_events
            WHERE category IN ('session_online', 'session.new', 'agent.online')
              AND CAST(strftime('%s', created_at) AS INTEGER) > ?
            ORDER BY created_at DESC LIMIT ?
            "#,
        )
        .bind(since_sec)
        .bind(limit as i64)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if authenticated.0.scope == "all" {
            for row in rows {
                let id: String = row.get("id");
                let session_id: String = row.get("session_id");
                items.push(json!({
                    "id": format!("c2evt:{id}"),
                    "level": "p0",
                    "type": "c2_session_online",
                    "title": text(english, "C2 新会话上线", "C2 new session online"),
                    "desc": row.get::<String, _>("message"),
                    "ts": timestamp_from_unix(row.get("created_sec")),
                    "count": 1,
                    "actionable": false,
                    "read": read_ids.contains(&format!("c2evt:{id}")),
                    "sessionId": session_id,
                }));
                c2_online += 1;
            }
        }
    }

    items.retain(|item| {
        item["actionable"].as_bool().unwrap_or(false) || !item["read"].as_bool().unwrap_or(false)
    });
    items.sort_by(|left, right| {
        right["ts"]
            .as_str()
            .unwrap_or_default()
            .cmp(left["ts"].as_str().unwrap_or_default())
    });
    items.truncate(limit);
    let p0_count = items.iter().filter(|item| item["level"] == "p0").count();
    let unread_count = items.len();
    counts.insert("hitlPending".into(), json!(hitl_count));
    counts.insert("newCriticalVulns".into(), json!(critical));
    counts.insert("newHighVulns".into(), json!(high));
    counts.insert("newMediumVulns".into(), json!(medium));
    counts.insert("newLowVulns".into(), json!(low));
    counts.insert("newInfoVulns".into(), json!(info));
    counts.insert("failedExecutions".into(), json!(failed_executions));
    counts.insert("longRunningTasks".into(), json!(0));
    counts.insert("completedTasks".into(), json!(0));
    counts.insert("c2SessionOnline".into(), json!(c2_online));
    Ok(Json(json!({
        "sinceMs": since_ms.max(1),
        "generatedAt": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "p0Count": p0_count,
        "unreadCount": unread_count,
        "counts": counts,
        "items": items,
    })))
}

fn markable_event_id(value: &str) -> Option<&str> {
    let value = value.trim();
    [
        "vuln:",
        "exec_failed:",
        "task_long:",
        "task_completed:",
        "c2evt:",
    ]
    .iter()
    .any(|prefix| value.starts_with(prefix))
    .then_some(value)
}

pub async fn mark_notifications_read(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let event_ids = payload
        .get("eventIds")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if event_ids.is_empty() {
        return Ok(Json(json!({ "ok": true, "marked": 0 })));
    }
    let now = crate::db::sqlite_time_now();
    let mut marked = 0_usize;
    for raw in event_ids {
        let Some(event_id) = raw.as_str().and_then(markable_event_id) else {
            continue;
        };
        sqlx::query(
            r#"
            INSERT INTO notification_reads_by_user (user_id, event_id, read_at)
            VALUES (?, ?, ?)
            ON CONFLICT(user_id, event_id) DO UPDATE SET read_at = excluded.read_at
            "#,
        )
        .bind(&authenticated.0.user.id)
        .bind(event_id)
        .bind(&now)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        marked += 1;
    }
    sqlx::query(
        r#"
        DELETE FROM notification_reads_by_user
        WHERE user_id = ? AND event_id NOT IN (
            SELECT event_id FROM notification_reads_by_user
            WHERE user_id = ? ORDER BY read_at DESC, rowid DESC LIMIT ?
        )
        "#,
    )
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
    .bind(READ_LIMIT)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "ok": true, "marked": marked })))
}
