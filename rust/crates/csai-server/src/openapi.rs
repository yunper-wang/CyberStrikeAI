use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Uri};
use serde_json::{Value, json};

use crate::server::{ApiError, AppState, Authenticated};
use crate::vulnerabilities::VulnerabilityFilter;

fn path_item(method: &str, summary: &str) -> Value {
    let mut item = serde_json::Map::new();
    item.insert(
        method.to_ascii_lowercase(),
        json!({
            "summary": summary,
            "responses": {
                "200": { "description": "Success" },
                "400": { "description": "Invalid request" },
                "401": { "description": "Unauthorized" },
                "403": { "description": "Forbidden" },
                "404": { "description": "Not found" }
            }
        }),
    );
    Value::Object(item)
}

fn routes() -> Vec<(&'static str, &'static str, &'static str)> {
    vec![
        ("get", "/healthz", "Health check"),
        ("get", "/readyz", "Readiness check"),
        ("get", "/metrics", "Prometheus metrics"),
        ("post", "/api/auth/login", "Login"),
        ("post", "/api/auth/logout", "Logout"),
        ("get", "/api/auth/validate", "Validate session"),
        ("post", "/api/auth/change-password", "Change password"),
        ("get", "/api/rbac/me", "Current identity"),
        ("get", "/api/rbac/metadata", "RBAC metadata"),
        ("get", "/api/rbac/users", "List users"),
        ("post", "/api/rbac/users", "Create user"),
        ("get", "/api/rbac/roles", "List roles"),
        ("post", "/api/rbac/roles", "Create role"),
        ("get", "/api/rbac/resources", "List assignable resources"),
        ("get", "/api/config", "Get configuration"),
        ("put", "/api/config", "Update configuration"),
        ("post", "/api/config/apply", "Apply configuration"),
        ("get", "/api/conversations", "List conversations"),
        ("post", "/api/conversations", "Create conversation"),
        ("get", "/api/conversations/{id}", "Get conversation"),
        ("put", "/api/conversations/{id}", "Update conversation"),
        ("delete", "/api/conversations/{id}", "Delete conversation"),
        (
            "get",
            "/api/conversations/{id}/results",
            "Aggregate conversation results",
        ),
        ("post", "/api/runtime/chat", "Run agent synchronously"),
        ("post", "/api/runtime/runs", "Start agent run"),
        (
            "get",
            "/api/runtime/runs/{run_id}/events",
            "Stream run events",
        ),
        (
            "post",
            "/api/runtime/runs/{run_id}/control",
            "Control agent run",
        ),
        ("get", "/api/runtime/tools", "List runtime tools"),
        (
            "post",
            "/api/runtime/missions",
            "Run an acceptance-gated agent mission",
        ),
        (
            "get",
            "/api/runtime/missions",
            "List persisted agent missions",
        ),
        (
            "get",
            "/api/runtime/missions/{mission_id}",
            "Get persisted mission checkpoint",
        ),
        (
            "get",
            "/api/runtime/evidence",
            "List recorded tool evidence",
        ),
        ("get", "/api/projects", "List projects"),
        ("post", "/api/projects", "Create project"),
        ("get", "/api/assets", "List assets"),
        ("get", "/api/vulnerabilities", "List vulnerabilities"),
        ("post", "/api/vulnerabilities", "Create vulnerability"),
        ("get", "/api/audit/logs", "List audit logs"),
        ("get", "/api/monitor", "List tool executions"),
        ("get", "/api/notifications/summary", "Notification summary"),
        ("post", "/api/notifications/read", "Mark notifications read"),
        ("get", "/api/workflows", "List workflows"),
        ("post", "/api/workflows", "Create workflow"),
        ("post", "/api/workflows/validate", "Validate workflow"),
        ("post", "/api/workflows/dry-run", "Dry-run workflow"),
        ("get", "/api/knowledge/items", "List knowledge items"),
        ("post", "/api/knowledge/search", "Search knowledge base"),
        ("get", "/api/skills", "List skills"),
        ("get", "/api/roles", "List roles"),
        ("get", "/api/external-mcp", "List external MCP servers"),
        ("get", "/api/asm/resources", "List ASM resources"),
        ("get", "/api/c2/listeners", "List C2 listeners"),
        (
            "get",
            "/api/webshell/connections",
            "List WebShell connections",
        ),
        ("get", "/api/deep-assessments", "List deep assessments"),
    ]
}

pub async fn openapi_spec(
    authenticated: Authenticated,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("openapi:read") {
        return Err(ApiError::Forbidden(
            "missing permission: openapi:read".into(),
        ));
    }
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .filter(|value| matches!(*value, "http" | "https"))
        .unwrap_or("http");
    let host = headers
        .get("host")
        .and_then(|value| value.to_str().ok())
        .or_else(|| uri.authority().map(|authority| authority.as_str()))
        .unwrap_or("localhost");

    let mut paths = serde_json::Map::new();
    for (method, route, summary) in routes() {
        if let Some(Value::Object(existing)) = paths.get_mut(route) {
            if let Value::Object(operations) = path_item(method, summary) {
                existing.extend(operations);
            }
        } else {
            paths.insert(route.to_owned(), path_item(method, summary));
        }
    }

    Ok(Json(json!({
        "openapi": "3.0.0",
        "info": {
            "title": "CyberStrikeAI API",
            "description": "CyberStrikeAI Rust server API",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "servers": [{ "url": format!("{scheme}://{host}") }],
        "components": {
            "securitySchemes": {
                "bearerAuth": {
                    "type": "http",
                    "scheme": "bearer",
                    "bearerFormat": "JWT"
                }
            },
            "schemas": {
                "Error": {
                    "type": "object",
                    "properties": { "error": { "type": "string" } },
                    "required": ["error"]
                },
                "ConversationResults": {
                    "type": "object",
                    "properties": {
                        "conversationId": { "type": "string" },
                        "messages": { "type": "array", "items": { "type": "object" } },
                        "vulnerabilities": { "type": "array", "items": { "type": "object" } },
                        "executionResults": { "type": "array", "items": { "type": "object" } }
                    },
                    "required": ["conversationId", "messages", "vulnerabilities", "executionResults"]
                }
            }
        },
        "security": [{ "bearerAuth": [] }],
        "paths": paths
    })))
}

pub async fn conversation_results(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(conversation_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("chat:read") {
        return Err(ApiError::Forbidden("missing permission: chat:read".into()));
    }
    let conversation = state
        .db
        .get_conversation(&conversation_id, true)
        .await?
        .ok_or_else(|| ApiError::NotFound("conversation not found".into()))?;
    if !state
        .db
        .user_can_access(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            "conversation",
            &conversation_id,
        )
        .await?
    {
        return Err(ApiError::Forbidden("conversation access denied".into()));
    }
    let (vulnerabilities, _) = state
        .db
        .list_vulnerabilities(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            1000,
            0,
            &VulnerabilityFilter {
                conversation_id: conversation_id.clone(),
                ..VulnerabilityFilter::default()
            },
        )
        .await?;
    Ok(Json(json!({
        "conversationId": conversation.id,
        "messages": conversation.messages,
        "vulnerabilities": vulnerabilities,
        "executionResults": []
    })))
}
