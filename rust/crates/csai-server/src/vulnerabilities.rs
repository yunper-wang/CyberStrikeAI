use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{QueryBuilder, Row, Sqlite};
use uuid::Uuid;

use crate::db::{sqlite_time_now, Database, DatabaseError};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Vulnerability {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub conversation_tag: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task_tag: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub project_archived: bool,
    #[serde(default)]
    pub r#type: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub targets: Vec<Value>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub case_id: String,
    #[serde(default)]
    pub preconditions: String,
    #[serde(default)]
    pub reproduction_steps: String,
    #[serde(default)]
    pub evidence: String,
    #[serde(default)]
    pub impact: String,
    #[serde(default)]
    pub recommendation: String,
    #[serde(default)]
    pub retest_notes: String,
    #[serde(default)]
    pub retest_log: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fingerprint: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct VulnerabilityFilter {
    pub q: String,
    pub project_id: String,
    pub conversation_id: String,
    pub severity: String,
    pub status: String,
    pub case_id: String,
    pub conversation_tag: String,
    pub task_tag: String,
    pub archived: Option<bool>,
    pub sort: String,
}

#[derive(Debug, Clone, Default)]
pub struct VulnerabilityUpdate {
    pub project_id: Option<String>,
    pub conversation_tag: Option<String>,
    pub task_tag: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub severity: Option<String>,
    pub status: Option<String>,
    pub r#type: Option<String>,
    pub target: Option<String>,
    pub preconditions: Option<String>,
    pub reproduction_steps: Option<String>,
    pub evidence: Option<String>,
    pub impact: Option<String>,
    pub recommendation: Option<String>,
    pub retest_notes: Option<String>,
}

impl Database {
    pub async fn create_vulnerability(
        &self,
        owner_user_id: &str,
        vuln: Vulnerability,
    ) -> Result<Vulnerability, DatabaseError> {
        if vuln.title.trim().is_empty() {
            return Err(DatabaseError::Invalid(
                "vulnerability title must not be empty".into(),
            ));
        }
        let severity = vuln.severity.trim().to_ascii_lowercase();
        if !matches!(severity.as_str(), "critical" | "high" | "medium" | "low" | "info") {
            return Err(DatabaseError::Invalid(
                "severity must be critical, high, medium, low or info".into(),
            ));
        }
        let status = if vuln.status.trim().is_empty() {
            "open".to_owned()
        } else {
            vuln.status.trim().to_ascii_lowercase()
        };
        let mut project_id = vuln.project_id.trim().to_owned();
        if project_id.is_empty() && !vuln.conversation_id.trim().is_empty() {
            project_id = sqlx::query_scalar::<_, Option<String>>(
                "SELECT project_id FROM conversations WHERE id = ?",
            )
            .bind(vuln.conversation_id.trim())
            .fetch_optional(self.pool())
            .await?
            .flatten()
            .unwrap_or_default();
        }
        if !project_id.is_empty()
            && self.get_project(&project_id).await?.is_none()
        {
            return Err(DatabaseError::Invalid("project not found".into()));
        }
        let id = Uuid::new_v4().to_string();
        let now = sqlite_time_now();
        let fingerprint = if vuln.fingerprint.trim().is_empty() {
            fingerprint(&vuln.title, &vuln.target, &severity)
        } else {
            vuln.fingerprint.trim().to_owned()
        };
        let mut transaction = self.pool().begin().await?;
        sqlx::query(
            r#"
            INSERT INTO vulnerabilities
                (id, conversation_id, conversation_tag, task_tag, title, description,
                 severity, status, manually_archived, vulnerability_type, target,
                 targets_json, preconditions, reproduction_steps, evidence, impact,
                 recommendation, retest_notes, retest_log, created_at, updated_at,
                 project_id, owner_user_id, fingerprint)
            VALUES (?, NULLIF(?, ''), ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                    '', ?, ?, NULLIF(?, ''), ?, ?)
            "#,
        )
        .bind(&id)
        .bind(vuln.conversation_id.trim())
        .bind(vuln.conversation_tag.trim())
        .bind(vuln.task_tag.trim())
        .bind(vuln.title.trim())
        .bind(&vuln.description)
        .bind(&severity)
        .bind(&status)
        .bind(i64::from(vuln.archived))
        .bind(vuln.r#type.trim())
        .bind(vuln.target.trim())
        .bind(json!(vuln.targets).to_string())
        .bind(&vuln.preconditions)
        .bind(&vuln.reproduction_steps)
        .bind(&vuln.evidence)
        .bind(&vuln.impact)
        .bind(&vuln.recommendation)
        .bind(&vuln.retest_notes)
        .bind(&now)
        .bind(&now)
        .bind(&project_id)
        .bind(owner_user_id)
        .bind(&fingerprint)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            r#"
            INSERT OR IGNORE INTO rbac_resource_assignments
                (id, user_id, resource_type, resource_id, created_at)
            VALUES (?, ?, 'vulnerability', ?, ?)
            "#,
        )
        .bind(Uuid::new_v4().to_string())
        .bind(owner_user_id)
        .bind(&id)
        .bind(&now)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        let created = self.get_vulnerability(&id).await?.ok_or_else(|| {
            DatabaseError::Invalid("failed to reload created vulnerability".into())
        })?;
        let _ = self.enqueue_vulnerability_alert_deliveries(&created).await;
        Ok(created)
    }

    pub async fn enqueue_vulnerability_alert_deliveries(
        &self,
        vulnerability: &Vulnerability,
    ) -> Result<(), DatabaseError> {
        let severity_rank = |value: &str| match value.trim().to_ascii_lowercase().as_str() {
            "critical" => Some(4),
            "high" => Some(3),
            "medium" => Some(2),
            "low" => Some(1),
            "info" => Some(0),
            _ => None,
        };
        let Some(rank) = severity_rank(&vulnerability.severity) else {
            return Ok(());
        };
        let rows = sqlx::query(
            r#"
            SELECT DISTINCT s.user_id, s.min_severity, b.platform, b.external_user_id
            FROM vulnerability_alert_subscriptions s
            JOIN rbac_users u ON u.id = s.user_id AND u.enabled = 1
            JOIN robot_user_bindings b ON b.rbac_user_id = s.user_id AND b.enabled = 1
            WHERE s.enabled = 1
              AND b.platform IN ('telegram', 'slack', 'discord', 'wecom', 'lark')
              AND (
                    EXISTS (SELECT 1 FROM vulnerabilities v
                            WHERE v.id = ? AND COALESCE(v.owner_user_id, '') = s.user_id)
                 OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra
                            WHERE ra.user_id = s.user_id
                              AND ra.resource_type = 'vulnerability'
                              AND ra.resource_id = ?)
                 OR (? <> '' AND (
                        EXISTS (SELECT 1 FROM projects p
                                WHERE p.id = ? AND p.owner_user_id = s.user_id)
                     OR EXISTS (SELECT 1 FROM rbac_resource_assignments pra
                                WHERE pra.user_id = s.user_id
                                  AND pra.resource_type = 'project'
                                  AND pra.resource_id = ?)))
                 OR (? <> '' AND (
                        EXISTS (SELECT 1 FROM conversations c
                                WHERE c.id = ? AND c.owner_user_id = s.user_id)
                     OR EXISTS (SELECT 1 FROM rbac_resource_assignments cra
                                WHERE cra.user_id = s.user_id
                                  AND cra.resource_type = 'conversation'
                                  AND cra.resource_id = ?)))
              )
            "#,
        )
        .bind(&vulnerability.id)
        .bind(&vulnerability.id)
        .bind(&vulnerability.project_id)
        .bind(&vulnerability.project_id)
        .bind(&vulnerability.project_id)
        .bind(&vulnerability.conversation_id)
        .bind(&vulnerability.conversation_id)
        .bind(&vulnerability.conversation_id)
        .fetch_all(self.pool())
        .await?;
        let now = sqlite_time_now();
        for row in rows {
            let minimum: String = row.get("min_severity");
            if severity_rank(&minimum).is_none_or(|minimum| rank < minimum) {
                continue;
            }
            sqlx::query(
                r#"
                INSERT OR IGNORE INTO vulnerability_alert_deliveries
                    (vulnerability_id, user_id, platform, external_user_id, status,
                     attempts, next_attempt_at, last_error, created_at, updated_at)
                VALUES (?, ?, ?, ?, 'pending', 0, ?, '', ?, ?)
                "#,
            )
            .bind(&vulnerability.id)
            .bind(row.get::<String, _>("user_id"))
            .bind(row.get::<String, _>("platform"))
            .bind(row.get::<String, _>("external_user_id"))
            .bind(&now)
            .bind(&now)
            .bind(&now)
            .execute(self.pool())
            .await?;
        }
        Ok(())
    }

    pub async fn get_vulnerability(
        &self,
        id: &str,
    ) -> Result<Option<Vulnerability>, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT v.*,
                   CASE WHEN COALESCE(p.status, 'active') = 'archived' THEN 1 ELSE 0 END
                       AS project_archived
            FROM vulnerabilities v
            LEFT JOIN projects p ON p.id = v.project_id
            WHERE v.id = ?
            "#,
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map(vulnerability_from_row))
    }

    pub async fn user_can_access_vulnerability(
        &self,
        user_id: &str,
        scope: &str,
        id: &str,
    ) -> Result<bool, DatabaseError> {
        if scope == "all" {
            let exists: i64 = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM vulnerabilities WHERE id = ?)",
            )
            .bind(id)
            .fetch_one(self.pool())
            .await?;
            return Ok(exists != 0);
        }
        let allowed = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT EXISTS(
                SELECT 1 FROM vulnerabilities v
                WHERE v.id = ?
                  AND (COALESCE(v.owner_user_id, '') = ?
                       OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra
                                  WHERE ra.user_id = ? AND ra.resource_type = 'vulnerability'
                                    AND ra.resource_id = v.id)
                       OR (COALESCE(v.project_id, '') != ''
                           AND (EXISTS (SELECT 1 FROM projects p
                                        WHERE p.id = v.project_id AND p.owner_user_id = ?)
                                OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa
                                           WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                             AND pa.resource_id = v.project_id)))
                       OR (COALESCE(v.conversation_id, '') != ''
                           AND (EXISTS (SELECT 1 FROM conversations c
                                        WHERE c.id = v.conversation_id AND c.owner_user_id = ?)
                                OR EXISTS (SELECT 1 FROM rbac_resource_assignments ca
                                           WHERE ca.user_id = ? AND ca.resource_type = 'conversation'
                                             AND ca.resource_id = v.conversation_id))))
            )
            "#,
        )
        .bind(id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .fetch_one(self.pool())
        .await?;
        Ok(allowed != 0)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list_vulnerabilities(
        &self,
        user_id: &str,
        scope: &str,
        limit: i64,
        offset: i64,
        filter: &VulnerabilityFilter,
    ) -> Result<(Vec<Vulnerability>, i64), DatabaseError> {
        let mut query = vulnerability_select();
        push_vulnerability_where(&mut query, user_id, scope, filter);
        query.push(" ORDER BY ");
        query.push(match filter.sort.as_str() {
            "oldest" => {
                "v.created_at ASC, v.id ASC"
            }
            "severity" => {
                "CASE v.severity WHEN 'critical' THEN 0 WHEN 'high' THEN 1 WHEN 'medium' THEN 2 WHEN 'low' THEN 3 ELSE 4 END, v.updated_at DESC"
            }
            _ => "v.updated_at DESC, v.created_at DESC",
        });
        query.push(" LIMIT ");
        query.push_bind(limit);
        query.push(" OFFSET ");
        query.push_bind(offset);
        let rows = query.build().fetch_all(self.pool()).await?;
        let vulnerabilities = rows.into_iter().map(vulnerability_from_row).collect();

        let mut count = QueryBuilder::<Sqlite>::new("SELECT COUNT(*) FROM vulnerabilities v");
        push_vulnerability_where(&mut count, user_id, scope, filter);
        let total = count.build_query_scalar::<i64>().fetch_one(self.pool()).await?;
        Ok((vulnerabilities, total))
    }

    pub async fn update_vulnerability(
        &self,
        id: &str,
        update: VulnerabilityUpdate,
    ) -> Result<Option<Vulnerability>, DatabaseError> {
        let Some(existing) = self.get_vulnerability(id).await? else {
            return Ok(None);
        };
        let project_id = update
            .project_id
            .unwrap_or(existing.project_id)
            .trim()
            .to_owned();
        if !project_id.is_empty()
            && self.get_project(&project_id).await?.is_none()
        {
            return Err(DatabaseError::Invalid("project not found".into()));
        }
        let title = update
            .title
            .unwrap_or(existing.title)
            .trim()
            .to_owned();
        if title.is_empty() {
            return Err(DatabaseError::Invalid(
                "vulnerability title must not be empty".into(),
            ));
        }
        let severity = update
            .severity
            .unwrap_or(existing.severity)
            .trim()
            .to_ascii_lowercase();
        if !matches!(severity.as_str(), "critical" | "high" | "medium" | "low" | "info") {
            return Err(DatabaseError::Invalid("invalid severity".into()));
        }
        let status = update
            .status
            .unwrap_or(existing.status)
            .trim()
            .to_ascii_lowercase();
        let target = update.target.unwrap_or(existing.target);
        let fingerprint = fingerprint(&title, &target, &severity);
        let now = sqlite_time_now();
        sqlx::query(
            r#"
            UPDATE vulnerabilities
            SET project_id = NULLIF(?, ''), conversation_tag = ?, task_tag = ?,
                title = ?, description = ?, severity = ?, status = ?,
                vulnerability_type = ?, target = ?, preconditions = ?,
                reproduction_steps = ?, evidence = ?, impact = ?, recommendation = ?,
                retest_notes = ?, fingerprint = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(project_id)
        .bind(update.conversation_tag.unwrap_or(existing.conversation_tag))
        .bind(update.task_tag.unwrap_or(existing.task_tag))
        .bind(title)
        .bind(update.description.unwrap_or(existing.description))
        .bind(severity)
        .bind(status)
        .bind(update.r#type.unwrap_or(existing.r#type))
        .bind(target)
        .bind(update.preconditions.unwrap_or(existing.preconditions))
        .bind(update.reproduction_steps.unwrap_or(existing.reproduction_steps))
        .bind(update.evidence.unwrap_or(existing.evidence))
        .bind(update.impact.unwrap_or(existing.impact))
        .bind(update.recommendation.unwrap_or(existing.recommendation))
        .bind(update.retest_notes.unwrap_or(existing.retest_notes))
        .bind(fingerprint)
        .bind(now)
        .bind(id)
        .execute(self.pool())
        .await?;
        self.get_vulnerability(id).await
    }

    pub async fn delete_vulnerability(&self, id: &str) -> Result<bool, DatabaseError> {
        let mut transaction = self.pool().begin().await?;
        let result = sqlx::query("DELETE FROM vulnerabilities WHERE id = ?")
            .bind(id)
            .execute(&mut *transaction)
            .await?;
        sqlx::query(
            "DELETE FROM rbac_resource_assignments WHERE resource_type = 'vulnerability' AND resource_id = ?",
        )
        .bind(id)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(result.rows_affected() != 0)
    }

    pub async fn set_vulnerability_archived(
        &self,
        id: &str,
        archived: bool,
    ) -> Result<bool, DatabaseError> {
        let result = sqlx::query(
            "UPDATE vulnerabilities SET manually_archived = ?, updated_at = ? WHERE id = ?",
        )
        .bind(i64::from(archived))
        .bind(sqlite_time_now())
        .bind(id)
        .execute(self.pool())
        .await?;
        Ok(result.rows_affected() != 0)
    }

    pub async fn vulnerability_stats(
        &self,
        user_id: &str,
        scope: &str,
        filter: &VulnerabilityFilter,
    ) -> Result<Value, DatabaseError> {
        let mut severity_query =
            QueryBuilder::<Sqlite>::new("SELECT v.severity, COUNT(*) AS count FROM vulnerabilities v");
        push_vulnerability_where(&mut severity_query, user_id, scope, filter);
        severity_query.push(" GROUP BY v.severity ORDER BY count DESC");
        let severity_rows = severity_query.build().fetch_all(self.pool()).await?;
        let mut by_severity = serde_json::Map::new();
        for row in severity_rows {
            by_severity.insert(
                row.get("severity"),
                json!(row.get::<i64, _>("count")),
            );
        }
        let mut status_query =
            QueryBuilder::<Sqlite>::new("SELECT v.status, COUNT(*) AS count FROM vulnerabilities v");
        push_vulnerability_where(&mut status_query, user_id, scope, filter);
        status_query.push(" GROUP BY v.status ORDER BY count DESC");
        let status_rows = status_query.build().fetch_all(self.pool()).await?;
        let mut by_status = serde_json::Map::new();
        for row in status_rows {
            by_status.insert(
                row.get("status"),
                json!(row.get::<i64, _>("count")),
            );
        }
        let mut total_query =
            QueryBuilder::<Sqlite>::new("SELECT COUNT(*) FROM vulnerabilities v");
        push_vulnerability_where(&mut total_query, user_id, scope, filter);
        let total = total_query
            .build_query_scalar::<i64>()
            .fetch_one(self.pool())
            .await?;
        Ok(json!({
            "total": total,
            "distinct": total,
            "by_severity": by_severity,
            "by_status": by_status,
        }))
    }

    pub async fn vulnerability_filter_options(
        &self,
        user_id: &str,
        scope: &str,
        archived: Option<bool>,
    ) -> Result<Value, DatabaseError> {
        let filter = VulnerabilityFilter {
            archived,
            ..Default::default()
        };
        let (items, _) = self
            .list_vulnerabilities(user_id, scope, 500, 0, &filter)
            .await?;
        let collect = |field: fn(&Vulnerability) -> String| {
            let mut values = items
                .iter()
                .map(field)
                .filter(|value| !value.trim().is_empty())
                .collect::<Vec<_>>();
            values.sort();
            values.dedup();
            values
        };
        Ok(json!({
            "id": collect(|item| item.id.clone()),
            "conversation_id": collect(|item| item.conversation_id.clone()),
            "project_id": collect(|item| item.project_id.clone()),
            "severity": collect(|item| item.severity.clone()),
            "status": collect(|item| item.status.clone()),
            "conversation_tag": collect(|item| item.conversation_tag.clone()),
            "task_tag": collect(|item| item.task_tag.clone()),
        }))
    }
}

fn vulnerability_select() -> QueryBuilder<'static, Sqlite> {
    QueryBuilder::<Sqlite>::new(
        r#"
        SELECT v.*,
               CASE WHEN COALESCE(p.status, 'active') = 'archived' THEN 1 ELSE 0 END
                   AS project_archived
        FROM vulnerabilities v
        LEFT JOIN projects p ON p.id = v.project_id
        "#,
    )
}

fn push_vulnerability_where(
    query: &mut QueryBuilder<'_, Sqlite>,
    user_id: &str,
    scope: &str,
    filter: &VulnerabilityFilter,
) {
    query.push(" WHERE 1 = 1");
    query.push(
        " AND (v.manually_archived != 0 OR EXISTS (SELECT 1 FROM projects p2 WHERE p2.id = v.project_id AND p2.status = 'archived')) = ",
    );
    query.push_bind(i64::from(filter.archived.unwrap_or(false)));
    if !filter.project_id.trim().is_empty() {
        query
            .push(" AND COALESCE(v.project_id, '') = ")
            .push_bind(filter.project_id.trim().to_owned());
    }
    if !filter.conversation_id.trim().is_empty() {
        query
            .push(" AND COALESCE(v.conversation_id, '') = ")
            .push_bind(filter.conversation_id.trim().to_owned());
    }
    if !filter.severity.trim().is_empty() {
        query
            .push(" AND v.severity = ")
            .push_bind(filter.severity.trim().to_owned());
    }
    if !filter.status.trim().is_empty() {
        query
            .push(" AND v.status = ")
            .push_bind(filter.status.trim().to_owned());
    }
    if !filter.case_id.trim().is_empty() {
        query
            .push(" AND COALESCE(v.case_id, '') = ")
            .push_bind(filter.case_id.trim().to_owned());
    }
    if !filter.conversation_tag.trim().is_empty() {
        query
            .push(" AND COALESCE(v.conversation_tag, '') = ")
            .push_bind(filter.conversation_tag.trim().to_owned());
    }
    if !filter.task_tag.trim().is_empty() {
        query
            .push(" AND COALESCE(v.task_tag, '') = ")
            .push_bind(filter.task_tag.trim().to_owned());
    }
    if !filter.q.trim().is_empty() {
        let pattern = format!("%{}%", filter.q.trim());
        query.push(
            " AND (LOWER(v.id) LIKE LOWER(",
        )
        .push_bind(pattern.clone())
        .push(") OR LOWER(v.title) LIKE LOWER(")
        .push_bind(pattern.clone())
        .push(") OR LOWER(COALESCE(v.description, '')) LIKE LOWER(")
        .push_bind(pattern.clone())
        .push(") OR LOWER(COALESCE(v.target, '')) LIKE LOWER(")
        .push_bind(pattern.clone())
        .push(") OR LOWER(COALESCE(v.vulnerability_type, '')) LIKE LOWER(")
        .push_bind(pattern)
        .push("))");
    }
    if scope != "all" {
        query
            .push(" AND (COALESCE(v.owner_user_id, '') = ")
            .push_bind(user_id.to_owned())
            .push(" OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra WHERE ra.user_id = ")
            .push_bind(user_id.to_owned())
            .push(" AND ra.resource_type = 'vulnerability' AND ra.resource_id = v.id)")
            .push(" OR (COALESCE(v.project_id, '') != '' AND (EXISTS (SELECT 1 FROM projects p3 WHERE p3.id = v.project_id AND p3.owner_user_id = ")
            .push_bind(user_id.to_owned())
            .push(") OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa WHERE pa.user_id = ")
            .push_bind(user_id.to_owned())
            .push(" AND pa.resource_type = 'project' AND pa.resource_id = v.project_id)))")
            .push(" OR (COALESCE(v.conversation_id, '') != '' AND (EXISTS (SELECT 1 FROM conversations c WHERE c.id = v.conversation_id AND c.owner_user_id = ")
            .push_bind(user_id.to_owned())
            .push(") OR EXISTS (SELECT 1 FROM rbac_resource_assignments ca WHERE ca.user_id = ")
            .push_bind(user_id.to_owned())
            .push(" AND ca.resource_type = 'conversation' AND ca.resource_id = v.conversation_id))))");
    }
}

fn vulnerability_from_row(row: sqlx::sqlite::SqliteRow) -> Vulnerability {
    let targets_raw = row.get::<String, _>("targets_json");
    let manually_archived = row.get::<i64, _>("manually_archived") != 0;
    let project_archived = row.get::<i64, _>("project_archived") != 0;
    Vulnerability {
        id: row.get("id"),
        conversation_id: row
            .get::<Option<String>, _>("conversation_id")
            .unwrap_or_default(),
        project_id: row.get::<Option<String>, _>("project_id").unwrap_or_default(),
        conversation_tag: row
            .get::<Option<String>, _>("conversation_tag")
            .unwrap_or_default(),
        task_tag: row.get::<Option<String>, _>("task_tag").unwrap_or_default(),
        title: row.get("title"),
        description: row.get::<Option<String>, _>("description").unwrap_or_default(),
        severity: row.get("severity"),
        status: row.get("status"),
        archived: manually_archived || project_archived,
        project_archived,
        r#type: row
            .get::<Option<String>, _>("vulnerability_type")
            .unwrap_or_default(),
        target: row.get::<Option<String>, _>("target").unwrap_or_default(),
        targets: serde_json::from_str(&targets_raw).unwrap_or_default(),
        case_id: row.get::<Option<String>, _>("case_id").unwrap_or_default(),
        preconditions: row
            .get::<Option<String>, _>("preconditions")
            .unwrap_or_default(),
        reproduction_steps: row
            .get::<Option<String>, _>("reproduction_steps")
            .unwrap_or_default(),
        evidence: row.get::<Option<String>, _>("evidence").unwrap_or_default(),
        impact: row.get::<Option<String>, _>("impact").unwrap_or_default(),
        recommendation: row
            .get::<Option<String>, _>("recommendation")
            .unwrap_or_default(),
        retest_notes: row
            .get::<Option<String>, _>("retest_notes")
            .unwrap_or_default(),
        retest_log: row.get("retest_log"),
        fingerprint: row.get("fingerprint"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

fn fingerprint(title: &str, target: &str, severity: &str) -> String {
    use sha2::{Digest, Sha256};
    let normalized = format!(
        "{}|{}|{}",
        title.trim().to_ascii_lowercase(),
        target.trim().to_ascii_lowercase(),
        severity.trim().to_ascii_lowercase()
    );
    hex::encode(Sha256::digest(normalized.as_bytes()))
}
