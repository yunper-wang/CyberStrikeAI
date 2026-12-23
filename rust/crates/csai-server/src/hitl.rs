use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;

use crate::db::{Database, DatabaseError, escape_like};

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HitlConversationConfig {
    pub enabled: bool,
    pub mode: String,
    pub sensitive_tools: Vec<String>,
    pub timeout_seconds: i64,
    pub reviewer: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HitlInterrupt {
    pub id: String,
    pub conversation_id: String,
    pub message_id: String,
    pub mode: String,
    pub tool_name: String,
    pub tool_call_id: String,
    pub payload: Value,
    pub status: String,
    pub reviewer: String,
    pub decision: String,
    pub comment: String,
    pub decided_by: String,
    pub created_at: String,
    pub decided_at: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct HitlFilter {
    pub conversation_id: String,
    pub tool_name: String,
    pub decision: String,
    pub decided_by: String,
    pub status: String,
    pub search: String,
}

const ACCESS_SQL: &str = r#"
    (? = 'all'
     OR EXISTS (
         SELECT 1 FROM conversations c
         WHERE c.id = conversation_id
           AND (COALESCE(c.owner_user_id, '') = ?
                OR EXISTS (
                    SELECT 1 FROM rbac_resource_assignments ra
                    WHERE ra.user_id = ? AND ra.resource_type = 'conversation'
                      AND ra.resource_id = c.id
                )
                OR EXISTS (
                    SELECT 1 FROM projects p
                    WHERE p.id = c.project_id
                      AND (COALESCE(p.owner_user_id, '') = ?
                           OR EXISTS (
                               SELECT 1 FROM rbac_resource_assignments pa
                               WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                 AND pa.resource_id = p.id
                           ))
                ))
     ))
"#;

impl Database {
    pub async fn list_hitl_interrupts(
        &self,
        logs: bool,
        filter: &HitlFilter,
        user_id: &str,
        scope: &str,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<HitlInterrupt>, i64), DatabaseError> {
        let status_clause = if logs {
            "status != 'pending'"
        } else {
            "status = 'pending' AND COALESCE(reviewer, 'human') = 'human'"
        };
        let access = ACCESS_SQL;
        let search = format!("%{}%", escape_like(&filter.search));
        let decide_by = normalize_decider(&filter.decided_by);
        let base = format!(
            r#"
            SELECT id, conversation_id, COALESCE(message_id, '') AS message_id,
                   mode, tool_name, COALESCE(tool_call_id, '') AS tool_call_id,
                   payload, status, COALESCE(reviewer, 'human') AS reviewer,
                   COALESCE(decision, '') AS decision,
                   COALESCE(decision_comment, '') AS decision_comment,
                   COALESCE(decided_by, 'human') AS decided_by,
                   created_at, decided_at
            FROM hitl_interrupts
            WHERE {status_clause}
              AND {access}
              AND (? = '' OR conversation_id = ?)
              AND (? = '' OR tool_name LIKE ? ESCAPE '\')
              AND (? = '' OR ? = 'all' OR decision = ?)
              AND (? = '' OR ? = 'all' OR COALESCE(decided_by, 'human') = ? OR (? = 'human' AND COALESCE(decided_by, 'human') LIKE 'human:%'))
              AND (? = '' OR ? = 'all' OR status = ?)
              AND (? = '' OR id LIKE ? ESCAPE '\' OR conversation_id LIKE ? ESCAPE '\'
                   OR tool_name LIKE ? ESCAPE '\'
                   OR COALESCE(payload, '') LIKE ? ESCAPE '\'
                   OR COALESCE(decision_comment, '') LIKE ? ESCAPE '\')
            "#,
        );
        let query = format!(
            "{base} ORDER BY {} LIMIT ? OFFSET ?",
            if logs {
                "COALESCE(decided_at, created_at) DESC"
            } else {
                "created_at DESC"
            }
        );
        let rows = sqlx::query(&query)
            .bind(scope)
            .bind(user_id)
            .bind(user_id)
            .bind(user_id)
            .bind(user_id)
            .bind(&filter.conversation_id)
            .bind(&filter.conversation_id)
            .bind(&filter.tool_name)
            .bind(format!("%{}%", escape_like(&filter.tool_name)))
            .bind(&filter.decision)
            .bind(&filter.decision)
            .bind(&filter.decision)
            .bind(&filter.decided_by)
            .bind(&filter.decided_by)
            .bind(&decide_by)
            .bind(&decide_by)
            .bind(&filter.status)
            .bind(&filter.status)
            .bind(&filter.status)
            .bind(&filter.search)
            .bind(&search)
            .bind(&search)
            .bind(&search)
            .bind(&search)
            .bind(&search)
            .bind(limit)
            .bind(offset)
            .fetch_all(self.pool())
            .await?;
        let total =
            sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM ({base}) AS hitl_count"))
                .bind(scope)
                .bind(user_id)
                .bind(user_id)
                .bind(user_id)
                .bind(user_id)
                .bind(&filter.conversation_id)
                .bind(&filter.conversation_id)
                .bind(&filter.tool_name)
                .bind(format!("%{}%", escape_like(&filter.tool_name)))
                .bind(&filter.decision)
                .bind(&filter.decision)
                .bind(&filter.decision)
                .bind(&filter.decided_by)
                .bind(&filter.decided_by)
                .bind(&decide_by)
                .bind(&decide_by)
                .bind(&filter.status)
                .bind(&filter.status)
                .bind(&filter.status)
                .bind(&filter.search)
                .bind(&search)
                .bind(&search)
                .bind(&search)
                .bind(&search)
                .bind(&search)
                .fetch_one(self.pool())
                .await?;
        Ok((rows.into_iter().map(interrupt_from_row).collect(), total))
    }

    pub async fn get_hitl_interrupt(
        &self,
        id: &str,
    ) -> Result<Option<HitlInterrupt>, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT id, conversation_id, COALESCE(message_id, '') AS message_id,
                   mode, tool_name, COALESCE(tool_call_id, '') AS tool_call_id,
                   payload, status, COALESCE(reviewer, 'human') AS reviewer,
                   COALESCE(decision, '') AS decision,
                   COALESCE(decision_comment, '') AS decision_comment,
                   COALESCE(decided_by, 'human') AS decided_by,
                   created_at, decided_at
            FROM hitl_interrupts WHERE id = ?
            "#,
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map(interrupt_from_row))
    }

    pub async fn resolve_hitl_interrupt(
        &self,
        id: &str,
        decision: &str,
        comment: &str,
        edited_arguments: Option<&Value>,
        effective_arguments: Option<&Value>,
        decided_by: &str,
    ) -> Result<bool, DatabaseError> {
        let decision = normalize_decision(decision);
        if decision.is_empty() {
            return Err(DatabaseError::Invalid(
                "decision must be approve or reject".into(),
            ));
        }
        let result = sqlx::query(
            r#"
            UPDATE hitl_interrupts
            SET status = 'decided', decision = ?, decision_comment = ?,
                decided_at = CURRENT_TIMESTAMP, decided_by = ?
            WHERE id = ? AND status = 'pending'
            "#,
        )
        .bind(&decision)
        .bind(comment)
        .bind(decided_by)
        .bind(id)
        .execute(self.pool())
        .await?
        .rows_affected();
        if result > 0 && (edited_arguments.is_some() || effective_arguments.is_some()) {
            let row = sqlx::query("SELECT payload FROM hitl_interrupts WHERE id = ?")
                .bind(id)
                .fetch_one(self.pool())
                .await?;
            let mut stored = row
                .get::<Option<String>, _>("payload")
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .unwrap_or_else(|| serde_json::json!({}));
            if let Some(edited) = edited_arguments
                && let Some(object) = stored.as_object_mut()
            {
                object.insert("editedArguments".into(), edited.clone());
            }
            if let Some(effective) = effective_arguments
                && let Some(object) = stored.as_object_mut()
            {
                object.insert("effectiveArguments".into(), effective.clone());
            }
            sqlx::query("UPDATE hitl_interrupts SET payload = ? WHERE id = ?")
                .bind(stored.to_string())
                .bind(id)
                .execute(self.pool())
                .await?;
        }
        Ok(result > 0)
    }

    pub async fn dismiss_hitl_interrupt(&self, id: &str, decided_by: &str) -> Result<bool, DatabaseError> {
        Ok(sqlx::query(
            r#"
            UPDATE hitl_interrupts
            SET status = 'cancelled', decision = 'reject',
                decision_comment = 'dismissed by user',
                decided_at = CURRENT_TIMESTAMP, decided_by = ?
            WHERE id = ? AND status = 'pending'
            "#,
        )
        .bind(decided_by)
        .bind(id)
        .execute(self.pool())
        .await?
        .rows_affected()
            > 0)
    }

    pub async fn hitl_log_ids(
        &self,
        filter: &HitlFilter,
        user_id: &str,
        scope: &str,
    ) -> Result<Vec<String>, DatabaseError> {
        let (items, _) = self
            .list_hitl_interrupts(true, filter, user_id, scope, 100_000, 0)
            .await?;
        Ok(items.into_iter().map(|item| item.id).collect())
    }

    pub async fn delete_hitl_interrupts(&self, ids: &[String]) -> Result<u64, DatabaseError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let mut transaction = self.pool().begin().await?;
        let mut deleted = 0;
        for id in ids {
            deleted +=
                sqlx::query("DELETE FROM hitl_interrupts WHERE id = ? AND status != 'pending'")
                    .bind(id)
                    .execute(&mut *transaction)
                    .await?
                    .rows_affected();
        }
        transaction.commit().await?;
        Ok(deleted)
    }

    pub async fn conversation_owner(&self, conversation_id: &str) -> Result<String, DatabaseError> {
        let owner = sqlx::query_scalar::<_, Option<String>>(
            "SELECT owner_user_id FROM conversations WHERE id = ?",
        )
        .bind(conversation_id)
        .fetch_optional(self.pool())
        .await?;
        Ok(owner.flatten().unwrap_or_default())
    }

    pub async fn get_hitl_conversation_config(
        &self,
        conversation_id: &str,
    ) -> Result<Option<HitlConversationConfig>, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT enabled, mode, sensitive_tools, timeout_seconds, reviewer
            FROM hitl_conversation_configs WHERE conversation_id = ?
            "#,
        )
        .bind(conversation_id)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map(|row| HitlConversationConfig {
            enabled: row.get::<i64, _>("enabled") != 0,
            mode: normalize_mode(&row.get::<String, _>("mode")),
            sensitive_tools: serde_json::from_str(
                &row.get::<Option<String>, _>("sensitive_tools")
                    .unwrap_or_else(|| "[]".into()),
            )
            .unwrap_or_default(),
            timeout_seconds: row.get::<i64, _>("timeout_seconds").max(0),
            reviewer: normalize_reviewer(&row.get::<String, _>("reviewer")),
        }))
    }

    pub async fn upsert_hitl_conversation_config(
        &self,
        conversation_id: &str,
        config: &HitlConversationConfig,
    ) -> Result<(), DatabaseError> {
        let now = crate::db::sqlite_time_now();
        sqlx::query(
            r#"
            INSERT INTO hitl_conversation_configs
                (conversation_id, enabled, mode, sensitive_tools, timeout_seconds, updated_at, reviewer)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(conversation_id) DO UPDATE SET
                enabled = excluded.enabled,
                mode = excluded.mode,
                sensitive_tools = excluded.sensitive_tools,
                timeout_seconds = excluded.timeout_seconds,
                updated_at = excluded.updated_at,
                reviewer = excluded.reviewer
            "#,
        )
        .bind(conversation_id)
        .bind(i64::from(config.enabled))
        .bind(&config.mode)
        .bind(serde_json::to_string(&config.sensitive_tools).unwrap_or_else(|_| "[]".into()))
        .bind(config.timeout_seconds.max(0))
        .bind(now)
        .bind(&config.reviewer)
        .execute(self.pool())
        .await?;
        Ok(())
    }
}

