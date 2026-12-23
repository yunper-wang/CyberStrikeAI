use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, State};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;

use crate::db::{DatabaseError, sqlite_time_now};
use crate::server::{ApiError, AppState, Authenticated};

#[derive(Debug, Clone)]
struct ChainNode {
    id: String,
    node_type: String,
    label: String,
    tool_execution_id: Option<String>,
    metadata: Value,
    risk_score: i64,
    created_at: String,
}

#[derive(Debug, Clone)]
struct ChainEdge {
    id: String,
    source: String,
    target: String,
    edge_type: String,
    weight: i64,
}

fn short_hash(value: &str) -> String {
    hex::encode(&Sha256::digest(value.as_bytes())[..8])
}

async fn ensure_access(
    state: &AppState,
    authenticated: &Authenticated,
    conversation_id: &str,
    permission: &str,
) -> Result<(), ApiError> {
    if !authenticated.0.has_permission(permission) {
        return Err(ApiError::Forbidden(format!(
            "missing permission: {permission}"
        )));
    }
    if state
        .db
        .get_conversation(conversation_id, false)
        .await?
        .is_none()
    {
        return Err(ApiError::NotFound("conversation not found".into()));
    }
    if !state
        .db
        .user_can_access(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            "conversation",
            conversation_id,
        )
        .await?
    {
        return Err(ApiError::Forbidden("conversation access denied".into()));
    }
    Ok(())
}

async fn load_cached(state: &AppState, conversation_id: &str) -> Result<Option<Value>, ApiError> {
    let node_rows = sqlx::query(
        r#"
        SELECT id, node_type, node_name, tool_execution_id, metadata, risk_score
        FROM attack_chain_nodes
        WHERE conversation_id = ?
        ORDER BY created_at ASC, rowid ASC
        "#,
    )
    .bind(conversation_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    if node_rows.is_empty() {
        return Ok(None);
    }
    let edge_rows = sqlx::query(
        r#"
        SELECT id, source_node_id, target_node_id, edge_type, weight
        FROM attack_chain_edges
        WHERE conversation_id = ?
        ORDER BY created_at ASC, rowid ASC
        "#,
    )
    .bind(conversation_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let nodes = node_rows
        .iter()
        .map(|row| {
            let metadata: String = row.get("metadata");
            let metadata = redact_value(&serde_json::from_str(&metadata).unwrap_or_else(|_| json!({})));
            let tool_execution_id: Option<String> = row.get("tool_execution_id");
            let mut value = json!({
                "id": row.get::<String, _>("id"),
                "type": row.get::<String, _>("node_type"),
                "label": row.get::<String, _>("node_name"),
                "metadata": metadata,
                "risk_score": row.get::<i64, _>("risk_score"),
            });
            if let Some(execution_id) = tool_execution_id.filter(|value| !value.is_empty()) {
                value["tool_execution_id"] = json!(execution_id);
            }
            value
        })
        .collect::<Vec<_>>();
    let edges = edge_rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "source": row.get::<String, _>("source_node_id"),
                "target": row.get::<String, _>("target_node_id"),
                "type": row.get::<String, _>("edge_type"),
                "weight": row.get::<i64, _>("weight"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Some(json!({
        "nodes": nodes,
        "edges": edges,
        "context_summaries": [],
    })))
}

/// BE-030: 工具参数脱敏后入缓存（敏感键名 + Bearer/密码形态）。
fn redact_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, child)| {
                    let lower = key.to_ascii_lowercase();
                    let sensitive = [
                        "password", "passwd", "secret", "token", "api_key", "apikey",
                        "authorization", "cookie", "credential", "private_key",
                    ]
                    .iter()
                    .any(|needle| lower.contains(needle));
                    (
                        key.clone(),
                        if sensitive {
                            json!("[redacted]")
                        } else {
                            redact_value(child)
                        },
                    )
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(redact_value).collect()),
        Value::String(text) => json!(redact_text(text)),
        other => other.clone(),
    }
}

