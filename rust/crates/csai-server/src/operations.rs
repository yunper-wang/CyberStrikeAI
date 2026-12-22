use std::collections::BTreeMap;

use chrono::{Duration, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::Row;

use crate::db::{Database, DatabaseError};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditLog {
    pub id: String,
    pub created_at: String,
    pub level: String,
    pub category: String,
    pub action: String,
    pub result: String,
    pub actor: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub session_hint: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub client_ip: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub user_agent: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub resource_type: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub resource_id: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct AuditFilter {
    pub actor: String,
    pub level: String,
    pub category: String,
    pub action: String,
    pub result: String,
    pub q: String,
    pub since: String,
    pub until: String,
    pub resource_type: String,
    pub resource_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecution {
    pub id: String,
    pub tool_name: String,
    pub arguments: Value,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    pub start_time: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub partial_output: String,
    pub partial_output_bytes: i64,
    pub partial_output_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial_output_updated_at: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub conversation_id: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ToolStats {
    #[serde(rename = "toolName")]
    pub tool_name: String,
    #[serde(rename = "totalCalls")]
    pub total_calls: i64,
    #[serde(rename = "successCalls")]
    pub success_calls: i64,
    #[serde(rename = "failedCalls")]
    pub failed_calls: i64,
    #[serde(rename = "blockedCalls")]
    pub blocked_calls: i64,
    #[serde(rename = "lastCallTime", skip_serializing_if = "Option::is_none")]
    pub last_call_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UsageSummary {
    pub events: i64,
    pub model_calls: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
    pub cache_write_tokens: i64,
    pub cached_tokens: i64,
    pub reasoning_tokens: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageBreakdown {
    pub key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(flatten)]
    pub usage: UsageSummary,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageRecord {
    pub id: String,
    pub process_detail_id: String,
    pub message_id: String,
    pub conversation_id: String,
    pub source: String,
    pub orchestration: String,
    pub reason: String,
    pub model: String,
    pub model_calls: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
    pub cache_write_tokens: i64,
    pub cached_tokens: i64,
    pub reasoning_tokens: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessDetail {
    pub id: String,
    pub message_id: String,
    pub conversation_id: String,
    pub event_type: String,
    pub message: String,
    pub data: Value,
    pub created_at: String,
}

impl ProcessDetail {
    pub fn client_value(&self, summary: bool) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or_else(|_| json!({}));
        if !summary {
            return value;
        }
        let message_len = self.message.chars().count();
        let event_type = self.event_type.as_str();
        match event_type {
            "thinking" | "reasoning_chain" => {
                if message_len > 1200 {
                    value["message"] = Value::String(String::new());
                    if let Some(data) = value.get_mut("data").and_then(Value::as_object_mut) {
                        data.insert("_payloadDeferred".into(), Value::Bool(true));
                        data.insert("_textLength".into(), json!(message_len));
                    }
                }
            }
            "tool_call" => {
                let args_len = value
                    .pointer("/data/argumentsObj")
                    .or_else(|| value.pointer("/data/arguments"))
                    .map(|args| args.to_string().chars().count())
                    .unwrap_or(0);
                if args_len > 2000
                    && let Some(data) = value.get_mut("data").and_then(Value::as_object_mut)
                {
                    data.remove("arguments");
                    data.remove("argumentsObj");
                    data.insert("_argsDeferred".into(), Value::Bool(true));
                    data.insert("_hasPayload".into(), Value::Bool(true));
                    data.insert("_textLength".into(), json!(args_len));
                }
            }
            "tool_result" => {
                let result_len = value
                    .pointer("/data/result")
                    .or_else(|| value.pointer("/data/resultPreview"))
                    .map(|result| result.to_string().chars().count())
                    .unwrap_or(message_len);
                if result_len > 4000 {
                    value["message"] = Value::String(String::new());
                    if let Some(data) = value.get_mut("data").and_then(Value::as_object_mut) {
                        data.remove("result");
                        data.remove("resultPreview");
                        data.insert("_payloadDeferred".into(), Value::Bool(true));
                        data.insert("_hasPayload".into(), Value::Bool(true));
                        data.insert("_textLength".into(), json!(result_len));
                    }
                }
            }
            _ => {}
        }
        value
    }
}

impl Database {
    pub async fn list_audit_logs(
        &self,
        filter: &AuditFilter,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<AuditLog>, i64), DatabaseError> {
        let pattern = format!("%{}%", filter.q);
        let rows = sqlx::query(
            r#"
            SELECT * FROM audit_logs
            WHERE (? = '' OR actor = ?)
              AND (? = '' OR level = ?)
              AND (? = '' OR category = ?)
              AND (? = '' OR action = ?)
              AND (? = '' OR result = ?)
              AND (? = '' OR message LIKE ? OR COALESCE(detail_json, '') LIKE ?)
              AND (? = '' OR created_at >= ?)
              AND (? = '' OR created_at <= ?)
              AND (? = '' OR resource_type = ?)
              AND (? = '' OR resource_id = ?)
            ORDER BY created_at DESC, rowid DESC
            LIMIT ? OFFSET ?
            "#,
        )
        .bind(&filter.actor)
        .bind(&filter.actor)
        .bind(&filter.level)
        .bind(&filter.level)
        .bind(&filter.category)
        .bind(&filter.category)
        .bind(&filter.action)
        .bind(&filter.action)
        .bind(&filter.result)
        .bind(&filter.result)
        .bind(&filter.q)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&filter.since)
        .bind(&filter.since)
        .bind(&filter.until)
        .bind(&filter.until)
        .bind(&filter.resource_type)
        .bind(&filter.resource_type)
        .bind(&filter.resource_id)
        .bind(&filter.resource_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(self.pool())
        .await?;
        let total = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT COUNT(*) FROM audit_logs
            WHERE (? = '' OR actor = ?)
              AND (? = '' OR level = ?)
              AND (? = '' OR category = ?)
              AND (? = '' OR action = ?)
              AND (? = '' OR result = ?)
              AND (? = '' OR message LIKE ? OR COALESCE(detail_json, '') LIKE ?)
              AND (? = '' OR created_at >= ?)
              AND (? = '' OR created_at <= ?)
              AND (? = '' OR resource_type = ?)
              AND (? = '' OR resource_id = ?)
            "#,
        )
        .bind(&filter.actor)
        .bind(&filter.actor)
        .bind(&filter.level)
        .bind(&filter.level)
        .bind(&filter.category)
        .bind(&filter.category)
        .bind(&filter.action)
        .bind(&filter.action)
        .bind(&filter.result)
        .bind(&filter.result)
        .bind(&filter.q)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&filter.since)
        .bind(&filter.since)
        .bind(&filter.until)
        .bind(&filter.until)
        .bind(&filter.resource_type)
        .bind(&filter.resource_type)
        .bind(&filter.resource_id)
        .bind(&filter.resource_id)
        .fetch_one(self.pool())
        .await?;
        Ok((rows.into_iter().map(audit_from_row).collect(), total))
    }

    pub async fn get_audit_log(&self, id: &str) -> Result<Option<AuditLog>, DatabaseError> {
        let row = sqlx::query("SELECT * FROM audit_logs WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        Ok(row.map(audit_from_row))
    }

    pub async fn audit_summary(&self, filter: &AuditFilter) -> Result<Value, DatabaseError> {
        let (_, total) = self.list_audit_logs(filter, 1, 0).await?;
        let mut failed = filter.clone();
        failed.result = "failure".into();
        let (_, failures) = self.list_audit_logs(&failed, 1, 0).await?;
        let since = (Utc::now() - Duration::days(7))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        let mut recent = filter.clone();
        recent.since = recent.since.max(since);
        let (_, recent_7d) = self.list_audit_logs(&recent, 1, 0).await?;
        Ok(json!({
            "total": total,
            "failures": failures,
            "recent_7d": recent_7d,
            "has_filters": !filter.category.is_empty() || !filter.action.is_empty()
                || !filter.result.is_empty() || !filter.q.is_empty()
                || !filter.since.is_empty() || !filter.until.is_empty()
                || !filter.resource_type.is_empty() || !filter.resource_id.is_empty(),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list_tool_executions(
        &self,
        user_id: &str,
        scope: &str,
        status: &str,
        tool: &str,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<ToolExecution>, i64), DatabaseError> {
        let access = r#"
            (? = 'all'
             OR COALESCE(te.owner_user_id, '') = ?
             OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra
                        WHERE ra.user_id = ? AND ra.resource_type = 'conversation'
                          AND ra.resource_id = te.conversation_id)
             OR (COALESCE(te.conversation_id, '') != '' AND EXISTS (
                    SELECT 1 FROM conversations c
                    LEFT JOIN projects p ON p.id = c.project_id
                    WHERE c.id = te.conversation_id
                      AND (COALESCE(c.owner_user_id, '') = ?
                           OR COALESCE(p.owner_user_id, '') = ?
                           OR EXISTS (
                               SELECT 1 FROM rbac_resource_assignments pa
                               WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                 AND pa.resource_id = p.id
                           ))
               )))
        "#;
        let rows = sqlx::query(&format!(
            r#"
            SELECT te.* FROM tool_executions te
            WHERE {access}
              AND (? = '' OR te.status = ?)
              AND (? = '' OR te.tool_name LIKE ?)
            ORDER BY te.start_time DESC, te.rowid DESC
            LIMIT ? OFFSET ?
            "#
        ))
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(status)
        .bind(status)
        .bind(tool)
        .bind(format!("%{tool}%"))
        .bind(limit)
        .bind(offset)
        .fetch_all(self.pool())
        .await?;
        let total = sqlx::query_scalar::<_, i64>(&format!(
            r#"
            SELECT COUNT(*) FROM tool_executions te
            WHERE {access}
              AND (? = '' OR te.status = ?)
              AND (? = '' OR te.tool_name LIKE ?)
            "#
        ))
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(status)
        .bind(status)
        .bind(tool)
        .bind(format!("%{tool}%"))
        .fetch_one(self.pool())
        .await?;
        Ok((rows.into_iter().map(execution_from_row).collect(), total))
    }

    pub async fn tool_stats(
        &self,
        user_id: &str,
        scope: &str,
    ) -> Result<(Value, Vec<ToolStats>), DatabaseError> {
        let (executions, total) = self
            .list_tool_executions(user_id, scope, "", "", 10_000, 0)
            .await?;
        let mut stats: BTreeMap<String, ToolStats> = BTreeMap::new();
        let mut total_calls = 0_i64;
        let mut success_calls = 0_i64;
        let mut failed_calls = 0_i64;
        let mut blocked_calls = 0_i64;
        let mut last_call: Option<String> = None;
        for execution in executions {
            total_calls += 1;
            let entry = stats
                .entry(execution.tool_name.clone())
                .or_insert_with(|| ToolStats {
                    tool_name: execution.tool_name.clone(),
                    ..Default::default()
                });
            entry.total_calls += 1;
            match execution.status.as_str() {
                "completed" => {
                    success_calls += 1;
                    entry.success_calls += 1;
                }
                "blocked" => {
                    blocked_calls += 1;
                    entry.blocked_calls += 1;
                }
                "failed" | "hard_timeout" | "orphaned" => {
                    failed_calls += 1;
                    entry.failed_calls += 1;
                }
                _ => {}
            }
            if entry
                .last_call_time
                .as_ref()
                .is_none_or(|current| execution.start_time > *current)
            {
                entry.last_call_time = Some(execution.start_time.clone());
            }
            if last_call
                .as_ref()
                .is_none_or(|current| execution.start_time > *current)
            {
                last_call = Some(execution.start_time);
            }
        }
        let mut top: Vec<_> = stats.into_values().collect();
        top.sort_by_key(|item| std::cmp::Reverse(item.total_calls));
        top.truncate(6);
        Ok((
            json!({
                "totalCalls": total_calls,
                "successCalls": success_calls,
                "failedCalls": failed_calls,
                "blockedCalls": blocked_calls,
                "lastCallTime": last_call,
                "toolCount": top.len(),
                "total": total,
            }),
            top,
        ))
    }

    pub async fn token_usage_stats(
        &self,
        user_id: &str,
        scope: &str,
        conversation_id: &str,
        project_id: &str,
        days: i64,
        limit: i64,
    ) -> Result<Value, DatabaseError> {
        let since = format!("-{} days", days.saturating_sub(1));
        let access = r#"
            (? = 'all'
             OR EXISTS (SELECT 1 FROM conversations c
                        LEFT JOIN projects p ON p.id = c.project_id
                        WHERE c.id = u.conversation_id
                          AND (COALESCE(c.owner_user_id, '') = ?
                               OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra
                                          WHERE ra.user_id = ? AND ra.resource_type = 'conversation'
                                            AND ra.resource_id = c.id)
                               OR COALESCE(p.owner_user_id, '') = ?
                               OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa
                                          WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                            AND pa.resource_id = p.id))))
        "#;
        let base_where = format!(
            r#"
            WHERE {access}
              AND (? = '' OR u.conversation_id = ?)
              AND (? = '' OR COALESCE(u.project_id, '') = ?)
              AND datetime(u.created_at) >= datetime('now', ?)
            "#
        );
        let summary = self
            .usage_summary_query(
                &format!(
                    "SELECT {} FROM model_token_usage u {base_where}",
                    usage_columns()
                ),
                scope,
                user_id,
                conversation_id,
                project_id,
                &since,
            )
            .await?;
        let today = self
            .usage_summary_query(
                &format!(
                    "SELECT {} FROM model_token_usage u {base_where} AND date(u.created_at) = date('now')",
                    usage_columns()
                ),
                scope,
                user_id,
                conversation_id,
                project_id,
                &since,
            )
            .await?;
        let by_day = self
            .usage_breakdown_query(
                "date(u.created_at)",
                "GROUP BY date(u.created_at) ORDER BY date(u.created_at) DESC",
                scope,
                user_id,
                conversation_id,
                project_id,
                &since,
            )
            .await?;
        let by_model = self
            .usage_breakdown_query(
                "COALESCE(NULLIF(u.model, ''), 'unknown')",
                "GROUP BY u.model ORDER BY SUM(u.total_tokens) DESC",
                scope,
                user_id,
                conversation_id,
                project_id,
                &since,
            )
            .await?;
        let by_orchestration = self
            .usage_breakdown_query(
                "COALESCE(NULLIF(u.orchestration, ''), 'default')",
                "GROUP BY u.orchestration ORDER BY SUM(u.total_tokens) DESC",
                scope,
                user_id,
                conversation_id,
                project_id,
                &since,
            )
            .await?;
        let recent_rows = sqlx::query(&format!(
            r#"
            SELECT u.* FROM model_token_usage u
            {base_where}
            ORDER BY u.created_at DESC LIMIT ?
            "#
        ))
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(conversation_id)
        .bind(conversation_id)
        .bind(project_id)
        .bind(project_id)
        .bind(&since)
        .bind(limit)
        .fetch_all(self.pool())
        .await?;
        Ok(json!({
            "summary": summary,
            "today": today,
            "byDay": by_day,
            "byModel": by_model,
            "byOrchestration": by_orchestration,
            "recent": recent_rows.into_iter().map(usage_from_row).collect::<Vec<_>>(),
        }))
    }

    async fn usage_summary_query(
        &self,
        sql: &str,
        scope: &str,
        user_id: &str,
        conversation_id: &str,
        project_id: &str,
        since: &str,
    ) -> Result<UsageSummary, DatabaseError> {
        let row = sqlx::query(sql)
            .bind(scope)
            .bind(user_id)
            .bind(user_id)
            .bind(user_id)
            .bind(user_id)
            .bind(conversation_id)
            .bind(conversation_id)
            .bind(project_id)
            .bind(project_id)
            .bind(since)
            .fetch_one(self.pool())
            .await?;
        Ok(summary_from_row(&row))
    }

    #[allow(clippy::too_many_arguments)]
    async fn usage_breakdown_query(
        &self,
        key_expression: &str,
        suffix: &str,
        scope: &str,
        user_id: &str,
        conversation_id: &str,
        project_id: &str,
        since: &str,
    ) -> Result<Vec<UsageBreakdown>, DatabaseError> {
        let sql = format!(
            r#"
            SELECT {key_expression} AS key,
                   {columns}
            FROM model_token_usage u
            WHERE (? = 'all'
                   OR EXISTS (SELECT 1 FROM conversations c
                              LEFT JOIN projects p ON p.id = c.project_id
                              WHERE c.id = u.conversation_id
                                AND (COALESCE(c.owner_user_id, '') = ?
                                     OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra
                                                WHERE ra.user_id = ? AND ra.resource_type = 'conversation'
                                                  AND ra.resource_id = c.id)
                                     OR COALESCE(p.owner_user_id, '') = ?
                                     OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa
                                                WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                                  AND pa.resource_id = p.id))))
              AND (? = '' OR u.conversation_id = ?)
              AND (? = '' OR COALESCE(u.project_id, '') = ?)
              AND datetime(u.created_at) >= datetime('now', ?)
            {suffix} LIMIT 100
            "#,
            columns = usage_columns()
        );
        let rows = sqlx::query(&sql)
            .bind(scope)
            .bind(user_id)
            .bind(user_id)
            .bind(user_id)
            .bind(user_id)
            .bind(conversation_id)
            .bind(conversation_id)
            .bind(project_id)
            .bind(project_id)
            .bind(since)
            .fetch_all(self.pool())
            .await?;
        Ok(rows
            .into_iter()
            .map(|row| UsageBreakdown {
                key: row.get("key"),
                label: row.get("key"),
                usage: summary_from_row(&row),
            })
            .collect())
    }

    pub async fn message_process_details(
        &self,
        message_id: &str,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<ProcessDetail>, i64), DatabaseError> {
        let rows = sqlx::query(
            r#"
            SELECT id, message_id, conversation_id, event_type, message, data, created_at
            FROM process_details WHERE message_id = ?
            ORDER BY created_at ASC, rowid ASC LIMIT ? OFFSET ?
            "#,
        )
        .bind(message_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(self.pool())
        .await?;
        let total = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM process_details WHERE message_id = ?",
        )
        .bind(message_id)
        .fetch_one(self.pool())
        .await?;
        Ok((
            rows.into_iter().map(process_detail_from_row).collect(),
            total,
        ))
    }

    pub async fn get_process_detail(
        &self,
        id: &str,
    ) -> Result<Option<ProcessDetail>, DatabaseError> {
        let row = sqlx::query(
            "SELECT id, message_id, conversation_id, event_type, message, data, created_at FROM process_details WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map(process_detail_from_row))
    }

    pub async fn add_process_detail(
        &self,
        message_id: &str,
        conversation_id: &str,
        event_type: &str,
        message: &str,
        data: &Value,
    ) -> Result<String, DatabaseError> {
        let serialized = serde_json::to_string(data).unwrap_or_else(|_| "{}".into());
        let previous = sqlx::query(
            r#"
            SELECT id, event_type, COALESCE(message, '') AS message, COALESCE(data, '') AS data
            FROM process_details
            WHERE message_id = ?
            ORDER BY created_at DESC, rowid DESC
            LIMIT 1
            "#,
        )
        .bind(message_id)
        .fetch_optional(self.pool())
        .await?;
        if let Some(row) = previous {
            let same = row.get::<String, _>("event_type") == event_type
                && row.get::<String, _>("message") == message
                && row.get::<String, _>("data") == serialized;
            if same {
                return Ok(row.get("id"));
            }
        }
        let id = uuid::Uuid::new_v4().to_string();
        let now = crate::db::sqlite_time_now();
        sqlx::query(
            r#"
            INSERT INTO process_details
                (id, message_id, conversation_id, event_type, message, data, created_at)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&id)
        .bind(message_id)
        .bind(conversation_id)
        .bind(event_type)
        .bind(message)
        .bind(serialized)
        .bind(now)
        .execute(self.pool())
        .await?;
        Ok(id)
    }

    pub async fn delete_process_detail(&self, id: &str) -> Result<bool, DatabaseError> {
        let result = sqlx::query("DELETE FROM process_details WHERE id = ?")
            .bind(id)
            .execute(self.pool())
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn conversation_process_details(
        &self,
        conversation_id: &str,
    ) -> Result<BTreeMap<String, Vec<ProcessDetail>>, DatabaseError> {
        let rows = sqlx::query(
            r#"
            SELECT id, message_id, conversation_id, event_type, message, data, created_at
            FROM process_details
            WHERE conversation_id = ?
            ORDER BY created_at ASC, rowid ASC
            "#,
        )
        .bind(conversation_id)
        .fetch_all(self.pool())
        .await?;
        let mut grouped: BTreeMap<String, Vec<ProcessDetail>> = BTreeMap::new();
        for row in rows {
            let detail = process_detail_from_row(row);
            grouped
                .entry(detail.message_id.clone())
                .or_default()
                .push(detail);
        }
        Ok(grouped)
    }

    pub async fn delete_conversation_turn(
        &self,
        conversation_id: &str,
        anchor_message_id: &str,
    ) -> Result<Vec<String>, DatabaseError> {
        let anchor_at = sqlx::query_scalar::<_, String>(
            "SELECT created_at FROM messages WHERE id = ? AND conversation_id = ?",
        )
        .bind(anchor_message_id)
        .bind(conversation_id)
        .fetch_optional(self.pool())
        .await?
        .ok_or_else(|| DatabaseError::Invalid("message not found in conversation".into()))?;
        let turn_start = sqlx::query_scalar::<_, String>(
            r#"
            SELECT created_at FROM messages
            WHERE conversation_id = ? AND role = 'user' AND created_at <= ?
            ORDER BY created_at DESC, rowid DESC LIMIT 1
            "#,
        )
        .bind(conversation_id)
        .bind(&anchor_at)
        .fetch_optional(self.pool())
        .await?
        .unwrap_or(anchor_at);
        let turn_end = sqlx::query_scalar::<_, String>(
            r#"
            SELECT created_at FROM messages
            WHERE conversation_id = ? AND role = 'user' AND created_at > ?
            ORDER BY created_at ASC, rowid ASC LIMIT 1
            "#,
        )
        .bind(conversation_id)
        .bind(&turn_start)
        .fetch_optional(self.pool())
        .await?;
        let rows = if let Some(end) = turn_end {
            sqlx::query(
                r#"
                SELECT id FROM messages
                WHERE conversation_id = ? AND created_at >= ? AND created_at < ?
                ORDER BY created_at ASC, rowid ASC
                "#,
            )
            .bind(conversation_id)
            .bind(&turn_start)
            .bind(end)
            .fetch_all(self.pool())
            .await?
        } else {
            sqlx::query(
                r#"
                SELECT id FROM messages
                WHERE conversation_id = ? AND created_at >= ?
                ORDER BY created_at ASC, rowid ASC
                "#,
            )
            .bind(conversation_id)
            .bind(&turn_start)
            .fetch_all(self.pool())
            .await?
        };
        let ids = rows
            .into_iter()
            .map(|row| row.get::<String, _>("id"))
            .collect::<Vec<_>>();
        if !ids.is_empty() {
            let mut transaction = self.pool().begin().await?;
            for id in &ids {
                sqlx::query("DELETE FROM messages WHERE id = ?")
                    .bind(id)
                    .execute(&mut *transaction)
                    .await?;
            }
            sqlx::query(
                "UPDATE conversations SET last_react_input = NULL, last_react_output = NULL WHERE id = ?",
            )
            .bind(conversation_id)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
        }
        Ok(ids)
    }
}

fn usage_columns() -> &'static str {
    "COUNT(*) AS events, COALESCE(SUM(model_calls), 0) AS model_calls, \
     COALESCE(SUM(prompt_tokens), 0) AS prompt_tokens, \
     COALESCE(SUM(completion_tokens), 0) AS completion_tokens, \
     COALESCE(SUM(total_tokens), 0) AS total_tokens, \
     COALESCE(SUM(cache_write_tokens), 0) AS cache_write_tokens, \
     COALESCE(SUM(cached_tokens), 0) AS cached_tokens, \
     COALESCE(SUM(reasoning_tokens), 0) AS reasoning_tokens"
}

fn summary_from_row(row: &sqlx::sqlite::SqliteRow) -> UsageSummary {
    UsageSummary {
        events: row.get("events"),
        model_calls: row.get("model_calls"),
        prompt_tokens: row.get("prompt_tokens"),
        completion_tokens: row.get("completion_tokens"),
        total_tokens: row.get("total_tokens"),
        cache_write_tokens: row.get("cache_write_tokens"),
        cached_tokens: row.get("cached_tokens"),
        reasoning_tokens: row.get("reasoning_tokens"),
    }
}

fn audit_from_row(row: sqlx::sqlite::SqliteRow) -> AuditLog {
    let detail = row
        .get::<Option<String>, _>("detail_json")
        .and_then(|raw| serde_json::from_str(&raw).ok());
    AuditLog {
        id: row.get("id"),
        created_at: row.get("created_at"),
        level: row.get("level"),
        category: row.get("category"),
        action: row.get("action"),
        result: row.get("result"),
        actor: row.get("actor"),
        session_hint: row
            .get::<Option<String>, _>("session_hint")
            .unwrap_or_default(),
        client_ip: row
            .get::<Option<String>, _>("client_ip")
            .unwrap_or_default(),
        user_agent: row
            .get::<Option<String>, _>("user_agent")
            .unwrap_or_default(),
        resource_type: row
            .get::<Option<String>, _>("resource_type")
            .unwrap_or_default(),
        resource_id: row
            .get::<Option<String>, _>("resource_id")
            .unwrap_or_default(),
        message: row.get("message"),
        detail,
    }
}

fn execution_from_row(row: sqlx::sqlite::SqliteRow) -> ToolExecution {
    let arguments = row
        .get::<String, _>("arguments")
        .parse::<Value>()
        .unwrap_or_else(|_| json!({ "raw": row.get::<String, _>("arguments") }));
    let result = row
        .get::<Option<String>, _>("result")
        .and_then(|raw| serde_json::from_str(&raw).ok());
    ToolExecution {
        id: row.get("id"),
        tool_name: row.get("tool_name"),
        arguments,
        status: row.get("status"),
        result,
        error: row.get::<Option<String>, _>("error").unwrap_or_default(),
        start_time: row.get("start_time"),
        end_time: row.get("end_time"),
        duration: row.get("duration_ms"),
        partial_output: row
            .get::<Option<String>, _>("partial_output")
            .unwrap_or_default(),
        partial_output_bytes: row.get("partial_output_bytes"),
        partial_output_truncated: row.get::<i64, _>("partial_output_truncated") != 0,
        partial_output_updated_at: row.get("partial_output_updated_at"),
        conversation_id: row
            .get::<Option<String>, _>("conversation_id")
            .unwrap_or_default(),
    }
}

fn usage_from_row(row: sqlx::sqlite::SqliteRow) -> UsageRecord {
    UsageRecord {
        id: row.get("id"),
        process_detail_id: row.get("process_detail_id"),
        message_id: row.get("message_id"),
        conversation_id: row.get("conversation_id"),
        source: row.get("source"),
        orchestration: row.get("orchestration"),
        reason: row.get("reason"),
        model: row.get("model"),
        model_calls: row.get("model_calls"),
        prompt_tokens: row.get("prompt_tokens"),
        completion_tokens: row.get("completion_tokens"),
        total_tokens: row.get("total_tokens"),
        cache_write_tokens: row.get("cache_write_tokens"),
        cached_tokens: row.get("cached_tokens"),
        reasoning_tokens: row.get("reasoning_tokens"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

fn process_detail_from_row(row: sqlx::sqlite::SqliteRow) -> ProcessDetail {
    let raw = row.get::<Option<String>, _>("data").unwrap_or_default();
    ProcessDetail {
        id: row.get("id"),
        message_id: row.get("message_id"),
        conversation_id: row.get("conversation_id"),
        event_type: row.get("event_type"),
        message: row.get::<Option<String>, _>("message").unwrap_or_default(),
        data: serde_json::from_str(&raw).unwrap_or(Value::String(raw)),
        created_at: row.get("created_at"),
    }
}
