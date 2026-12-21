use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::{Path as FsPath, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use chrono::{SecondsFormat, Utc};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use tokio::process::Command;
use uuid::Uuid;

use crate::db::{DatabaseError, sqlite_time_now};
use crate::server::{ApiError, AppState, Authenticated, require_permission as require};
use crate::vulnerabilities::VulnerabilityFilter;

fn text(payload: &Value, key: &str) -> String {
    payload
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn required(payload: &Value, key: &str) -> Result<String, ApiError> {
    let value = text(payload, key);
    if value.is_empty() {
        Err(ApiError::BadRequest(format!("{key} is required")))
    } else {
        Ok(value)
    }
}

fn string_ids(payload: &Value, key: &str) -> Result<Vec<String>, ApiError> {
    let values = payload
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::BadRequest(format!("{key} is required")))?
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if values.is_empty() {
        Err(ApiError::BadRequest(format!("{key} is required")))
    } else {
        Ok(values)
    }
}

async fn ensure_conversation_access(
    state: &AppState,
    authenticated: &Authenticated,
    conversation_id: &str,
) -> Result<(), ApiError> {
    crate::access::ensure_conversation_access(
        state,
        &authenticated.0,
        conversation_id,
        None,
        crate::access::MissingResource::Reject,
    )
    .await
}

async fn ensure_project_access(
    state: &AppState,
    authenticated: &Authenticated,
    project_id: &str,
) -> Result<(), ApiError> {
    crate::access::ensure_project_access(
        state,
        &authenticated.0,
        project_id,
        None,
        crate::access::MissingResource::Reject,
    )
    .await
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/agent-loop/cancel", post(cancel_agent_loop))
        .route("/api/agent-loop/tasks", get(list_agent_tasks))
        .route(
            "/api/agent-loop/tasks/completed",
            get(list_completed_agent_tasks),
        )
        .route(
            "/api/agent-loop/task-events",
            get(subscribe_agent_task_events),
        )
        .route("/api/assets/collections", get(list_asset_collections))
        .route("/api/assets/collections/{id}", get(get_asset_collection))
        .route("/api/assets/{id}/facts", get(list_asset_facts))
        .route("/api/assets/scan-links", post(record_asset_scans))
        .route("/api/assets/merge", post(merge_assets))
        .route("/api/config/detect-context", post(detect_context))
        .route("/api/config/list-models", post(list_models))
        .route("/api/config/test-openai", post(test_openai))
        .route("/api/config/test-audit-model", post(test_audit_model))
        .route("/api/config/test-vision", post(test_vision))
        .route("/api/config/test-embedding", post(test_embedding))
        .route(
            "/api/conversations/{id}/plan-tasks",
            get(conversation_plan_tasks),
        )
        .route(
            "/api/monitor/execution/{id}/cancel",
            post(cancel_monitor_execution),
        )
        .route("/api/monitor/executions", delete(delete_monitor_executions))
        .route(
            "/api/monitor/executions/names",
            post(batch_monitor_execution_names),
        )
        .route("/api/monitor/calls-timeline", get(monitor_calls_timeline))
        .route("/api/mcp", post(mcp_endpoint))
        .route(
            "/api/projects/{id}/credentials",
            get(list_project_credentials).post(create_project_credential),
        )
        .route(
            "/api/projects/{id}/credentials/{credential_id}",
            put(update_project_credential).delete(delete_project_credential),
        )
        .route(
            "/api/projects/{id}/credentials/{credential_id}/revoke",
            post(revoke_project_credential),
        )
        .route("/api/projects/{id}/fact-graph", get(project_fact_graph))
        .route("/api/projects/{id}/lessons", get(list_project_lessons))
        .route(
            "/api/projects/{id}/lessons/extract",
            post(extract_project_lessons),
        )
        .route(
            "/api/projects/{id}/promote-attack-chain/{conversation_id}",
            post(promote_attack_chain),
        )
        .route("/api/storage/meta", get(storage_meta))
        .route("/api/storage/status", get(storage_status))
        .route("/api/storage/cleanup", post(storage_cleanup))
        .route("/api/system/update", get(crate::system_update_api::status))
        .route(
            "/api/system/update/branches",
            get(crate::system_update_api::branches),
        )
        .route("/api/system/update/job", get(crate::system_update_api::job))
        .route(
            "/api/system/update/check",
            post(crate::system_update_api::check),
        )
        .route(
            "/api/system/update/apply",
            post(crate::system_update_api::apply),
        )
        .route(
            "/api/system/update/restart",
            post(crate::system_update_api::restart),
        )
        .route(
            "/api/system/update/rollback",
            post(crate::system_update_api::rollback),
        )
        .route(
            "/api/system/update/rollback/job",
            post(crate::system_update_api::rollback_job),
        )
        .route(
            "/api/system/update/adopt",
            post(crate::system_update_api::adopt),
        )
        .route(
            "/api/system/update/source",
            post(crate::system_update_api::save_source),
        )
        .route("/api/terminal/run", post(terminal_run))
        .route("/api/terminal/run/stream", post(terminal_run_stream))
        .route("/api/terminal/ws", get(terminal_ws))
        .route("/api/vulnerabilities/cases", post(merge_vulnerability_case))
        .route(
            "/api/vulnerabilities/cases/{case_id}/split",
            post(split_vulnerability_case),
        )
        .route("/api/vulnerabilities/export", get(export_vulnerabilities))
        .route(
            "/api/vulnerabilities/{id}/context",
            get(vulnerability_context),
        )
        .route(
            "/api/vulnerabilities/{id}/download",
            get(download_vulnerability),
        )
        .route(
            "/api/vulnerabilities/{id}/export",
            get(export_vulnerability),
        )
        .route(
            "/api/vulnerabilities/{id}/retest",
            post(create_vulnerability_retest),
        )
        .route(
            "/api/vulnerability-alerts/subscription",
            get(get_alert_subscription).put(update_alert_subscription),
        )
}

mod agent_tasks;
use agent_tasks::*;
mod probes;
use probes::*;
mod plan_monitor;
use plan_monitor::*;
mod project_credentials;
use project_credentials::*;
mod storage_terminal;
use storage_terminal::*;
mod vulnerability_exports;
use vulnerability_exports::*;
async fn get_alert_subscription(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "vulnerability:read")?;
    let row = sqlx::query(
        "SELECT enabled, min_severity, created_at, updated_at FROM vulnerability_alert_subscriptions WHERE user_id = ?",
    )
    .bind(&authenticated.0.user.id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(if let Some(row) = row {
        json!({
            "enabled": row.get::<i64, _>("enabled") != 0,
            "min_severity": row.get::<String, _>("min_severity"),
            "created_at": row.get::<String, _>("created_at"),
            "updated_at": row.get::<String, _>("updated_at"),
        })
    } else {
        json!({
            "enabled": false,
            "min_severity": "high",
        })
    }))
}