pub fn normalize_mode(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "feedback" | "followup" => "approval".into(),
        "review_edit" => "review_edit".into(),
        "off" => "off".into(),
        "approval" => "approval".into(),
        _ => "approval".into(),
    }
}

pub fn normalize_default_mode(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "feedback" | "followup" | "approval" => "approval".into(),
        "review_edit" => "review_edit".into(),
        _ => "off".into(),
    }
}

pub fn normalize_reviewer(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "audit_agent" | "agent" | "ai" => "audit_agent".into(),
        _ => "human".into(),
    }
}

fn normalize_decider(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "audit_agent" | "agent" | "ai" => "audit_agent".into(),
        "system" | "timeout" => "system".into(),
        "manual" => "manual".into(),
        _ => "human".into(),
    }
}

fn normalize_decision(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "approve" | "approved" | "pass" | "allow" | "yes" | "ok" => "approve".into(),
        "reject" | "rejected" | "deny" | "denied" | "block" | "no" => "reject".into(),
        "通过" | "批准" | "允许" => "approve".into(),
        "拒绝" | "驳回" | "禁止" => "reject".into(),
        _ => String::new(),
    }
}

fn interrupt_from_row(row: sqlx::sqlite::SqliteRow) -> HitlInterrupt {
    let payload = row
        .get::<Option<String>, _>("payload")
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null);
    HitlInterrupt {
        id: row.get("id"),
        conversation_id: row.get("conversation_id"),
        message_id: row.get("message_id"),
        mode: row.get("mode"),
        tool_name: row.get("tool_name"),
        tool_call_id: row.get("tool_call_id"),
        payload,
        status: row.get("status"),
        reviewer: row.get("reviewer"),
        decision: row.get("decision"),
        comment: row.get("decision_comment"),
        decided_by: row.get("decided_by"),
        created_at: row.get("created_at"),
        decided_at: row.get("decided_at"),
    }
}
