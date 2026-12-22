use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{QueryBuilder, Row, Sqlite};
use std::collections::HashSet;
use std::net::IpAddr;
use std::str::FromStr;
use uuid::Uuid;

use crate::db::{Database, DatabaseError, sqlite_time_now};
use crate::project_context::{ScopeCheckMode, TargetScopeGuard, parse_project_scope};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Asset {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project_name: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub ip: String,
    #[serde(default)]
    pub port: i64,
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub protocol: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub country: String,
    #[serde(default)]
    pub province: String,
    #[serde(default)]
    pub city: String,
    #[serde(default)]
    pub responsible_person: String,
    #[serde(default)]
    pub department: String,
    #[serde(default)]
    pub business_system: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub criticality: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub source_query: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub first_seen_at: String,
    #[serde(default)]
    pub last_seen_at: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_scan_at: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_scan_conversation_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_scan_queue_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_scan_task_id: String,
    #[serde(default)]
    pub vulnerability_count: i64,
    #[serde(default)]
    pub risk_level: String,
}

#[derive(Debug, Clone, Default)]
pub struct AssetFilter {
    pub id: String,
    pub q: String,
    pub status: String,
    pub protocol: String,
    pub project_id: String,
    pub project_unassigned: bool,
    pub source: String,
    pub tag: String,
    pub risk_level: String,
    pub host: String,
    pub ip: String,
    pub domain: String,
    pub port: Option<i64>,
    pub scan_state: String,
    pub scan_overdue_days: Option<i64>,
    pub country: String,
    pub province: String,
    pub city: String,
    pub responsible_person: String,
    pub department: String,
    pub business_system: String,
    pub environment: String,
    pub criticality: String,
    pub min_vulnerabilities: Option<i64>,
    pub max_vulnerabilities: Option<i64>,
    pub first_seen_after: String,
    pub first_seen_before: String,
    pub last_seen_after: String,
    pub last_seen_before: String,
    pub sort_by: String,
    pub sort_order: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AssetImportResult {
    pub created: i64,
    pub updated: i64,
    pub skipped: i64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub applied_ids: Vec<String>,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub project_conflicts: i64,
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

fn escape_asset_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

const ASSET_EFFECTIVE_LAST_SCAN: &str = "COALESCE(\
    (SELECT bt.completed_at FROM batch_tasks bt WHERE bt.id = a.last_scan_task_id AND bt.completed_at IS NOT NULL LIMIT 1),\
    (SELECT t.last_synced_at FROM asm_tasks t WHERE t.id = a.last_scan_task_id AND t.status = 'completed' AND t.last_synced_at IS NOT NULL LIMIT 1),\
    (SELECT MAX(m.updated_at) FROM messages m WHERE m.conversation_id = a.last_scan_conversation_id AND m.role = 'assistant'),\
    a.last_scan_at)";

fn push_asset_where(
    query: &mut QueryBuilder<'_, Sqlite>,
    user_id: &str,
    scope: &str,
    filter: &AssetFilter,
) {
    query
        .push(" WHERE (")
        .push_bind(scope.to_owned())
        .push(" = 'all' OR COALESCE(a.owner_user_id, '') = ")
        .push_bind(user_id.to_owned())
        .push(" OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra WHERE ra.user_id = ")
        .push_bind(user_id.to_owned())
        .push(" AND ra.resource_type = 'asset' AND ra.resource_id = a.id) OR (COALESCE(a.project_id, '') != '' AND (EXISTS (SELECT 1 FROM projects p2 WHERE p2.id = a.project_id AND p2.owner_user_id = ")
        .push_bind(user_id.to_owned())
        .push(") OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa WHERE pa.user_id = ")
        .push_bind(user_id.to_owned())
        .push(" AND pa.resource_type = 'project' AND pa.resource_id = a.project_id))))");
    if !filter.id.trim().is_empty() {
        query.push(" AND a.id = ").push_bind(filter.id.trim().to_owned());
    }
    if !filter.q.trim().is_empty() {
        let pattern = format!(
            "%{}%",
            escape_asset_like(&filter.q.trim().to_ascii_lowercase())
        );
        query.push(" AND (");
        for (index, column) in [
            "a.host",
            "a.ip",
            "a.domain",
            "a.title",
            "a.server",
            "a.tags_json",
            "a.responsible_person",
            "a.department",
            "a.business_system",
        ]
        .iter()
        .enumerate()
        {
            if index > 0 {
                query.push(" OR ");
            }
            query
                .push("LOWER(")
                .push(*column)
                .push(") LIKE ")
                .push_bind(pattern.clone())
                .push(" ESCAPE '\\'");
        }
        query.push(")");
    }
    if !filter.status.trim().is_empty() {
        query
            .push(" AND a.status = ")
            .push_bind(filter.status.trim().to_owned());
    }
    if !filter.protocol.trim().is_empty() {
        query
            .push(" AND a.protocol = ")
            .push_bind(filter.protocol.trim().to_owned());
    }
    if !filter.project_id.trim().is_empty() {
        query
            .push(" AND COALESCE(a.project_id, '') = ")
            .push_bind(filter.project_id.trim().to_owned());
    }
    if filter.project_unassigned {
        query.push(" AND COALESCE(a.project_id, '') = ''");
    }
    if !filter.source.trim().is_empty() {
        query
            .push(" AND LOWER(a.source) = LOWER(")
            .push_bind(filter.source.trim().to_owned())
            .push(")");
    }
    if !filter.tag.trim().is_empty() {
        let pattern = format!(
            "%\"{}\"%",
            escape_asset_like(&filter.tag.trim().to_ascii_lowercase())
        );
        query
            .push(" AND LOWER(a.tags_json) LIKE ")
            .push_bind(pattern)
            .push(" ESCAPE '\\'");
    }
    if !filter.risk_level.trim().is_empty() {
        query
            .push(" AND LOWER(a.risk_level) = LOWER(")
            .push_bind(filter.risk_level.trim().to_owned())
            .push(")");
    }
    for (value, column) in [
        (&filter.host, "a.host"),
        (&filter.ip, "a.ip"),
        (&filter.domain, "a.domain"),
    ] {
        if !value.trim().is_empty() {
            let pattern = format!(
                "%{}%",
                escape_asset_like(&value.trim().to_ascii_lowercase())
            );
            query
                .push(" AND LOWER(")
                .push(column)
                .push(") LIKE ")
                .push_bind(pattern)
                .push(" ESCAPE '\\'");
        }
    }
    if let Some(port) = filter.port {
        query.push(" AND a.port = ").push_bind(port);
    }
    if let Some(minimum) = filter.min_vulnerabilities {
        query
            .push(" AND a.vulnerability_count >= ")
            .push_bind(minimum);
    }
    if let Some(maximum) = filter.max_vulnerabilities {
        query
            .push(" AND a.vulnerability_count <= ")
            .push_bind(maximum);
    }
    for (value, column) in [
        (&filter.country, "a.country"),
        (&filter.province, "a.province"),
        (&filter.city, "a.city"),
        (&filter.responsible_person, "a.responsible_person"),
        (&filter.department, "a.department"),
        (&filter.business_system, "a.business_system"),
        (&filter.environment, "a.environment"),
        (&filter.criticality, "a.criticality"),
    ] {
        if !value.trim().is_empty() {
            query
                .push(" AND LOWER(")
                .push(column)
                .push(") = LOWER(")
                .push_bind(value.trim().to_owned())
                .push(")");
        }
    }
    match filter.scan_state.trim().to_ascii_lowercase().as_str() {
        "never" => {
            query
                .push(" AND ")
                .push(ASSET_EFFECTIVE_LAST_SCAN)
                .push(" IS NULL");
        }
        "scanned" => {
            query
                .push(" AND ")
                .push(ASSET_EFFECTIVE_LAST_SCAN)
                .push(" IS NOT NULL");
        }
        _ => {}
    }
    if let Some(days) = filter.scan_overdue_days {
        query
            .push(" AND (")
            .push(ASSET_EFFECTIVE_LAST_SCAN)
            .push(" IS NULL OR datetime(")
            .push(ASSET_EFFECTIVE_LAST_SCAN)
            .push(") < datetime('now', ")
            .push_bind(format!("-{} days", days.max(0)))
            .push("))");
    }
    for (value, column, operator) in [
        (&filter.first_seen_after, "a.first_seen_at", ">"),
        (&filter.first_seen_before, "a.first_seen_at", "<"),
        (&filter.last_seen_after, "a.last_seen_at", ">"),
        (&filter.last_seen_before, "a.last_seen_at", "<"),
    ] {
        if !value.trim().is_empty() {
            query
                .push(" AND julianday(")
                .push(column)
                .push(") ")
                .push(operator)
                .push(" julianday(")
                .push_bind(value.trim().to_owned())
                .push(")");
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AssetBulkPatch {
    pub status: Option<String>,
    pub responsible_person: Option<String>,
    pub department: Option<String>,
    pub business_system: Option<String>,
    pub environment: Option<String>,
    pub criticality: Option<String>,
    pub add_tags: Vec<String>,
    pub remove_tags: Vec<String>,
}

fn skip_surface_ingest_tool(tool_name: &str) -> bool {
    let tool = tool_name.trim().to_ascii_lowercase();
    matches!(
        tool.as_str(),
        "create_asset"
            | "update_asset"
            | "delete_asset"
            | "query_assets"
            | "get_asset"
            | "get_project_scope"
            | "list_project_facts"
            | "get_project_fact"
            | "search_project_facts"
            | "upsert_project_fact"
            | "deprecate_project_fact"
            | "restore_project_fact"
            | "project_credentials"
            | "web_search"
            | "web_fetch"
    ) || (tool.starts_with("asm_") && tool != "asm_list_assets")
}

fn unwrap_stored_tool_execution_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with('{')
        && let Ok(Value::Object(object)) = serde_json::from_str::<Value>(trimmed)
        && let Some(items) = object.get("content").and_then(Value::as_array)
    {
        let texts = items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>();
        if !texts.is_empty() {
            return texts.join("\n");
        }
    }
    trimmed.to_owned()
}

impl Database {
    pub async fn count_shared_project_facts(
        &self,
        project_id: &str,
    ) -> Result<i64, DatabaseError> {
        let project_id = project_id.trim();
        if project_id.is_empty() {
            return Ok(0);
        }
        Ok(sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_facts \
             WHERE project_id = ? AND confidence != 'deprecated' \
               AND fact_key NOT LIKE 'note/context-%'",
        )
        .bind(project_id)
        .fetch_one(self.pool())
        .await?)
    }

    pub async fn sync_project_precipitated_assets(
        &self,
        project_id: &str,
        owner_user_id: &str,
        allow_global: bool,
    ) -> Result<i64, DatabaseError> {
        const MAX_SYNC_FACTS: i64 = 500;
        const MAX_SYNC_EXECUTIONS: i64 = 80;
        const MAX_SYNC_PROMPTS: i64 = 40;
        const MAX_SYNC_VULNERABILITIES: i64 = 500;
        const MAX_SYNC_CHAIN_NODES: i64 = 500;
        const MAX_AUTOMATED_ASSETS: usize = 20_000;

        let project_id = project_id.trim();
        if project_id.is_empty() {
            return Ok(0);
        }
        let Some(project) = self.get_project(project_id).await? else {
            return Ok(0);
        };
        if project.status == "archived" {
            return Ok(0);
        }
        let owner_user_id = owner_user_id.trim();
        let now = sqlite_time_now();
        let mut adopted = 0i64;

        let adopt = if allow_global || owner_user_id.is_empty() {
            sqlx::query(
                "UPDATE assets SET project_id = ?, updated_at = ? \
                 WHERE COALESCE(project_id, '') = '' AND manually_unbound = 0 \
                   AND COALESCE(last_scan_conversation_id, '') <> '' \
                   AND EXISTS (SELECT 1 FROM conversations c \
                               WHERE c.id = assets.last_scan_conversation_id AND c.project_id = ?) \
                   AND NOT EXISTS (SELECT 1 FROM asset_suppressions s \
                                   WHERE s.dedup_key = assets.dedup_key AND s.scope_project_id = ?)",
            )
            .bind(project_id)
            .bind(&now)
            .bind(project_id)
            .bind(project_id)
            .execute(self.pool())
            .await?
        } else {
            sqlx::query(
                "UPDATE assets SET project_id = ?, updated_at = ? \
                 WHERE COALESCE(project_id, '') = '' AND manually_unbound = 0 \
                   AND COALESCE(owner_user_id, '') = ? \
                   AND COALESCE(last_scan_conversation_id, '') <> '' \
                   AND EXISTS (SELECT 1 FROM conversations c \
                               WHERE c.id = assets.last_scan_conversation_id AND c.project_id = ?) \
                   AND NOT EXISTS (SELECT 1 FROM asset_suppressions s \
                                   WHERE s.dedup_key = assets.dedup_key AND s.scope_project_id = ?)",
            )
            .bind(project_id)
            .bind(&now)
            .bind(owner_user_id)
            .bind(project_id)
            .bind(project_id)
            .execute(self.pool())
            .await?
        };
        adopted += adopt.rows_affected() as i64;

        let parsed_scope = parse_project_scope(&project.scope_json);
        let mut texts = parsed_scope.targets;

        let vulnerability_rows = sqlx::query(
            "SELECT COALESCE(target, ''), COALESCE(targets_json, '') \
             FROM vulnerabilities \
             WHERE project_id = ? AND manually_archived = 0 \
             ORDER BY updated_at DESC LIMIT ?",
        )
        .bind(project_id)
        .bind(MAX_SYNC_VULNERABILITIES)
        .fetch_all(self.pool())
        .await?;
        for row in vulnerability_rows {
            let target = row.get::<String, _>(0);
            if !target.trim().is_empty() {
                texts.push(target);
            }
            let targets_json = row.get::<String, _>(1);
            if !targets_json.trim().is_empty()
                && targets_json.trim() != "[]"
                && let Ok(items) = serde_json::from_str::<Vec<Value>>(&targets_json)
            {
                let mut targets = Vec::new();
                for item in items {
                    if let Some(raw) = item
                        .get("raw")
                        .and_then(Value::as_str)
                        .or_else(|| item.get("host").and_then(Value::as_str))
                        && !raw.trim().is_empty()
                    {
                        targets.push(raw.trim().to_owned());
                    }
                }
                if !targets.is_empty() {
                    texts.push(targets.join("\n"));
                }
            }
        }

        let chain_rows = sqlx::query(
            "SELECT acn.node_name, COALESCE(acn.metadata, '') \
             FROM attack_chain_nodes acn \
             INNER JOIN conversations c ON c.id = acn.conversation_id \
             WHERE c.project_id = ? AND LOWER(acn.node_type) = 'target' \
             ORDER BY acn.created_at DESC LIMIT ?",
        )
        .bind(project_id)
        .bind(MAX_SYNC_CHAIN_NODES)
        .fetch_all(self.pool())
        .await?;
        for row in chain_rows {
            let name = row.get::<String, _>(0);
            if !name.trim().is_empty() {
                texts.push(name);
            }
            let metadata = row.get::<String, _>(1);
            if let Ok(Value::Object(object)) = serde_json::from_str::<Value>(&metadata) {
                let mut values = Vec::new();
                for key in ["target", "host", "url", "domain", "ip"] {
                    if let Some(value) = object.get(key).and_then(Value::as_str)
                        && !value.trim().is_empty()
                    {
                        values.push(value.trim().to_owned());
                    }
                }
                if !values.is_empty() {
                    texts.push(values.join("\n"));
                }
            }
        }

        let fact_rows = sqlx::query(
            "SELECT category, fact_key, summary, COALESCE(body, '') \
             FROM project_facts \
             WHERE project_id = ? AND confidence != 'deprecated' \
             ORDER BY pinned DESC, updated_at DESC LIMIT ?",
        )
        .bind(project_id)
        .bind(MAX_SYNC_FACTS)
        .fetch_all(self.pool())
        .await?;
        for row in fact_rows {
            let fact_key = row.get::<String, _>(1);
            if fact_key.to_ascii_lowercase().starts_with("artifact/") {
                continue;
            }
            let summary = row.get::<String, _>(2);
            let body = row.get::<String, _>(3);
            if !summary.trim().is_empty() {
                texts.push(summary);
            }
            if !body.trim().is_empty() {
                texts.push(body);
            }
        }

        let prompt_rows = sqlx::query(
            "SELECT m.content FROM messages m \
             INNER JOIN conversations c ON c.id = m.conversation_id \
             WHERE c.project_id = ? AND m.role = 'user' \
               AND NOT EXISTS (SELECT 1 FROM deep_assessment_sessions das \
                               WHERE das.conversation_id = c.id) \
             ORDER BY m.created_at DESC LIMIT ?",
        )
        .bind(project_id)
        .bind(MAX_SYNC_PROMPTS)
        .fetch_all(self.pool())
        .await?;
        texts.extend(
            prompt_rows
                .into_iter()
                .map(|row| row.get::<String, _>(0))
                .filter(|text| !text.trim().is_empty()),
        );

        let execution_rows = sqlx::query(
            "SELECT COALESCE(te.tool_name, ''), COALESCE(te.result, '') \
             FROM tool_executions te \
             INNER JOIN conversations c ON c.id = te.conversation_id \
             WHERE c.project_id = ? AND te.status = 'completed' \
               AND COALESCE(te.result, '') <> '' \
               AND NOT EXISTS (SELECT 1 FROM deep_assessment_sessions das \
                               WHERE das.conversation_id = c.id) \
             ORDER BY te.created_at DESC LIMIT ?",
        )
        .bind(project_id)
        .bind(MAX_SYNC_EXECUTIONS)
        .fetch_all(self.pool())
        .await?;
        for row in execution_rows {
            let tool_name = row.get::<String, _>(0);
            if skip_surface_ingest_tool(&tool_name) {
                continue;
            }
            let raw = row.get::<String, _>(1);
            let text = unwrap_stored_tool_execution_text(&raw);
            if !text.trim().is_empty() {
                texts.push(text);
            }
        }

        let guard = TargetScopeGuard::from_scope_json(&project.scope_json);
        let mut seen = HashSet::new();
        let mut assets = Vec::new();
        for text in texts {
            for target in crate::vulnerabilities::vulnerability_targets(&text) {
                let host = target
                    .get("host")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                if host.is_empty() {
                    continue;
                }
                if guard
                    .check_host(&host, ScopeCheckMode::ExcludeOnly)
                    .is_some()
                {
                    continue;
                }
                if guard.strict_enabled()
                    && guard
                        .check_host(&host, ScopeCheckMode::Full)
                        .is_some()
                {
                    continue;
                }
                let scheme = target
                    .get("scheme")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let port = target
                    .get("port")
                    .and_then(Value::as_str)
                    .and_then(|value| value.parse::<i64>().ok())
                    .unwrap_or(0);
                let key = format!("{host}|{port}|{scheme}");
                if !seen.insert(key) || assets.len() >= MAX_AUTOMATED_ASSETS {
                    continue;
                }
                let is_ip = target.get("kind").and_then(Value::as_str) == Some("ip")
                    || IpAddr::from_str(host.trim_matches(['[', ']'])).is_ok();
                let domain = target
                    .get("domain")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                assets.push(Asset {
                    project_id: project_id.to_owned(),
                    host: host.clone(),
                    ip: if is_ip { host } else { String::new() },
                    port,
                    domain: if is_ip { String::new() } else { domain },
                    protocol: scheme,
                    source: "project_sync".into(),
                    source_query: "project_precipitation".into(),
                    status: "active".into(),
                    ..Default::default()
                });
            }
        }
        if assets.is_empty() {
            return Ok(adopted);
        }
        let result = self
            .upsert_scoped_assets(
                owner_user_id,
                allow_global,
                Some(project_id),
                true,
                assets,
            )
            .await?;
        Ok(adopted + result.applied_ids.len() as i64)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list_assets(
        &self,
        user_id: &str,
        scope: &str,
        limit: i64,
        offset: i64,
        filter: &AssetFilter,
    ) -> Result<(Vec<Asset>, i64), DatabaseError> {
        let mut query = QueryBuilder::<Sqlite>::new(
            "SELECT a.*, COALESCE(p.name, '') AS project_name FROM assets a LEFT JOIN projects p ON p.id = a.project_id",
        );
        push_asset_where(&mut query, user_id, scope, filter);
        query.push(
            " ORDER BY \
             CASE WHEN ",
        );
        query.push_bind(filter.sort_by.clone());
        query.push(" = 'risk_score' AND ");
        query.push_bind(filter.sort_order.clone());
        query.push(" = 'asc' THEN a.risk_score END ASC, CASE WHEN ");
        query.push_bind(filter.sort_by.clone());
        query.push(" = 'risk_score' AND ");
        query.push_bind(filter.sort_order.clone());
        query.push(" != 'asc' THEN a.risk_score END DESC, CASE WHEN ");
        query.push_bind(filter.sort_by.clone());
        query.push(" = 'first_seen_at' AND ");
        query.push_bind(filter.sort_order.clone());
        query.push(" = 'asc' THEN a.first_seen_at END ASC, CASE WHEN ");
        query.push_bind(filter.sort_by.clone());
        query.push(" = 'first_seen_at' AND ");
        query.push_bind(filter.sort_order.clone());
        query.push(" != 'asc' THEN a.first_seen_at END DESC, CASE WHEN ");
        query.push_bind(filter.sort_by.clone());
        query.push(" = 'updated_at' AND ");
        query.push_bind(filter.sort_order.clone());
        query.push(" != 'asc' THEN a.updated_at END DESC, CASE WHEN ");
        query.push_bind(filter.sort_by.clone());
        query.push(" NOT IN ('risk_score','first_seen_at','updated_at') AND ");
        query.push_bind(filter.sort_order.clone());
        query.push(" != 'asc' THEN a.last_seen_at END DESC, a.created_at DESC LIMIT ");
        query.push_bind(limit);
        query.push(" OFFSET ");
        query.push_bind(offset);
        let rows = query.build().fetch_all(self.pool()).await?;

        let mut count = QueryBuilder::<Sqlite>::new("SELECT COUNT(*) FROM assets a");
        push_asset_where(&mut count, user_id, scope, filter);
        let total = count
            .build_query_scalar::<i64>()
            .fetch_one(self.pool())
            .await?;
        Ok((rows.into_iter().map(asset_from_row).collect(), total))
    }

    pub async fn get_asset(
        &self,
        id: &str,
        user_id: &str,
        scope: &str,
    ) -> Result<Option<Asset>, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT a.*, COALESCE(p.name, '') AS project_name
            FROM assets a
            LEFT JOIN projects p ON p.id = a.project_id
            WHERE a.id = ?
              AND (? = 'all'
                   OR COALESCE(a.owner_user_id, '') = ?
                   OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra
                              WHERE ra.user_id = ? AND ra.resource_type = 'asset'
                                AND ra.resource_id = a.id)
                   OR (COALESCE(a.project_id, '') != ''
                       AND (EXISTS (SELECT 1 FROM projects p2
                                    WHERE p2.id = a.project_id AND p2.owner_user_id = ?)
                            OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa
                                       WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                         AND pa.resource_id = a.project_id))))
            "#,
        )
        .bind(id)
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map(asset_from_row))
    }

    pub async fn upsert_assets(
        &self,
        owner_user_id: &str,
        assets: Vec<Asset>,
        source: &str,
        source_query: &str,
    ) -> Result<AssetImportResult, DatabaseError> {
        let mut assets = assets;
        for asset in &mut assets {
            if asset.source.trim().is_empty() {
                asset.source = source.trim().to_owned();
            }
            if asset.source_query.trim().is_empty() {
                asset.source_query = source_query.trim().to_owned();
            }
        }
        self.upsert_scoped_assets(owner_user_id, true, None, false, assets)
            .await
    }

    pub async fn upsert_scoped_assets(
        &self,
        owner_user_id: &str,
        allow_global: bool,
        project_boundary: Option<&str>,
        automated: bool,
        assets: Vec<Asset>,
    ) -> Result<AssetImportResult, DatabaseError> {
        if assets.is_empty() || assets.len() > 100_000 {
            return Err(DatabaseError::Invalid(
                "assets count must be between 1 and 100000".into(),
            ));
        }
        let mut transaction = self.pool().begin().await?;
        let mut result = AssetImportResult::default();
        let now = sqlite_time_now();
        for mut asset in assets {
            normalize_asset(&mut asset);
            if asset.host.is_empty() && asset.ip.is_empty() && asset.domain.is_empty() {
                result.skipped += 1;
                continue;
            }
            let boundary = project_boundary.unwrap_or_default().trim();
            if !boundary.is_empty() && asset.project_id.trim() != boundary {
                return Err(DatabaseError::Invalid(
                    "asset is outside the current project".into(),
                ));
            }
            if asset.source.is_empty() {
                asset.source = "manual".into();
            }
            if asset.source_query.is_empty() {
                asset.source_query.clear();
            }
            let dedup_key = asset_dedup_key(&asset);
            if dedup_key == "|0|" {
                result.skipped += 1;
                continue;
            }
            if automated {
                let suppressed = sqlx::query_scalar::<_, i64>(
                    "SELECT EXISTS(SELECT 1 FROM asset_suppressions WHERE dedup_key = ? AND scope_project_id = ?)",
                )
                .bind(&dedup_key)
                .bind(asset.project_id.trim())
                .fetch_one(&mut *transaction)
                .await?;
                if suppressed != 0 {
                    result.skipped += 1;
                    continue;
                }
            }
            let existing = sqlx::query(
                "SELECT id, COALESCE(owner_user_id, '') AS owner_user_id, COALESCE(project_id, '') AS project_id, COALESCE(manually_unbound, 0) AS manually_unbound FROM assets WHERE dedup_key = ?",
            )
            .bind(&dedup_key)
            .fetch_optional(&mut *transaction)
            .await?;
            let tags_json = json!(asset.tags).to_string();
            if let Some(existing) = existing {
                let id: String = existing.get("id");
                let existing_owner: String = existing.get("owner_user_id");
                let existing_project: String = existing.get("project_id");
                let manually_unbound = existing.get::<i64, _>("manually_unbound") != 0;
                if !allow_global && existing_owner.trim() != owner_user_id.trim() {
                    result.skipped += 1;
                    continue;
                }
                let target_project = asset.project_id.trim();
                if existing_project.trim() != target_project {
                    let can_adopt = existing_project.trim().is_empty()
                        && !target_project.is_empty()
                        && (!automated || !manually_unbound);
                    if !can_adopt {
                        result.skipped += 1;
                        result.project_conflicts += 1;
                        continue;
                    }
                }
                if !automated {
                    sqlx::query(
                        "DELETE FROM asset_suppressions WHERE dedup_key = ? AND scope_project_id IN (?, '')",
                    )
                    .bind(&dedup_key)
                    .bind(target_project)
                    .execute(&mut *transaction)
                    .await?;
                }
                let adopt_project =
                    existing_project.trim().is_empty() && !target_project.is_empty();
                if automated {
                    let has_enrichment = !asset.title.is_empty()
                        || !asset.server.is_empty()
                        || !asset.country.is_empty()
                        || !asset.province.is_empty()
                        || !asset.city.is_empty()
                        || !asset.tags.is_empty();
                    if adopt_project || has_enrichment {
                        sqlx::query(
                            r#"
                            UPDATE assets SET
                                project_id = CASE WHEN COALESCE(project_id, '') = '' AND ? <> '' THEN ? ELSE project_id END,
                                host = CASE WHEN COALESCE(host, '') = '' AND ? <> '' THEN ? ELSE host END,
                                ip = CASE WHEN COALESCE(ip, '') = '' AND ? <> '' THEN ? ELSE ip END,
                                domain = CASE WHEN COALESCE(domain, '') = '' AND ? <> '' THEN ? ELSE domain END,
                                protocol = CASE WHEN COALESCE(protocol, '') = '' AND ? <> '' THEN ? ELSE protocol END,
                                title = CASE WHEN COALESCE(title, '') = '' AND ? <> '' THEN ? ELSE title END,
                                server = CASE WHEN COALESCE(server, '') = '' AND ? <> '' THEN ? ELSE server END,
                                country = CASE WHEN COALESCE(country, '') = '' AND ? <> '' THEN ? ELSE country END,
                                province = CASE WHEN COALESCE(province, '') = '' AND ? <> '' THEN ? ELSE province END,
                                city = CASE WHEN COALESCE(city, '') = '' AND ? <> '' THEN ? ELSE city END,
                                tags_json = CASE WHEN (COALESCE(tags_json, '') = '' OR tags_json = '[]') AND ? <> '[]' THEN ? ELSE tags_json END
                            WHERE id = ?
                            "#,
                        )
                        .bind(target_project)
                        .bind(target_project)
                        .bind(&asset.host)
                        .bind(&asset.host)
                        .bind(&asset.ip)
                        .bind(&asset.ip)
                        .bind(&asset.domain)
                        .bind(&asset.domain)
                        .bind(&asset.protocol)
                        .bind(&asset.protocol)
                        .bind(&asset.title)
                        .bind(&asset.title)
                        .bind(&asset.server)
                        .bind(&asset.server)
                        .bind(&asset.country)
                        .bind(&asset.country)
                        .bind(&asset.province)
                        .bind(&asset.province)
                        .bind(&asset.city)
                        .bind(&asset.city)
                        .bind(&tags_json)
                        .bind(&tags_json)
                        .bind(&id)
                        .execute(&mut *transaction)
                        .await?;
                    }
                    if adopt_project {
                        result.updated += 1;
                    }
                    if !owner_user_id.trim().is_empty()
                        && (existing_owner.trim().is_empty()
                            || existing_owner.trim() == owner_user_id.trim())
                    {
                        sqlx::query(
                            "INSERT OR IGNORE INTO rbac_resource_assignments (id, user_id, resource_type, resource_id, created_at) SELECT ?, id, 'asset', ?, ? FROM rbac_users WHERE id = ?",
                        )
                        .bind(Uuid::new_v4().to_string())
                        .bind(&id)
                        .bind(&now)
                        .bind(owner_user_id)
                        .execute(&mut *transaction)
                        .await?;
                    }
                    result.applied_ids.push(id);
                    continue;
                }
                sqlx::query(
                    r#"
                    UPDATE assets
                    SET project_id = CASE WHEN COALESCE(project_id, '') = '' AND ? <> '' THEN ? ELSE project_id END,
                        manually_unbound = CASE WHEN ? <> '' THEN 0 ELSE manually_unbound END,
                        host = CASE WHEN ? != '' THEN ? ELSE host END,
                        ip = CASE WHEN ? != '' THEN ? ELSE ip END,
                        port = CASE WHEN ? > 0 THEN ? ELSE port END,
                        domain = CASE WHEN ? != '' THEN ? ELSE domain END,
                        protocol = CASE WHEN ? != '' THEN ? ELSE protocol END,
                        title = CASE WHEN ? != '' THEN ? ELSE title END,
                        server = CASE WHEN ? != '' THEN ? ELSE server END,
                        country = CASE WHEN ? != '' THEN ? ELSE country END,
                        province = CASE WHEN ? != '' THEN ? ELSE province END,
                        city = CASE WHEN ? != '' THEN ? ELSE city END,
                        responsible_person = CASE WHEN ? != '' THEN ? ELSE responsible_person END,
                        department = CASE WHEN ? != '' THEN ? ELSE department END,
                        business_system = CASE WHEN ? != '' THEN ? ELSE business_system END,
                        environment = CASE WHEN ? != '' THEN ? ELSE environment END,
                        criticality = CASE WHEN ? != '' THEN ? ELSE criticality END,
                        source = CASE WHEN ? != '' THEN ? ELSE source END,
                        source_query = CASE WHEN ? != '' THEN ? ELSE source_query END,
                        status = CASE WHEN ? != '' THEN ? ELSE status END,
                        tags_json = CASE WHEN ? != '[]' THEN ? ELSE tags_json END,
                        last_seen_at = ?, updated_at = ?
                    WHERE id = ?
                    "#,
                )
                .bind(target_project)
                .bind(target_project)
                .bind(target_project)
                .bind(&asset.host)
                .bind(&asset.host)
                .bind(&asset.ip)
                .bind(&asset.ip)
                .bind(asset.port)
                .bind(asset.port)
                .bind(&asset.domain)
                .bind(&asset.domain)
                .bind(&asset.protocol)
                .bind(&asset.protocol)
                .bind(&asset.title)
                .bind(&asset.title)
                .bind(&asset.server)
                .bind(&asset.server)
                .bind(&asset.country)
                .bind(&asset.country)
                .bind(&asset.province)
                .bind(&asset.province)
                .bind(&asset.city)
                .bind(&asset.city)
                .bind(&asset.responsible_person)
                .bind(&asset.responsible_person)
                .bind(&asset.department)
                .bind(&asset.department)
                .bind(&asset.business_system)
                .bind(&asset.business_system)
                .bind(&asset.environment)
                .bind(&asset.environment)
                .bind(&asset.criticality)
                .bind(&asset.criticality)
                .bind(&asset.source)
                .bind(&asset.source)
                .bind(&asset.source_query)
                .bind(&asset.source_query)
                .bind(&asset.status)
                .bind(&asset.status)
                .bind(&tags_json)
                .bind(&tags_json)
                .bind(&now)
                .bind(&now)
                .bind(&id)
                .execute(&mut *transaction)
                .await?;
                if !owner_user_id.trim().is_empty()
                    && (existing_owner.trim().is_empty()
                        || existing_owner.trim() == owner_user_id.trim())
                {
                    sqlx::query(
                        "INSERT OR IGNORE INTO rbac_resource_assignments (id, user_id, resource_type, resource_id, created_at) SELECT ?, id, 'asset', ?, ? FROM rbac_users WHERE id = ?",
                    )
                    .bind(Uuid::new_v4().to_string())
                    .bind(&id)
                    .bind(&now)
                    .bind(owner_user_id)
                    .execute(&mut *transaction)
                    .await?;
                }
                result.updated += 1;
                result.applied_ids.push(id);
                continue;
            }
            if !automated {
                sqlx::query(
                    "DELETE FROM asset_suppressions WHERE dedup_key = ? AND scope_project_id IN (?, '')",
                )
                .bind(&dedup_key)
                .bind(asset.project_id.trim())
                .execute(&mut *transaction)
                .await?;
            }
            let id = Uuid::new_v4().to_string();
            sqlx::query(
                r#"
                INSERT INTO assets
                    (id, dedup_key, project_id, host, ip, port, domain, protocol,
                     title, server, country, province, city, responsible_person,
                     department, business_system, environment, criticality, source,
                     source_query, status, tags_json, first_seen_at, last_seen_at,
                     created_at, updated_at, owner_user_id)
                VALUES (?, ?, NULLIF(?, ''), ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                        ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&id)
            .bind(&dedup_key)
            .bind(&asset.project_id)
            .bind(&asset.host)
            .bind(&asset.ip)
            .bind(asset.port)
            .bind(&asset.domain)
            .bind(&asset.protocol)
            .bind(&asset.title)
            .bind(&asset.server)
            .bind(&asset.country)
            .bind(&asset.province)
            .bind(&asset.city)
            .bind(&asset.responsible_person)
            .bind(&asset.department)
            .bind(&asset.business_system)
            .bind(&asset.environment)
            .bind(&asset.criticality)
            .bind(&asset.source)
            .bind(&asset.source_query)
            .bind(&asset.status)
            .bind(&tags_json)
            .bind(&now)
            .bind(&now)
            .bind(&now)
            .bind(&now)
            .bind(owner_user_id)
            .execute(&mut *transaction)
            .await?;
            if !owner_user_id.trim().is_empty() {
                sqlx::query(
                    "INSERT OR IGNORE INTO rbac_resource_assignments (id, user_id, resource_type, resource_id, created_at) SELECT ?, id, 'asset', ?, ? FROM rbac_users WHERE id = ?",
                )
                .bind(Uuid::new_v4().to_string())
                .bind(&id)
                .bind(&now)
                .bind(owner_user_id)
                .execute(&mut *transaction)
                .await?;
            }
            result.created += 1;
            result.applied_ids.push(id);
        }
        transaction.commit().await?;
        Ok(result)
    }

    pub async fn update_asset(
        &self,
        id: &str,
        mut asset: Asset,
        user_id: &str,
        scope: &str,
    ) -> Result<Option<Asset>, DatabaseError> {
        if self.get_asset(id, user_id, scope).await?.is_none() {
            return Ok(None);
        }
        normalize_asset(&mut asset);
        let now = sqlite_time_now();
        sqlx::query(
            r#"
            UPDATE assets
            SET project_id = NULLIF(?, ''), host = ?, ip = ?, port = ?, domain = ?,
                protocol = ?, title = ?, server = ?, country = ?, province = ?, city = ?,
                responsible_person = ?, department = ?, business_system = ?,
                environment = ?, criticality = ?, source = ?, source_query = ?,
                status = ?, tags_json = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&asset.project_id)
        .bind(&asset.host)
        .bind(&asset.ip)
        .bind(asset.port)
        .bind(&asset.domain)
        .bind(&asset.protocol)
        .bind(&asset.title)
        .bind(&asset.server)
        .bind(&asset.country)
        .bind(&asset.province)
        .bind(&asset.city)
        .bind(&asset.responsible_person)
        .bind(&asset.department)
        .bind(&asset.business_system)
        .bind(&asset.environment)
        .bind(&asset.criticality)
        .bind(&asset.source)
        .bind(&asset.source_query)
        .bind(&asset.status)
        .bind(json!(asset.tags).to_string())
        .bind(now)
        .bind(id)
        .execute(self.pool())
        .await?;
        self.get_asset(id, user_id, scope).await
    }

    pub async fn bulk_update_assets(
        &self,
        ids: &[String],
        patch: &AssetBulkPatch,
        user_id: &str,
        scope: &str,
    ) -> Result<i64, DatabaseError> {
        let mut updated = 0;
        let now = sqlite_time_now();
        for id in ids {
            let Some(mut asset) = self.get_asset(id, user_id, scope).await? else {
                continue;
            };
            if let Some(value) = &patch.status {
                asset.status = value.trim().to_ascii_lowercase();
            }
            if let Some(value) = &patch.responsible_person {
                asset.responsible_person = value.trim().to_owned();
            }
            if let Some(value) = &patch.department {
                asset.department = value.trim().to_owned();
            }
            if let Some(value) = &patch.business_system {
                asset.business_system = value.trim().to_owned();
            }
            if let Some(value) = &patch.environment {
                asset.environment = value.trim().to_ascii_lowercase();
            }
            if let Some(value) = &patch.criticality {
                asset.criticality = value.trim().to_ascii_lowercase();
            }
            asset
                .tags
                .retain(|tag| !patch.remove_tags.iter().any(|removed| removed == tag));
            for tag in &patch.add_tags {
                if !tag.trim().is_empty() && !asset.tags.iter().any(|item| item == tag) {
                    asset.tags.push(tag.trim().to_owned());
                }
            }
            sqlx::query(
                r#"
                UPDATE assets
                SET status = ?, responsible_person = ?, department = ?,
                    business_system = ?, environment = ?, criticality = ?,
                    tags_json = ?, updated_at = ?
                WHERE id = ?
                "#,
            )
            .bind(&asset.status)
            .bind(&asset.responsible_person)
            .bind(&asset.department)
            .bind(&asset.business_system)
            .bind(&asset.environment)
            .bind(&asset.criticality)
            .bind(json!(asset.tags).to_string())
            .bind(&now)
            .bind(id)
            .execute(self.pool())
            .await?;
            updated += 1;
        }
        Ok(updated)
    }

    pub async fn delete_assets(
        &self,
        ids: &[String],
        user_id: &str,
        scope: &str,
    ) -> Result<i64, DatabaseError> {
        let mut deleted = 0;
        let now = sqlite_time_now();
        for id in ids {
            if self.get_asset(id, user_id, scope).await?.is_none() {
                continue;
            }
            let binding = sqlx::query(
                "SELECT COALESCE(project_id, ''), COALESCE(dedup_key, '') FROM assets WHERE id = ?",
            )
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
            let mut transaction = self.pool().begin().await?;
            if let Some(binding) = binding {
                let project_id = binding.get::<String, _>(0);
                let dedup_key = binding.get::<String, _>(1);
                if !dedup_key.is_empty() {
                    sqlx::query(
                        "INSERT INTO asset_suppressions (scope_project_id, dedup_key, reason, updated_at) \
                         VALUES (?, ?, 'deleted', ?) \
                         ON CONFLICT(scope_project_id, dedup_key) DO UPDATE SET \
                             reason = excluded.reason, updated_at = excluded.updated_at",
                    )
                    .bind(&project_id)
                    .bind(&dedup_key)
                    .bind(&now)
                    .execute(&mut *transaction)
                    .await?;
                }
            }
                sqlx::query("DELETE FROM assets WHERE id = ?")
                    .bind(id)
                    .execute(&mut *transaction)
                    .await?;
            transaction.commit().await?;
            deleted += 1;
        }
        Ok(deleted)
    }

    pub async fn asset_id_by_dedup_key(
        &self,
        dedup_key: &str,
    ) -> Result<Option<String>, DatabaseError> {
        Ok(
            sqlx::query_scalar::<_, String>("SELECT id FROM assets WHERE dedup_key = ?")
                .bind(dedup_key)
                .fetch_optional(self.pool())
                .await?,
        )
    }

    pub async fn complete_asset_scan(
        &self,
        id: &str,
        conversation_id: &str,
        user_id: &str,
        scope: &str,
    ) -> Result<bool, DatabaseError> {
        if self.get_asset(id, user_id, scope).await?.is_none() {
            return Ok(false);
        }
        let now = sqlite_time_now();
        let result = sqlx::query(
            "UPDATE assets SET last_scan_at = ?, last_scan_conversation_id = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&now)
        .bind(conversation_id)
        .bind(&now)
        .bind(id)
        .execute(self.pool())
        .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn set_assets_project(
        &self,
        ids: &[String],
        project_id: &str,
        user_id: &str,
        scope: &str,
    ) -> Result<i64, DatabaseError> {
        let mut updated = 0;
        let now = sqlite_time_now();
        let target = project_id.trim();
        for id in ids {
            if self.get_asset(id, user_id, scope).await?.is_none() {
                continue;
            }
            let binding = sqlx::query(
                "SELECT COALESCE(project_id, ''), COALESCE(dedup_key, '') FROM assets WHERE id = ?",
            )
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
            let mut transaction = self.pool().begin().await?;
            if let Some(binding) = binding {
                let old_project = binding.get::<String, _>(0);
                let dedup_key = binding.get::<String, _>(1);
                if !old_project.trim().is_empty()
                    && old_project.trim() != target
                    && !dedup_key.is_empty()
                {
                    let reason = if target.is_empty() {
                        "unbound"
                    } else {
                        "reassigned"
                    };
                    sqlx::query(
                        "INSERT INTO asset_suppressions (scope_project_id, dedup_key, reason, updated_at) \
                         VALUES (?, ?, ?, ?) \
                         ON CONFLICT(scope_project_id, dedup_key) DO UPDATE SET \
                             reason = excluded.reason, updated_at = excluded.updated_at",
                    )
                    .bind(old_project.trim())
                    .bind(&dedup_key)
                    .bind(reason)
                    .bind(&now)
                    .execute(&mut *transaction)
                    .await?;
                }
                if !target.is_empty() && !dedup_key.is_empty() {
                    sqlx::query(
                        "DELETE FROM asset_suppressions \
                         WHERE scope_project_id = ? AND dedup_key = ?",
                    )
                    .bind(target)
                    .bind(&dedup_key)
                    .execute(&mut *transaction)
                    .await?;
                }
            }
                sqlx::query(
                    "UPDATE assets SET project_id = NULLIF(?, ''), manually_unbound = ?, updated_at = ? WHERE id = ?",
                )
                .bind(target)
                .bind(i64::from(target.is_empty()))
                .bind(&now)
                .bind(id)
                .execute(&mut *transaction)
                .await?;
            transaction.commit().await?;
            updated += 1;
        }
        Ok(updated)
    }

    pub async fn asset_stats(
        &self,
        user_id: &str,
        scope: &str,
        days: i64,
    ) -> Result<Value, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT COUNT(*) AS total,
                   COUNT(DISTINCT NULLIF(a.ip, '')) AS ips,
                   COUNT(DISTINCT NULLIF(a.domain, '')) AS domains,
                   COUNT(DISTINCT CASE WHEN a.port > 0 THEN CAST(a.port AS TEXT) END) AS ports,
                   COALESCE(SUM(CASE WHEN datetime(a.last_seen_at) >= datetime('now','-7 days')
                                     THEN 1 ELSE 0 END), 0) AS recent,
                   COALESCE(SUM(CASE WHEN a.last_scan_at IS NOT NULL THEN 1 ELSE 0 END), 0) AS scanned,
                   COALESCE(SUM(CASE WHEN a.last_scan_at IS NULL THEN 1 ELSE 0 END), 0) AS never_scanned,
                   COALESCE(SUM(CASE WHEN a.status = 'active' THEN 1 ELSE 0 END), 0) AS active
            FROM assets a
            WHERE (? = 'all'
                   OR COALESCE(a.owner_user_id, '') = ?
                   OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra
                              WHERE ra.user_id = ? AND ra.resource_type = 'asset'
                                AND ra.resource_id = a.id)
                   OR (COALESCE(a.project_id, '') != ''
                       AND (EXISTS (SELECT 1 FROM projects p
                                    WHERE p.id = a.project_id AND p.owner_user_id = ?)
                            OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa
                                       WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                         AND pa.resource_id = a.project_id))))
            "#,
        )
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .fetch_one(self.pool())
        .await?;
        let rows = sqlx::query(
            r#"
            SELECT CASE WHEN protocol = '' THEN 'unknown' ELSE protocol END AS name,
                   COUNT(*) AS count
            FROM assets a
            WHERE (? = 'all'
                   OR COALESCE(a.owner_user_id, '') = ?
                   OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra
                              WHERE ra.user_id = ? AND ra.resource_type = 'asset'
                                AND ra.resource_id = a.id)
                   OR (COALESCE(a.project_id, '') != ''
                       AND (EXISTS (SELECT 1 FROM projects p
                                    WHERE p.id = a.project_id AND p.owner_user_id = ?)
                            OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa
                                       WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                         AND pa.resource_id = a.project_id))))
            GROUP BY name ORDER BY count DESC LIMIT 8
            "#,
        )
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .fetch_all(self.pool())
        .await?;
        let protocols = rows
            .into_iter()
            .map(|row| {
                json!({
                    "name": row.get::<String, _>("name"),
                    "count": row.get::<i64, _>("count"),
                })
            })
            .collect::<Vec<_>>();
        let total: i64 = row.get("total");
        let scanned: i64 = row.get("scanned");
        Ok(json!({
            "total": total,
            "ips": row.get::<i64, _>("ips"),
            "domains": row.get::<i64, _>("domains"),
            "ports": row.get::<i64, _>("ports"),
            "recent": row.get::<i64, _>("recent"),
            "protocols": protocols,
            "period_days": days,
            "coverage": {
                "scanned": scanned,
                "never_scanned": row.get::<i64, _>("never_scanned"),
                "active": row.get::<i64, _>("active"),
                "rate": if total == 0 { 0 } else { scanned * 100 / total },
            },
        }))
    }
}

