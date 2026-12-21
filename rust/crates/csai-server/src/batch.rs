use serde::Serialize;
use sqlx::Row;
use uuid::Uuid;

use crate::db::{Database, DatabaseError, sqlite_time_now};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchTask {
    pub id: String,
    pub message: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub conversation_id: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub result: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchQueue {
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub role: String,
    pub hitl_policy: String,
    pub agent_mode: String,
    pub schedule_mode: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cron_expr: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<String>,
    pub schedule_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_schedule_trigger_at: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_schedule_error: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_run_error: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub project_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub collection_id: String,
    pub concurrency: i64,
    pub tasks: Vec<BatchTask>,
    pub status: String,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    pub current_index: i64,
}

#[derive(Debug, Clone, Default)]
pub struct BatchQueueFilter {
    pub status: String,
    pub keyword: String,
}

#[derive(Debug, Clone)]
pub struct NewBatchQueue {
    pub title: String,
    pub role: String,
    pub hitl_policy: String,
    pub agent_mode: String,
    pub schedule_mode: String,
    pub cron_expr: String,
    pub next_run_at: Option<String>,
    pub project_id: String,
    pub collection_id: String,
    pub concurrency: i64,
    pub owner_user_id: String,
    pub tasks: Vec<String>,
}

impl Database {
    pub async fn create_batch_queue(
        &self,
        input: &NewBatchQueue,
    ) -> Result<BatchQueue, DatabaseError> {
        if input.tasks.is_empty() {
            return Err(DatabaseError::Invalid("task list must not be empty".into()));
        }
        if input.tasks.len() > 10_000 {
            return Err(DatabaseError::Invalid(
                "queue cannot contain more than 10000 tasks".into(),
            ));
        }
        let id = format!(
            "{}-{}",
            chrono::Utc::now().format("%Y%m%d%H%M%S"),
            &Uuid::new_v4().simple().to_string()[..8]
        );
        let now = sqlite_time_now();
        let mut transaction = self.pool().begin().await?;
        sqlx::query(
            r#"
            INSERT INTO batch_task_queues
                (id, title, role, agent_mode, hitl_policy, schedule_mode, cron_expr,
                 next_run_at, schedule_enabled, project_id, concurrency, status,
                 created_at, current_index, owner_user_id, collection_id)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?, 'pending', ?, 0, ?, ?)
            "#,
        )
        .bind(&id)
        .bind(&input.title)
        .bind(&input.role)
        .bind(&input.agent_mode)
        .bind(&input.hitl_policy)
        .bind(&input.schedule_mode)
        .bind(&input.cron_expr)
        .bind(&input.next_run_at)
        .bind(&input.project_id)
        .bind(input.concurrency)
        .bind(&now)
        .bind(&input.owner_user_id)
        .bind(&input.collection_id)
        .execute(&mut *transaction)
        .await?;
        for message in &input.tasks {
            if message.trim().is_empty() {
                continue;
            }
            let task_id = Uuid::new_v4().simple().to_string()[..8].to_owned();
            sqlx::query(
                "INSERT INTO batch_tasks (id, queue_id, message, status) VALUES (?, ?, ?, 'pending')",
            )
            .bind(task_id)
            .bind(&id)
            .bind(message)
            .execute(&mut *transaction)
            .await?;
        }
        sqlx::query(
            r#"
            INSERT OR IGNORE INTO rbac_resource_assignments
                (id, user_id, resource_type, resource_id, created_at)
            VALUES (?, ?, 'batch_task', ?, ?)
            "#,
        )
        .bind(Uuid::new_v4().to_string())
        .bind(&input.owner_user_id)
        .bind(&id)
        .bind(&now)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        self.get_batch_queue(&id)
            .await?
            .ok_or_else(|| DatabaseError::Invalid("failed to load created batch queue".into()))
    }

    pub async fn get_batch_queue(&self, id: &str) -> Result<Option<BatchQueue>, DatabaseError> {
        let row = sqlx::query("SELECT * FROM batch_task_queues WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let tasks = sqlx::query(
            r#"
            SELECT id, message, COALESCE(conversation_id, '') AS conversation_id, status,
                   started_at, completed_at, COALESCE(error, '') AS error,
                   COALESCE(result, '') AS result
            FROM batch_tasks WHERE queue_id = ? ORDER BY rowid ASC
            "#,
        )
        .bind(id)
        .fetch_all(self.pool())
        .await?
        .into_iter()
        .map(task_from_row)
        .collect();
        Ok(Some(queue_from_row(row, tasks)))
    }

    pub async fn list_batch_queues(
        &self,
        filter: &BatchQueueFilter,
        user_id: &str,
        scope: &str,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<BatchQueue>, i64), DatabaseError> {
        let access = r#"
            (? = 'all'
             OR COALESCE(q.owner_user_id, '') = ?
             OR EXISTS (
                 SELECT 1 FROM rbac_resource_assignments ra
                 WHERE ra.user_id = ? AND ra.resource_type = 'batch_task'
                   AND ra.resource_id = q.id
             ))
        "#;
        let keyword = format!("%{}%", filter.keyword);
        let rows = sqlx::query(&format!(
            r#"
            SELECT q.* FROM batch_task_queues q
            WHERE {access}
              AND (? = '' OR ? = 'all' OR q.status = ?)
              AND (? = '' OR q.title LIKE ? OR COALESCE(q.role, '') LIKE ?)
            ORDER BY q.created_at DESC, q.rowid DESC LIMIT ? OFFSET ?
            "#
        ))
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(&filter.status)
        .bind(&filter.status)
        .bind(&filter.status)
        .bind(&filter.keyword)
        .bind(&keyword)
        .bind(&keyword)
        .bind(limit)
        .bind(offset)
        .fetch_all(self.pool())
        .await?;
        let total = sqlx::query_scalar::<_, i64>(&format!(
            r#"
            SELECT COUNT(*) FROM batch_task_queues q
            WHERE {access}
              AND (? = '' OR ? = 'all' OR q.status = ?)
              AND (? = '' OR q.title LIKE ? OR COALESCE(q.role, '') LIKE ?)
            "#
        ))
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(&filter.status)
        .bind(&filter.status)
        .bind(&filter.status)
        .bind(&filter.keyword)
        .bind(&keyword)
        .bind(&keyword)
        .fetch_one(self.pool())
        .await?;
        let mut queues = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row.get("id");
            let tasks = self.batch_tasks(&id).await?;
            queues.push(queue_from_row(row, tasks));
        }
        Ok((queues, total))
    }

    async fn batch_tasks(&self, queue_id: &str) -> Result<Vec<BatchTask>, DatabaseError> {
        Ok(self
            .get_batch_queue(queue_id)
            .await?
            .map(|queue| queue.tasks)
            .unwrap_or_default())
    }

    pub async fn batch_queue_access(
        &self,
        id: &str,
        user_id: &str,
        scope: &str,
    ) -> Result<bool, DatabaseError> {
        if scope == "all" {
            return Ok(self.get_batch_queue(id).await?.is_some());
        }
        let count = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT COUNT(*) FROM batch_task_queues q
            WHERE q.id = ?
              AND (COALESCE(q.owner_user_id, '') = ?
                   OR EXISTS (
                       SELECT 1 FROM rbac_resource_assignments ra
                       WHERE ra.user_id = ? AND ra.resource_type = 'batch_task'
                         AND ra.resource_id = q.id
                   ))
            "#,
        )
        .bind(id)
        .bind(user_id)
        .bind(user_id)
        .fetch_one(self.pool())
        .await?;
        Ok(count > 0)
    }

    pub async fn update_batch_queue_metadata(
        &self,
        id: &str,
        title: &str,
        role: &str,
        agent_mode: &str,
        concurrency: i64,
        hitl_policy: Option<&str>,
    ) -> Result<bool, DatabaseError> {
        Ok(sqlx::query(
            r#"
            UPDATE batch_task_queues
            SET title = ?, role = ?, agent_mode = ?, concurrency = ?,
                hitl_policy = COALESCE(?, hitl_policy)
            WHERE id = ?
            "#,
        )
        .bind(title)
        .bind(role)
        .bind(agent_mode)
        .bind(concurrency.clamp(1, 8))
        .bind(hitl_policy)
        .bind(id)
        .execute(self.pool())
        .await?
        .rows_affected()
            > 0)
    }

    pub async fn update_batch_queue_schedule(
        &self,
        id: &str,
        schedule_mode: &str,
        cron_expr: &str,
        next_run_at: Option<&str>,
        schedule_enabled: Option<bool>,
    ) -> Result<bool, DatabaseError> {
        Ok(sqlx::query(
            r#"
            UPDATE batch_task_queues
            SET schedule_mode = ?, cron_expr = ?, next_run_at = ?,
                schedule_enabled = COALESCE(?, schedule_enabled)
            WHERE id = ?
            "#,
        )
        .bind(schedule_mode)
        .bind(cron_expr)
        .bind(next_run_at)
        .bind(schedule_enabled.map(i64::from))
        .bind(id)
        .execute(self.pool())
        .await?
        .rows_affected()
            > 0)
    }

    pub async fn set_batch_queue_schedule_enabled(
        &self,
        id: &str,
        enabled: bool,
    ) -> Result<bool, DatabaseError> {
        Ok(
            sqlx::query("UPDATE batch_task_queues SET schedule_enabled = ? WHERE id = ?")
                .bind(i64::from(enabled))
                .bind(id)
                .execute(self.pool())
                .await?
                .rows_affected()
                > 0,
        )
    }

    pub async fn cron_scheduled_batch_queues(&self) -> Result<Vec<BatchQueue>, DatabaseError> {
        let rows = sqlx::query(
            r#"
            SELECT * FROM batch_task_queues
            WHERE schedule_mode = 'cron'
              AND schedule_enabled = 1
              AND status NOT IN ('cancelled', 'running', 'paused')
            ORDER BY created_at ASC, rowid ASC
            "#,
        )
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| queue_from_row(row, Vec::new()))
            .collect())
    }

    pub async fn set_batch_queue_schedule_error(
        &self,
        id: &str,
        error: &str,
    ) -> Result<(), DatabaseError> {
        sqlx::query("UPDATE batch_task_queues SET last_schedule_error = ? WHERE id = ?")
            .bind(error)
            .bind(id)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    pub async fn refresh_batch_queue_next_run(
        &self,
        id: &str,
        next_run_at: &str,
    ) -> Result<(), DatabaseError> {
        sqlx::query(
            "UPDATE batch_task_queues SET next_run_at = ? WHERE id = ? AND schedule_mode = 'cron'",
        )
        .bind(next_run_at)
        .bind(id)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub async fn claim_scheduled_batch_queue_run(
        &self,
        id: &str,
        next_run_at: &str,
    ) -> Result<Option<String>, DatabaseError> {
        let now = sqlite_time_now();
        let mut transaction = self.pool().begin().await?;
        let owner = sqlx::query_scalar::<_, Option<String>>(
            "SELECT owner_user_id FROM batch_task_queues WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&mut *transaction)
        .await?
        .flatten();
        let Some(owner) = owner else {
            return Ok(None);
        };
        let updated = sqlx::query(
            r#"
            UPDATE batch_task_queues
            SET status = 'running', started_at = ?, completed_at = NULL,
                current_index = 0, last_run_error = '',
                last_schedule_trigger_at = ?, last_schedule_error = '',
                next_run_at = ?
            WHERE id = ?
              AND schedule_mode = 'cron'
              AND schedule_enabled = 1
              AND status NOT IN ('running', 'paused', 'cancelled')
            "#,
        )
        .bind(&now)
        .bind(&now)
        .bind(next_run_at)
        .bind(id)
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        if updated == 0 {
            return Ok(None);
        }
        sqlx::query(
            r#"
            UPDATE batch_tasks
            SET status = 'pending', started_at = NULL, completed_at = NULL,
                error = '', result = '', conversation_id = NULL
            WHERE queue_id = ?
            "#,
        )
        .bind(id)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(Some(owner))
    }

    pub async fn begin_batch_queue(&self, id: &str) -> Result<bool, DatabaseError> {
        let now = sqlite_time_now();
        let result = sqlx::query(
            r#"
            UPDATE batch_task_queues
            SET status = 'running', started_at = COALESCE(started_at, ?),
                completed_at = NULL, last_run_error = ''
            WHERE id = ? AND status != 'running'
            "#,
        )
        .bind(&now)
        .bind(id)
        .execute(self.pool())
        .await?
        .rows_affected();
        Ok(result > 0)
    }

    pub async fn pause_batch_queue(&self, id: &str) -> Result<bool, DatabaseError> {
        Ok(sqlx::query(
            "UPDATE batch_task_queues SET status = 'paused' WHERE id = ? AND status IN ('pending', 'running', 'paused')",
        )
        .bind(id)
        .execute(self.pool())
        .await?
        .rows_affected()
            > 0)
    }

    pub async fn finish_batch_queue(
        &self,
        id: &str,
        status: &str,
        error: &str,
    ) -> Result<(), DatabaseError> {
        let now = sqlite_time_now();
        sqlx::query(
            r#"
            UPDATE batch_task_queues
            SET status = ?, completed_at = ?, last_run_error = ?
            WHERE id = ? AND status = 'running'
            "#,
        )
        .bind(status)
        .bind(&now)
        .bind(error)
        .bind(id)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub async fn reset_batch_queue(&self, id: &str) -> Result<bool, DatabaseError> {
        let mut transaction = self.pool().begin().await?;
        let updated = sqlx::query(
            r#"
            UPDATE batch_task_queues
            SET status = 'pending', started_at = NULL, completed_at = NULL,
                current_index = 0, last_run_error = ''
            WHERE id = ? AND status IN ('completed', 'cancelled', 'paused', 'pending')
            "#,
        )
        .bind(id)
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        if updated > 0 {
            sqlx::query(
                r#"
                UPDATE batch_tasks
                SET status = 'pending', started_at = NULL, completed_at = NULL,
                    error = '', result = '', conversation_id = NULL
                WHERE queue_id = ?
                "#,
            )
            .bind(id)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(updated > 0)
    }

    pub async fn add_batch_task(
        &self,
        queue_id: &str,
        message: &str,
    ) -> Result<BatchTask, DatabaseError> {
        if message.trim().is_empty() {
            return Err(DatabaseError::Invalid(
                "task message must not be empty".into(),
            ));
        }
        let id = Uuid::new_v4().simple().to_string()[..8].to_owned();
        sqlx::query(
            "INSERT INTO batch_tasks (id, queue_id, message, status) VALUES (?, ?, ?, 'pending')",
        )
        .bind(&id)
        .bind(queue_id)
        .bind(message)
        .execute(self.pool())
        .await?;
        Ok(BatchTask {
            id,
            message: message.into(),
            conversation_id: String::new(),
            status: "pending".into(),
            started_at: None,
            completed_at: None,
            error: String::new(),
            result: String::new(),
        })
    }

    pub async fn update_batch_task_message(
        &self,
        queue_id: &str,
        task_id: &str,
        message: &str,
    ) -> Result<bool, DatabaseError> {
        Ok(sqlx::query(
            "UPDATE batch_tasks SET message = ? WHERE queue_id = ? AND id = ? AND status != 'running'",
        )
        .bind(message)
        .bind(queue_id)
        .bind(task_id)
        .execute(self.pool())
        .await?
        .rows_affected()
            > 0)
    }

    pub async fn delete_batch_task(
        &self,
        queue_id: &str,
        task_id: &str,
    ) -> Result<bool, DatabaseError> {
        Ok(sqlx::query(
            "DELETE FROM batch_tasks WHERE queue_id = ? AND id = ? AND status != 'running'",
        )
        .bind(queue_id)
        .bind(task_id)
        .execute(self.pool())
        .await?
        .rows_affected()
            > 0)
    }

    pub async fn delete_batch_queue(&self, id: &str) -> Result<bool, DatabaseError> {
        let status =
            sqlx::query_scalar::<_, String>("SELECT status FROM batch_task_queues WHERE id = ?")
                .bind(id)
                .fetch_optional(self.pool())
                .await?;
        if status.as_deref() == Some("running") {
            return Err(DatabaseError::Invalid(
                "batch queue is still running".into(),
            ));
        }
        Ok(sqlx::query("DELETE FROM batch_task_queues WHERE id = ?")
            .bind(id)
            .execute(self.pool())
            .await?
            .rows_affected()
            > 0)
    }

    pub async fn pending_batch_tasks(
        &self,
        queue_id: &str,
        limit: i64,
    ) -> Result<Vec<BatchTask>, DatabaseError> {
        Ok(sqlx::query(
            r#"
            SELECT id, message, COALESCE(conversation_id, '') AS conversation_id, status,
                   started_at, completed_at, COALESCE(error, '') AS error,
                   COALESCE(result, '') AS result
            FROM batch_tasks
            WHERE queue_id = ? AND status IN ('pending', 'cancelled')
            ORDER BY rowid ASC LIMIT ?
            "#,
        )
        .bind(queue_id)
        .bind(limit)
        .fetch_all(self.pool())
        .await?
        .into_iter()
        .map(task_from_row)
        .collect())
    }

    pub async fn mark_batch_task_running(&self, task_id: &str) -> Result<bool, DatabaseError> {
        Ok(sqlx::query(
            r#"
            UPDATE batch_tasks
            SET status = 'running', started_at = ?, completed_at = NULL,
                error = '', result = ''
            WHERE id = ? AND status != 'running'
            "#,
        )
        .bind(sqlite_time_now())
        .bind(task_id)
        .execute(self.pool())
        .await?
        .rows_affected()
            > 0)
    }

    pub async fn fail_pending_batch_tasks(
        &self,
        queue_id: &str,
        status: &str,
        error: &str,
    ) -> Result<u64, DatabaseError> {
        Ok(sqlx::query(
            r#"
            UPDATE batch_tasks
            SET status = ?, completed_at = ?, error = ?
            WHERE queue_id = ? AND status IN ('pending', 'cancelled')
            "#,
        )
        .bind(status)
        .bind(sqlite_time_now())
        .bind(error)
        .bind(queue_id)
        .execute(self.pool())
        .await?
        .rows_affected())
    }

    pub async fn reset_batch_task(
        &self,
        queue_id: &str,
        task_id: &str,
    ) -> Result<bool, DatabaseError> {
        Ok(sqlx::query(
            r#"
            UPDATE batch_tasks
            SET status = 'pending', started_at = NULL, completed_at = NULL,
                error = '', result = '', conversation_id = NULL
            WHERE queue_id = ? AND id = ?
            "#,
        )
        .bind(queue_id)
        .bind(task_id)
        .execute(self.pool())
        .await?
        .rows_affected()
            > 0)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn complete_batch_task(
        &self,
        task_id: &str,
        status: &str,
        conversation_id: &str,
        result: &str,
        error: &str,
    ) -> Result<(), DatabaseError> {
        sqlx::query(
            r#"
            UPDATE batch_tasks
            SET status = ?, conversation_id = NULLIF(?, ''), result = ?,
                error = ?, completed_at = ?
            WHERE id = ?
            "#,
        )
        .bind(status)
        .bind(conversation_id)
        .bind(result)
        .bind(error)
        .bind(sqlite_time_now())
        .bind(task_id)
        .execute(self.pool())
        .await?;
        Ok(())
    }
}

fn queue_from_row(row: sqlx::sqlite::SqliteRow, tasks: Vec<BatchTask>) -> BatchQueue {
    BatchQueue {
        id: row.get("id"),
        title: row.get::<Option<String>, _>("title").unwrap_or_default(),
        role: row.get::<Option<String>, _>("role").unwrap_or_default(),
        hitl_policy: row.get("hitl_policy"),
        agent_mode: row.get("agent_mode"),
        schedule_mode: row.get("schedule_mode"),
        cron_expr: row
            .get::<Option<String>, _>("cron_expr")
            .unwrap_or_default(),
        next_run_at: row.get("next_run_at"),
        schedule_enabled: row.get::<i64, _>("schedule_enabled") != 0,
        last_schedule_trigger_at: row.get("last_schedule_trigger_at"),
        last_schedule_error: row
            .get::<Option<String>, _>("last_schedule_error")
            .unwrap_or_default(),
        last_run_error: row
            .get::<Option<String>, _>("last_run_error")
            .unwrap_or_default(),
        project_id: row
            .get::<Option<String>, _>("project_id")
            .unwrap_or_default(),
        collection_id: row
            .get::<Option<String>, _>("collection_id")
            .unwrap_or_default(),
        concurrency: row
            .get::<Option<i64>, _>("concurrency")
            .unwrap_or(1)
            .clamp(1, 8),
        tasks,
        status: row.get("status"),
        created_at: row.get("created_at"),
        started_at: row.get("started_at"),
        completed_at: row.get("completed_at"),
        current_index: row.get::<Option<i64>, _>("current_index").unwrap_or(0),
    }
}

fn task_from_row(row: sqlx::sqlite::SqliteRow) -> BatchTask {
    BatchTask {
        id: row.get("id"),
        message: row.get("message"),
        conversation_id: row.get("conversation_id"),
        status: row.get("status"),
        started_at: row.get("started_at"),
        completed_at: row.get("completed_at"),
        error: row.get("error"),
        result: row.get("result"),
    }
}