fn redact_text(text: &str) -> String {
    let mut out = text.to_owned();
    for marker in ["Bearer ", "bearer "] {
        let mut cursor = 0;
        while let Some(relative) = out[cursor..].find(marker) {
            let index = cursor + relative;
            let start = index + marker.len();
            let end = out[start..]
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ','))
                .map(|offset| start + offset)
                .unwrap_or(out.len());
            out.replace_range(start..end, "[redacted]");
            cursor = start + "[redacted]".len();
        }
    }
    out
}

/// BE-030: 源数据指纹（计数 + 最新时间），变化则缓存失效重建。
async fn source_fingerprint(state: &AppState, conversation_id: &str) -> Result<String, ApiError> {
    let row = sqlx::query(
        r#"
        SELECT
          (SELECT COUNT(*) FROM tool_executions WHERE conversation_id = ?) AS tools,
          (SELECT COALESCE(MAX(start_time), '') FROM tool_executions WHERE conversation_id = ?) AS tools_max,
          (SELECT COUNT(*) FROM vulnerabilities WHERE conversation_id = ?) AS vulns,
          (SELECT COALESCE(MAX(created_at), '') FROM vulnerabilities WHERE conversation_id = ?) AS vulns_max,
          (SELECT COUNT(*) FROM attack_chain_nodes WHERE conversation_id = ? AND node_type = 'tool') AS cached_tools,
          (SELECT COUNT(*) FROM attack_chain_nodes WHERE conversation_id = ? AND node_type = 'vulnerability') AS cached_vulns,
          (SELECT COALESCE(MAX(created_at), '') FROM attack_chain_nodes WHERE conversation_id = ?) AS cached_max
        "#,
    )
    .bind(conversation_id)
    .bind(conversation_id)
    .bind(conversation_id)
    .bind(conversation_id)
    .bind(conversation_id)
    .bind(conversation_id)
    .bind(conversation_id)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let tools: i64 = row.get("tools");
    let vulns: i64 = row.get("vulns");
    let cached_tools: i64 = row.get("cached_tools");
    let cached_vulns: i64 = row.get("cached_vulns");
    let source_max = std::cmp::max(
        row.get::<String, _>("tools_max"),
        row.get::<String, _>("vulns_max"),
    );
    let cached_max: String = row.get("cached_max");
    if tools == cached_tools && vulns == cached_vulns && source_max <= cached_max {
        Ok("fresh".into())
    } else {
        Ok("stale".into())
    }
}

fn severity_risk(severity: &str) -> i64 {
    match severity.trim().to_ascii_lowercase().as_str() {
        "critical" => 90,
        "high" => 75,
        "medium" => 50,
        "low" => 25,
        _ => 10,
    }
}

fn add_edge(edges: &mut Vec<ChainEdge>, source: &str, target: &str, edge_type: &str, weight: i64) {
    if source == target {
        return;
    }
    let id = format!(
        "edge:{}",
        short_hash(&format!("{source}\0{target}\0{edge_type}"))
    );
    if edges.iter().any(|edge| edge.id == id) {
        return;
    }
    edges.push(ChainEdge {
        id,
        source: source.to_owned(),
        target: target.to_owned(),
        edge_type: edge_type.to_owned(),
        weight,
    });
}

fn extract_target(arguments: &Value) -> Option<String> {
    for key in ["target", "url", "host", "domain"] {
        if let Some(value) = arguments.get(key).and_then(Value::as_str)
            && !value.trim().is_empty()
        {
            return Some(value.trim().to_owned());
        }
    }
    None
}

fn target_node(
    nodes: &mut Vec<ChainNode>,
    targets: &mut BTreeMap<String, String>,
    conversation_id: &str,
    target: &str,
    now: &str,
) -> String {
    targets
        .entry(target.to_owned())
        .or_insert_with(|| {
            let id = format!(
                "target:{}",
                short_hash(&format!("{conversation_id}\0{target}"))
            );
            nodes.push(ChainNode {
                id: id.clone(),
                node_type: "target".into(),
                label: target.to_owned(),
                tool_execution_id: None,
                metadata: json!({ "target": target }),
                risk_score: 35,
                created_at: now.to_owned(),
            });
            id
        })
        .clone()
}