async fn update_alert_subscription(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "vulnerability:read")?;
    let enabled = payload
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let severity = payload
        .get("min_severity")
        .and_then(Value::as_str)
        .unwrap_or("high")
        .to_ascii_lowercase();
    if !matches!(
        severity.as_str(),
        "critical" | "high" | "medium" | "low" | "info"
    ) {
        return Err(ApiError::BadRequest(
            "min_severity must be critical, high, medium, low, or info".into(),
        ));
    }
    let now = sqlite_time_now();
    sqlx::query(
        "INSERT INTO vulnerability_alert_subscriptions (user_id, enabled, min_severity, created_at, updated_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT(user_id) DO UPDATE SET enabled = excluded.enabled, min_severity = excluded.min_severity, updated_at = excluded.updated_at",
    )
    .bind(&authenticated.0.user.id)
    .bind(enabled as i64)
    .bind(&severity)
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "enabled": enabled,
        "min_severity": severity,
        "updated_at": now,
    })))
}

fn jsonrpc_result(id: Value, result: Value) -> Response {
    Json(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    }))
    .into_response()
}

fn jsonrpc_error(id: Value, code: i64, message: &str, data: Option<Value>) -> Response {
    let mut error = json!({"code": code, "message": message});
    if let Some(data) = data {
        error["data"] = data;
    }
    Json(json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": error,
    }))
    .into_response()
}

async fn mcp_endpoint(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Response {
    if let Err(error) = require(&authenticated, "mcp:execute") {
        return error.into_response();
    }
    let id = payload.get("id").cloned().unwrap_or(Value::Null);
    if payload.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || payload.get("method").and_then(Value::as_str).is_none()
    {
        return jsonrpc_error(id, -32600, "Invalid Request", None);
    }
    let method = payload
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = payload.get("params").cloned().unwrap_or_else(|| json!({}));
    if id.is_null() && method.starts_with("notifications/") {
        return StatusCode::ACCEPTED.into_response();
    }
    match method {
        "initialize" => {
            let protocol = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05");
            jsonrpc_result(
                id,
                json!({
                    "protocolVersion": protocol,
                    "capabilities": {
                        "tools": {"listChanged": false},
                        "prompts": {"listChanged": false},
                        "resources": {"listChanged": false, "subscribe": false},
                    },
                    "serverInfo": {
                        "name": "cyberstrike-ai",
                        "version": state.config.version,
                    },
                    "instructions": "CyberStrikeAI Rust runtime MCP endpoint",
                }),
            )
        }
        "ping" => jsonrpc_result(id, json!({})),
        "tools/list" => {
            let tools = state
                .runtime
                .all_tool_specs()
                .await
                .into_iter()
                .map(|tool| {
                    json!({
                        "name": tool.name,
                        "description": tool.description,
                        "inputSchema": tool.parameters,
                    })
                })
                .collect::<Vec<_>>();
            jsonrpc_result(id, json!({"tools": tools}))
        }
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return jsonrpc_error(
                    id,
                    -32602,
                    "Invalid params",
                    Some(json!("name is required")),
                );
            };
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !arguments.is_object() {
                return jsonrpc_error(
                    id,
                    -32602,
                    "Invalid params",
                    Some(json!("arguments must be an object")),
                );
            }
            match state
                .runtime
                .execute_tool_with_context(
                    name,
                    arguments,
                    Some(&authenticated.0.user.id),
                    None,
                    "",
                )
                .await
            {
                Ok(result) => {
                    let mut value = json!({
                        "content": [{"type": "text", "text": result.content}],
                        "isError": result.is_error,
                    });
                    if let Some(structured) = result.structured {
                        value["structuredContent"] = structured;
                    }
                    jsonrpc_result(id, value)
                }
                Err(error) => jsonrpc_result(
                    id,
                    json!({
                        "content": [{"type": "text", "text": error}],
                        "isError": true,
                    }),
                ),
            }
        }
        "prompts/list" => jsonrpc_result(id, json!({"prompts": []})),
        "resources/list" => jsonrpc_result(id, json!({"resources": []})),
        "prompts/get" | "resources/read" => jsonrpc_error(
            id,
            -32602,
            "Invalid params",
            Some(json!("requested prompt or resource does not exist")),
        ),
        _ => jsonrpc_error(id, -32601, "Method not found", Some(json!(method))),
    }
}
