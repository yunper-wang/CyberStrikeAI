use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

use crate::db::{Database, DatabaseError, escape_like, sqlite_time_now};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub scope_json: String,
    pub lessons_mode: String,
    pub status: String,
    pub pinned: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectFact {
    pub id: String,
    pub project_id: String,
    pub fact_key: String,
    pub category: String,
    pub summary: String,
    #[serde(default)]
    pub body: String,
    pub confidence: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_conversation_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_message_id: String,
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub related_vulnerability_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub confirmation_note: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asset_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub execution_ids: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectFactEdge {
    pub id: String,
    pub project_id: String,
    pub source_fact_key: String,
    pub target_fact_key: String,
    pub edge_type: String,
    pub confidence: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_conversation_id: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectStats {
    pub fact_count: i64,
    pub vuln_count: i64,
    pub conversation_count: i64,
    pub sparse_fact_count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectSummaryItem {
    pub id: String,
    pub name: String,
    pub description: String,
    pub scope_json: String,
    pub lessons_mode: String,
    pub status: String,
    pub pinned: bool,
    pub created_at: String,
    pub updated_at: String,
    pub conversation_count: i64,
    pub fact_count: i64,
    pub vulnerability_count: i64,
    pub last_activity_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DashboardFact {
    pub id: String,
    pub project_id: String,
    pub project_name: String,
    pub fact_key: String,
    pub category: String,
    pub summary: String,
    pub confidence: String,
    pub pinned: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DashboardSummary {
    pub active_projects: i64,
    pub total_facts: i64,
    pub open_vulnerabilities: i64,
    pub recent_facts: Vec<DashboardFact>,
}

#[derive(Debug, Clone)]
pub struct ProjectUpdate {
    pub name: Option<String>,
    pub description: Option<String>,
    pub scope_json: Option<String>,
    pub lessons_mode: Option<String>,
    pub status: Option<String>,
    pub pinned: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct ProjectFactUpdate {
    pub fact_key: Option<String>,
    pub category: Option<String>,
    pub summary: Option<String>,
    pub body: Option<String>,
    pub clear_body: bool,
    pub confidence: Option<String>,
    pub pinned: Option<bool>,
    pub related_vulnerability_id: Option<String>,
    pub confirmation_note: Option<String>,
    pub asset_ids: Option<Vec<String>>,
    pub execution_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default)]
pub struct ProjectFactListFilter {
    pub category: String,
    pub confidence: String,
    pub search: String,
    pub related_vulnerability_id: String,
    pub exclude_deprecated: bool,
    pub sparse_only: bool,
    pub limit: i64,
    pub offset: i64,
}

pub fn requires_attack_chain_body(category: &str, fact_key: &str) -> bool {
    let category = category.trim().to_ascii_lowercase();
    if matches!(category.as_str(), "finding" | "chain" | "exploit" | "poc" | "vuln") {
        return true;
    }
    let key = fact_key.trim().to_ascii_lowercase();
    ["finding/", "chain/", "exploit/", "poc/"]
        .iter()
        .any(|prefix| key.starts_with(prefix))
}

pub fn is_sparse_fact_body(category: &str, fact_key: &str, body: &str) -> bool {
    if !requires_attack_chain_body(category, fact_key) {
        return false;
    }
    let body = body.trim();
    if body.is_empty() {
        return true;
    }
    let lower = body.to_ascii_lowercase();
    let has_steps = lower.contains("攻击链")
        || lower.contains("## 攻击")
        || lower.contains("## exploit")
        || lower.contains("## poc");
    let has_http = lower.contains("```http")
        || lower.contains("```bash")
        || lower.contains("curl ")
        || lower.contains("get ")
        || lower.contains("post ");
    let has_request = lower.contains("请求")
        || lower.contains("响应")
        || lower.contains("payload");
    !(has_steps || has_http || has_request)
}

impl Database {
    pub async fn list_projects_for_access(
        &self,
        user_id: &str,
        scope: &str,
        status: &str,
        search: &str,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<Project>, i64), DatabaseError> {
        let pattern = format!("%{}%", escape_like(search));
        let rows = sqlx::query(
            r#"
            SELECT id, name, COALESCE(description, '') AS description,
                   COALESCE(scope_json, '') AS scope_json,
                   lessons_mode, status, COALESCE(pinned, 0) AS pinned,
                   created_at, updated_at
            FROM projects
            WHERE (? = 'all'
                   OR COALESCE(owner_user_id, '') = ?
                   OR EXISTS (
                       SELECT 1 FROM rbac_resource_assignments a
                       WHERE a.user_id = ? AND a.resource_type = 'project'
                         AND a.resource_id = projects.id
                   ))
              AND (? = '' OR status = ?)
              AND (? = '' OR LOWER(name) LIKE LOWER(?) ESCAPE '\'
                   OR LOWER(COALESCE(description, '')) LIKE LOWER(?) ESCAPE '\'
                   OR LOWER(id) LIKE LOWER(?) ESCAPE '\')
            ORDER BY pinned DESC, updated_at DESC
            LIMIT ? OFFSET ?
            "#,
        )
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(status)
        .bind(status)
        .bind(search)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&pattern)
        .bind(limit)
        .bind(offset)
        .fetch_all(self.pool())
        .await?;
        let total = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT COUNT(*)
            FROM projects
            WHERE (? = 'all'
                   OR COALESCE(owner_user_id, '') = ?
                   OR EXISTS (
                       SELECT 1 FROM rbac_resource_assignments a
                       WHERE a.user_id = ? AND a.resource_type = 'project'
                         AND a.resource_id = projects.id
                   ))
              AND (? = '' OR status = ?)
              AND (? = '' OR LOWER(name) LIKE LOWER(?) ESCAPE '\'
                   OR LOWER(COALESCE(description, '')) LIKE LOWER(?) ESCAPE '\'
                   OR LOWER(id) LIKE LOWER(?) ESCAPE '\')
            "#,
        )
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(status)
        .bind(status)
        .bind(search)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&pattern)
        .fetch_one(self.pool())
        .await?;
        Ok((rows.into_iter().map(project_from_row).collect(), total))
    }

    pub async fn list_project_summaries(
        &self,
        user_id: &str,
        scope: &str,
        limit: i64,
    ) -> Result<Vec<ProjectSummaryItem>, DatabaseError> {
        let rows = sqlx::query(
            r#"
            SELECT p.id, p.name, COALESCE(p.description, '') AS description,
                   COALESCE(p.scope_json, '') AS scope_json, p.lessons_mode, p.status,
                   COALESCE(p.pinned, 0) AS pinned, p.created_at, p.updated_at,
                   (SELECT COUNT(*) FROM conversations c WHERE c.project_id = p.id) AS conversation_count,
                   (SELECT COUNT(*) FROM project_facts f
                    WHERE f.project_id = p.id AND f.confidence != 'deprecated') AS fact_count,
                   (SELECT COUNT(*) FROM vulnerabilities v WHERE v.project_id = p.id) AS vulnerability_count,
                   COALESCE(p.updated_at, p.created_at) AS last_activity_at
            FROM projects p
            WHERE (? = 'all'
                   OR COALESCE(p.owner_user_id, '') = ?
                   OR EXISTS (
                       SELECT 1 FROM rbac_resource_assignments a
                       WHERE a.user_id = ? AND a.resource_type = 'project'
                         AND a.resource_id = p.id
                   ))
            ORDER BY p.pinned DESC, p.updated_at DESC
            LIMIT ?
            "#,
        )
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(limit)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| ProjectSummaryItem {
                id: row.get("id"),
                name: row.get("name"),
                description: row.get("description"),
                scope_json: row.get("scope_json"),
                lessons_mode: row.get("lessons_mode"),
                status: row.get("status"),
                pinned: row.get::<i64, _>("pinned") != 0,
                created_at: row.get("created_at"),
                updated_at: row.get("updated_at"),
                conversation_count: row.get("conversation_count"),
                fact_count: row.get("fact_count"),
                vulnerability_count: row.get("vulnerability_count"),
                last_activity_at: row.get("last_activity_at"),
            })
            .collect())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_project(
        &self,
        owner_user_id: &str,
        name: &str,
        description: &str,
        scope_json: &str,
        lessons_mode: &str,
        status: &str,
        pinned: bool,
    ) -> Result<Project, DatabaseError> {
        let name = validate_project_name(name)?;
        let lessons_mode = if lessons_mode.trim().is_empty() {
            "off"
        } else {
            lessons_mode.trim()
        };
        validate_lessons_mode(lessons_mode)?;
        let status = if status.trim().is_empty() {
            "active"
        } else {
            status.trim()
        };
        validate_project_status(status)?;
        let id = Uuid::new_v4().to_string();
        let now = sqlite_time_now();
        let mut transaction = self.pool().begin().await?;
        sqlx::query(
            r#"
            INSERT INTO projects
                (id, name, description, scope_json, lessons_mode, status, pinned,
                 created_at, updated_at, owner_user_id)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&id)
        .bind(name)
        .bind(clamp_chars(description, 4000))
        .bind(scope_json)
        .bind(lessons_mode)
        .bind(status)
        .bind(i64::from(pinned))
        .bind(&now)
        .bind(&now)
        .bind(owner_user_id)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            r#"
            INSERT OR IGNORE INTO rbac_resource_assignments
                (id, user_id, resource_type, resource_id, created_at)
            VALUES (?, ?, 'project', ?, ?)
            "#,
        )
        .bind(Uuid::new_v4().to_string())
        .bind(owner_user_id)
        .bind(&id)
        .bind(&now)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(Project {
            id,
            name: name.to_owned(),
            description: clamp_chars(description, 4000),
            scope_json: scope_json.to_owned(),
            lessons_mode: lessons_mode.to_owned(),
            status: status.to_owned(),
            pinned,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub async fn get_project(&self, id: &str) -> Result<Option<Project>, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT id, name, COALESCE(description, '') AS description,
                   COALESCE(scope_json, '') AS scope_json, lessons_mode, status,
                   COALESCE(pinned, 0) AS pinned, created_at, updated_at
            FROM projects WHERE id = ?
            "#,
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map(project_from_row))
    }

    pub async fn update_project(
        &self,
        id: &str,
        update: ProjectUpdate,
    ) -> Result<Option<Project>, DatabaseError> {
        let Some(existing) = self.get_project(id).await? else {
            return Ok(None);
        };
        let name = match update
            .name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(value) => validate_project_name(value)?.to_owned(),
            None => existing.name.clone(),
        };
        let description = update
            .description
            .as_deref()
            .map(|value| clamp_chars(value, 4000))
            .unwrap_or(existing.description);
        let scope_json = update.scope_json.unwrap_or(existing.scope_json);
        let lessons_mode = update.lessons_mode.unwrap_or(existing.lessons_mode);
        validate_lessons_mode(&lessons_mode)?;
        let status = update
            .status
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(&existing.status)
            .to_owned();
        validate_project_status(&status)?;
        let pinned = update.pinned.unwrap_or(existing.pinned);
        let now = sqlite_time_now();
        sqlx::query(
            r#"
            UPDATE projects
            SET name = ?, description = ?, scope_json = ?, lessons_mode = ?,
                status = ?, pinned = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&name)
        .bind(description)
        .bind(scope_json)
        .bind(&lessons_mode)
        .bind(&status)
        .bind(i64::from(pinned))
        .bind(now)
        .bind(id)
        .execute(self.pool())
        .await?;
        self.get_project(id).await
    }

    /// 删除项目及其全部级联记录，返回各表实际删除计数（表名 -> 行数，
    /// 仅含非零项）；项目不存在返回 None。
    pub async fn delete_project_records(
        &self,
        id: &str,
    ) -> Result<Option<std::collections::BTreeMap<String, u64>>, DatabaseError> {
        if self.get_project(id).await?.is_none() {
            return Ok(None);
        }
        let mut deleted: std::collections::BTreeMap<String, u64> = Default::default();
        macro_rules! delete_counted {
            ($transaction:expr, $label:expr, $sql:expr) => {{
                let result = sqlx::query($sql)
                    .bind(id)
                    .execute(&mut *$transaction)
                    .await?;
                let rows = result.rows_affected();
                if rows > 0 {
                    *deleted.entry($label.to_owned()).or_default() += rows;
                }
            }};
        }
        let mut transaction = self.pool().begin().await?;
        let busy = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT CASE WHEN
                EXISTS(SELECT 1 FROM deep_assessments
                       WHERE project_id = ? AND status IN
                       ('running','pausing','cancelling','recovering','waiting_retry','waiting_progress'))
                OR EXISTS(SELECT 1 FROM batch_task_queues WHERE project_id = ? AND status = 'running')
                OR EXISTS(SELECT 1 FROM asm_tasks
                          WHERE project_id = ? AND status IN ('running','submitted','queued'))
                OR EXISTS(SELECT 1 FROM workflow_runs
                          WHERE project_id = ? AND status IN ('running','awaiting_hitl'))
                OR EXISTS(SELECT 1 FROM c2_listeners WHERE project_id = ? AND status = 'running')
            THEN 1 ELSE 0 END
            "#,
        )
        .bind(id)
        .bind(id)
        .bind(id)
        .bind(id)
        .bind(id)
        .fetch_one(&mut *transaction)
        .await?;
        if busy != 0 {
            return Err(DatabaseError::Invalid(
                "project still has running tasks; stop them before deletion".into(),
            ));
        }

        for table in [
            "workflow_runs",
            "batch_task_queues",
            "deep_assessments",
            "asm_tasks",
            "webshell_connections",
            "c2_listeners",
            "assets",
            "vulnerabilities",
            "vulnerability_cases",
        ] {
            let sql = format!("DELETE FROM {table} WHERE project_id = ?");
            delete_counted!(transaction, table, &sql);
        }
        delete_counted!(
            transaction,
            "conversations",
            "DELETE FROM conversations WHERE project_id = ?"
        );
        // 事实边显式级联（不只靠 FK ON DELETE CASCADE，FK 关闭的存量库也不留孤儿边）
        delete_counted!(
            transaction,
            "project_fact_edges",
            "DELETE FROM project_fact_edges WHERE project_id = ?"
        );
        delete_counted!(
            transaction,
            "project_facts",
            "DELETE FROM project_facts WHERE project_id = ?"
        );
        // 证据图显式级联（事实版本/能力/引用/校准/复核，同事实边口径）
        for sql in [
            "DELETE FROM capability_references WHERE project_id = ?",
            "DELETE FROM project_capability_versions WHERE project_id = ?",
            "DELETE FROM project_capabilities WHERE project_id = ?",
            "DELETE FROM fact_calibration_tasks WHERE project_id = ?",
            "DELETE FROM independent_reviews WHERE project_id = ?",
            "DELETE FROM project_fact_versions WHERE project_id = ?",
        ] {
            let label = sql
                .strip_prefix("DELETE FROM ")
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or("unknown");
            delete_counted!(transaction, label, sql);
        }
        // 业务逻辑链路/用例/清单显式级联（同事实边口径，不只靠 FK）
        for sql in [
            "DELETE FROM business_flow_edges WHERE flow_id IN (SELECT id FROM business_flows WHERE project_id = ?)",
            "DELETE FROM business_flow_nodes WHERE flow_id IN (SELECT id FROM business_flows WHERE project_id = ?)",
            "DELETE FROM business_flows WHERE project_id = ?",
            "DELETE FROM logic_test_cases WHERE project_id = ?",
            "DELETE FROM logic_checklist_marks WHERE project_id = ?",
        ] {
            let label = sql
                .strip_prefix("DELETE FROM ")
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or("unknown");
            delete_counted!(transaction, label, sql);
        }
        // 评审/对照/路由/标记/预算显式级联（同事实边口径，不只靠 FK；
        // model_prices 为全局价格表，不随项目删除）
        for sql in [
            "DELETE FROM route_findings WHERE project_id = ?",
            "DELETE FROM app_routes WHERE project_id = ?",
            "DELETE FROM poc_comparisons WHERE project_id = ?",
            "DELETE FROM source_reviews WHERE project_id = ?",
            "DELETE FROM source_verdicts WHERE project_id = ?",
            "DELETE FROM source_candidates WHERE project_id = ?",
            "DELETE FROM engagement_markers WHERE project_id = ?",
            "DELETE FROM project_cost_budgets WHERE project_id = ?",
            "DELETE FROM work_order_sessions WHERE project_id = ?",
            "DELETE FROM work_order_events WHERE project_id = ?",
            "DELETE FROM work_orders WHERE project_id = ?",
            "DELETE FROM work_order_policies WHERE project_id = ?",
            "DELETE FROM stuck_alerts WHERE project_id = ?",
            "DELETE FROM execution_receipts WHERE project_id = ?",
            "DELETE FROM verification_checks WHERE project_id = ?",
            "DELETE FROM attack_tree_nodes WHERE project_id = ?",
        ] {
            let label = sql
                .strip_prefix("DELETE FROM ")
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or("unknown");
            delete_counted!(transaction, label, sql);
        }
        delete_counted!(
            transaction,
            "project_lessons",
            "DELETE FROM project_lessons WHERE project_id = ?"
        );
        delete_counted!(
            transaction,
            "rbac_resource_assignments",
            "DELETE FROM rbac_resource_assignments WHERE resource_type = 'project' AND resource_id = ?"
        );
        delete_counted!(transaction, "projects", "DELETE FROM projects WHERE id = ?");
        transaction.commit().await?;
        Ok(Some(deleted))
    }

    /// 存量孤儿事实清理（启动时调用，幂等）：删除 project_id 已不存在的
    /// 事实与事实边。这类行源于旧版本删除未级联/FK 关闭期写入，所有查询
    /// 都按项目作用域或 JOIN projects，本身不可达；启动清理而非查询过滤
    /// 是为了真正回收存量数据，JOIN 过滤保留作纵深。返回 (事实数, 边数)。
    pub async fn cleanup_orphan_project_facts(&self) -> Result<(u64, u64), DatabaseError> {
        let edges = sqlx::query(
            "DELETE FROM project_fact_edges
             WHERE NOT EXISTS (SELECT 1 FROM projects WHERE projects.id = project_fact_edges.project_id)",
        )
        .execute(self.pool())
        .await?;
        let facts = sqlx::query(
            "DELETE FROM project_facts
             WHERE NOT EXISTS (SELECT 1 FROM projects WHERE projects.id = project_facts.project_id)",
        )
        .execute(self.pool())
        .await?;
        Ok((facts.rows_affected(), edges.rows_affected()))
    }

    pub async fn project_stats(&self, project_id: &str) -> Result<ProjectStats, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT
                (SELECT COUNT(*) FROM project_facts
                 WHERE project_id = ? AND confidence != 'deprecated') AS fact_count,
                (SELECT COUNT(*) FROM vulnerabilities WHERE project_id = ?) AS vuln_count,
                (SELECT COUNT(*) FROM conversations WHERE project_id = ?) AS conversation_count,
                (SELECT COUNT(*) FROM project_facts
                 WHERE project_id = ? AND confidence != 'deprecated'
                   AND (LENGTH(TRIM(COALESCE(body, ''))) < 80)) AS sparse_fact_count
            "#,
        )
        .bind(project_id)
        .bind(project_id)
        .bind(project_id)
        .bind(project_id)
        .fetch_one(self.pool())
        .await?;
        Ok(ProjectStats {
            fact_count: row.get("fact_count"),
            vuln_count: row.get("vuln_count"),
            conversation_count: row.get("conversation_count"),
            sparse_fact_count: row.get("sparse_fact_count"),
        })
    }

    pub async fn project_conversations(
        &self,
        project_id: &str,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<crate::db::Conversation>, i64), DatabaseError> {
        let rows = sqlx::query(
            r#"
            SELECT id, title, COALESCE(project_id, '') AS project_id,
                   COALESCE(role_name, '默认') AS role_name,
                   COALESCE(agent_mode, 'eino_single') AS agent_mode,
                   COALESCE(pinned, 0) AS pinned, created_at, updated_at
            FROM conversations WHERE project_id = ?
            ORDER BY updated_at DESC
            LIMIT ? OFFSET ?
            "#,
        )
        .bind(project_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(self.pool())
        .await?;
        let total =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM conversations WHERE project_id = ?")
                .bind(project_id)
                .fetch_one(self.pool())
                .await?;
        Ok((
            rows.into_iter()
                .map(|row| crate::db::Conversation {
                    id: row.get("id"),
                    title: row.get("title"),
                    project_id: Some(row.get("project_id")),
                    role_name: row.get("role_name"),
                    agent_mode: row.get("agent_mode"),
                    pinned: row.get::<i64, _>("pinned") != 0,
                    created_at: row.get("created_at"),
                    updated_at: row.get("updated_at"),
                    messages: Vec::new(),
                })
                .collect(),
            total,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list_project_facts(
        &self,
        project_id: &str,
        category: &str,
        confidence: &str,
        search: &str,
        exclude_deprecated: bool,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ProjectFact>, DatabaseError> {
        let pattern = format!("%{}%", escape_like(search));
        let rows = sqlx::query(
            r#"
            SELECT id, project_id, fact_key, category, summary,
                   COALESCE(body, '') AS body, confidence,
                   COALESCE(source_conversation_id, '') AS source_conversation_id,
                   COALESCE(source_message_id, '') AS source_message_id,
                   COALESCE(pinned, 0) AS pinned,
                   COALESCE(related_vulnerability_id, '') AS related_vulnerability_id,
                   COALESCE(confirmation_note, '') AS confirmation_note,
                   created_at, updated_at
            FROM project_facts
            WHERE project_id = ?
              AND (? = '' OR category = ?)
              AND (? = '' OR confidence = ?)
              AND (? = 0 OR confidence != 'deprecated')
              AND (? = '' OR LOWER(fact_key) LIKE LOWER(?) ESCAPE '\'
                   OR LOWER(summary) LIKE LOWER(?) ESCAPE '\'
                   OR LOWER(COALESCE(body, '')) LIKE LOWER(?) ESCAPE '\')
            ORDER BY pinned DESC, updated_at DESC
            LIMIT ? OFFSET ?
            "#,
        )
        .bind(project_id)
        .bind(category)
        .bind(category)
        .bind(confidence)
        .bind(confidence)
        .bind(i64::from(exclude_deprecated))
        .bind(search)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&pattern)
        .bind(limit)
        .bind(offset)
        .fetch_all(self.pool())
        .await?;
        let mut facts = rows.into_iter().map(fact_from_row).collect::<Vec<_>>();
        self.load_fact_links(&mut facts).await?;
        Ok(facts)
    }

    pub async fn list_project_facts_filtered(
        &self,
        project_id: &str,
        filter: &ProjectFactListFilter,
    ) -> Result<Vec<ProjectFact>, DatabaseError> {
        let pattern = format!("%{}%", escape_like(&filter.search)); // BE-046
        let fetch_limit = if filter.sparse_only {
            10_000
        } else {
            filter.limit.clamp(1, 1000)
        };
        let fetch_offset = if filter.sparse_only {
            0
        } else {
            filter.offset.max(0)
        };
        let rows = sqlx::query(
            r#"
            SELECT id, project_id, fact_key, category, summary,
                   COALESCE(body, '') AS body, confidence,
                   COALESCE(source_conversation_id, '') AS source_conversation_id,
                   COALESCE(source_message_id, '') AS source_message_id,
                   COALESCE(pinned, 0) AS pinned,
                   COALESCE(related_vulnerability_id, '') AS related_vulnerability_id,
                   COALESCE(confirmation_note, '') AS confirmation_note,
                   created_at, updated_at
            FROM project_facts
            WHERE project_id = ?
              AND (? = '' OR category = ?)
              AND (? = '' OR confidence = ?)
              AND (? = 0 OR confidence != 'deprecated')
              AND (? = '' OR COALESCE(related_vulnerability_id, '') = ?)
              AND (? = '' OR LOWER(fact_key) LIKE LOWER(?) ESCAPE '\'
                   OR LOWER(summary) LIKE LOWER(?) ESCAPE '\'
                   OR LOWER(COALESCE(body, '')) LIKE LOWER(?) ESCAPE '\')
            ORDER BY pinned DESC, updated_at DESC
            LIMIT ? OFFSET ?
            "#,
        )
        .bind(project_id)
        .bind(&filter.category)
        .bind(&filter.category)
        .bind(&filter.confidence)
        .bind(&filter.confidence)
        .bind(i64::from(filter.exclude_deprecated))
        .bind(&filter.related_vulnerability_id)
        .bind(&filter.related_vulnerability_id)
        .bind(&filter.search)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&pattern)
        .bind(fetch_limit)
        .bind(fetch_offset)
        .fetch_all(self.pool())
        .await?;
        let mut facts = rows.into_iter().map(fact_from_row).collect::<Vec<_>>();
        if filter.sparse_only {
            facts.retain(|fact| is_sparse_fact_body(&fact.category, &fact.fact_key, &fact.body));
            facts = facts
                .into_iter()
                .skip(filter.offset.max(0) as usize)
                .take(filter.limit.clamp(1, 1000) as usize)
                .collect();
        }
        self.load_fact_links(&mut facts).await?;
        Ok(facts)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list_project_facts_scoped(
        &self,
        project_id: &str,
        category: &str,
        confidence: &str,
        search: &str,
        source_conversation_id: &str,
        include_history: bool,
        context_conversation_id: &str,
        exclude_deprecated: bool,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ProjectFact>, DatabaseError> {
        let pattern = format!("%{}%", escape_like(search));
        let rows = sqlx::query(
            r#"
            SELECT id, project_id, fact_key, category, summary,
                   COALESCE(body, '') AS body, confidence,
                   COALESCE(source_conversation_id, '') AS source_conversation_id,
                   COALESCE(source_message_id, '') AS source_message_id,
                   COALESCE(pinned, 0) AS pinned,
                   COALESCE(related_vulnerability_id, '') AS related_vulnerability_id,
                   COALESCE(confirmation_note, '') AS confirmation_note,
                   created_at, updated_at
            FROM project_facts
            WHERE project_id = ?
              AND (? = '' OR category = ?)
              AND (? = '' OR confidence = ?)
              AND (? = 0 OR confidence != 'deprecated')
              AND (? = '' OR LOWER(fact_key) LIKE LOWER(?) ESCAPE '\'
                   OR LOWER(summary) LIKE LOWER(?) ESCAPE '\'
                   OR LOWER(COALESCE(body, '')) LIKE LOWER(?) ESCAPE '\')
              AND (? = '' OR COALESCE(source_conversation_id, '') = ?)
              AND (? = 1
                   OR substr(fact_key, 1, 13) != 'note/context-'
                   OR COALESCE(source_conversation_id, '') = ?)
            ORDER BY pinned DESC, updated_at DESC
            LIMIT ? OFFSET ?
            "#,
        )
        .bind(project_id)
        .bind(category)
        .bind(category)
        .bind(confidence)
        .bind(confidence)
        .bind(i64::from(exclude_deprecated))
        .bind(search)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&pattern)
        .bind(source_conversation_id)
        .bind(source_conversation_id)
        .bind(i64::from(include_history))
        .bind(context_conversation_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(self.pool())
        .await?;
        let mut facts = rows.into_iter().map(fact_from_row).collect::<Vec<_>>();
        self.load_fact_links(&mut facts).await?;
        Ok(facts)
    }

    pub async fn get_project_fact_by_key(
        &self,
        project_id: &str,
        fact_key: &str,
    ) -> Result<Option<ProjectFact>, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT id, project_id, fact_key, category, summary,
                   COALESCE(body, '') AS body, confidence,
                   COALESCE(source_conversation_id, '') AS source_conversation_id,
                   COALESCE(source_message_id, '') AS source_message_id,
                   COALESCE(pinned, 0) AS pinned,
                   COALESCE(related_vulnerability_id, '') AS related_vulnerability_id,
                   COALESCE(confirmation_note, '') AS confirmation_note,
                   created_at, updated_at
            FROM project_facts WHERE project_id = ? AND fact_key = ?
            "#,
        )
        .bind(project_id)
        .bind(fact_key)
        .fetch_optional(self.pool())
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut fact = fact_from_row(row);
        self.load_fact_links(std::slice::from_mut(&mut fact))
            .await?;
        Ok(Some(fact))
    }

    pub async fn get_project_fact_by_id(
        &self,
        id: &str,
    ) -> Result<Option<ProjectFact>, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT id, project_id, fact_key, category, summary,
                   COALESCE(body, '') AS body, confidence,
                   COALESCE(source_conversation_id, '') AS source_conversation_id,
                   COALESCE(source_message_id, '') AS source_message_id,
                   COALESCE(pinned, 0) AS pinned,
                   COALESCE(related_vulnerability_id, '') AS related_vulnerability_id,
                   COALESCE(confirmation_note, '') AS confirmation_note,
                   created_at, updated_at
            FROM project_facts WHERE id = ?
            "#,
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut fact = fact_from_row(row);
        self.load_fact_links(std::slice::from_mut(&mut fact))
            .await?;
        Ok(Some(fact))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn save_project_fact(
        &self,
        project_id: &str,
        fact_key: &str,
        category: &str,
        summary: &str,
        body: &str,
        confidence: &str,
        pinned: bool,
        related_vulnerability_id: &str,
        confirmation_note: &str,
        asset_ids: Option<&[String]>,
        execution_ids: Option<&[String]>,
        source_conversation_id: Option<&str>,
    ) -> Result<ProjectFact, DatabaseError> {
        validate_fact_key(fact_key)?;
        let now = sqlite_time_now();
        let existing = self.get_project_fact_by_key(project_id, fact_key).await?;
        if let Some(existing) = existing {
            sqlx::query(
                r#"
                UPDATE project_facts
                SET category = ?, summary = ?, body = ?, confidence = ?, pinned = ?,
                    related_vulnerability_id = NULLIF(?, ''), confirmation_note = ?, updated_at = ?
                WHERE id = ?
                "#,
            )
            .bind(category)
            .bind(summary)
            .bind(body)
            .bind(confidence)
            .bind(i64::from(pinned))
            .bind(related_vulnerability_id)
            .bind(confirmation_note)
            .bind(&now)
            .bind(&existing.id)
            .execute(self.pool())
            .await?;
        } else {
            let id = Uuid::new_v4().to_string();
            sqlx::query(
                r#"
                INSERT INTO project_facts
                    (id, project_id, fact_key, category, summary, body, confidence,
                     pinned, related_vulnerability_id, confirmation_note,
                     source_conversation_id, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULLIF(?, ''), ?, NULLIF(?, ''), ?, ?)
                "#,
            )
            .bind(&id)
            .bind(project_id)
            .bind(fact_key)
            .bind(category)
            .bind(summary)
            .bind(body)
            .bind(confidence)
            .bind(i64::from(pinned))
            .bind(related_vulnerability_id)
            .bind(confirmation_note)
            .bind(source_conversation_id.unwrap_or(""))
            .bind(&now)
            .bind(&now)
            .execute(self.pool())
            .await?;
        }
        let fact = self
            .get_project_fact_by_key(project_id, fact_key)
            .await?
            .ok_or_else(|| DatabaseError::Invalid("failed to persist project fact".into()))?;
        if let Some(asset_ids) = asset_ids {
            self.replace_fact_links("project_fact_assets", "asset_id", &fact.id, asset_ids)
                .await?;
        }
        if let Some(execution_ids) = execution_ids {
            self.replace_fact_links(
                "project_fact_receipts",
                "execution_id",
                &fact.id,
                execution_ids,
            )
            .await?;
        }
        let saved = self
            .get_project_fact_by_key(project_id, fact_key)
            .await?
            .ok_or_else(|| DatabaseError::Invalid("failed to reload project fact".into()))?;
        self.snapshot_project_fact_version(&saved, confirmation_note, "", "")
            .await?;
        // 矛盾断言自动生成校准待办（幂等，只生成待办不改事实）
        crate::evidence_graph::scan_contradictions(self.pool(), project_id, "").await?;
        Ok(saved)
    }

    async fn replace_fact_links(
        &self,
        table: &str,
        value_column: &str,
        fact_id: &str,
        values: &[String],
    ) -> Result<(), DatabaseError> {
        let delete = format!("DELETE FROM {table} WHERE fact_id = ?");
        sqlx::query(&delete)
            .bind(fact_id)
            .execute(self.pool())
            .await?;
        let insert =
            format!("INSERT OR IGNORE INTO {table} (fact_id, {value_column}) VALUES (?, ?)");
        for value in values {
            sqlx::query(&insert)
                .bind(fact_id)
                .bind(value)
                .execute(self.pool())
                .await?;
        }
        Ok(())
    }

    async fn load_fact_links(&self, facts: &mut [ProjectFact]) -> Result<(), DatabaseError> {
        for fact in facts {
            fact.asset_ids = sqlx::query_scalar::<_, String>(
                "SELECT asset_id FROM project_fact_assets WHERE fact_id = ? ORDER BY asset_id",
            )
            .bind(&fact.id)
            .fetch_all(self.pool())
            .await?;
            fact.execution_ids = sqlx::query_scalar::<_, String>(
                "SELECT execution_id FROM project_fact_receipts WHERE fact_id = ? ORDER BY execution_id",
            )
            .bind(&fact.id)
            .fetch_all(self.pool())
            .await?;
        }
        Ok(())
    }

    /// 事实版本快照（证据图第二批）：内容与最新版本不同才追加新版本，
    /// 保留修订原因与影响范围；存量事实首次快照为 v1 基线（原因如实标注）。
    /// 返回最新版本号。表由 ensure_evidence_graph_tables 幂等创建。
    pub async fn snapshot_project_fact_version(
        &self,
        fact: &ProjectFact,
        change_reason: &str,
        impact_scope: &str,
        changed_by: &str,
    ) -> Result<i64, DatabaseError> {
        let latest = sqlx::query(
            "SELECT version, fact_key, category, summary, body, confidence \
             FROM project_fact_versions WHERE fact_id = ? ORDER BY version DESC LIMIT 1",
        )
        .bind(&fact.id)
        .fetch_optional(self.pool())
        .await?;
        if let Some(row) = &latest {
            let same = row.get::<String, _>("fact_key") == fact.fact_key
                && row.get::<String, _>("category") == fact.category
                && row.get::<String, _>("summary") == fact.summary
                && row.get::<String, _>("body") == fact.body
                && row.get::<String, _>("confidence") == fact.confidence;
            if same {
                return Ok(row.get::<i64, _>("version"));
            }
        }
        let version = latest
            .as_ref()
            .map(|row| row.get::<i64, _>("version") + 1)
            .unwrap_or(1);
        let reason = if change_reason.trim().is_empty() {
            if version == 1 {
                "首次纳入版本管理（存量基线快照，历史修订原因未记录）"
            } else {
                "通过事实接口修订（未填写修订原因）"
            }
        } else {
            change_reason.trim()
        };
        sqlx::query(
            "INSERT INTO project_fact_versions \
             (id, project_id, fact_id, fact_key, version, category, summary, body, \
              confidence, change_reason, impact_scope, changed_by, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(&fact.project_id)
        .bind(&fact.id)
        .bind(&fact.fact_key)
        .bind(version)
        .bind(&fact.category)
        .bind(&fact.summary)
        .bind(&fact.body)
        .bind(&fact.confidence)
        .bind(reason)
        .bind(impact_scope.trim())
        .bind(changed_by.trim())
        .bind(sqlite_time_now())
        .execute(self.pool())
        .await?;
        Ok(version)
    }

    pub async fn update_project_fact(
        &self,
        id: &str,
        update: ProjectFactUpdate,
    ) -> Result<Option<ProjectFact>, DatabaseError> {
        let Some(existing) = self.get_project_fact_by_id(id).await? else {
            return Ok(None);
        };
        let fact_key = update
            .fact_key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(&existing.fact_key)
            .to_owned();
        validate_fact_key(&fact_key)?;
        let category = update
            .category
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(existing.category);
        let summary = update
            .summary
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(existing.summary);
        let body = if update.clear_body {
            String::new()
        } else {
            update.body.unwrap_or(existing.body)
        };
        let confidence = update
            .confidence
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(existing.confidence);
        let pinned = update.pinned.unwrap_or(existing.pinned);
        let related = update
            .related_vulnerability_id
            .unwrap_or(existing.related_vulnerability_id);
        let note = update
            .confirmation_note
            .unwrap_or(existing.confirmation_note);
        let now = sqlite_time_now();
        let mut transaction = self.pool().begin().await?;
        sqlx::query(
            r#"
            UPDATE project_facts
            SET fact_key = ?, category = ?, summary = ?, body = ?, confidence = ?,
                pinned = ?, related_vulnerability_id = NULLIF(?, ''), confirmation_note = ?,
                updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&fact_key)
        .bind(category)
        .bind(summary)
        .bind(body)
        .bind(confidence)
        .bind(i64::from(pinned))
        .bind(related)
        .bind(note)
        .bind(&now)
        .bind(id)
        .execute(&mut *transaction)
        .await?;
        if fact_key != existing.fact_key {
            sqlx::query(
                r#"
                UPDATE project_fact_edges SET source_fact_key = ?, updated_at = ?
                WHERE project_id = ? AND source_fact_key = ?
                "#,
            )
            .bind(&fact_key)
            .bind(&now)
            .bind(&existing.project_id)
            .bind(&existing.fact_key)
            .execute(&mut *transaction)
            .await?;
            sqlx::query(
                r#"
                UPDATE project_fact_edges SET target_fact_key = ?, updated_at = ?
                WHERE project_id = ? AND target_fact_key = ?
                "#,
            )
            .bind(&fact_key)
            .bind(&now)
            .bind(&existing.project_id)
            .bind(&existing.fact_key)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        let fact = self.get_project_fact_by_id(id).await?.ok_or_else(|| {
            DatabaseError::Invalid("project fact disappeared during update".into())
        })?;
        if let Some(asset_ids) = update.asset_ids {
            self.replace_fact_links("project_fact_assets", "asset_id", &fact.id, &asset_ids)
                .await?;
        }
        if let Some(execution_ids) = update.execution_ids {
            self.replace_fact_links(
                "project_fact_receipts",
                "execution_id",
                &fact.id,
                &execution_ids,
            )
            .await?;
        }
        let saved = self.get_project_fact_by_id(id).await?;
        if let Some(saved) = &saved {
            self.snapshot_project_fact_version(saved, &saved.confirmation_note.clone(), "", "")
                .await?;
            crate::evidence_graph::scan_contradictions(
                self.pool(),
                &saved.project_id.clone(),
                "",
            )
            .await?;
        }
        Ok(saved)
    }

    pub async fn delete_project_fact(&self, id: &str) -> Result<bool, DatabaseError> {
        let result = sqlx::query("DELETE FROM project_facts WHERE id = ?")
            .bind(id)
            .execute(self.pool())
            .await?;
        Ok(result.rows_affected() != 0)
    }

    pub async fn list_project_fact_edges(
        &self,
        project_id: &str,
    ) -> Result<Vec<ProjectFactEdge>, DatabaseError> {
        let rows = sqlx::query(
            r#"
            SELECT id, project_id, source_fact_key, target_fact_key, edge_type,
                   confidence, COALESCE(source_conversation_id, '') AS source_conversation_id,
                   created_at, updated_at
            FROM project_fact_edges WHERE project_id = ?
            ORDER BY created_at ASC
            "#,
        )
        .bind(project_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows.into_iter().map(edge_from_row).collect())
    }

    pub async fn list_incoming_project_fact_edges(
        &self,
        project_id: &str,
        target_fact_key: &str,
    ) -> Result<Vec<ProjectFactEdge>, DatabaseError> {
        let rows = sqlx::query(
            r#"
            SELECT id, project_id, source_fact_key, target_fact_key, edge_type,
                   confidence, COALESCE(source_conversation_id, '') AS source_conversation_id,
                   created_at, updated_at
            FROM project_fact_edges
            WHERE project_id = ? AND target_fact_key = ?
            ORDER BY created_at ASC, rowid ASC
            "#,
        )
        .bind(project_id)
        .bind(target_fact_key)
        .fetch_all(self.pool())
        .await?;
        Ok(rows.into_iter().map(edge_from_row).collect())
    }

    pub async fn list_outgoing_project_fact_edges(
        &self,
        project_id: &str,
        source_fact_key: &str,
    ) -> Result<Vec<ProjectFactEdge>, DatabaseError> {
        let rows = sqlx::query(
            r#"
            SELECT id, project_id, source_fact_key, target_fact_key, edge_type,
                   confidence, COALESCE(source_conversation_id, '') AS source_conversation_id,
                   created_at, updated_at
            FROM project_fact_edges
            WHERE project_id = ? AND source_fact_key = ?
            ORDER BY created_at ASC, rowid ASC
            "#,
        )
        .bind(project_id)
        .bind(source_fact_key)
        .fetch_all(self.pool())
        .await?;
        Ok(rows.into_iter().map(edge_from_row).collect())
    }

    pub async fn replace_incoming_project_fact_edges(
        &self,
        project_id: &str,
        target_fact_key: &str,
        inputs: &[(String, String, String)],
    ) -> Result<(), DatabaseError> {
        validate_fact_key(target_fact_key)?;
        let mut normalized = Vec::with_capacity(inputs.len());
        let mut seen = std::collections::HashSet::new();
        for (source, edge_type, confidence) in inputs {
            let source = source.trim();
            validate_fact_key(source)?;
            if source == target_fact_key {
                return Err(DatabaseError::Invalid(format!(
                    "project fact edge cannot point to itself: {target_fact_key}"
                )));
            }
            let edge_type = normalize_fact_edge_type(edge_type)?;
            let confidence = normalize_fact_edge_confidence(confidence);
            if seen.insert((source.to_owned(), edge_type.clone())) {
                normalized.push((source.to_owned(), edge_type, confidence));
            }
        }
        let now = sqlite_time_now();
        let mut transaction = self.pool().begin().await?;
        sqlx::query("DELETE FROM project_fact_edges WHERE project_id = ? AND target_fact_key = ?")
            .bind(project_id)
            .bind(target_fact_key)
            .execute(&mut *transaction)
            .await?;
        for (source, edge_type, confidence) in normalized {
            let source_conversation_id = sqlx::query_scalar::<_, Option<String>>(
                "SELECT source_conversation_id FROM project_facts WHERE project_id = ? AND fact_key = ?",
            )
            .bind(project_id)
            .bind(&source)
            .fetch_optional(&mut *transaction)
            .await?
            .flatten()
            .unwrap_or_default();
            sqlx::query(
                r#"
                INSERT INTO project_fact_edges
                    (id, project_id, source_fact_key, target_fact_key, edge_type,
                     confidence, source_conversation_id, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, NULLIF(?, ''), ?, ?)
                ON CONFLICT(project_id, source_fact_key, target_fact_key, edge_type)
                DO UPDATE SET confidence = excluded.confidence, updated_at = excluded.updated_at
                "#,
            )
            .bind(Uuid::new_v4().to_string())
            .bind(project_id)
            .bind(&source)
            .bind(target_fact_key)
            .bind(&edge_type)
            .bind(&confidence)
            .bind(source_conversation_id)
            .bind(&now)
            .bind(&now)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    pub async fn create_project_fact_edge(
        &self,
        project_id: &str,
        source_fact_key: &str,
        target_fact_key: &str,
        edge_type: &str,
        confidence: &str,
    ) -> Result<ProjectFactEdge, DatabaseError> {
        if source_fact_key.trim().is_empty()
            || target_fact_key.trim().is_empty()
            || edge_type.trim().is_empty()
        {
            return Err(DatabaseError::Invalid(
                "source_fact_key, target_fact_key and edge_type are required".into(),
            ));
        }
        let now = sqlite_time_now();
        let id = Uuid::new_v4().to_string();
        let confidence = if confidence.trim().is_empty() {
            "tentative"
        } else {
            confidence.trim()
        };
        sqlx::query(
            r#"
            INSERT INTO project_fact_edges
                (id, project_id, source_fact_key, target_fact_key, edge_type,
                 confidence, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&id)
        .bind(project_id)
        .bind(source_fact_key.trim())
        .bind(target_fact_key.trim())
        .bind(edge_type.trim())
        .bind(confidence)
        .bind(&now)
        .bind(&now)
        .execute(self.pool())
        .await?;
        Ok(ProjectFactEdge {
            id,
            project_id: project_id.to_owned(),
            source_fact_key: source_fact_key.trim().to_owned(),
            target_fact_key: target_fact_key.trim().to_owned(),
            edge_type: edge_type.trim().to_owned(),
            confidence: confidence.to_owned(),
            source_conversation_id: String::new(),
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub async fn delete_project_fact_edge(&self, id: &str) -> Result<bool, DatabaseError> {
        let result = sqlx::query("DELETE FROM project_fact_edges WHERE id = ?")
            .bind(id)
            .execute(self.pool())
            .await?;
        Ok(result.rows_affected() != 0)
    }

    pub async fn project_dashboard_summary(
        &self,
        user_id: &str,
        scope: &str,
        fact_limit: i64,
    ) -> Result<DashboardSummary, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT
                (SELECT COUNT(*) FROM projects p
                 WHERE p.status = 'active'
                   AND (? = 'all' OR COALESCE(p.owner_user_id, '') = ?
                        OR EXISTS (SELECT 1 FROM rbac_resource_assignments a
                                   WHERE a.user_id = ? AND a.resource_type = 'project'
                                     AND a.resource_id = p.id))) AS active_projects,
                (SELECT COUNT(*) FROM project_facts f
                 JOIN projects p ON p.id = f.project_id
                 WHERE f.confidence != 'deprecated' AND p.status = 'active'
                   AND (? = 'all' OR COALESCE(p.owner_user_id, '') = ?
                        OR EXISTS (SELECT 1 FROM rbac_resource_assignments a
                                   WHERE a.user_id = ? AND a.resource_type = 'project'
                                     AND a.resource_id = p.id))) AS total_facts,
                (SELECT COUNT(*) FROM vulnerabilities v
                 WHERE COALESCE(v.status, 'open') NOT IN ('fixed','false_positive','closed')
                   AND (? = 'all' OR COALESCE(v.owner_user_id, '') = ?
                        OR EXISTS (SELECT 1 FROM rbac_resource_assignments a
                                   WHERE a.user_id = ? AND a.resource_type = 'vulnerability'
                                     AND a.resource_id = v.id))) AS open_vulnerabilities
            "#,
        )
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .fetch_one(self.pool())
        .await?;
        let rows = sqlx::query(
            r#"
            SELECT f.id, f.project_id, p.name AS project_name, f.fact_key,
                   f.category, f.summary, f.confidence,
                   COALESCE(f.pinned, 0) AS pinned, f.updated_at
            FROM project_facts f
            JOIN projects p ON p.id = f.project_id
            WHERE f.confidence != 'deprecated' AND p.status = 'active'
              AND (? = 'all' OR COALESCE(p.owner_user_id, '') = ?
                   OR EXISTS (SELECT 1 FROM rbac_resource_assignments a
                              WHERE a.user_id = ? AND a.resource_type = 'project'
                                AND a.resource_id = p.id))
            ORDER BY f.pinned DESC, f.updated_at DESC
            LIMIT ?
            "#,
        )
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(fact_limit)
        .fetch_all(self.pool())
        .await?;
        Ok(DashboardSummary {
            active_projects: row.get("active_projects"),
            total_facts: row.get("total_facts"),
            open_vulnerabilities: row.get("open_vulnerabilities"),
            recent_facts: rows
                .into_iter()
                .map(|row| DashboardFact {
                    id: row.get("id"),
                    project_id: row.get("project_id"),
                    project_name: row.get("project_name"),
                    fact_key: row.get("fact_key"),
                    category: row.get("category"),
                    summary: row.get("summary"),
                    confidence: row.get("confidence"),
                    pinned: row.get::<i64, _>("pinned") != 0,
                    updated_at: row.get("updated_at"),
                })
                .collect(),
        })
    }

    pub async fn deprecate_project_fact(
        &self,
        project_id: &str,
        fact_key: &str,
    ) -> Result<bool, DatabaseError> {
        let result = sqlx::query(
            "UPDATE project_facts SET confidence = 'deprecated', updated_at = ? WHERE project_id = ? AND fact_key = ?",
        )
        .bind(sqlite_time_now())
        .bind(project_id)
        .bind(fact_key)
        .execute(self.pool())
        .await?;
        if result.rows_affected() != 0
            && let Some(fact) = self.get_project_fact_by_key(project_id, fact_key).await?
        {
            self.snapshot_project_fact_version(&fact, "废弃事实（deprecate）", "", "")
                .await?;
        }
        Ok(result.rows_affected() != 0)
    }

    pub async fn restore_project_fact(
        &self,
        project_id: &str,
        fact_key: &str,
        confidence: &str,
    ) -> Result<bool, DatabaseError> {
        let confidence = if confidence == "confirmed" {
            "confirmed"
        } else {
            "tentative"
        };
        let result = sqlx::query(
            "UPDATE project_facts SET confidence = ?, updated_at = ? WHERE project_id = ? AND fact_key = ?",
        )
        .bind(confidence)
        .bind(sqlite_time_now())
        .bind(project_id)
        .bind(fact_key)
        .execute(self.pool())
        .await?;
        if result.rows_affected() != 0
            && let Some(fact) = self.get_project_fact_by_key(project_id, fact_key).await?
        {
            self.snapshot_project_fact_version(&fact, "恢复事实（restore）", "", "")
                .await?;
        }
        Ok(result.rows_affected() != 0)
    }
}

fn project_from_row(row: sqlx::sqlite::SqliteRow) -> Project {
    Project {
        id: row.get("id"),
        name: row.get("name"),
        description: row.get("description"),
        scope_json: row.get("scope_json"),
        lessons_mode: row.get("lessons_mode"),
        status: row.get("status"),
        pinned: row.get::<i64, _>("pinned") != 0,
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

fn fact_from_row(row: sqlx::sqlite::SqliteRow) -> ProjectFact {
    ProjectFact {
        id: row.get("id"),
        project_id: row.get("project_id"),
        fact_key: row.get("fact_key"),
        category: row.get("category"),
        summary: row.get("summary"),
        body: row.get("body"),
        confidence: row.get("confidence"),
        source_conversation_id: row.get("source_conversation_id"),
        source_message_id: row.get("source_message_id"),
        pinned: row.get::<i64, _>("pinned") != 0,
        related_vulnerability_id: row.get("related_vulnerability_id"),
        confirmation_note: row.get("confirmation_note"),
        asset_ids: Vec::new(),
        execution_ids: Vec::new(),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

fn edge_from_row(row: sqlx::sqlite::SqliteRow) -> ProjectFactEdge {
    ProjectFactEdge {
        id: row.get("id"),
        project_id: row.get("project_id"),
        source_fact_key: row.get("source_fact_key"),
        target_fact_key: row.get("target_fact_key"),
        edge_type: row.get("edge_type"),
        confidence: row.get("confidence"),
        source_conversation_id: row.get("source_conversation_id"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

pub fn validate_fact_key(key: &str) -> Result<(), DatabaseError> {
    if key.trim().is_empty() {
        return Err(DatabaseError::Invalid("fact_key must not be empty".into()));
    }
    if key.len() > 128 {
        return Err(DatabaseError::Invalid(
            "fact_key must be at most 128 bytes".into(),
        ));
    }
    if key.trim() != key
        || !key
            .chars()
            .next()
            .is_some_and(|value| value.is_ascii_alphanumeric())
        || !key
            .chars()
            .all(|value| value.is_ascii_alphanumeric() || "._/:-".contains(value))
    {
        return Err(DatabaseError::Invalid(
            "fact_key 须以字母/数字开头，仅含字母、数字及 . _ / : -".into(),
        ));
    }
    Ok(())
}

pub fn normalize_fact_edge_type(value: &str) -> Result<String, DatabaseError> {
    let edge_type = value.trim().to_ascii_lowercase();
    if !matches!(
        edge_type.as_str(),
        "depends_on"
            | "leads_to"
            | "enables"
            | "exploits"
            | "discovered_on"
            | "contains"
            | "part_of"
            | "supports"
    ) {
        return Err(DatabaseError::Invalid(format!(
            "unsupported project fact edge type: {value}"
        )));
    }
    Ok(edge_type)
}

pub fn normalize_fact_edge_confidence(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "confirmed" => "confirmed".into(),
        "deprecated" => "deprecated".into(),
        _ => "tentative".into(),
    }
}

/// 项目名长度上限（字符数）：防止超大名称入库并在列表/上下文中放大。
pub const MAX_PROJECT_NAME_CHARS: usize = 200;

fn validate_project_name(value: &str) -> Result<&str, DatabaseError> {
    let name = value.trim();
    if name.is_empty() {
        return Err(DatabaseError::Invalid(
            "project name must not be empty".into(),
        ));
    }
    if name.chars().count() > MAX_PROJECT_NAME_CHARS {
        return Err(DatabaseError::Invalid(format!(
            "project name must contain at most {MAX_PROJECT_NAME_CHARS} characters"
        )));
    }
    Ok(name)
}

fn validate_lessons_mode(value: &str) -> Result<(), DatabaseError> {
    if matches!(value, "off" | "shadow" | "inject") {
        Ok(())
    } else {
        Err(DatabaseError::Invalid(
            "lessons_mode must be off, shadow or inject".into(),
        ))
    }
}

fn validate_project_status(value: &str) -> Result<(), DatabaseError> {
    if matches!(value, "active" | "archived") {
        Ok(())
    } else {
        Err(DatabaseError::Invalid(
            "project status must be active or archived".into(),
        ))
    }
}

fn clamp_chars(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::{MAX_PROJECT_NAME_CHARS, validate_project_name};

    #[test]
    fn validate_project_name_enforces_length_limit() {
        assert_eq!(validate_project_name("  demo  ").unwrap(), "demo");
        assert!(validate_project_name("   ").is_err());
        let at_limit = "项".repeat(MAX_PROJECT_NAME_CHARS);
        assert!(validate_project_name(&at_limit).is_ok());
        let over_limit = "项".repeat(MAX_PROJECT_NAME_CHARS + 1);
        assert!(validate_project_name(&over_limit).is_err());
        let one_mb = "a".repeat(1024 * 1024);
        assert!(validate_project_name(&one_mb).is_err());
    }
}
