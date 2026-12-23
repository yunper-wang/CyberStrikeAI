use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{QueryBuilder, Row, Sqlite};
use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;
use std::str::FromStr;
use std::sync::OnceLock;
use url::Url;
use uuid::Uuid;

use crate::db::{Database, DatabaseError, sqlite_time_now};

/// 验证状态：待验证 / 已复现确认 / 已排除 / 人工复核。
/// 存量漏洞（迁移前无此列）默认 `pending`，证据等级默认 `L1`。
pub const VERIFICATION_STATUSES: [&str; 4] =
    ["pending", "confirmed", "excluded", "manual_review"];
/// 证据等级：L1 线索、L2 请求/响应证据、L3 可复现 PoC、L4 独立复现确认。
pub const EVIDENCE_LEVELS: [&str; 4] = ["L1", "L2", "L3", "L4"];

pub fn normalize_verification_status(value: &str) -> Option<String> {
    let value = value.trim().to_ascii_lowercase();
    if value.is_empty() {
        return Some("pending".into());
    }
    VERIFICATION_STATUSES
        .contains(&value.as_str())
        .then_some(value)
}

pub fn normalize_evidence_level(value: &str) -> Option<String> {
    let value = value.trim().to_ascii_uppercase();
    if value.is_empty() {
        return Some("L1".into());
    }
    EVIDENCE_LEVELS.contains(&value.as_str()).then_some(value)
}

/// 严重/高危且证据等级未达 L3：证据不足，不得作为确认结论。
pub fn evidence_insufficient(severity: &str, evidence_level: &str) -> bool {
    matches!(severity.trim().to_ascii_lowercase().as_str(), "critical" | "high")
        && !matches!(
            normalize_evidence_level(evidence_level).as_deref(),
            Some("L3" | "L4")
        )
}

fn default_verification_status() -> String {
    "pending".into()
}

