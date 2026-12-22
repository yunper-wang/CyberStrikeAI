use std::path::Path;
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

const APPLICATION_SCHEMA: &str = include_str!("../assets/application.sql");

const CORE_COMPAT_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS rbac_users (
    id TEXT PRIMARY KEY,
    username TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL DEFAULT '',
    password_hash TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    is_builtin INTEGER NOT NULL DEFAULT 0,
    created_at DATETIME NOT NULL,
    updated_at DATETIME NOT NULL
);
CREATE TABLE IF NOT EXISTS rbac_roles (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    description TEXT NOT NULL DEFAULT '',
    scope TEXT NOT NULL DEFAULT 'assigned',
    is_system INTEGER NOT NULL DEFAULT 0,
    created_at DATETIME NOT NULL,
    updated_at DATETIME NOT NULL
);
CREATE TABLE IF NOT EXISTS rbac_permissions (
    key TEXT PRIMARY KEY,
    description TEXT NOT NULL DEFAULT '',
    created_at DATETIME NOT NULL
);
CREATE TABLE IF NOT EXISTS rbac_user_roles (
    user_id TEXT NOT NULL,
    role_id TEXT NOT NULL,
    created_at DATETIME NOT NULL,
    PRIMARY KEY (user_id, role_id)
);
CREATE TABLE IF NOT EXISTS rbac_role_permissions (
    role_id TEXT NOT NULL,
    permission_key TEXT NOT NULL,
    created_at DATETIME NOT NULL,
    PRIMARY KEY (role_id, permission_key)
);
CREATE TABLE IF NOT EXISTS rbac_resource_assignments (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    resource_type TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    created_at DATETIME NOT NULL,
    UNIQUE(user_id, resource_type, resource_id)
);
CREATE TABLE IF NOT EXISTS rbac_sessions (
    token_hash TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    expires_unix INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_rbac_sessions_user ON rbac_sessions(user_id);
CREATE INDEX IF NOT EXISTS idx_rbac_sessions_expires ON rbac_sessions(expires_unix);
CREATE TABLE IF NOT EXISTS chat_upload_owners (
    relative_path TEXT PRIMARY KEY,
    owner_user_id TEXT NOT NULL,
    created_at DATETIME NOT NULL
);
CREATE TABLE IF NOT EXISTS conversations (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    created_at DATETIME NOT NULL,
    updated_at DATETIME NOT NULL,
    role_name TEXT NOT NULL DEFAULT '默认',
    agent_mode TEXT NOT NULL DEFAULT 'eino_single',
    last_react_input TEXT,
    last_react_output TEXT,
    agent_session_revision INTEGER NOT NULL DEFAULT 0,
    pinned INTEGER DEFAULT 0,
    webshell_connection_id TEXT,
    project_id TEXT,
    owner_user_id TEXT
);
CREATE TABLE IF NOT EXISTS messages (
    id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    mcp_execution_ids TEXT,
    turn_started_at DATETIME,
    created_at DATETIME NOT NULL,
    updated_at DATETIME NOT NULL,
    reasoning_content TEXT
);
CREATE TABLE IF NOT EXISTS knowledge_base_items (
    id TEXT PRIMARY KEY,
    category TEXT NOT NULL,
    title TEXT NOT NULL,
    file_path TEXT NOT NULL,
    content TEXT,
    created_at DATETIME NOT NULL,
    updated_at DATETIME NOT NULL
);
CREATE TABLE IF NOT EXISTS knowledge_embeddings (
    id TEXT PRIMARY KEY,
    item_id TEXT NOT NULL,
    chunk_index INTEGER NOT NULL,
    chunk_text TEXT NOT NULL,
    embedding TEXT NOT NULL,
    sub_indexes TEXT NOT NULL DEFAULT '',
    embedding_model TEXT NOT NULL DEFAULT '',
    embedding_dim INTEGER NOT NULL DEFAULT 0,
    created_at DATETIME NOT NULL,
    FOREIGN KEY (item_id) REFERENCES knowledge_base_items(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_knowledge_embeddings_item_id
    ON knowledge_embeddings(item_id);
CREATE INDEX IF NOT EXISTS idx_knowledge_items_category
    ON knowledge_base_items(category);
CREATE TABLE IF NOT EXISTS external_mcp_trust_snapshots (
    server_name TEXT PRIMARY KEY,
    catalog_sha256 TEXT NOT NULL,
    tools_json TEXT NOT NULL,
    approved_by TEXT NOT NULL,
    approved_at DATETIME NOT NULL,
    note TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS project_credentials (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    label TEXT NOT NULL,
    role_tag TEXT NOT NULL DEFAULT '',
    auth_kind TEXT NOT NULL DEFAULT 'other',
    username TEXT NOT NULL DEFAULT '',
    target_scope TEXT NOT NULL DEFAULT '',
    allowed_purposes TEXT NOT NULL DEFAULT '[]',
    secret_enc TEXT NOT NULL DEFAULT '',
    secret_hint TEXT NOT NULL DEFAULT '',
    notes TEXT NOT NULL DEFAULT '',
    expires_at DATETIME,
    revoked_at DATETIME,
    revoked_reason TEXT NOT NULL DEFAULT '',
    revision INTEGER NOT NULL DEFAULT 1,
    created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX IF NOT EXISTS idx_project_credentials_project
    ON project_credentials(project_id, updated_at DESC);
CREATE TABLE IF NOT EXISTS agent_async_runs (
    run_id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    assistant_message_id TEXT NOT NULL,
    status TEXT NOT NULL,
    result TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(user_id, idempotency_key)
);
CREATE TABLE IF NOT EXISTS agent_run_events (
    run_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    event_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (run_id, seq),
    FOREIGN KEY (run_id) REFERENCES agent_async_runs(run_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_agent_run_events_run
    ON agent_run_events(run_id, seq);
CREATE TABLE IF NOT EXISTS operation_evidence (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    project_id TEXT NOT NULL DEFAULT '',
    conversation_id TEXT NOT NULL DEFAULT '',
    execution_id TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL,
    source TEXT NOT NULL,
    method TEXT NOT NULL DEFAULT '',
    url TEXT NOT NULL DEFAULT '',
    status INTEGER NOT NULL DEFAULT 0,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    truncated INTEGER NOT NULL DEFAULT 0,
    sha256 TEXT NOT NULL,
    created_at TEXT NOT NULL,
    payload TEXT NOT NULL,
    provenance TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS operation_evidence_scope
    ON operation_evidence(conversation_id, created_at);
CREATE INDEX IF NOT EXISTS operation_evidence_created
    ON operation_evidence(kind, created_at);
CREATE TABLE IF NOT EXISTS operation_evidence_bindings (
    evidence_id TEXT NOT NULL REFERENCES operation_evidence(id) ON DELETE CASCADE,
    vulnerability_id TEXT NOT NULL REFERENCES vulnerabilities(id) ON DELETE CASCADE,
    role TEXT NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    PRIMARY KEY(evidence_id, vulnerability_id, role)
);
CREATE INDEX IF NOT EXISTS operation_evidence_bindings_vulnerability
    ON operation_evidence_bindings(vulnerability_id, evidence_id);
CREATE TRIGGER IF NOT EXISTS operation_evidence_conversation_cleanup
AFTER DELETE ON conversations BEGIN
    DELETE FROM operation_evidence WHERE conversation_id = OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS operation_evidence_project_cleanup
AFTER DELETE ON projects BEGIN
    DELETE FROM operation_evidence WHERE project_id = OLD.id;
END;
"#;

#[derive(Debug, thiserror::Error)]
pub enum DatabaseError {
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),
    #[error("{0}")]
    Invalid(String),
}

#[derive(Debug, Clone)]
pub struct Database {
    pool: SqlitePool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub role_name: String,
    pub agent_mode: String,
    pub pinned: bool,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationProjectGroup {
    pub project_id: String,
    pub total: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: String,
    pub conversation_id: String,
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mcp_execution_ids: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRunRecord {
    pub run_id: String,
    #[serde(skip)]
    pub user_id: String,
    #[serde(skip)]
    pub idempotency_key: String,
    #[serde(skip)]
    pub fingerprint: String,
    pub conversation_id: String,
    pub assistant_message_id: String,
    pub status: String,
    pub result: Value,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct UserAuthRow {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub password_hash: String,
    pub enabled: bool,
    pub roles: Vec<String>,
    pub permissions: Vec<String>,
    pub scope: String,
}

impl Database {
    pub async fn connect(path: impl AsRef<Path>) -> Result<Self, DatabaseError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                DatabaseError::Invalid(format!(
                    "failed to create database directory {}: {error}",
                    parent.display()
                ))
            })?;
        }
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(options)
            .await?;
        let database = Self { pool };
        database.initialize_schema().await?;
        Ok(database)
    }

    async fn initialize_schema(&self) -> Result<(), DatabaseError> {
        sqlx::raw_sql(APPLICATION_SCHEMA)
            .execute(&self.pool)
            .await?;
        sqlx::raw_sql(CORE_COMPAT_SCHEMA)
            .execute(&self.pool)
            .await?;
        self.ensure_c2_security_columns().await?;
        self.ensure_vulnerability_verification_columns().await?;
        self.ensure_batch_scope_columns().await?;
        self.ensure_methodology_marks().await?;
        self.ensure_plugin_embed_state().await?;
        self.migrate_legacy_pi_identifiers().await?;
        self.recover_interrupted_agent_runs().await?;
        Ok(())
    }

    async fn recover_interrupted_agent_runs(&self) -> Result<(), DatabaseError> {
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        let result = serde_json::json!({
            "error": "server restarted before completion"
        })
        .to_string();
        sqlx::query(
            r#"
            UPDATE agent_async_runs
            SET status = 'interrupted', result = ?, updated_at = ?
            WHERE status IN ('accepted', 'running', 'waiting')
            "#,
        )
        .bind(result)
        .bind(now)
        .execute(&self.pool)
        .await?;
        sqlx::query(
            r#"
            UPDATE messages
            SET content = 'Error: server restarted before completion'
            WHERE content = ''
              AND id IN (
                  SELECT assistant_message_id FROM agent_async_runs
                  WHERE status = 'interrupted' AND assistant_message_id <> ''
              )
            "#,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn create_agent_run(&self, record: &AgentRunRecord) -> Result<(), DatabaseError> {
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        sqlx::query(
            r#"
            INSERT INTO agent_async_runs(
                run_id, user_id, idempotency_key, fingerprint, conversation_id,
                assistant_message_id, status, result, created_at, updated_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&record.run_id)
        .bind(&record.user_id)
        .bind(&record.idempotency_key)
        .bind(&record.fingerprint)
        .bind(&record.conversation_id)
        .bind(&record.assistant_message_id)
        .bind(&record.status)
        .bind(record.result.to_string())
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn start_tool_execution(
        &self,
        execution_id: &str,
        tool_name: &str,
        arguments: &Value,
        owner_user_id: &str,
        conversation_id: &str,
    ) -> Result<(), DatabaseError> {
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        sqlx::query(
            r#"
            INSERT INTO tool_executions(
                id, tool_name, arguments, status, start_time,
                owner_user_id, conversation_id, created_at
            ) VALUES(?, ?, ?, 'running', ?, ?, ?, ?)
            ON CONFLICT(id) DO UPDATE SET
                tool_name = excluded.tool_name,
                arguments = excluded.arguments,
                status = CASE
                    WHEN tool_executions.status IN ('completed', 'failed')
                    THEN tool_executions.status
                    ELSE 'running'
                END,
                owner_user_id = excluded.owner_user_id,
                conversation_id = excluded.conversation_id
            "#,
        )
        .bind(execution_id)
        .bind(tool_name)
        .bind(arguments.to_string())
        .bind(&now)
        .bind(owner_user_id)
        .bind(conversation_id)
        .bind(&now)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn finish_tool_execution(
        &self,
        execution_id: &str,
        tool_name: &str,
        arguments: &Value,
        status: &str,
        result: &str,
        error: Option<&str>,
        owner_user_id: &str,
        conversation_id: &str,
    ) -> Result<(), DatabaseError> {
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        let stored_result = serde_json::from_str::<Value>(result)
            .unwrap_or_else(|_| Value::String(result.to_owned()))
            .to_string();
        sqlx::query(
            r#"
            INSERT INTO tool_executions(
                id, tool_name, arguments, status, result, error,
                start_time, end_time, duration_ms,
                owner_user_id, conversation_id, created_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?)
            ON CONFLICT(id) DO UPDATE SET
                tool_name = excluded.tool_name,
                arguments = excluded.arguments,
                status = excluded.status,
                result = excluded.result,
                error = excluded.error,
                end_time = excluded.end_time,
                duration_ms = MAX(
                    0,
                    CAST(
                        (julianday(excluded.end_time) - julianday(tool_executions.start_time))
                        * 86400000.0
                        AS INTEGER
                    )
                ),
                owner_user_id = excluded.owner_user_id,
                conversation_id = excluded.conversation_id
            "#,
        )
        .bind(execution_id)
        .bind(tool_name)
        .bind(arguments.to_string())
        .bind(status)
        .bind(&stored_result)
        .bind(error)
        .bind(&now)
        .bind(&now)
        .bind(owner_user_id)
        .bind(conversation_id)
        .bind(&now)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub async fn update_tool_execution_progress(
        &self,
        execution_id: &str,
        partial_output: &str,
    ) -> Result<(), DatabaseError> {
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        sqlx::query(
            r#"
            UPDATE tool_executions
            SET partial_output = ?,
                partial_output_bytes = ?,
                partial_output_truncated = 0,
                partial_output_updated_at = ?
            WHERE id = ? AND status = 'running'
            "#,
        )
        .bind(partial_output)
        .bind(partial_output.len() as i64)
        .bind(&now)
        .bind(execution_id)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub async fn mark_tool_executions_orphaned(
        &self,
        execution_ids: &[String],
    ) -> Result<(), DatabaseError> {
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        for execution_id in execution_ids {
            sqlx::query(
                r#"
                UPDATE tool_executions
                SET status = 'orphaned',
                    error = COALESCE(error, 'execution ended before its result was committed'),
                    end_time = ?,
                    duration_ms = MAX(
                        0,
                        CAST((julianday(?) - julianday(start_time)) * 86400000.0 AS INTEGER)
                    )
                WHERE id = ? AND status = 'running'
                "#,
            )
            .bind(&now)
            .bind(&now)
            .bind(execution_id)
            .execute(self.pool())
            .await?;
        }
        Ok(())
    }

    pub async fn record_runtime_hitl_request(
        &self,
        execution_id: &str,
        conversation_id: &str,
        tool_name: &str,
        tool_call_id: &str,
        arguments: &Value,
        script_snapshot: Option<&Value>,
    ) -> Result<(), DatabaseError> {
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        let mut payload = serde_json::json!({
            "source": "rust_runtime",
            "executionId": execution_id,
            "toolName": tool_name,
            "toolCallId": tool_call_id,
            "arguments": arguments,
        });
        if let Some(snapshot) = script_snapshot
            && let Some(object) = payload.as_object_mut()
        {
            object.insert("scriptSnapshot".into(), snapshot.clone());
        }
        sqlx::query(
            r#"
            INSERT OR IGNORE INTO hitl_interrupts(
                id, conversation_id, mode, tool_name, tool_call_id,
                payload, status, reviewer, created_at, decided_by
            ) VALUES(?, ?, 'approval', ?, ?, ?, 'pending', 'human', ?, 'human')
            "#,
        )
        .bind(execution_id)
        .bind(conversation_id)
        .bind(tool_name)
        .bind(tool_call_id)
        .bind(payload.to_string())
        .bind(&now)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub async fn resolve_runtime_hitl_event(
        &self,
        execution_id: &str,
        approved: bool,
        comment: &str,
    ) -> Result<(), DatabaseError> {
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        sqlx::query(
            r#"
            UPDATE hitl_interrupts
            SET status = 'decided', decision = ?, decision_comment = ?,
                decided_at = ?, decided_by = 'human'
            WHERE id = ? AND status = 'pending'
            "#,
        )
        .bind(if approved { "approve" } else { "reject" })
        .bind(comment)
        .bind(&now)
        .bind(execution_id)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub async fn find_agent_run_by_key(
        &self,
        user_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<AgentRunRecord>, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT run_id, user_id, idempotency_key, fingerprint, conversation_id,
                   assistant_message_id, status, result, created_at, updated_at
            FROM agent_async_runs
            WHERE user_id = ? AND idempotency_key = ?
            "#,
        )
        .bind(user_id)
        .bind(idempotency_key)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(agent_run_from_row))
    }

    pub async fn get_agent_run(
        &self,
        run_id: &str,
    ) -> Result<Option<AgentRunRecord>, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT run_id, user_id, idempotency_key, fingerprint, conversation_id,
                   assistant_message_id, status, result, created_at, updated_at
            FROM agent_async_runs
            WHERE run_id = ?
            "#,
        )
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(agent_run_from_row))
    }

    pub async fn finish_agent_run(
        &self,
        run_id: &str,
        status: &str,
        result: &Value,
        assistant_message_id: Option<&str>,
    ) -> Result<(), DatabaseError> {
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        sqlx::query(
            r#"
            UPDATE agent_async_runs
            SET status = ?, result = ?, updated_at = ?,
                assistant_message_id = COALESCE(?, assistant_message_id)
            WHERE run_id = ?
            "#,
        )
        .bind(status)
        .bind(result.to_string())
        .bind(now)
        .bind(assistant_message_id)
        .bind(run_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn append_agent_run_event(
        &self,
        run_id: &str,
        sequence: u64,
        event: &Value,
    ) -> Result<(), DatabaseError> {
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        sqlx::query(
            r#"
            INSERT INTO agent_run_events(run_id, seq, event_json, created_at)
            VALUES(?, ?, ?, ?)
            ON CONFLICT(run_id, seq) DO UPDATE SET event_json = excluded.event_json
            "#,
        )
        .bind(run_id)
        .bind(sequence as i64)
        .bind(event.to_string())
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn list_agent_run_events(&self, run_id: &str) -> Result<Vec<Value>, DatabaseError> {
        let rows = sqlx::query(
            "SELECT event_json FROM agent_run_events WHERE run_id = ? ORDER BY seq ASC",
        )
        .bind(run_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let raw: String = row.get("event_json");
                serde_json::from_str(&raw).ok()
            })
            .collect())
    }

    pub async fn assistant_run_events(
        &self,
        assistant_message_id: &str,
    ) -> Result<Vec<(i64, Value, String)>, DatabaseError> {
        let rows = sqlx::query(
            r#"
            SELECT e.seq, e.event_json, e.created_at
            FROM agent_run_events e
            JOIN agent_async_runs r ON r.run_id = e.run_id
            WHERE r.assistant_message_id = ?
            ORDER BY r.created_at ASC, e.seq ASC
            "#,
        )
        .bind(assistant_message_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let raw: String = row.get("event_json");
                let value = serde_json::from_str(&raw).ok()?;
                Some((row.get("seq"), value, row.get("created_at")))
            })
            .collect())
    }

    async fn ensure_plugin_embed_state(&self) -> Result<(), DatabaseError> {
        sqlx::raw_sql(
            r#"
            CREATE TABLE IF NOT EXISTS plugin_embed_tickets (
                ticket_hash TEXT PRIMARY KEY,
                install_id TEXT NOT NULL,
                generation INTEGER NOT NULL,
                expires_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_plugin_embed_tickets_expires
                ON plugin_embed_tickets(expires_at);
            CREATE TABLE IF NOT EXISTS plugin_embed_sessions (
                token_hash TEXT PRIMARY KEY,
                install_id TEXT NOT NULL,
                generation INTEGER NOT NULL,
                expires_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_plugin_embed_sessions_expires
                ON plugin_embed_sessions(expires_at);
            "#,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn ensure_c2_security_columns(&self) -> Result<(), DatabaseError> {
        let columns = sqlx::query("PRAGMA table_info(c2_listeners)")
            .fetch_all(&self.pool)
            .await?;
        let has_ciphertext = columns
            .iter()
            .any(|column| column.get::<String, _>("name") == "implant_token_ciphertext");
        if !has_ciphertext {
            sqlx::query(
                "ALTER TABLE c2_listeners ADD COLUMN implant_token_ciphertext TEXT NOT NULL DEFAULT ''",
            )
            .execute(&self.pool)
            .await?;
            sqlx::query(
                "UPDATE c2_listeners SET implant_token_ciphertext = encryption_key WHERE encryption_key LIKE 'v1:%' AND implant_token_ciphertext = ''",
            )
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    /// 证据与验证（增强第一批）：给存量 vulnerabilities 幂等补列。
    /// 旧漏洞默认待验证（pending）/ L1 线索；重复启动不重复加列、不改已有值。
    async fn ensure_vulnerability_verification_columns(&self) -> Result<(), DatabaseError> {
        let columns = sqlx::query("PRAGMA table_info(vulnerabilities)")
            .fetch_all(&self.pool)
            .await?;
        let existing: Vec<String> = columns
            .iter()
            .map(|column| column.get::<String, _>("name"))
            .collect();
        for (name, definition) in [
            (
                "verification_status",
                "TEXT NOT NULL DEFAULT 'pending'",
            ),
            ("evidence_level", "TEXT NOT NULL DEFAULT 'L1'"),
            ("poc_script", "TEXT NOT NULL DEFAULT ''"),
            ("request_evidence", "TEXT NOT NULL DEFAULT ''"),
            ("response_evidence", "TEXT NOT NULL DEFAULT ''"),
            ("verified_by", "TEXT NOT NULL DEFAULT ''"),
            ("verified_at", "TEXT NOT NULL DEFAULT ''"),
            ("verification_note", "TEXT NOT NULL DEFAULT ''"),
        ] {
            if !existing.iter().any(|column| column == name) {
                sqlx::query(&format!(
                    "ALTER TABLE vulnerabilities ADD COLUMN {name} {definition}"
                ))
                .execute(&self.pool)
                .await?;
            }
        }
        // 空字符串旧值归一到默认值（幂等：归一后不再命中）。
        sqlx::query(
            "UPDATE vulnerabilities SET verification_status = 'pending'              WHERE COALESCE(verification_status, '') = ''",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "UPDATE vulnerabilities SET evidence_level = 'L1'              WHERE COALESCE(evidence_level, '') = ''",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_vulnerabilities_verification              ON vulnerabilities(verification_status, evidence_level)",
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 目标与范围纪律（增强第二批）：给存量 batch_task_queues 幂等补列。
    /// 旧队列默认授权未确认（authorization_confirmed=0、无目标清单），不假装已授权。
    async fn ensure_batch_scope_columns(&self) -> Result<(), DatabaseError> {
        let columns = sqlx::query("PRAGMA table_info(batch_task_queues)")
            .fetch_all(&self.pool)
            .await?;
        let existing: Vec<String> = columns
            .iter()
            .map(|column| column.get::<String, _>("name"))
            .collect();
        for (name, definition) in [
            ("authorized_targets", "TEXT NOT NULL DEFAULT '[]'"),
            ("authorizer", "TEXT NOT NULL DEFAULT ''"),
            ("authorization_confirmed", "INTEGER NOT NULL DEFAULT 0"),
            ("authorization_confirmed_by", "TEXT NOT NULL DEFAULT ''"),
            ("authorization_confirmed_at", "TEXT NOT NULL DEFAULT ''"),
            ("scope_hash", "TEXT NOT NULL DEFAULT ''"),
            ("acceptance_items", "TEXT NOT NULL DEFAULT '[]'"),
            ("time_budget_minutes", "INTEGER NOT NULL DEFAULT 0"),
            ("cost_budget_cents", "INTEGER NOT NULL DEFAULT 0"),
            ("cost_currency", "TEXT NOT NULL DEFAULT 'CNY'"),
        ] {
            if !existing.iter().any(|column| column == name) {
                sqlx::query(&format!(
                    "ALTER TABLE batch_task_queues ADD COLUMN {name} {definition}"
                ))
                .execute(&self.pool)
                .await?;
            }
        }
        Ok(())
    }

    /// 方法论覆盖（增强第三批）：不适用人工标记表，幂等建表。
    async fn ensure_methodology_marks(&self) -> Result<(), DatabaseError> {
        sqlx::raw_sql(
            r#"
            CREATE TABLE IF NOT EXISTS methodology_stage_marks (
                scope_key TEXT NOT NULL,
                stage_key TEXT NOT NULL,
                reason TEXT NOT NULL DEFAULT '',
                marked_by TEXT NOT NULL DEFAULT '',
                marked_at TEXT NOT NULL DEFAULT '',
                PRIMARY KEY (scope_key, stage_key)
            );
            "#,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn migrate_legacy_pi_identifiers(&self) -> Result<(), DatabaseError> {
        let columns = sqlx::query("PRAGMA table_info(conversations)")
            .fetch_all(&self.pool)
            .await?;
        let has_legacy_column = columns
            .iter()
            .any(|column| column.get::<String, _>("name") == "pi_session_revision");
        let has_agent_column = columns
            .iter()
            .any(|column| column.get::<String, _>("name") == "agent_session_revision");
        if has_legacy_column && !has_agent_column {
            sqlx::query(
                "ALTER TABLE conversations RENAME COLUMN pi_session_revision TO agent_session_revision",
            )
            .execute(&self.pool)
            .await?;
        } else if has_legacy_column && has_agent_column {
            sqlx::query(
                "UPDATE conversations SET agent_session_revision = pi_session_revision WHERE agent_session_revision = 0 AND pi_session_revision <> 0",
            )
            .execute(&self.pool)
            .await?;
            sqlx::query("ALTER TABLE conversations DROP COLUMN pi_session_revision")
                .execute(&self.pool)
                .await?;
        }

        let legacy_table = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'pi_session_roots'",
        )
        .fetch_one(&self.pool)
        .await?;
        if legacy_table > 0 {
            let agent_table = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'agent_session_roots'",
            )
            .fetch_one(&self.pool)
            .await?;
            if agent_table == 0 {
                sqlx::query("ALTER TABLE pi_session_roots RENAME TO agent_session_roots")
                    .execute(&self.pool)
                    .await?;
            } else {
                sqlx::query(
                    "INSERT OR IGNORE INTO agent_session_roots(path) SELECT path FROM pi_session_roots",
                )
                .execute(&self.pool)
                .await?;
                sqlx::query("DROP TABLE pi_session_roots")
                    .execute(&self.pool)
                    .await?;
            }
        }

        sqlx::query(
            r#"
            UPDATE process_details
            SET event_type = CASE event_type
                WHEN 'pi_pending_orphaned' THEN 'agent_pending_orphaned'
                WHEN 'pi_model_retry' THEN 'agent_model_retry'
                WHEN 'pi_model_failover' THEN 'agent_model_failover'
                WHEN 'pi_stream_error' THEN 'agent_stream_error'
                ELSE event_type
            END
            WHERE event_type IN ('pi_pending_orphaned', 'pi_model_retry', 'pi_model_failover', 'pi_stream_error')
            "#,
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "UPDATE process_details SET data = REPLACE(data, '\"piScope\"', '\"agentScope\"') WHERE data LIKE '%\"piScope\"%'",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "UPDATE operation_evidence SET source = REPLACE(source, 'pi_', 'agent_') WHERE source IN ('pi_provider_hook', 'pi_native_provider')",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            r#"
            UPDATE agent_run_events
            SET event_json = REPLACE(REPLACE(REPLACE(REPLACE(REPLACE(event_json,
                '"pi_pending_orphaned"', '"agent_pending_orphaned"'),
                '"pi_model_retry"', '"agent_model_retry"'),
                '"pi_model_failover"', '"agent_model_failover"'),
                '"pi_stream_error"', '"agent_stream_error"'),
                '"piScope"', '"agentScope"')
            WHERE event_json LIKE '%"pi_%' OR event_json LIKE '%"piScope"%'
            "#,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list_conversations(
        &self,
        user_id: &str,
        scope: &str,
        limit: i64,
        offset: i64,
        search: &str,
        project_filter: &str,
        project_unassigned: bool,
        sort_by: &str,
    ) -> Result<(Vec<Conversation>, i64), DatabaseError> {
        let pattern = format!("%{search}%");
        let project_any = project_filter.trim().is_empty() && !project_unassigned;
        let project_none = project_unassigned;
        let project_id = project_filter.trim();
        let rows = sqlx::query(
            r#"
            SELECT c.id, c.title, COALESCE(c.project_id, '') AS project_id,
                   COALESCE(c.role_name, '默认') AS role_name,
                   COALESCE(c.agent_mode, 'eino_single') AS agent_mode,
                   COALESCE(c.pinned, 0) AS pinned,
                   c.created_at, c.updated_at
            FROM conversations c
            WHERE (? = 'all'
                   OR COALESCE(c.owner_user_id, '') = ?
                   OR EXISTS (
                       SELECT 1 FROM rbac_resource_assignments a
                       WHERE a.user_id = ? AND a.resource_type = 'conversation'
                         AND a.resource_id = c.id
                   )
                   OR EXISTS (
                       SELECT 1 FROM projects p
                       WHERE p.id = c.project_id
                         AND (
                             COALESCE(p.owner_user_id, '') = ?
                             OR EXISTS (
                                 SELECT 1 FROM rbac_resource_assignments pa
                                 WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                   AND pa.resource_id = p.id
                             )
                         )
                   ))
              AND (? = '' OR c.title LIKE ?
                   OR EXISTS (
                       SELECT 1 FROM messages m
                       WHERE m.conversation_id = c.id AND m.content LIKE ?
                   ))
              AND (? = 1
                   OR (? = 1 AND COALESCE(c.project_id, '') = '')
                   OR (? = 0 AND ? = 0 AND COALESCE(c.project_id, '') = ?))
            ORDER BY COALESCE(c.pinned, 0) DESC,
                     CASE WHEN LOWER(?) = 'created_at' THEN c.created_at ELSE c.updated_at END DESC
            LIMIT ? OFFSET ?
            "#,
        )
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(search)
        .bind(&pattern)
        .bind(&pattern)
        .bind(i64::from(project_any))
        .bind(i64::from(project_none))
        .bind(i64::from(project_none))
        .bind(i64::from(project_any))
        .bind(project_id)
        .bind(sort_by.trim())
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await?;

        let total: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*)
            FROM conversations c
            WHERE (? = 'all'
                   OR COALESCE(c.owner_user_id, '') = ?
                   OR EXISTS (
                       SELECT 1 FROM rbac_resource_assignments a
                       WHERE a.user_id = ? AND a.resource_type = 'conversation'
                         AND a.resource_id = c.id
                   )
                   OR EXISTS (
                       SELECT 1 FROM projects p
                       WHERE p.id = c.project_id
                         AND (
                             COALESCE(p.owner_user_id, '') = ?
                             OR EXISTS (
                                 SELECT 1 FROM rbac_resource_assignments pa
                                 WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                   AND pa.resource_id = p.id
                             )
                         )
                   ))
              AND (? = '' OR c.title LIKE ?
                   OR EXISTS (
                       SELECT 1 FROM messages m
                       WHERE m.conversation_id = c.id AND m.content LIKE ?
                   ))
              AND (? = 1
                   OR (? = 1 AND COALESCE(c.project_id, '') = '')
                   OR (? = 0 AND ? = 0 AND COALESCE(c.project_id, '') = ?))
            "#,
        )
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(search)
        .bind(&pattern)
        .bind(&pattern)
        .bind(i64::from(project_any))
        .bind(i64::from(project_none))
        .bind(i64::from(project_none))
        .bind(i64::from(project_any))
        .bind(project_id)
        .fetch_one(&self.pool)
        .await?;

        let conversations = rows
            .iter()
            .map(|row| Conversation {
                id: row.get("id"),
                title: row.get("title"),
                project_id: non_empty(row.get::<String, _>("project_id")),
                role_name: row.get("role_name"),
                agent_mode: row.get("agent_mode"),
                pinned: row.get::<i64, _>("pinned") != 0,
                created_at: row.get("created_at"),
                updated_at: row.get("updated_at"),
                messages: Vec::new(),
            })
            .collect();
        Ok((conversations, total))
    }

    pub async fn list_conversation_project_groups(
        &self,
        user_id: &str,
        scope: &str,
        search: &str,
    ) -> Result<Vec<ConversationProjectGroup>, DatabaseError> {
        let pattern = format!("%{search}%");
        let rows = sqlx::query(
            r#"
            SELECT TRIM(COALESCE(c.project_id, '')) AS project_id,
                   COUNT(*) AS total
            FROM conversations c
            WHERE (? = 'all'
                   OR COALESCE(c.owner_user_id, '') = ?
                   OR EXISTS (
                       SELECT 1 FROM rbac_resource_assignments a
                       WHERE a.user_id = ? AND a.resource_type = 'conversation'
                         AND a.resource_id = c.id
                   )
                   OR EXISTS (
                       SELECT 1 FROM projects p
                       WHERE p.id = c.project_id
                         AND (
                             COALESCE(p.owner_user_id, '') = ?
                             OR EXISTS (
                                 SELECT 1 FROM rbac_resource_assignments pa
                                 WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                   AND pa.resource_id = p.id
                             )
                         )
                   ))
              AND (? = '' OR c.title LIKE ?
                   OR EXISTS (
                       SELECT 1 FROM messages m
                       WHERE m.conversation_id = c.id AND m.content LIKE ?
                   ))
            GROUP BY 1
            ORDER BY MAX(c.updated_at) DESC, 1
            "#,
        )
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(search)
        .bind(&pattern)
        .bind(&pattern)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|row| ConversationProjectGroup {
                project_id: row.get("project_id"),
                total: row.get("total"),
            })
            .collect())
    }

    pub async fn create_conversation(
        &self,
        owner_user_id: &str,
        title: &str,
        project_id: &str,
    ) -> Result<Conversation, DatabaseError> {
        let title = if title.trim().is_empty() {
            "新对话"
        } else {
            title.trim()
        };
        let project_id = project_id.trim();
        if !project_id.is_empty() {
            self.validate_active_project(project_id).await?;
        }
        let id = Uuid::new_v4().to_string();
        let now = sqlite_time_now();
        let mut transaction = self.pool.begin().await?;
        sqlx::query(
            r#"
            INSERT INTO conversations
                (id, title, created_at, updated_at, role_name, agent_mode, project_id, owner_user_id)
            VALUES (?, ?, ?, ?, '默认', 'rust_native', NULLIF(?, ''), ?)
            "#,
        )
        .bind(&id)
        .bind(title)
        .bind(&now)
        .bind(&now)
        .bind(project_id)
        .bind(owner_user_id)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            r#"
            INSERT OR IGNORE INTO rbac_resource_assignments
                (id, user_id, resource_type, resource_id, created_at)
            VALUES (?, ?, 'conversation', ?, ?)
            "#,
        )
        .bind(Uuid::new_v4().to_string())
        .bind(owner_user_id)
        .bind(&id)
        .bind(&now)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(Conversation {
            id,
            title: title.to_owned(),
            project_id: non_empty(project_id.to_owned()),
            role_name: "默认".into(),
            agent_mode: "rust_native".into(),
            pinned: false,
            created_at: now.clone(),
            updated_at: now,
            messages: Vec::new(),
        })
    }

    pub async fn update_conversation_agent_mode(
        &self,
        id: &str,
        agent_mode: &str,
    ) -> Result<(), DatabaseError> {
        let mode = match agent_mode.trim() {
            "deep" => "deep",
            "plan_execute" => "plan_execute",
            "supervisor" => "supervisor",
            _ => "single",
        };
        sqlx::query("UPDATE conversations SET agent_mode = ?, updated_at = ? WHERE id = ?")
            .bind(mode)
            .bind(sqlite_time_now())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn get_conversation(
        &self,
        id: &str,
        include_messages: bool,
    ) -> Result<Option<Conversation>, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT id, title, COALESCE(project_id, '') AS project_id,
                   COALESCE(role_name, '默认') AS role_name,
                   COALESCE(agent_mode, 'eino_single') AS agent_mode,
                   COALESCE(pinned, 0) AS pinned,
                   created_at, updated_at
            FROM conversations WHERE id = ?
            "#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let messages = if include_messages {
            self.get_messages(id).await?
        } else {
            Vec::new()
        };
        Ok(Some(Conversation {
            id: row.get("id"),
            title: row.get("title"),
            project_id: non_empty(row.get::<String, _>("project_id")),
            role_name: row.get("role_name"),
            agent_mode: row.get("agent_mode"),
            pinned: row.get::<i64, _>("pinned") != 0,
            created_at: row.get("created_at"),
            updated_at: row.get("updated_at"),
            messages,
        }))
    }

    pub async fn get_messages(&self, conversation_id: &str) -> Result<Vec<Message>, DatabaseError> {
        let rows = sqlx::query(
            r#"
            SELECT id, conversation_id, role, content,
                   COALESCE(reasoning_content, '') AS reasoning_content,
                   mcp_execution_ids, created_at, updated_at
            FROM messages
            WHERE conversation_id = ?
            ORDER BY created_at ASC, rowid ASC
            "#,
        )
        .bind(conversation_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|row| Message {
                id: row.get("id"),
                conversation_id: row.get("conversation_id"),
                role: row.get("role"),
                content: row.get("content"),
                reasoning_content: non_empty(row.get::<String, _>("reasoning_content")),
                mcp_execution_ids: row
                    .get::<Option<String>, _>("mcp_execution_ids")
                    .and_then(|raw| serde_json::from_str(&raw).ok())
                    .unwrap_or_default(),
                created_at: row.get("created_at"),
                updated_at: row.get("updated_at"),
            })
            .collect())
    }

    pub async fn add_message(
        &self,
        conversation_id: &str,
        role: &str,
        content: &str,
    ) -> Result<Message, DatabaseError> {
        let id = Uuid::new_v4().to_string();
        let now = sqlite_time_now();
        let mut transaction = self.pool.begin().await?;
        let result = sqlx::query(
            r#"
            INSERT INTO messages
                (id, conversation_id, role, content, reasoning_content, mcp_execution_ids,
                 turn_started_at, created_at, updated_at)
            VALUES (?, ?, ?, ?, '', '', NULL, ?, ?)
            "#,
        )
        .bind(&id)
        .bind(conversation_id)
        .bind(role)
        .bind(content)
        .bind(&now)
        .bind(&now)
        .execute(&mut *transaction)
        .await?;
        if result.rows_affected() != 1 {
            return Err(DatabaseError::Invalid("conversation not found".into()));
        }
        sqlx::query("UPDATE conversations SET updated_at = ? WHERE id = ?")
            .bind(&now)
            .bind(conversation_id)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok(Message {
            id,
            conversation_id: conversation_id.to_owned(),
            role: role.to_owned(),
            content: content.to_owned(),
            reasoning_content: None,
            mcp_execution_ids: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub async fn get_message(
        &self,
        message_id: &str,
    ) -> Result<Option<Message>, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT id, conversation_id, role, content,
                   COALESCE(reasoning_content, '') AS reasoning_content,
                   mcp_execution_ids, created_at, updated_at
            FROM messages WHERE id = ?
            "#,
        )
        .bind(message_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| Message {
            id: row.get("id"),
            conversation_id: row.get("conversation_id"),
            role: row.get("role"),
            content: row.get("content"),
            reasoning_content: non_empty(row.get::<String, _>("reasoning_content")),
            mcp_execution_ids: row
                .get::<Option<String>, _>("mcp_execution_ids")
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default(),
            created_at: row.get("created_at"),
            updated_at: row.get("updated_at"),
        }))
    }

    pub async fn update_message_content(
        &self,
        message_id: &str,
        content: &str,
    ) -> Result<bool, DatabaseError> {
        let now = sqlite_time_now();
        let mut transaction = self.pool.begin().await?;
        let result = sqlx::query(
            r#"
            UPDATE messages
            SET content = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(content)
        .bind(&now)
        .bind(message_id)
        .execute(&mut *transaction)
        .await?;
        if result.rows_affected() > 0 {
            sqlx::query(
                r#"
                UPDATE conversations
                SET updated_at = ?
                WHERE id = (SELECT conversation_id FROM messages WHERE id = ?)
                "#,
            )
            .bind(&now)
            .bind(message_id)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn delete_message(&self, message_id: &str) -> Result<bool, DatabaseError> {
        let result = sqlx::query("DELETE FROM messages WHERE id = ?")
            .bind(message_id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn update_title(&self, id: &str, title: &str) -> Result<bool, DatabaseError> {
        let now = sqlite_time_now();
        let result = sqlx::query("UPDATE conversations SET title = ?, updated_at = ? WHERE id = ?")
            .bind(title.trim())
            .bind(now)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn update_conversation_role(
        &self,
        id: &str,
        role_name: &str,
    ) -> Result<bool, DatabaseError> {
        let result =
            sqlx::query("UPDATE conversations SET role_name = ?, updated_at = ? WHERE id = ?")
                .bind(role_name.trim())
                .bind(sqlite_time_now())
                .bind(id)
                .execute(&self.pool)
                .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn set_pinned(&self, id: &str, pinned: bool) -> Result<bool, DatabaseError> {
        let result = sqlx::query("UPDATE conversations SET pinned = ? WHERE id = ?")
            .bind(i64::from(pinned))
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn set_project(&self, id: &str, project_id: &str) -> Result<bool, DatabaseError> {
        let project_id = project_id.trim();
        if !project_id.is_empty() {
            self.validate_active_project(project_id).await?;
        }
        let now = sqlite_time_now();
        let mut transaction = self.pool.begin().await?;
        let previous = sqlx::query_scalar::<_, Option<String>>(
            "SELECT project_id FROM conversations WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&mut *transaction)
        .await?;
        let Some(previous) = previous else {
            return Ok(false);
        };
        let previous_project_id = previous.unwrap_or_default();
        let result = sqlx::query(
            "UPDATE conversations SET project_id = NULLIF(?, ''), updated_at = ? WHERE id = ?",
        )
        .bind(project_id)
        .bind(&now)
        .bind(id)
        .execute(&mut *transaction)
        .await?;
        if result.rows_affected() == 0 {
            return Ok(false);
        }
        if previous_project_id != project_id {
            if previous_project_id.is_empty() && !project_id.is_empty() {
                sqlx::query(
                    r#"
                    UPDATE assets
                    SET project_id = ?, updated_at = ?
                    WHERE last_scan_conversation_id = ?
                      AND COALESCE(project_id, '') = ''
                      AND manually_unbound = 0
                      AND NOT EXISTS (
                          SELECT 1 FROM asset_suppressions s
                          WHERE s.dedup_key = assets.dedup_key
                            AND s.scope_project_id = ?
                      )
                    "#,
                )
                .bind(project_id)
                .bind(&now)
                .bind(id)
                .bind(project_id)
                .execute(&mut *transaction)
                .await?;
            }
            let vulnerability_ids = sqlx::query_scalar::<_, String>(
                r#"
                SELECT id FROM vulnerabilities
                WHERE conversation_id = ? AND COALESCE(project_id, '') = ?
                "#,
            )
            .bind(id)
            .bind(&previous_project_id)
            .fetch_all(&mut *transaction)
            .await?;
            for vulnerability_id in &vulnerability_ids {
                let relation = sqlx::query(
                    "SELECT COALESCE(project_id, ''), COALESCE(case_id, '') FROM vulnerabilities WHERE id = ?",
                )
                .bind(vulnerability_id)
                .fetch_one(&mut *transaction)
                .await?;
                let vulnerability_project: String = relation.get(0);
                let case_id: String = relation.get(1);
                if !case_id.is_empty() && vulnerability_project != project_id {
                    sqlx::query(
                        r#"
                        INSERT INTO vulnerability_case_events
                            (case_id, action, actor, reason, finding_ids)
                        VALUES (?, 'detach', 'system', '项目归属变更', ?)
                        "#,
                    )
                    .bind(&case_id)
                    .bind(serde_json::json!([vulnerability_id]).to_string())
                    .execute(&mut *transaction)
                    .await?;
                    sqlx::query("UPDATE vulnerabilities SET case_id = NULL WHERE id = ?")
                        .bind(vulnerability_id)
                        .execute(&mut *transaction)
                        .await?;
                }
            }
            if !vulnerability_ids.is_empty() {
                sqlx::query(
                    r#"
                    UPDATE vulnerabilities
                    SET project_id = NULLIF(?, '')
                    WHERE conversation_id = ? AND COALESCE(project_id, '') = ?
                    "#,
                )
                .bind(project_id)
                .bind(id)
                .bind(&previous_project_id)
                .execute(&mut *transaction)
                .await?;
            }
        }
        transaction.commit().await?;
        Ok(true)
    }

    pub async fn delete_conversation(&self, id: &str) -> Result<bool, DatabaseError> {
        let result = sqlx::query("DELETE FROM conversations WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn user_can_access(
        &self,
        user_id: &str,
        scope: &str,
        resource_type: &str,
        resource_id: &str,
    ) -> Result<bool, DatabaseError> {
        if scope == "all" {
            let exists: i64 =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?)")
                    .bind(resource_id)
                    .fetch_one(&self.pool)
                    .await?;
            return Ok(exists != 0);
        }
        let allowed: i64 = sqlx::query_scalar(
            r#"
            SELECT EXISTS(
                SELECT 1 FROM conversations c
                WHERE c.id = ? AND (
                    COALESCE(c.owner_user_id, '') = ?
                    OR EXISTS (
                        SELECT 1 FROM rbac_resource_assignments a
                        WHERE a.user_id = ? AND a.resource_type = ? AND a.resource_id = c.id
                    )
                    OR EXISTS (
                        SELECT 1 FROM projects p
                        WHERE p.id = c.project_id
                          AND (
                              COALESCE(p.owner_user_id, '') = ?
                              OR EXISTS (
                                  SELECT 1 FROM rbac_resource_assignments pa
                                  WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                    AND pa.resource_id = p.id
                              )
                          )
                    )
                )
            )
            "#,
        )
        .bind(resource_id)
        .bind(user_id)
        .bind(user_id)
        .bind(resource_type)
        .bind(user_id)
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(allowed != 0)
    }

    pub async fn user_can_access_project(
        &self,
        user_id: &str,
        scope: &str,
        project_id: &str,
    ) -> Result<bool, DatabaseError> {
        if scope == "all" {
            let exists: i64 =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?)")
                    .bind(project_id)
                    .fetch_one(&self.pool)
                    .await?;
            return Ok(exists != 0);
        }
        let allowed: i64 = sqlx::query_scalar(
            r#"
            SELECT EXISTS(
                SELECT 1 FROM projects p
                WHERE p.id = ? AND (
                    COALESCE(p.owner_user_id, '') = ?
                    OR EXISTS (
                        SELECT 1 FROM rbac_resource_assignments a
                        WHERE a.user_id = ? AND a.resource_type = 'project'
                          AND a.resource_id = p.id
                    )
                )
            )
            "#,
        )
        .bind(project_id)
        .bind(user_id)
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(allowed != 0)
    }

    pub async fn user_can_access_deep_assessment(
        &self,
        user_id: &str,
        scope: &str,
        assessment_id: &str,
    ) -> Result<bool, DatabaseError> {
        if scope == "all" {
            let exists: i64 = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM deep_assessments WHERE id = ?)",
            )
            .bind(assessment_id)
            .fetch_one(&self.pool)
            .await?;
            return Ok(exists != 0);
        }
        let allowed: i64 = sqlx::query_scalar(
            r#"
            SELECT EXISTS(
                SELECT 1 FROM deep_assessments t
                WHERE t.id = ?
                  AND (
                      COALESCE(t.owner_user_id, '') = ?
                      OR EXISTS (
                          SELECT 1 FROM rbac_resource_assignments r
                          WHERE r.user_id = ? AND r.resource_type = 'deep_assessment'
                            AND r.resource_id = t.id
                      )
                      OR (
                          COALESCE(t.project_id, '') != ''
                          AND (
                              EXISTS (
                                  SELECT 1 FROM projects p
                                  WHERE p.id = t.project_id
                                    AND COALESCE(p.owner_user_id, '') = ?
                              )
                              OR EXISTS (
                                  SELECT 1 FROM rbac_resource_assignments pa
                                  WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                    AND pa.resource_id = t.project_id
                              )
                          )
                      )
                  )
            )
            "#,
        )
        .bind(assessment_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(allowed != 0)
    }

    async fn validate_active_project(&self, project_id: &str) -> Result<(), DatabaseError> {
        let status = sqlx::query_scalar::<_, String>("SELECT status FROM projects WHERE id = ?")
            .bind(project_id)
            .fetch_optional(&self.pool)
            .await?;
        match status.as_deref() {
            None => Err(DatabaseError::Invalid("project not found".into())),
            Some("archived") => Err(DatabaseError::Invalid(
                "project is archived and cannot accept conversations".into(),
            )),
            Some(_) => Ok(()),
        }
    }

    pub async fn find_user_for_auth(
        &self,
        username: &str,
    ) -> Result<Option<UserAuthRow>, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT id, username, display_name, password_hash, enabled
            FROM rbac_users WHERE username = ?
            "#,
        )
        .bind(username)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(
            self.build_user_auth(
                row.get("id"),
                row.get("username"),
                row.get("display_name"),
                row.get("password_hash"),
                row.get::<i64, _>("enabled") != 0,
            )
            .await?,
        ))
    }

    pub async fn find_user_for_auth_by_id(
        &self,
        user_id: &str,
    ) -> Result<Option<UserAuthRow>, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT id, username, display_name, password_hash, enabled
            FROM rbac_users WHERE id = ?
            "#,
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(
            self.build_user_auth(
                row.get("id"),
                row.get("username"),
                row.get("display_name"),
                row.get("password_hash"),
                row.get::<i64, _>("enabled") != 0,
            )
            .await?,
        ))
    }

    pub async fn user_scope(&self, user_id: &str) -> Result<String, DatabaseError> {
        let scopes = sqlx::query_scalar::<_, String>(
            r#"
            SELECT COALESCE(r.scope, 'assigned')
            FROM rbac_user_roles ur
            JOIN rbac_roles r ON r.id = ur.role_id
            WHERE ur.user_id = ?
            "#,
        )
        .bind(user_id.trim())
        .fetch_all(&self.pool)
        .await?;
        if scopes.iter().any(|scope| scope == "all") {
            Ok("all".into())
        } else {
            Ok("assigned".into())
        }
    }

    async fn build_user_auth(
        &self,
        user_id: String,
        username: String,
        display_name: String,
        password_hash: String,
        enabled: bool,
    ) -> Result<UserAuthRow, DatabaseError> {
        let role_rows = sqlx::query(
            r#"
            SELECT r.name, r.scope
            FROM rbac_roles r
            JOIN rbac_user_roles ur ON ur.role_id = r.id
            WHERE ur.user_id = ?
            "#,
        )
        .bind(&user_id)
        .fetch_all(&self.pool)
        .await?;
        let roles = role_rows
            .iter()
            .map(|role| role.get::<String, _>("name"))
            .collect::<Vec<_>>();
        let scope = if role_rows
            .iter()
            .any(|role| role.get::<String, _>("scope") == "all")
        {
            "all"
        } else {
            "assigned"
        };
        let permissions = sqlx::query_scalar::<_, String>(
            r#"
            SELECT DISTINCT rp.permission_key
            FROM rbac_role_permissions rp
            JOIN rbac_user_roles ur ON ur.role_id = rp.role_id
            WHERE ur.user_id = ?
            ORDER BY rp.permission_key
            "#,
        )
        .bind(&user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(UserAuthRow {
            id: user_id,
            username,
            display_name,
            password_hash,
            enabled,
            roles,
            permissions,
            scope: scope.into(),
        })
    }

    pub async fn create_auth_session(
        &self,
        token_hash: &str,
        user_id: &str,
        expires_unix: i64,
    ) -> Result<(), DatabaseError> {
        sqlx::query(
            r#"
            INSERT INTO rbac_sessions (token_hash, user_id, expires_unix, created_at)
            VALUES (?, ?, ?, ?)
            ON CONFLICT(token_hash) DO UPDATE SET
                user_id = excluded.user_id,
                expires_unix = excluded.expires_unix,
                created_at = excluded.created_at
            "#,
        )
        .bind(token_hash)
        .bind(user_id)
        .bind(expires_unix)
        .bind(Utc::now().timestamp())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn find_auth_session(
        &self,
        token_hash: &str,
    ) -> Result<Option<(String, i64)>, DatabaseError> {
        Ok(sqlx::query_as::<_, (String, i64)>(
            "SELECT user_id, expires_unix FROM rbac_sessions WHERE token_hash = ?",
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn delete_auth_session(&self, token_hash: &str) -> Result<(), DatabaseError> {
        sqlx::query("DELETE FROM rbac_sessions WHERE token_hash = ?")
            .bind(token_hash)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_auth_sessions_for_user(&self, user_id: &str) -> Result<(), DatabaseError> {
        sqlx::query("DELETE FROM rbac_sessions WHERE user_id = ?")
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_all_auth_sessions(&self) -> Result<(), DatabaseError> {
        sqlx::query("DELETE FROM rbac_sessions")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_expired_auth_sessions(&self, now_unix: i64) -> Result<(), DatabaseError> {
        sqlx::query("DELETE FROM rbac_sessions WHERE expires_unix <= ?")
            .bind(now_unix)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn bootstrap_admin(
        &self,
        username: &str,
        password_hash: &str,
        permissions: &[&str],
    ) -> Result<bool, DatabaseError> {
        let mut transaction = self.pool.begin().await?;
        let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM rbac_users")
            .fetch_one(&mut *transaction)
            .await?;
        if users > 0 {
            transaction.rollback().await?;
            return Ok(false);
        }
        let now = sqlite_time_now();
        let user_id = Uuid::new_v4().to_string();
        let role_id = "builtin-admin".to_string();
        sqlx::query(
            r#"
            INSERT INTO rbac_roles
                (id, name, description, scope, is_system, created_at, updated_at)
            VALUES (?, '管理员', '内置管理员角色', 'all', 1, ?, ?)
            "#,
        )
        .bind(&role_id)
        .bind(&now)
        .bind(&now)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            r#"
            INSERT INTO rbac_users
                (id, username, display_name, password_hash, enabled, is_builtin, created_at, updated_at)
            VALUES (?, ?, ?, ?, 1, 1, ?, ?)
            "#,
        )
        .bind(&user_id)
        .bind(username)
        .bind(username)
        .bind(password_hash)
        .bind(&now)
        .bind(&now)
        .execute(&mut *transaction)
        .await?;
        sqlx::query("INSERT INTO rbac_user_roles (user_id, role_id, created_at) VALUES (?, ?, ?)")
            .bind(&user_id)
            .bind(&role_id)
            .bind(&now)
            .execute(&mut *transaction)
            .await?;
        for permission in permissions {
            sqlx::query(
                "INSERT OR IGNORE INTO rbac_permissions (key, description, created_at) VALUES (?, '', ?)",
            )
            .bind(permission)
            .bind(&now)
            .execute(&mut *transaction)
            .await?;
            sqlx::query(
                "INSERT OR IGNORE INTO rbac_role_permissions (role_id, permission_key, created_at) VALUES (?, ?, ?)",
            )
            .bind(&role_id)
            .bind(permission)
            .bind(&now)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(true)
    }

    pub async fn update_password_hash(
        &self,
        user_id: &str,
        password_hash: &str,
    ) -> Result<(), DatabaseError> {
        sqlx::query("UPDATE rbac_users SET password_hash = ?, updated_at = ? WHERE id = ?")
            .bind(password_hash)
            .bind(sqlite_time_now())
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn update_builtin_admin_password_hash(
        &self,
        password_hash: &str,
    ) -> Result<bool, DatabaseError> {
        let result = sqlx::query(
            "UPDATE rbac_users SET password_hash = ?, updated_at = ? WHERE username = 'admin' AND is_builtin = 1",
        )
        .bind(password_hash)
        .bind(sqlite_time_now())
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }
}

fn agent_run_from_row(row: sqlx::sqlite::SqliteRow) -> AgentRunRecord {
    let raw_result: String = row.get("result");
    let result = serde_json::from_str(&raw_result)
        .unwrap_or_else(|_| serde_json::json!({ "raw": raw_result }));
    AgentRunRecord {
        run_id: row.get("run_id"),
        user_id: row.get("user_id"),
        idempotency_key: row.get("idempotency_key"),
        fingerprint: row.get("fingerprint"),
        conversation_id: row.get("conversation_id"),
        assistant_message_id: row.get("assistant_message_id"),
        status: row.get("status"),
        result,
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

pub fn sqlite_time_now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn non_empty(value: String) -> Option<String> {
    if value.is_empty() { None } else { Some(value) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn vulnerability_verification_columns_migrate_legacy_rows_idempotently() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("legacy-vuln.db");
        let legacy = Database::connect(&path).await.expect("legacy database");
        sqlx::query(
            "INSERT INTO vulnerabilities(id, title, severity) VALUES ('v-old', 'old finding', 'high')",
        )
        .execute(legacy.pool())
        .await
        .expect("insert legacy vulnerability");
        // 还原迁移前表结构：去掉增强第一批新增索引与列。
        sqlx::query("DROP INDEX IF EXISTS idx_vulnerabilities_verification")
            .execute(legacy.pool())
            .await
            .expect("drop new index");
        for column in [
            "verification_status",
            "evidence_level",
            "poc_script",
            "request_evidence",
            "response_evidence",
            "verified_by",
            "verified_at",
            "verification_note",
        ] {
            sqlx::query(&format!("ALTER TABLE vulnerabilities DROP COLUMN {column}"))
                .execute(legacy.pool())
                .await
                .expect("drop new column");
        }
        drop(legacy);

        for _ in 0..2 {
            let upgraded = Database::connect(&path).await.expect("upgraded database");
            let (status, level): (String, String) = sqlx::query_as(
                "SELECT verification_status, evidence_level FROM vulnerabilities WHERE id = 'v-old'",
            )
            .fetch_one(upgraded.pool())
            .await
            .expect("migrated row");
            assert_eq!(status, "pending");
            assert_eq!(level, "L1");
            let columns: Vec<String> = sqlx::query("PRAGMA table_info(vulnerabilities)")
                .fetch_all(upgraded.pool())
                .await
                .expect("columns")
                .iter()
                .map(|row| row.get::<String, _>("name"))
                .collect();
            assert_eq!(
                columns.iter().filter(|name| *name == "verification_status").count(),
                1
            );
            drop(upgraded);
        }
    }


    #[tokio::test]
    async fn batch_scope_columns_migrate_legacy_rows_idempotently() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("legacy-batch.db");
        let legacy = Database::connect(&path).await.expect("legacy database");
        sqlx::query(
            "INSERT INTO batch_task_queues(id, title, status, created_at) VALUES ('q-old', 'old queue', 'paused', '2026-01-01 00:00:00')",
        )
        .execute(legacy.pool())
        .await
        .expect("insert legacy queue");
        for column in [
            "authorized_targets",
            "authorizer",
            "authorization_confirmed",
            "authorization_confirmed_by",
            "authorization_confirmed_at",
            "scope_hash",
            "acceptance_items",
            "time_budget_minutes",
            "cost_budget_cents",
            "cost_currency",
        ] {
            sqlx::query(&format!(
                "ALTER TABLE batch_task_queues DROP COLUMN {column}"
            ))
            .execute(legacy.pool())
            .await
            .expect("drop new column");
        }
        drop(legacy);

        for _ in 0..2 {
            let upgraded = Database::connect(&path).await.expect("upgraded database");
            let (confirmed, targets, authorizer): (i64, String, String) = sqlx::query_as(
                "SELECT authorization_confirmed, authorized_targets, authorizer FROM batch_task_queues WHERE id = 'q-old'",
            )
            .fetch_one(upgraded.pool())
            .await
            .expect("migrated row");
            // 存量队列默认未确认，不假装已授权。
            assert_eq!(confirmed, 0);
            assert_eq!(targets, "[]");
            assert_eq!(authorizer, "");
            let columns: Vec<String> =
                sqlx::query("PRAGMA table_info(batch_task_queues)")
                    .fetch_all(upgraded.pool())
                    .await
                    .expect("columns")
                    .iter()
                    .map(|row| row.get::<String, _>("name"))
                    .collect();
            assert_eq!(
                columns
                    .iter()
                    .filter(|name| *name == "authorization_confirmed")
                    .count(),
                1
            );
            drop(upgraded);
        }
    }

    #[tokio::test]
    async fn database_upgrade_migrates_legacy_pi_identifiers() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("legacy.db");
        let legacy = Database::connect(&path).await.expect("legacy database");
        sqlx::query(
            "ALTER TABLE conversations RENAME COLUMN agent_session_revision TO pi_session_revision",
        )
        .execute(legacy.pool())
        .await
        .expect("restore legacy column");
        sqlx::query("DROP TABLE agent_session_roots")
            .execute(legacy.pool())
            .await
            .expect("drop new root table");
        sqlx::query("CREATE TABLE pi_session_roots (path TEXT PRIMARY KEY)")
            .execute(legacy.pool())
            .await
            .expect("create legacy root table");
        sqlx::query("INSERT INTO pi_session_roots(path) VALUES ('legacy-root')")
            .execute(legacy.pool())
            .await
            .expect("insert legacy root");
        sqlx::query(
            "INSERT INTO conversations(id, title, created_at, updated_at) VALUES ('c1', 'legacy', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .execute(legacy.pool())
        .await
        .expect("insert conversation");
        sqlx::query(
            "INSERT INTO messages(id, conversation_id, role, content, created_at, updated_at) VALUES ('m1', 'c1', 'assistant', '', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .execute(legacy.pool())
        .await
        .expect("insert message");
        sqlx::query(
            "INSERT INTO process_details(id, message_id, conversation_id, event_type, message, data, created_at) VALUES ('pd1', 'm1', 'c1', 'pi_model_retry', 'retry', '{\"piScope\":\"main\"}', '2026-01-01T00:00:00Z')",
        )
        .execute(legacy.pool())
        .await
        .expect("insert process detail");
        sqlx::query(
            "INSERT INTO operation_evidence(id, owner_id, kind, source, sha256, created_at, payload) VALUES ('ev1', 'u1', 'http', 'pi_provider_hook', 'sha', '2026-01-01T00:00:00Z', '{}')",
        )
        .execute(legacy.pool())
        .await
        .expect("insert evidence");
        drop(legacy);

        let upgraded = Database::connect(&path)
            .await
            .expect("upgraded database");
        let columns: Vec<String> = sqlx::query("PRAGMA table_info(conversations)")
            .fetch_all(upgraded.pool())
            .await
            .expect("conversation columns")
            .iter()
            .map(|row| row.get::<String, _>("name"))
            .collect();
        assert!(columns.iter().any(|name| name == "agent_session_revision"));
        assert!(!columns.iter().any(|name| name == "pi_session_revision"));
        let old_table: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'pi_session_roots'",
        )
        .fetch_one(upgraded.pool())
        .await
        .expect("legacy table check");
        assert_eq!(old_table, 0);
        let root: String = sqlx::query_scalar("SELECT path FROM agent_session_roots")
            .fetch_one(upgraded.pool())
            .await
            .expect("migrated root");
        assert_eq!(root, "legacy-root");
        let (event_type, data): (String, String) = sqlx::query_as(
            "SELECT event_type, data FROM process_details WHERE id = 'pd1'",
        )
        .fetch_one(upgraded.pool())
        .await
        .expect("migrated process detail");
        assert_eq!(event_type, "agent_model_retry");
        assert!(data.contains("\"agentScope\""));
        let source: String =
            sqlx::query_scalar("SELECT source FROM operation_evidence WHERE id = 'ev1'")
                .fetch_one(upgraded.pool())
                .await
                .expect("migrated evidence");
        assert_eq!(source, "agent_provider_hook");
    }
}