pub(crate) fn normalize_asset(asset: &mut Asset) {
    asset.host = asset.host.trim().to_owned();
    asset.ip = asset.ip.trim().to_ascii_lowercase();
    asset.domain = asset
        .domain
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    asset.protocol = asset.protocol.trim().to_ascii_lowercase();
    asset.status = asset.status.trim().to_ascii_lowercase();
    if asset.status.is_empty() {
        asset.status = "active".into();
    }
    asset.source = asset.source.trim().to_owned();
    if asset.source.is_empty() {
        asset.source = "manual".into();
    }
    asset.environment = asset.environment.trim().to_ascii_lowercase();
    asset.criticality = asset.criticality.trim().to_ascii_lowercase();
    if let Some((scheme, host)) = asset.host.split_once("://") {
        if asset.protocol.is_empty() {
            asset.protocol = scheme.to_ascii_lowercase();
        }
        let authority = host.split('/').next().unwrap_or(host);
        let hostname = authority
            .rsplit_once('@')
            .map(|(_, value)| value)
            .unwrap_or(authority);
        let (name, port) = hostname
            .rsplit_once(':')
            .filter(|(_, raw)| raw.chars().all(|value| value.is_ascii_digit()))
            .map(|(name, raw)| (name, raw.parse::<i64>().ok()))
            .unwrap_or((hostname, None));
        if let Some(port) = port
            && asset.port == 0
        {
            asset.port = port;
        }
        if asset.ip.is_empty()
            && name
                .chars()
                .all(|value| value.is_ascii_digit() || value == '.')
        {
            asset.ip = name.to_owned();
        }
        if asset.domain.is_empty()
            && !name
                .chars()
                .all(|value| value.is_ascii_digit() || value == '.')
        {
            asset.domain = name.to_ascii_lowercase();
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    asset.tags = asset
        .tags
        .drain(..)
        .filter_map(|tag| {
            let tag = tag.trim().to_owned();
            (!tag.is_empty() && seen.insert(tag.clone())).then_some(tag)
        })
        .collect();
    asset.tags.truncate(30);
}

pub(crate) fn asset_dedup_key(asset: &Asset) -> String {
    let target = if !asset.domain.is_empty() {
        &asset.domain
    } else if !asset.ip.is_empty() {
        &asset.ip
    } else {
        &asset.host
    };
    let raw = format!(
        "{}|{}|{}",
        target.to_ascii_lowercase(),
        asset.port,
        asset.protocol.to_ascii_lowercase()
    );
    let digest = Sha256::digest(raw.as_bytes());
    hex::encode(digest)
}

fn asset_from_row(row: sqlx::sqlite::SqliteRow) -> Asset {
    let tags_raw = row.get::<String, _>("tags_json");
    Asset {
        id: row.get("id"),
        project_id: row
            .get::<Option<String>, _>("project_id")
            .unwrap_or_default(),
        project_name: row.get("project_name"),
        host: row.get("host"),
        ip: row.get("ip"),
        port: row.get("port"),
        domain: row.get("domain"),
        protocol: row.get("protocol"),
        title: row.get("title"),
        server: row.get("server"),
        country: row.get("country"),
        province: row.get("province"),
        city: row.get("city"),
        responsible_person: row.get("responsible_person"),
        department: row.get("department"),
        business_system: row.get("business_system"),
        environment: row.get("environment"),
        criticality: row.get("criticality"),
        source: row.get("source"),
        source_query: row.get("source_query"),
        status: row.get("status"),
        tags: serde_json::from_str(&tags_raw).unwrap_or_default(),
        first_seen_at: row.get("first_seen_at"),
        last_seen_at: row.get("last_seen_at"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
        last_scan_at: row.get::<Option<String>, _>("last_scan_at"),
        last_scan_conversation_id: row.get("last_scan_conversation_id"),
        last_scan_queue_id: row.get("last_scan_queue_id"),
        last_scan_task_id: row.get("last_scan_task_id"),
        vulnerability_count: row.get("vulnerability_count"),
        risk_level: row.get("risk_level"),
    }
}