async fn build_chain(state: &AppState, conversation_id: &str) -> Result<Value, ApiError> {
    let tool_rows = sqlx::query(
        r#"
        SELECT id, tool_name, arguments, status, result, error, start_time
        FROM tool_executions
        WHERE conversation_id = ?
        ORDER BY start_time ASC, rowid ASC
        "#,
    )
    .bind(conversation_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let vulnerability_rows = sqlx::query(
        r#"
        SELECT id, title, severity, status, target, created_at
        FROM vulnerabilities
        WHERE conversation_id = ?
        ORDER BY created_at ASC, rowid ASC
        "#,
    )
    .bind(conversation_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;

    let now = sqlite_time_now();
    let mut nodes = Vec::<ChainNode>::new();
    let mut edges = Vec::<ChainEdge>::new();
    let mut target_nodes = BTreeMap::<String, String>::new();
    let mut previous_tool: Option<String> = None;
    let mut last_completed_tool: Option<String> = None;

    for row in &tool_rows {
        let execution_id: String = row.get("id");
        let tool_name: String = row.get("tool_name");
        let arguments_raw: String = row.get("arguments");
        let arguments = serde_json::from_str::<Value>(&arguments_raw)
            .unwrap_or_else(|_| json!({ "raw": arguments_raw }));
        let status: String = row.get("status");
        let result: Option<String> = row.get("result");
        let error: Option<String> = row.get("error");
        let node_id = format!("tool:{execution_id}");
        let risk_score = if status == "failed" { 60 } else { 20 };
        nodes.push(ChainNode {
            id: node_id.clone(),
            node_type: "tool".into(),
            label: tool_name.clone(),
            tool_execution_id: Some(execution_id.clone()),
            metadata: json!({
                "tool_name": tool_name,
                "status": status,
                "arguments": redact_value(&arguments),
                "result_preview": redact_text(&result.unwrap_or_default().chars().take(500).collect::<String>()),
                "error": redact_text(&error.unwrap_or_default()),
            }),
            risk_score,
            created_at: row.get("start_time"),
        });
        if let Some(previous) = &previous_tool {
            add_edge(&mut edges, previous, &node_id, "leads_to", 1);
        }
        previous_tool = Some(node_id.clone());
        if status == "completed" || status == "success" {
            last_completed_tool = Some(node_id.clone());
        }
        if let Some(target) = extract_target(&arguments) {
            let target_id = target_node(
                &mut nodes,
                &mut target_nodes,
                conversation_id,
                &target,
                &now,
            );
            add_edge(&mut edges, &node_id, &target_id, "depends_on", 1);
        }
    }

    for row in &vulnerability_rows {
        let vulnerability_id: String = row.get("id");
        let title: String = row.get("title");
        let severity: String = row.get("severity");
        let status: String = row.get("status");
        let target: String = row.get("target");
        let node_id = format!("vuln:{vulnerability_id}");
        nodes.push(ChainNode {
            id: node_id.clone(),
            node_type: "vulnerability".into(),
            label: title,
            tool_execution_id: None,
            metadata: json!({
                "vulnerability_id": vulnerability_id,
                "severity": severity,
                "status": status,
                "target": target,
            }),
            risk_score: severity_risk(&severity),
            created_at: row.get("created_at"),
        });
        if let Some(tool_node) = &last_completed_tool {
            add_edge(&mut edges, tool_node, &node_id, "exploits", 2);
        }
        if !target.trim().is_empty() {
            let target_id = target_node(
                &mut nodes,
                &mut target_nodes,
                conversation_id,
                &target,
                &now,
            );
            add_edge(&mut edges, &node_id, &target_id, "leads_to", 1);
        }
    }

    let mut transaction = state.db.pool().begin().await.map_err(DatabaseError::from)?;
    sqlx::query("DELETE FROM attack_chain_edges WHERE conversation_id = ?")
        .bind(conversation_id)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
    sqlx::query("DELETE FROM attack_chain_nodes WHERE conversation_id = ?")
        .bind(conversation_id)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
    for node in &nodes {
        sqlx::query(
            r#"
            INSERT INTO attack_chain_nodes
                (id, conversation_id, node_type, node_name, tool_execution_id,
                 metadata, risk_score, created_at)
            VALUES (?, ?, ?, ?, NULLIF(?, ''), ?, ?, ?)
            "#,
        )
        .bind(&node.id)
        .bind(conversation_id)
        .bind(&node.node_type)
        .bind(&node.label)
        .bind(node.tool_execution_id.as_deref().unwrap_or_default())
        .bind(node.metadata.to_string())
        .bind(node.risk_score)
        .bind(&node.created_at)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
    }
    for edge in &edges {
        sqlx::query(
            r#"
            INSERT INTO attack_chain_edges
                (id, conversation_id, source_node_id, target_node_id,
                 edge_type, weight, created_at)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&edge.id)
        .bind(conversation_id)
        .bind(&edge.source)
        .bind(&edge.target)
        .bind(&edge.edge_type)
        .bind(edge.weight)
        .bind(&now)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
    }
    transaction.commit().await.map_err(DatabaseError::from)?;
    // `load_cached` returns `None` when there are no cached node rows. That
    // must stay distinct from a built chain for `get_attack_chain`: a
    // conversation that was never built has no rows either, and returning an
    // empty chain there would skip the first build for conversations that do
    // have tool executions / vulnerabilities. Here, after a build, `None`
    // with zero built nodes is the legitimate empty chain (new conversation
    // with no tool executions and no vulnerabilities), not an error. `None`
    // after building nodes is a real cache inconsistency and stays Internal.
    // Database errors from `load_cached` still propagate via `?` above.
    resolve_built_chain(load_cached(state, conversation_id).await?, nodes.len())
}

fn empty_chain() -> Value {
    json!({
        "nodes": [],
        "edges": [],
        "context_summaries": [],
    })
}

fn resolve_built_chain(cached: Option<Value>, built_node_count: usize) -> Result<Value, ApiError> {
    match cached {
        Some(chain) => Ok(chain),
        None if built_node_count == 0 => Ok(empty_chain()),
        None => Err(ApiError::Internal(
            "attack chain cache could not be reloaded".into(),
        )),
    }
}

pub async fn get_attack_chain(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(conversation_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    ensure_access(
        &state,
        &authenticated,
        &conversation_id,
        "attackchain:read",
    )
    .await?;
    if source_fingerprint(&state, &conversation_id).await? == "fresh"
        && let Some(chain) = load_cached(&state, &conversation_id).await?
    {
        return Ok(Json(chain));
    }
    Ok(Json(build_chain(&state, &conversation_id).await?))
}

pub async fn regenerate_attack_chain(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(conversation_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    ensure_access(
        &state,
        &authenticated,
        &conversation_id,
        "attackchain:write",
    )
    .await?;
    Ok(Json(build_chain(&state, &conversation_id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_built_chain_is_not_an_error() {
        // Regression: a conversation with no tool executions and no
        // vulnerabilities builds zero nodes, so `load_cached` returns `None`
        // after the cache rewrite. That must surface as an empty chain,
        // not `ApiError::Internal`.
        let chain = resolve_built_chain(None, 0).expect("empty chain must not error");
        assert_eq!(chain, empty_chain());
        assert_eq!(chain["nodes"], json!([]));
        assert_eq!(chain["edges"], json!([]));
        assert_eq!(chain["context_summaries"], json!([]));
    }

    #[test]
    fn built_chain_passes_through_cached_value() {
        let cached = json!({
            "nodes": [{"id": "tool:1"}],
            "edges": [],
            "context_summaries": [],
        });
        let chain = resolve_built_chain(Some(cached.clone()), 1)
            .expect("cached chain must pass through");
        assert_eq!(chain, cached);
    }

    #[test]
    fn missing_cache_after_building_nodes_is_still_internal() {
        // Nodes were built and committed but cannot be reloaded: a real
        // inconsistency that must not be masked as an empty chain.
        let result = resolve_built_chain(None, 1);
        assert!(matches!(result, Err(ApiError::Internal(_))));
    }
}