fn default_evidence_level() -> String {
    "L1".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task_queue_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task_queue_title: String,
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
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub case_title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub assessment_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub assessment_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub assessment_step_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub assessment_step_title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target_host: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub summary_only: bool,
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
    #[serde(default = "default_verification_status")]
    pub verification_status: String,
    #[serde(default = "default_evidence_level")]
    pub evidence_level: String,
    #[serde(default)]
    pub poc_script: String,
    #[serde(default)]
    pub request_evidence: String,
    #[serde(default)]
    pub response_evidence: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub verified_by: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub verified_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub verification_note: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fingerprint: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

impl Default for Vulnerability {
    fn default() -> Self {
        Self {
            id: String::new(),
            conversation_id: String::new(),
            project_id: String::new(),
            conversation_tag: String::new(),
            task_tag: String::new(),
            task_id: String::new(),
            task_queue_id: String::new(),
            task_queue_title: String::new(),
            title: String::new(),
            description: String::new(),
            severity: String::new(),
            status: String::new(),
            archived: false,
            project_archived: false,
            r#type: String::new(),
            target: String::new(),
            targets: Vec::new(),
            case_id: String::new(),
            case_title: String::new(),
            assessment_id: String::new(),
            assessment_name: String::new(),
            assessment_step_id: String::new(),
            assessment_step_title: String::new(),
            target_host: String::new(),
            summary_only: false,
            preconditions: String::new(),
            reproduction_steps: String::new(),
            evidence: String::new(),
            impact: String::new(),
            recommendation: String::new(),
            retest_notes: String::new(),
            retest_log: String::new(),
            verification_status: default_verification_status(),
            evidence_level: default_evidence_level(),
            poc_script: String::new(),
            request_evidence: String::new(),
            response_evidence: String::new(),
            verified_by: String::new(),
            verified_at: String::new(),
            verification_note: String::new(),
            fingerprint: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Default)]
pub struct VulnerabilityFilter {
    pub id: String,
    pub q: String,
    pub host_q: String,
    pub task_q: String,
    pub project_id: String,
    pub conversation_id: String,
    pub severity: String,
    pub status: String,
    pub verification_status: String,
    pub evidence_level: String,
    pub case_id: String,
    pub conversation_tag: String,
    pub task_tag: String,
    pub task_id: String,
    pub assessment_id: String,
    pub assessment_step_id: String,
    pub archived: Option<bool>,
    pub sort: String,
    pub summary_only: bool,
    pub browser_selection: String,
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
    pub evidence_level: Option<String>,
    pub poc_script: Option<String>,
    pub request_evidence: Option<String>,
    pub response_evidence: Option<String>,
}

impl Database {
    pub async fn replace_vulnerability_links(
        &self,
        vulnerability_id: &str,
        asset_ids: &[String],
        receipt_ids: &[String],
    ) -> Result<(), DatabaseError> {
        let mut transaction = self.pool().begin().await?;
        sqlx::query("DELETE FROM vulnerability_assets WHERE vulnerability_id = ?")
            .bind(vulnerability_id)
            .execute(&mut *transaction)
            .await?;
        for asset_id in asset_ids {
            let asset_id = asset_id.trim();
            if asset_id.is_empty() {
                continue;
            }
            sqlx::query(
                "INSERT OR IGNORE INTO vulnerability_assets (vulnerability_id, asset_id) VALUES (?, ?)",
            )
            .bind(vulnerability_id)
            .bind(asset_id)
            .execute(&mut *transaction)
            .await?;
        }
        sqlx::query("DELETE FROM vulnerability_evidence_receipts WHERE vulnerability_id = ?")
            .bind(vulnerability_id)
            .execute(&mut *transaction)
            .await?;
        for receipt_id in receipt_ids {
            let receipt_id = receipt_id.trim();
            if receipt_id.is_empty() {
                continue;
            }
            sqlx::query(
                "INSERT OR IGNORE INTO vulnerability_evidence_receipts (vulnerability_id, receipt_id) VALUES (?, ?)",
            )
            .bind(vulnerability_id)
            .bind(receipt_id)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    pub async fn vulnerability_asset_ids(
        &self,
        vulnerability_id: &str,
    ) -> Result<Vec<String>, DatabaseError> {
        Ok(sqlx::query_scalar(
            "SELECT asset_id FROM vulnerability_assets WHERE vulnerability_id = ? ORDER BY asset_id",
        )
        .bind(vulnerability_id)
        .fetch_all(self.pool())
        .await?)
    }

    pub async fn apply_vulnerability_retest(
        &self,
        vulnerability_id: &str,
        status: &str,
        notes: &str,
        conversation_id: &str,
    ) -> Result<bool, DatabaseError> {
        let now = sqlite_time_now();
        let digest = hex::encode(Sha256::digest(
            format!("{vulnerability_id}\0{conversation_id}\0{status}\0{notes}").as_bytes(),
        ));
        let entry = format!("\n\n[复测 {now} | 对话 {conversation_id} | 状态 {status}]\n{notes}");
        let mut transaction = self.pool().begin().await?;
        let inserted = sqlx::query(
            "INSERT OR IGNORE INTO vulnerability_retest_results (id, vulnerability_id, conversation_id, status, evidence, created_at) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&digest)
        .bind(vulnerability_id)
        .bind(conversation_id)
        .bind(status)
        .bind(notes)
        .bind(&now)
        .execute(&mut *transaction)
        .await?;
        if inserted.rows_affected() == 0 {
            transaction.commit().await?;
            return Ok(false);
        }
        let updated = sqlx::query(
            "UPDATE vulnerabilities SET status = ?, retest_log = COALESCE(retest_log, '') || ?, updated_at = ? WHERE id = ?",
        )
        .bind(status)
        .bind(&entry)
        .bind(&now)
        .bind(vulnerability_id)
        .execute(&mut *transaction)
        .await?;
        if updated.rows_affected() == 0 {
            return Err(DatabaseError::Invalid("vulnerability not found".into()));
        }
        transaction.commit().await?;
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn save_vulnerability_quality(
        &self,
        vulnerability_id: &str,
        reachability: &str,
        preconditions: &str,
        reproducibility: &str,
        scope_check: &str,
        impact_check: &str,
        control_reachable: bool,
        mechanism_invalid: bool,
        blocked_by: &str,
    ) -> Result<(), DatabaseError> {
        sqlx::query(
            "INSERT INTO vulnerability_quality (vulnerability_id, reachability, preconditions, reproducibility, scope_check, impact_check, control_reachable, mechanism_invalid, blocked_by, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(vulnerability_id) DO UPDATE SET reachability = excluded.reachability, preconditions = excluded.preconditions, reproducibility = excluded.reproducibility, scope_check = excluded.scope_check, impact_check = excluded.impact_check, control_reachable = excluded.control_reachable, mechanism_invalid = excluded.mechanism_invalid, blocked_by = excluded.blocked_by, updated_at = excluded.updated_at",
        )
        .bind(vulnerability_id)
        .bind(reachability.trim())
        .bind(preconditions.trim())
        .bind(reproducibility.trim())
        .bind(scope_check.trim())
        .bind(impact_check.trim())
        .bind(i64::from(control_reachable))
        .bind(i64::from(mechanism_invalid))
        .bind(blocked_by.trim())
        .bind(sqlite_time_now())
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub async fn vulnerability_quality(
        &self,
        vulnerability_id: &str,
    ) -> Result<Option<Value>, DatabaseError> {
        let row = sqlx::query(
            "SELECT reachability, preconditions, reproducibility, scope_check, impact_check, control_reachable, mechanism_invalid, blocked_by, updated_at FROM vulnerability_quality WHERE vulnerability_id = ?",
        )
        .bind(vulnerability_id)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map(|row| {
            json!({
                "reachability": row.get::<String, _>("reachability"),
                "preconditions": row.get::<String, _>("preconditions"),
                "reproducibility": row.get::<String, _>("reproducibility"),
                "scope": row.get::<String, _>("scope_check"),
                "impact": row.get::<String, _>("impact_check"),
                "control_reachable": row.get::<i64, _>("control_reachable") != 0,
                "mechanism_invalid": row.get::<i64, _>("mechanism_invalid") != 0,
                "blocked_by": row.get::<String, _>("blocked_by"),
                "updated_at": row.get::<String, _>("updated_at"),
            })
        }))
    }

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
        if !matches!(
            severity.as_str(),
            "critical" | "high" | "medium" | "low" | "info"
        ) {
            return Err(DatabaseError::Invalid(
                "severity must be critical, high, medium, low or info".into(),
            ));
        }
        let status = if vuln.status.trim().is_empty() {
            "open".to_owned()
        } else {
            vuln.status.trim().to_ascii_lowercase()
        };
        if !matches!(
            status.as_str(),
            "open" | "confirmed" | "in_progress" | "fixed" | "resolved" | "retesting" | "closed"
                | "false_positive" | "ignored"
        ) {
            return Err(DatabaseError::Invalid("invalid vulnerability status".into()));
        }
        // BE-003: 创建时服务端强制 pending/L1 并清空 verified_*，
        // 确认结论只能经 verification 接口流转，杜绝伪造 confirmed/L4 进报告。
        let verification_status = "pending".to_owned();
        let evidence_level = "L1".to_owned();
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
        if !project_id.is_empty() && self.get_project(&project_id).await?.is_none() {
            return Err(DatabaseError::Invalid("project not found".into()));
        }
        let id = Uuid::new_v4().to_string();
        let now = sqlite_time_now();
        let fingerprint = if vuln.fingerprint.trim().is_empty() {
            fingerprint(&vuln.title, &vuln.target, &severity)
        } else {
            vuln.fingerprint.trim().to_owned()
        };
        let targets = if vuln.targets.is_empty() {
            vulnerability_targets(&vuln.target)
        } else {
            normalize_target_items(vuln.targets)
        };
        let mut transaction = self.pool().begin().await?;
        sqlx::query(
            r#"
            INSERT INTO vulnerabilities
                (id, conversation_id, conversation_tag, task_tag, title, description,
                 severity, status, manually_archived, vulnerability_type, target,
                 targets_json, preconditions, reproduction_steps, evidence, impact,
                 recommendation, retest_notes, retest_log, created_at, updated_at,
                 project_id, owner_user_id, fingerprint,
                 verification_status, evidence_level, poc_script,
                 request_evidence, response_evidence,
                 verified_by, verified_at, verification_note)
            VALUES (?, NULLIF(?, ''), ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                    '', ?, ?, NULLIF(?, ''), ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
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
        .bind(json!(targets).to_string())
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
        .bind(&verification_status)
        .bind(&evidence_level)
        .bind(&vuln.poc_script)
        .bind(&vuln.request_evidence)
        .bind(&vuln.response_evidence)
        .bind("")
        .bind("")
        .bind("")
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
            let exists: i64 =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM vulnerabilities WHERE id = ?)")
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
        let vulnerabilities = rows
            .into_iter()
            .map(vulnerability_from_row)
            .map(|mut vulnerability| {
                apply_vulnerability_summary(&mut vulnerability, filter.summary_only);
                vulnerability
            })
            .collect();

        let mut count = QueryBuilder::<Sqlite>::new("SELECT COUNT(*) FROM vulnerabilities v");
        push_vulnerability_where(&mut count, user_id, scope, filter);
        let total = count
            .build_query_scalar::<i64>()
            .fetch_one(self.pool())
            .await?;
        Ok((vulnerabilities, total))
    }

    pub async fn vulnerability_navigation(
        &self,
        user_id: &str,
        scope: &str,
        filter: &VulnerabilityFilter,
        view: &str,
    ) -> Result<Vec<Value>, DatabaseError> {
        let mut scoped = filter.clone();
        scoped.browser_selection.clear();
        let mut query = QueryBuilder::<Sqlite>::new("");
        if view == "task" {
            query.push(
                "SELECT DISTINCT v.id, v.severity, COALESCE(v.status, ''), \
                 COALESCE(v.task_tag, ''), ",
            );
            query.push(VULNERABILITY_TASK_ID_EXPR);
            query.push(", ");
            query.push(VULNERABILITY_QUEUE_ID_EXPR);
            query.push(", ");
            query.push(VULNERABILITY_QUEUE_TITLE_EXPR);
            query.push(", ");
            query.push(VULNERABILITY_ASSESSMENT_ID_EXPR);
            query.push(", ");
            query.push(VULNERABILITY_ASSESSMENT_NAME_EXPR);
            query.push(" FROM vulnerabilities v");
        } else {
            query.push(
                "SELECT DISTINCT v.id, v.severity, COALESCE(v.status, ''), \
                 COALESCE(v.task_tag, ''), \
                 COALESCE(json_extract(jt.value, '$.host'), ''), '', '', '', '' \
                 FROM vulnerabilities v \
                 LEFT JOIN json_each(v.targets_json) jt \
                   ON COALESCE(json_extract(jt.value, '$.group_host'), 0) = 1",
            );
        }
        push_vulnerability_where(&mut query, user_id, scope, &scoped);
        let rows = query.build().fetch_all(self.pool()).await?;

        let mut roots = BTreeMap::<String, VulnerabilityNavigationAccumulator>::new();
        let mut children =
            BTreeMap::<String, BTreeMap<String, VulnerabilityNavigationAccumulator>>::new();
        for row in rows {
            let id: String = row.get(0);
            let severity: String = row.get(1);
            let status: String = row.get(2);
            let tag = row.get::<String, _>(3).trim().to_owned();
            let target: String = row.get(4);
            let queue: String = row.get(5);
            let queue_title: String = row.get(6);
            let assessment: String = row.get(7);
            let assessment_name: String = row.get(8);

            let (key, label) = if view == "task" {
                if !target.is_empty() {
                    (format!("task:{target}"), target.clone())
                } else if !assessment.is_empty() {
                    (format!("assessment:{assessment}"), assessment_name.clone())
                } else {
                    (format!("tag:{tag}"), tag.clone())
                }
            } else {
                (format!("host:{target}"), target.clone())
            };
            let (root_key, root_label) = if view == "host" {
                if IpAddr::from_str(target.trim_matches(['[', ']'])).is_err()
                    && let Some(domain) = psl::domain_str(&target)
                {
                    (
                        format!("domain:{domain}"),
                        domain.to_owned(),
                    )
                } else {
                    (key.clone(), label.clone())
                }
            } else if !target.is_empty() && !queue.is_empty() {
                (format!("queue:{queue}"), queue_title.clone())
            } else {
                (key.clone(), label.clone())
            };

            let root = roots
                .entry(root_key.clone())
                .or_insert_with(|| {
                    VulnerabilityNavigationAccumulator::new(
                        root_key.clone(),
                        root_label.clone(),
                    )
                });
            root.add(&id, &severity, &status);
            if key != root_key {
                let child = children
                    .entry(root_key)
                    .or_default()
                    .entry(key.clone())
                    .or_insert_with(|| {
                        VulnerabilityNavigationAccumulator::new(key.clone(), label.clone())
                    });
                child.add(&id, &severity, &status);
            }
        }

        let mut result = Vec::new();
        for (key, mut root) in roots {
            let mut child_nodes = children
                .remove(&key)
                .unwrap_or_default()
                .into_values()
                .collect::<Vec<_>>();
            child_nodes.sort_by(navigation_order);
            if child_nodes.len() == 1 && child_nodes[0].label == root.label {
                root = child_nodes.remove(0);
            }
            child_nodes.sort_by(navigation_order);
            root.children = child_nodes;
            result.push(root);
        }
        result.sort_by(navigation_order);
        Ok(result.into_iter().map(|node| node.into_json()).collect())
    }

    pub async fn count_vulnerability_groups(
        &self,
        user_id: &str,
        scope: &str,
        filter: &VulnerabilityFilter,
        group_by: &str,
    ) -> Result<i64, DatabaseError> {
        let mut query = QueryBuilder::<Sqlite>::new("");
        match group_by {
            "host" => {
                query.push(
                    "SELECT COUNT(DISTINCT group_key) FROM (\
                     SELECT DISTINCT COALESCE(json_extract(jt.value, '$.host'), '') AS group_key \
                     FROM vulnerabilities v \
                     LEFT JOIN json_each(v.targets_json) jt \
                       ON COALESCE(json_extract(jt.value, '$.group_host'), 0) = 1",
                );
                push_vulnerability_where(&mut query, user_id, scope, filter);
                query.push(")");
            }
            "task" => {
                query.push(
                    "SELECT COUNT(DISTINCT group_key) FROM (\
                     SELECT DISTINCT v.id, CASE \
                       WHEN ",
                );
                query.push(VULNERABILITY_TASK_ID_EXPR);
                query.push(" <> '' THEN 'id:' || ");
                query.push(VULNERABILITY_TASK_ID_EXPR);
                query.push(" WHEN ");
                query.push(VULNERABILITY_ASSESSMENT_ID_EXPR);
                query.push(" <> '' THEN 'assessment:' || ");
                query.push(VULNERABILITY_ASSESSMENT_ID_EXPR);
                query.push(
                    " WHEN TRIM(COALESCE(v.task_tag, '')) <> '' THEN 'tag:' || TRIM(v.task_tag) \
                     ELSE '' END AS group_key FROM vulnerabilities v",
                );
                push_vulnerability_where(&mut query, user_id, scope, filter);
                query.push(")");
            }
            "case" => {
                query.push(
                    "SELECT COUNT(DISTINCT group_key) FROM (\
                     SELECT DISTINCT v.id, CASE \
                       WHEN COALESCE(v.case_id, '') <> '' THEN 'case:' || v.case_id \
                       ELSE 'row:' || v.id END AS group_key \
                     FROM vulnerabilities v",
                );
                push_vulnerability_where(&mut query, user_id, scope, filter);
                query.push(")");
            }
            _ => {
                query.push("SELECT COUNT(*) FROM vulnerabilities v");
                push_vulnerability_where(&mut query, user_id, scope, filter);
            }
        }
        Ok(query.build_query_scalar::<i64>().fetch_one(self.pool()).await?)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list_vulnerabilities_grouped(
        &self,
        user_id: &str,
        scope: &str,
        limit: i64,
        offset: i64,
        filter: &VulnerabilityFilter,
        group_by: &str,
        sort_by: &str,
    ) -> Result<Vec<Vulnerability>, DatabaseError> {
        if !matches!(group_by, "host" | "task" | "case") {
            let (items, _) = self
                .list_vulnerabilities(user_id, scope, limit, offset, filter)
                .await?;
            return Ok(items);
        }

        let mut query = QueryBuilder::<Sqlite>::new("WITH scoped AS (SELECT DISTINCT v.id, \
            v.created_at, ");
        match group_by {
            "host" => {
                query.push(
                    "COALESCE(json_extract(jt.value, '$.kind') = 'ip', 0) AS group_is_ip, ",
                );
                query.push(VULNERABILITY_SEVERITY_RANK_EXPR);
                query.push(
                    " AS severity_rank, COALESCE(json_extract(jt.value, '$.host'), '') AS group_key \
                     FROM vulnerabilities v LEFT JOIN json_each(v.targets_json) jt \
                       ON COALESCE(json_extract(jt.value, '$.group_host'), 0) = 1",
                );
            }
            "task" => {
                query.push("0 AS group_is_ip, ");
                query.push(VULNERABILITY_SEVERITY_RANK_EXPR);
                query.push(
                    " AS severity_rank, CASE WHEN ",
                );
                query.push(VULNERABILITY_TASK_ID_EXPR);
                query.push(" <> '' THEN 'id:' || ");
                query.push(VULNERABILITY_TASK_ID_EXPR);
                query.push(" WHEN ");
                query.push(VULNERABILITY_ASSESSMENT_ID_EXPR);
                query.push(" <> '' THEN 'assessment:' || ");
                query.push(VULNERABILITY_ASSESSMENT_ID_EXPR);
                query.push(
                    " WHEN TRIM(COALESCE(v.task_tag, '')) <> '' THEN 'tag:' || TRIM(v.task_tag) \
                     ELSE '' END AS group_key FROM vulnerabilities v",
                );
            }
            _ => {
                query.push("0 AS group_is_ip, ");
                query.push(VULNERABILITY_SEVERITY_RANK_EXPR);
                query.push(
                    " AS severity_rank, CASE WHEN COALESCE(v.case_id, '') <> '' \
                     THEN 'case:' || v.case_id ELSE 'row:' || v.id END AS group_key \
                     FROM vulnerabilities v",
                );
            }
        }
        push_vulnerability_where(&mut query, user_id, scope, filter);
        query.push(
            "), page_groups AS (\
             SELECT group_key, MIN(group_is_ip) AS group_is_ip, \
                    MIN(severity_rank) AS group_severity, \
                    MAX(created_at) AS group_latest, \
                    MIN(created_at) AS group_oldest \
             FROM scoped GROUP BY group_key ORDER BY ",
        );
        let group_base = if group_by == "host" {
            "group_key = '', group_is_ip, group_key"
        } else {
            "group_key = '', group_key"
        };
        match sort_by {
            "severity" => {
                query.push("group_severity, group_latest DESC, ");
                query.push(group_base);
            }
            "oldest" => {
                query.push("group_oldest ASC, ");
                query.push(group_base);
            }
            "latest" => {
                query.push("group_latest DESC, ");
                query.push(group_base);
            }
            _ => {
                query.push(group_base);
            }
        }
        query.push(" LIMIT ");
        query.push_bind(limit);
        query.push(" OFFSET ");
        query.push_bind(offset);
        query.push(
            "), page_items AS (\
             SELECT scoped.id, scoped.group_key, scoped.created_at, scoped.severity_rank, \
                    page_groups.group_is_ip, page_groups.group_severity, \
                    page_groups.group_latest, page_groups.group_oldest \
             FROM scoped JOIN page_groups ON page_groups.group_key = scoped.group_key) \
             SELECT page_items.id, page_items.group_key \
             FROM page_items ORDER BY ",
        );
        let outer_group_base = if group_by == "host" {
            "page_items.group_key = '', page_items.group_is_ip, page_items.group_key"
        } else {
            "page_items.group_key = '', page_items.group_key"
        };
        match sort_by {
            "severity" => {
                query.push("page_items.group_severity, page_items.group_latest DESC, ");
                query.push(outer_group_base);
            }
            "oldest" => {
                query.push("page_items.group_oldest ASC, ");
                query.push(outer_group_base);
            }
            "latest" => {
                query.push("page_items.group_latest DESC, ");
                query.push(outer_group_base);
            }
            _ => {
                query.push(outer_group_base);
            }
        }
        query.push(", ");
        match sort_by {
            "severity" => {
                query.push("page_items.severity_rank, page_items.created_at DESC");
            }
            "oldest" => {
                query.push("page_items.created_at ASC");
            }
            _ => {
                query.push("page_items.created_at DESC");
            }
        }
        query.push(", page_items.id");

        let rows = query.build().fetch_all(self.pool()).await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let ordered = rows
            .iter()
            .map(|row| {
                (
                    row.get::<String, _>(0),
                    row.get::<String, _>(1),
                )
            })
            .collect::<Vec<_>>();
        let mut select = vulnerability_select();
        select.push(" WHERE v.id IN (");
        let mut separated = select.separated(", ");
        for (id, _) in &ordered {
            separated.push_bind(id.clone());
        }
        separated.push_unseparated(")");
        let rows = select.build().fetch_all(self.pool()).await?;
        let by_id = rows
            .into_iter()
            .map(vulnerability_from_row)
            .map(|mut vulnerability| {
                apply_vulnerability_summary(&mut vulnerability, filter.summary_only);
                (vulnerability.id.clone(), vulnerability)
            })
            .collect::<BTreeMap<_, _>>();
        let mut result = Vec::new();
        for (id, group_key) in ordered {
            if let Some(mut vulnerability) = by_id.get(&id).cloned() {
                if group_by == "host" {
                    vulnerability.target_host = group_key;
                }
                result.push(vulnerability);
            }
        }
        Ok(result)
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
        if !project_id.is_empty() && self.get_project(&project_id).await?.is_none() {
            return Err(DatabaseError::Invalid("project not found".into()));
        }
        let title = update.title.unwrap_or_else(|| existing.title.clone()).trim().to_owned();
        if title.is_empty() {
            return Err(DatabaseError::Invalid(
                "vulnerability title must not be empty".into(),
            ));
        }
        let severity = update
            .severity
            .unwrap_or_else(|| existing.severity.clone())
            .trim()
            .to_ascii_lowercase();
        if !matches!(
            severity.as_str(),
            "critical" | "high" | "medium" | "low" | "info"
        ) {
            return Err(DatabaseError::Invalid("invalid severity".into()));
        }
        let status = update
            .status
            .unwrap_or_else(|| existing.status.clone())
            .trim()
            .to_ascii_lowercase();
        if status != existing.status.trim().to_ascii_lowercase()
            && !matches!(
                status.as_str(),
                "open" | "confirmed" | "in_progress" | "fixed" | "resolved" | "retesting" | "closed"
                    | "false_positive" | "ignored"
            )
        {
            return Err(DatabaseError::Invalid("invalid vulnerability status".into()));
        }
        let target_changed = update
            .target
            .as_deref()
            .is_some_and(|target| target.trim() != existing.target.trim());
        let target = update.target.unwrap_or_else(|| existing.target.clone());
        let targets = if !target_changed {
            existing.targets.clone()
        } else {
            vulnerability_targets(&target)
        };
        let evidence_level = match update.evidence_level.as_deref() {
            Some(value) => normalize_evidence_level(value).ok_or_else(|| {
                DatabaseError::Invalid("evidence_level must be L1, L2, L3 or L4".into())
            })?,
            None => normalize_evidence_level(&existing.evidence_level)
                .unwrap_or_else(|| "L1".into()),
        };
        // BE-015: 已 confirmed 的关键字段（标题/目标/严重度/类型/证据）变更，
        // 确认结论自动失效回退 pending 并清 verified_*。
        let confirmed_invalidated = existing.verification_status == "confirmed"
            && (title != existing.title.trim()
                || severity != existing.severity.trim().to_ascii_lowercase()
                || target.trim() != existing.target.trim()
                || update.r#type.as_deref().is_some_and(|v| v.trim() != existing.r#type.trim())
                || update.evidence.as_deref().is_some_and(|v| v != existing.evidence)
                || update.poc_script.as_deref().is_some_and(|v| v != existing.poc_script)
                || update.request_evidence.as_deref()
                    .is_some_and(|v| v != existing.request_evidence)
                || update.response_evidence.as_deref()
                    .is_some_and(|v| v != existing.response_evidence)
                || evidence_level == "L1");
        let fingerprint = fingerprint(&title, &target, &severity);
        let now = sqlite_time_now();
        sqlx::query(
            r#"
            UPDATE vulnerabilities
            SET project_id = NULLIF(?, ''), conversation_tag = ?, task_tag = ?,
                title = ?, description = ?, severity = ?, status = ?,
                vulnerability_type = ?, target = ?, preconditions = ?,
                reproduction_steps = ?, evidence = ?, impact = ?, recommendation = ?,
                retest_notes = ?, fingerprint = ?, targets_json = ?, targets_version = 2,
                evidence_level = ?, poc_script = ?, request_evidence = ?,
                response_evidence = ?, updated_at = ?,
                verification_status = CASE WHEN ? THEN 'pending' ELSE verification_status END,
                verified_by = CASE WHEN ? THEN '' ELSE verified_by END,
                verified_at = CASE WHEN ? THEN '' ELSE verified_at END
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
        .bind(update.r#type.clone().unwrap_or_else(|| existing.r#type.clone()))
        .bind(target)
        .bind(update.preconditions.unwrap_or(existing.preconditions))
        .bind(
            update
                .reproduction_steps
                .unwrap_or(existing.reproduction_steps),
        )
        .bind(update.evidence.clone().unwrap_or_else(|| existing.evidence.clone()))
        .bind(update.impact.unwrap_or(existing.impact))
        .bind(update.recommendation.unwrap_or(existing.recommendation))
        .bind(update.retest_notes.unwrap_or(existing.retest_notes))
        .bind(fingerprint)
        .bind(json!(targets).to_string())
        .bind(evidence_level)
        .bind(update.poc_script.clone().unwrap_or_else(|| existing.poc_script.clone()))
        .bind(update.request_evidence.clone().unwrap_or_else(|| existing.request_evidence.clone()))
        .bind(update.response_evidence.clone().unwrap_or_else(|| existing.response_evidence.clone()))
        .bind(now)
        .bind(i64::from(confirmed_invalidated))
        .bind(i64::from(confirmed_invalidated))
        .bind(i64::from(confirmed_invalidated))
        .bind(id)
        .execute(self.pool())
        .await?;
        self.get_vulnerability(id).await
    }

    /// 验证状态流转：记录验证人/时间/说明；证据等级可随结论一并更新。
    pub async fn set_vulnerability_verification(
        &self,
        id: &str,
        verification_status: &str,
        evidence_level: Option<&str>,
        verification_note: Option<&str>,
        verified_by: &str,
    ) -> Result<Option<Vulnerability>, DatabaseError> {
        let Some(existing) = self.get_vulnerability(id).await? else {
            return Ok(None);
        };
        let verification_status = normalize_verification_status(verification_status)
            .filter(|value| !verification_status.trim().is_empty() && value != "pending"
                || verification_status.trim().eq_ignore_ascii_case("pending"))
            .ok_or_else(|| {
                DatabaseError::Invalid(
                    "verification_status must be pending, confirmed, excluded or manual_review"
                        .into(),
                )
            })?;
        let evidence_level = match evidence_level {
            Some(value) if !value.trim().is_empty() => {
                normalize_evidence_level(value).ok_or_else(|| {
                    DatabaseError::Invalid("evidence_level must be L1, L2, L3 or L4".into())
                })?
            }
            _ => normalize_evidence_level(&existing.evidence_level)
                .unwrap_or_else(|| "L1".into()),
        };
        // BE-015: 状态机——excluded 不能直达 confirmed，confirmed 不能直达 excluded，
        // 均须先回 pending/manual_review 重新核验。
        let current = normalize_verification_status(&existing.verification_status)
            .unwrap_or_else(|| "pending".into());
        let allowed = matches!(
            (current.as_str(), verification_status.as_str()),
            ("pending", "pending" | "confirmed" | "excluded" | "manual_review")
                | ("manual_review", "pending" | "confirmed" | "excluded" | "manual_review")
                | ("confirmed", "pending" | "manual_review" | "confirmed")
                | ("excluded", "pending" | "manual_review" | "excluded")
        );
        if !allowed {
            return Err(DatabaseError::Invalid(format!(
                "verification transition {current} -> {verification_status} is not allowed; return to pending first"
            )));
        }
        if verification_status == "confirmed" {
            // BE-015: confirmed 须有可核验证据且等级高于 L1。
            let has_evidence = !existing.poc_script.trim().is_empty()
                || (!existing.request_evidence.trim().is_empty()
                    && !existing.response_evidence.trim().is_empty())
                || !existing.evidence.trim().is_empty();
            if !has_evidence || evidence_level == "L1" {
                return Err(DatabaseError::Invalid(
                    "confirmed requires PoC or request/response evidence and evidence level above L1"
                        .into(),
                ));
            }
        }
        let note = verification_note
            .map(str::to_owned)
            .unwrap_or_else(|| existing.verification_note.clone());
        if verification_status == "excluded" && note.trim().is_empty() {
            return Err(DatabaseError::Invalid(
                "excluded requires a verification note".into(),
            ));
        }
        let now = sqlite_time_now();
        // BE-015: 回退 pending 清空 verified_by/at，不保留旧确认痕迹冒充。
        let (verified_by_value, verified_at_value) = if verification_status == "pending" {
            (String::new(), String::new())
        } else {
            (verified_by.trim().to_owned(), now.clone())
        };
        sqlx::query(
            r#"
            UPDATE vulnerabilities
            SET verification_status = ?, evidence_level = ?, verification_note = ?,
                verified_by = ?, verified_at = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&verification_status)
        .bind(&evidence_level)
        .bind(&note)
        .bind(&verified_by_value)
        .bind(&verified_at_value)
        .bind(&now)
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
        let mut severity_query = QueryBuilder::<Sqlite>::new(
            "SELECT v.severity, COUNT(*) AS count FROM vulnerabilities v",
        );
        push_vulnerability_where(&mut severity_query, user_id, scope, filter);
        severity_query.push(" GROUP BY v.severity ORDER BY count DESC");
        let severity_rows = severity_query.build().fetch_all(self.pool()).await?;
        let mut by_severity = serde_json::Map::new();
        for row in severity_rows {
            by_severity.insert(row.get("severity"), json!(row.get::<i64, _>("count")));
        }
        let mut status_query = QueryBuilder::<Sqlite>::new(
            "SELECT v.status, COUNT(*) AS count FROM vulnerabilities v",
        );
        push_vulnerability_where(&mut status_query, user_id, scope, filter);
        status_query.push(" GROUP BY v.status ORDER BY count DESC");
        let status_rows = status_query.build().fetch_all(self.pool()).await?;
        let mut by_status = serde_json::Map::new();
        for row in status_rows {
            by_status.insert(row.get("status"), json!(row.get::<i64, _>("count")));
        }
        let mut total_query = QueryBuilder::<Sqlite>::new("SELECT COUNT(*) FROM vulnerabilities v");
        push_vulnerability_where(&mut total_query, user_id, scope, filter);
        let total = total_query
            .build_query_scalar::<i64>()
            .fetch_one(self.pool())
            .await?;
        // BE-048: 存量未知 verification/evidence 值与读路径同口径归一
        // （未知→pending/L1，大小写/空白归一），统计不再冒出未知分组。
        let mut verification_query = QueryBuilder::<Sqlite>::new(
            "SELECT CASE WHEN LOWER(TRIM(COALESCE(v.verification_status, ''))) IN ('pending','confirmed','excluded','manual_review') THEN LOWER(TRIM(v.verification_status)) ELSE 'pending' END AS verification_status, COUNT(*) AS count FROM vulnerabilities v",
        );
        push_vulnerability_where(&mut verification_query, user_id, scope, filter);
        verification_query.push(" GROUP BY verification_status");
        let verification_rows = verification_query.build().fetch_all(self.pool()).await?;
        let mut by_verification_status = serde_json::Map::new();
        for status in VERIFICATION_STATUSES {
            by_verification_status.insert(status.into(), json!(0));
        }
        for row in verification_rows {
            by_verification_status.insert(
                row.get("verification_status"),
                json!(row.get::<i64, _>("count")),
            );
        }
        let mut evidence_query = QueryBuilder::<Sqlite>::new(
            "SELECT CASE WHEN UPPER(TRIM(COALESCE(v.evidence_level, ''))) IN ('L1','L2','L3','L4') THEN UPPER(TRIM(v.evidence_level)) ELSE 'L1' END AS evidence_level, COUNT(*) AS count FROM vulnerabilities v",
        );
        push_vulnerability_where(&mut evidence_query, user_id, scope, filter);
        evidence_query.push(" GROUP BY evidence_level");
        let evidence_rows = evidence_query.build().fetch_all(self.pool()).await?;
        let mut by_evidence_level = serde_json::Map::new();
        for level in EVIDENCE_LEVELS {
            by_evidence_level.insert(level.into(), json!(0));
        }
        for row in evidence_rows {
            by_evidence_level
                .insert(row.get("evidence_level"), json!(row.get::<i64, _>("count")));
        }
        let mut insufficient_query = QueryBuilder::<Sqlite>::new(
            "SELECT COUNT(*) FROM vulnerabilities v",
        );
        push_vulnerability_where(&mut insufficient_query, user_id, scope, filter);
        insufficient_query.push(
            " AND v.severity IN ('critical', 'high') AND CASE WHEN UPPER(TRIM(COALESCE(v.evidence_level, ''))) IN ('L1','L2','L3','L4') THEN UPPER(TRIM(v.evidence_level)) ELSE 'L1' END NOT IN ('L3', 'L4')",
        );
        let evidence_insufficient_count = insufficient_query
            .build_query_scalar::<i64>()
            .fetch_one(self.pool())
            .await?;
        let pending_verification = by_verification_status
            .get("pending")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        Ok(json!({
            "total": total,
            "distinct": total,
            "by_severity": by_severity,
            "by_status": by_status,
            "by_verification_status": by_verification_status,
            "by_evidence_level": by_evidence_level,
            "pending_verification": pending_verification,
            "evidence_insufficient": evidence_insufficient_count,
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
            "vulnerability_ids": collect(|item| item.id.clone()),
            "conversation_ids": collect(|item| item.conversation_id.clone()),
            "project_ids": collect(|item| item.project_id.clone()),
            "task_ids": collect(|item| item.task_id.clone()),
            "queue_ids": collect(|item| item.task_queue_id.clone()),
            "assessment_ids": collect(|item| item.assessment_id.clone()),
            "severity": collect(|item| item.severity.clone()),
            "status": collect(|item| item.status.clone()),
            "verification_status": VERIFICATION_STATUSES,
            "evidence_level": EVIDENCE_LEVELS,
            "conversation_tags": collect(|item| item.conversation_tag.clone()),
            "task_tags": collect(|item| item.task_tag.clone()),
        }))
    }
}

fn vulnerability_target_pattern() -> &'static regex::Regex {
    static PATTERN: OnceLock<regex::Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)(?:[a-z][a-z0-9+.-]*://|//)[^\s<>"',;，；、（）]+|(?:\[[0-9a-f:]+\]|(?:[\p{L}\p{N}][\p{L}\p{N}.-]*\.)+[\p{L}\p{N}-]+|localhost)(?::[0-9]+)?(?:/[^\s<>"',;，；、（）]*)?"#,
        )
        .expect("valid vulnerability target regex")
    })
}

#[derive(Default)]
struct VulnerabilityNavigationAccumulator {
    key: String,
    label: String,
    ids: HashSet<String>,
    count: i64,
    severities: BTreeMap<String, i64>,
    pending: i64,
    children: Vec<Self>,
}

impl VulnerabilityNavigationAccumulator {
    fn new(key: String, label: String) -> Self {
        Self {
            key,
            label,
            ..Default::default()
        }
    }

    fn add(&mut self, id: &str, severity: &str, status: &str) {
        if !self.ids.insert(id.to_owned()) {
            return;
        }
        self.count += 1;
        *self.severities.entry(severity.to_owned()).or_insert(0) += 1;
        if status.is_empty() || status == "open" || status == "confirmed" {
            self.pending += 1;
        }
    }

    fn into_json(self) -> Value {
        let mut value = json!({
            "key": self.key,
            "label": self.label,
            "count": self.count,
            "severities": self.severities,
            "pending": self.pending,
        });
        if !self.children.is_empty() {
            value["children"] = json!(
                self.children
                    .into_iter()
                    .map(Self::into_json)
                    .collect::<Vec<_>>()
            );
        }
        value
    }
}

fn navigation_order(
    left: &VulnerabilityNavigationAccumulator,
    right: &VulnerabilityNavigationAccumulator,
) -> std::cmp::Ordering {
    let left_empty = left.label.is_empty();
    let right_empty = right.label.is_empty();
    if left_empty != right_empty {
        return left_empty.cmp(&right_empty);
    }
    left.key.cmp(&right.key)
}

fn vulnerability_version_context_pattern() -> &'static regex::Regex {
    static PATTERN: OnceLock<regex::Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)(?:版本(?:号)?|version|ver|Citrix Gateway|NetScaler(?: ADC)?|Keycloak|Ivanti Connect Secure|nginx|Apache|OpenSSL|Tomcat)\s*[:=]?\s*$"#,
        )
        .expect("valid vulnerability version context regex")
    })
}

fn vulnerability_version_token_pattern() -> &'static regex::Regex {
    static PATTERN: OnceLock<regex::Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)^\d+(?:\.\d+)*\.(?:x|final|release|snapshot|alpha\d*|beta\d*|rc\d*)$"#,
        )
        .expect("valid vulnerability version token regex")
    })
}

fn valid_asset_domain(domain: &str) -> bool {
    let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    if domain.is_empty() || domain.len() > 253 || IpAddr::from_str(&domain).is_ok() {
        return false;
    }
    domain.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    })
}

fn vulnerability_target_host(target: &str) -> Option<String> {
    let target = target.trim();
    let target = target
        .find(|ch: char| ch.is_whitespace() || "（），；、(,;".contains(ch))
        .map_or(target, |end| &target[..end]);
    if let Ok(ip) = IpAddr::from_str(target.trim_matches(['[', ']'])) {
        return Some(ip.to_string());
    }
    let (explicit_url, authority) = if let Some(rest) = target.strip_prefix("//") {
        (true, rest)
    } else if let Some((scheme, rest)) = target.split_once("://") {
        let valid_scheme = !scheme.is_empty()
            && scheme
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'));
        (valid_scheme, rest)
    } else {
        (false, target)
    };
    let authority = authority
        .find(['/', '?', '#'])
        .map_or(authority, |end| &authority[..end]);
    if authority.is_empty() {
        return None;
    }
    let parsed = Url::parse(&format!("http://{authority}")).ok()?;
    let host = parsed.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    if let Ok(ip) = IpAddr::from_str(host.trim_matches(['[', ']'])) {
        return Some(ip.to_string());
    }
    if !valid_asset_domain(&host) {
        return None;
    }
    if !explicit_url && parsed.port().is_none() && host != "localhost" && !host.contains('.') {
        return None;
    }
    Some(host)
}

pub(crate) fn vulnerability_targets(raw: &str) -> Vec<Value> {
    let mut matches = vulnerability_target_pattern()
        .find_iter(raw)
        .map(|matched| (matched.start(), matched.end(), matched.as_str()))
        .collect::<Vec<_>>();
    if matches.is_empty() {
        matches.push((0, raw.len(), raw));
    }
    let mut seen = HashSet::new();
    let mut targets = Vec::new();
    for (start, _, matched) in matches {
        let candidate = matched.trim();
        if start > 0
            && !candidate.contains("://")
            && raw[..start]
                .chars()
                .next_back()
                .is_some_and(|ch| matches!(ch, '/' | '@'))
        {
            continue;
        }
        let candidate = candidate.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '`']);
        let Some(host) = vulnerability_target_host(candidate) else {
            continue;
        };
        let is_ip = IpAddr::from_str(host.trim_matches(['[', ']'])).is_ok();
        let explicit_host = candidate.contains("://") || candidate.starts_with("//");
        if !explicit_host && vulnerability_version_token_pattern().is_match(&host) {
            continue;
        }
        if is_ip
            && !explicit_host
            && vulnerability_version_context_pattern().is_match(&raw[..start])
        {
            continue;
        }
        if !is_ip && !explicit_host {
            let local_host = host == "localhost"
                || [".test", ".local", ".internal", ".lan"]
                    .iter()
                    .any(|suffix| host.ends_with(suffix));
            if psl::suffix_str(&host).is_none() && !local_host {
                continue;
            }
        }
        let kind = if is_ip { "ip" } else { "domain" };
        let domain = if is_ip {
            host.clone()
        } else {
            psl::domain_str(&host).unwrap_or(&host).to_owned()
        };
        let parsed = if candidate.contains("://") {
            Url::parse(candidate)
        } else if let Some(rest) = candidate.strip_prefix("//") {
            Url::parse(&format!("http://{rest}"))
        } else {
            Url::parse(&format!("http://{candidate}"))
        };
        let (scheme, port, path) = parsed.map_or_else(
            |_| (String::new(), String::new(), String::new()),
            |parsed| {
                let scheme = if explicit_host {
                    parsed.scheme().to_ascii_lowercase()
                } else {
                    String::new()
                };
                let port = if explicit_host {
                    parsed.port().map(|value| value.to_string()).unwrap_or_default()
                } else {
                    candidate
                        .rsplit_once(':')
                        .map(|(_, port)| port.to_owned())
                        .filter(|port| port.chars().all(|ch| ch.is_ascii_digit()))
                        .unwrap_or_default()
                };
                (scheme, port, parsed.path().to_owned())
            },
        );
        let key = format!("{host}|{scheme}|{port}|{path}");
        if !seen.insert(key) {
            continue;
        }
        targets.push(json!({
            "raw": candidate,
            "host": host,
            "domain": domain,
            "scheme": scheme,
            "port": port,
            "path": path,
            "kind": kind,
            "group_host": kind == "domain",
        }));
    }
    let has_domain = targets
        .iter()
        .any(|target| target["kind"].as_str() == Some("domain"));
    if !has_domain {
        for target in &mut targets {
            if let Some(object) = target.as_object_mut() {
                object.insert("group_host".into(), Value::Bool(true));
            }
        }
    }
    targets
}

fn normalize_target_items(items: Vec<Value>) -> Vec<Value> {
    let mut seen = HashSet::new();
    let mut targets = Vec::new();
    for item in items {
        let raw = item
            .as_str()
            .map(str::to_owned)
            .or_else(|| {
                item.get("raw")
                    .and_then(Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .map(str::to_owned)
            })
            .or_else(|| {
                item.get("host")
                    .and_then(Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .map(str::to_owned)
            });
        let Some(raw) = raw else {
            continue;
        };
        for target in vulnerability_targets(&raw) {
            let key = format!(
                "{}|{}|{}|{}",
                target["host"].as_str().unwrap_or_default(),
                target["scheme"].as_str().unwrap_or_default(),
                target["port"].as_str().unwrap_or_default(),
                target["path"].as_str().unwrap_or_default(),
            );
            if seen.insert(key) {
                targets.push(target);
            }
        }
    }
    targets
}

fn vulnerability_select() -> QueryBuilder<'static, Sqlite> {
    QueryBuilder::<Sqlite>::new(
        r#"
        SELECT v.*,
               CASE WHEN COALESCE(p.status, 'active') = 'archived' THEN 1 ELSE 0 END
                   AS project_archived,
               COALESCE((SELECT bt.id FROM batch_tasks bt
                         WHERE bt.conversation_id = v.conversation_id
                         ORDER BY bt.id LIMIT 1), '') AS task_id,
               COALESCE((SELECT bt.queue_id FROM batch_tasks bt
                         WHERE bt.conversation_id = v.conversation_id
                         ORDER BY bt.id LIMIT 1), '') AS task_queue_id,
               COALESCE((SELECT bq.title FROM batch_tasks bt
                         JOIN batch_task_queues bq ON bq.id = bt.queue_id
                         WHERE bt.conversation_id = v.conversation_id
                         ORDER BY bt.id LIMIT 1), '') AS task_queue_title,
               COALESCE((SELECT vc.title FROM vulnerability_cases vc
                         WHERE vc.id = v.case_id), '') AS case_title,
               COALESCE((SELECT vas.assessment_id FROM vulnerability_assessment_sources vas
                         WHERE vas.vulnerability_id = v.id LIMIT 1), '') AS assessment_id,
               COALESCE((SELECT vas.assessment_name FROM vulnerability_assessment_sources vas
                         WHERE vas.vulnerability_id = v.id LIMIT 1), '') AS assessment_name,
               COALESCE((SELECT vas.step_id FROM vulnerability_assessment_sources vas
                         WHERE vas.vulnerability_id = v.id LIMIT 1), '') AS assessment_step_id,
               COALESCE((SELECT vas.step_title FROM vulnerability_assessment_sources vas
                         WHERE vas.vulnerability_id = v.id LIMIT 1), '') AS assessment_step_title
        FROM vulnerabilities v
        LEFT JOIN projects p ON p.id = v.project_id
        "#,
    )
}

const VULNERABILITY_TASK_ID_EXPR: &str = "COALESCE((SELECT bt.id FROM batch_tasks bt \
    WHERE bt.conversation_id = v.conversation_id ORDER BY bt.id LIMIT 1), '')";
const VULNERABILITY_QUEUE_ID_EXPR: &str = "COALESCE((SELECT bt.queue_id FROM batch_tasks bt \
    WHERE bt.conversation_id = v.conversation_id ORDER BY bt.id LIMIT 1), '')";
const VULNERABILITY_QUEUE_TITLE_EXPR: &str = "COALESCE((SELECT bq.title FROM batch_tasks bt \
    JOIN batch_task_queues bq ON bq.id = bt.queue_id \
    WHERE bt.conversation_id = v.conversation_id ORDER BY bt.id LIMIT 1), '')";
const VULNERABILITY_ASSESSMENT_ID_EXPR: &str = "COALESCE((SELECT vas.assessment_id \
    FROM vulnerability_assessment_sources vas \
    WHERE vas.vulnerability_id = v.id LIMIT 1), '')";
const VULNERABILITY_ASSESSMENT_NAME_EXPR: &str = "COALESCE((SELECT vas.assessment_name \
    FROM vulnerability_assessment_sources vas \
    WHERE vas.vulnerability_id = v.id LIMIT 1), '')";
const VULNERABILITY_SEVERITY_RANK_EXPR: &str = "CASE v.severity \
    WHEN 'critical' THEN 0 WHEN 'high' THEN 1 WHEN 'medium' THEN 2 \
    WHEN 'low' THEN 3 WHEN 'info' THEN 4 ELSE 5 END";

fn escape_vulnerability_like(value: &str) -> String {
    format!(
        "%{}%",
        value
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    )
}

fn push_vulnerability_selection(
    query: &mut QueryBuilder<'_, Sqlite>,
    selection: &str,
) {
    let selection = selection.trim();
    let Some((kind, value)) = selection.split_once(':') else {
        return;
    };
    let host = "COALESCE(json_extract(jt.value, '$.host'), '')";
    match kind {
        "host" if value.is_empty() => {
            query.push(
                " AND NOT EXISTS (SELECT 1 FROM json_each(v.targets_json) jt \
                   WHERE COALESCE(json_extract(jt.value, '$.group_host'), 0) = 1 \
                     AND COALESCE(json_extract(jt.value, '$.host'), '') <> '')",
            );
        }
        "host" => {
            query
                .push(
                    " AND EXISTS (SELECT 1 FROM json_each(v.targets_json) jt \
                       WHERE COALESCE(json_extract(jt.value, '$.group_host'), 0) = 1 AND ",
                )
                .push(host)
                .push(" = ")
                .push_bind(value.to_owned())
                .push(")");
        }
        "domain" => {
            let pattern = escape_vulnerability_like(&format!(".{}", value.to_ascii_lowercase()));
            let suffix = pattern
                .strip_suffix('%')
                .unwrap_or(&pattern)
                .to_owned();
            query
                .push(
                    " AND EXISTS (SELECT 1 FROM json_each(v.targets_json) jt \
                       WHERE COALESCE(json_extract(jt.value, '$.group_host'), 0) = 1 AND (",
                )
                .push(host)
                .push(" = ")
                .push_bind(value.to_owned())
                .push(" OR LOWER(")
                .push(host)
                .push(") LIKE ")
                .push_bind(suffix)
                .push(" ESCAPE '\\'))");
        }
        "task" => {
            query
                .push(" AND ")
                .push(VULNERABILITY_TASK_ID_EXPR)
                .push(" = ")
                .push_bind(value.to_owned());
        }
        "queue" => {
            query
                .push(" AND ")
                .push(VULNERABILITY_QUEUE_ID_EXPR)
                .push(" = ")
                .push_bind(value.to_owned());
        }
        "assessment" => {
            query
                .push(" AND ")
                .push(VULNERABILITY_TASK_ID_EXPR)
                .push(" = '' AND ")
                .push(VULNERABILITY_ASSESSMENT_ID_EXPR)
                .push(" = ")
                .push_bind(value.to_owned());
        }
        "tag" => {
            query
                .push(" AND ")
                .push(VULNERABILITY_TASK_ID_EXPR)
                .push(" = '' AND ")
                .push(VULNERABILITY_ASSESSMENT_ID_EXPR)
                .push(" = '' AND TRIM(COALESCE(v.task_tag, '')) = ")
                .push_bind(value.to_owned());
        }
        _ => {}
    }
}

fn push_vulnerability_where(
    query: &mut QueryBuilder<'_, Sqlite>,
    user_id: &str,
    scope: &str,
    filter: &VulnerabilityFilter,
) {
    query.push(" WHERE 1 = 1");
    push_vulnerability_selection(query, &filter.browser_selection);
    if let Some(archived) = filter.archived {
        query.push(
            " AND (v.manually_archived != 0 OR EXISTS (SELECT 1 FROM projects p2 WHERE p2.id = v.project_id AND p2.status = 'archived')) = ",
        );
        query.push_bind(i64::from(archived));
    }
    if !filter.id.trim().is_empty() {
        query
            .push(" AND v.id = ")
            .push_bind(filter.id.trim().to_owned());
    }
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
    if !filter.verification_status.trim().is_empty() {
        query
            .push(" AND CASE WHEN LOWER(TRIM(COALESCE(v.verification_status, ''))) IN ('pending','confirmed','excluded','manual_review') THEN LOWER(TRIM(v.verification_status)) ELSE 'pending' END = ")
            .push_bind(filter.verification_status.trim().to_ascii_lowercase());
    }
    if !filter.evidence_level.trim().is_empty() {
        query
            .push(" AND CASE WHEN UPPER(TRIM(COALESCE(v.evidence_level, ''))) IN ('L1','L2','L3','L4') THEN UPPER(TRIM(v.evidence_level)) ELSE 'L1' END = ")
            .push_bind(filter.evidence_level.trim().to_ascii_uppercase());
    }
    if !filter.host_q.trim().is_empty() {
        let pattern = escape_vulnerability_like(&filter.host_q.trim().to_ascii_lowercase()); // BE-046
        query
            .push(
                " AND (EXISTS (SELECT 1 FROM json_each(v.targets_json) jt \
                               WHERE LOWER(COALESCE(json_extract(jt.value, '$.host'), '')) LIKE ? ESCAPE '\\' \
                                 AND (COALESCE(json_extract(jt.value, '$.group_host'), 1) = 1 \
                                      OR COALESCE(v.target, '') = '')) \
                       OR LOWER(COALESCE(v.target, '')) LIKE ? ESCAPE '\\')",
            )
            .push_bind(pattern.clone())
            .push_bind(pattern);
    }
    if !filter.task_q.trim().is_empty() {
        let pattern = escape_vulnerability_like(&filter.task_q.trim().to_ascii_lowercase()); // BE-046
        query
            .push(
                " AND (LOWER(COALESCE(v.task_tag, '')) LIKE ? ESCAPE '\\' \
                       OR EXISTS (SELECT 1 FROM batch_tasks bt \
                                  LEFT JOIN batch_task_queues bq ON bq.id = bt.queue_id \
                                  WHERE bt.conversation_id = v.conversation_id \
                                    AND (LOWER(bt.id) LIKE ? ESCAPE '\\' OR LOWER(bt.queue_id) LIKE ? ESCAPE '\\' \
                                         OR LOWER(COALESCE(bq.title, '')) LIKE ? ESCAPE '\\')) \
                       OR EXISTS (SELECT 1 FROM vulnerability_assessment_sources src \
                                  LEFT JOIN deep_assessments d ON d.id = src.assessment_id \
                                  WHERE src.vulnerability_id = v.id \
                                    AND (LOWER(COALESCE(d.name, src.assessment_name, '')) LIKE ? ESCAPE '\\' \
                                         OR LOWER(src.assessment_id) LIKE ? ESCAPE '\\')))",
            )
            .push_bind(pattern.clone())
            .push_bind(pattern.clone())
            .push_bind(pattern.clone())
            .push_bind(pattern.clone())
            .push_bind(pattern.clone())
            .push_bind(pattern);
    }
    if !filter.task_id.trim().is_empty() {
        query
            .push(
                " AND EXISTS (SELECT 1 FROM batch_tasks bt \
                               WHERE bt.conversation_id = v.conversation_id \
                                 AND (bt.id = ? OR bt.queue_id = ?))",
            )
            .push_bind(filter.task_id.trim().to_owned())
            .push_bind(filter.task_id.trim().to_owned());
    }
    if !filter.assessment_id.trim().is_empty() {
        query
            .push(
                " AND EXISTS (SELECT 1 FROM vulnerability_assessment_sources src \
                               WHERE src.vulnerability_id = v.id AND src.assessment_id = ?)",
            )
            .push_bind(filter.assessment_id.trim().to_owned());
    }
    if !filter.assessment_step_id.trim().is_empty() {
        query
            .push(
                " AND EXISTS (SELECT 1 FROM vulnerability_assessment_sources src \
                               WHERE src.vulnerability_id = v.id AND src.step_id = ?)",
            )
            .push_bind(filter.assessment_step_id.trim().to_owned());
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
        let pattern = escape_vulnerability_like(filter.q.trim()); // BE-046
        query
            .push(" AND (LOWER(v.id) LIKE LOWER(")
            .push_bind(pattern.clone())
            .push(") ESCAPE '\\' OR LOWER(v.title) LIKE LOWER(")
            .push_bind(pattern.clone())
            .push(") ESCAPE '\\' OR LOWER(COALESCE(v.description, '')) LIKE LOWER(")
            .push_bind(pattern.clone())
            .push(") ESCAPE '\\' OR LOWER(COALESCE(v.target, '')) LIKE LOWER(")
            .push_bind(pattern.clone())
            .push(") ESCAPE '\\' OR LOWER(COALESCE(v.vulnerability_type, '')) LIKE LOWER(")
            .push_bind(pattern)
            .push(") ESCAPE '\\')");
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
        project_id: row
            .get::<Option<String>, _>("project_id")
            .unwrap_or_default(),
        conversation_tag: row
            .get::<Option<String>, _>("conversation_tag")
            .unwrap_or_default(),
        task_tag: row.get::<Option<String>, _>("task_tag").unwrap_or_default(),
        task_id: row
            .try_get::<Option<String>, _>("task_id")
            .ok()
            .flatten()
            .unwrap_or_default(),
        task_queue_id: row
            .try_get::<Option<String>, _>("task_queue_id")
            .ok()
            .flatten()
            .unwrap_or_default(),
        task_queue_title: row
            .try_get::<Option<String>, _>("task_queue_title")
            .ok()
            .flatten()
            .unwrap_or_default(),
        title: row.get("title"),
        description: row
            .get::<Option<String>, _>("description")
            .unwrap_or_default(),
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
        case_title: row
            .try_get::<Option<String>, _>("case_title")
            .ok()
            .flatten()
            .unwrap_or_default(),
        assessment_id: row
            .try_get::<Option<String>, _>("assessment_id")
            .ok()
            .flatten()
            .unwrap_or_default(),
        assessment_name: row
            .try_get::<Option<String>, _>("assessment_name")
            .ok()
            .flatten()
            .unwrap_or_default(),
        assessment_step_id: row
            .try_get::<Option<String>, _>("assessment_step_id")
            .ok()
            .flatten()
            .unwrap_or_default(),
        assessment_step_title: row
            .try_get::<Option<String>, _>("assessment_step_title")
            .ok()
            .flatten()
            .unwrap_or_default(),
        target_host: row
            .try_get::<Option<String>, _>("target_host")
            .ok()
            .flatten()
            .unwrap_or_default(),
        summary_only: false,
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
        verification_status: normalize_verification_status(
            &row.try_get::<Option<String>, _>("verification_status")
                .ok()
                .flatten()
                .unwrap_or_default(),
        )
        .unwrap_or_else(|| "pending".into()),
        evidence_level: normalize_evidence_level(
            &row.try_get::<Option<String>, _>("evidence_level")
                .ok()
                .flatten()
                .unwrap_or_default(),
        )
        .unwrap_or_else(|| "L1".into()),
        poc_script: row
            .try_get::<Option<String>, _>("poc_script")
            .ok()
            .flatten()
            .unwrap_or_default(),
        request_evidence: row
            .try_get::<Option<String>, _>("request_evidence")
            .ok()
            .flatten()
            .unwrap_or_default(),
        response_evidence: row
            .try_get::<Option<String>, _>("response_evidence")
            .ok()
            .flatten()
            .unwrap_or_default(),
        verified_by: row
            .try_get::<Option<String>, _>("verified_by")
            .ok()
            .flatten()
            .unwrap_or_default(),
        verified_at: row
            .try_get::<Option<String>, _>("verified_at")
            .ok()
            .flatten()
            .unwrap_or_default(),
        verification_note: row
            .try_get::<Option<String>, _>("verification_note")
            .ok()
            .flatten()
            .unwrap_or_default(),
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

fn apply_vulnerability_summary(vulnerability: &mut Vulnerability, summary_only: bool) {
    vulnerability.summary_only = summary_only;
    if !summary_only {
        return;
    }
    vulnerability.description = vulnerability.description.chars().take(240).collect();
    vulnerability.preconditions.clear();
    vulnerability.reproduction_steps.clear();
    vulnerability.evidence.clear();
    vulnerability.impact.clear();
    vulnerability.recommendation.clear();
    vulnerability.retest_notes.clear();
    vulnerability.retest_log.clear();
    vulnerability.poc_script.clear();
    vulnerability.request_evidence.clear();
    vulnerability.response_evidence.clear();
    vulnerability.verification_note.clear();
}
