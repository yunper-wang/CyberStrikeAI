use axum::extract::{FromRequestParts, MatchedPath, Request, State};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;

use crate::server::{ApiError, AppState, Authenticated};

fn crud_permission(method: &Method, module: &str) -> &'static str {
    match *method {
        Method::GET | Method::HEAD => match module {
            "assessments" => "assessments:read",
            "asset" => "asset:read",
            "attackchain" => "attackchain:read",
            "audit" => "audit:read",
            "c2" => "c2:read",
            "chat" => "chat:read",
            "config" => "config:read",
            "files" => "files:read",
            "knowledge" => "knowledge:read",
            "markdown-agents" | "agents" => "agents:read",
            "monitor" => "monitor:read",
            "project" => "project:read",
            "roles" => "roles:read",
            "skills" => "skills:read",
            "storage" => "storage:read",
            "tasks" => "tasks:read",
            "vulnerability" => "vulnerability:read",
            "workflow" => "workflow:read",
            "webshell" => "webshell:read",
            _ => "",
        },
        Method::DELETE => match module {
            "assessments" => "assessments:delete",
            "asset" => "asset:delete",
            "attackchain" => "attackchain:delete",
            "audit" => "audit:delete",
            "c2" => "c2:delete",
            "chat" => "chat:delete",
            "config" => "config:write",
            "files" => "files:delete",
            "knowledge" => "knowledge:delete",
            "markdown-agents" | "agents" => "agents:delete",
            "monitor" => "monitor:delete",
            "project" => "project:delete",
            "roles" => "roles:delete",
            "skills" => "skills:delete",
            "storage" => "storage:delete",
            "tasks" => "tasks:delete",
            "vulnerability" => "vulnerability:delete",
            "workflow" => "workflow:delete",
            "webshell" => "webshell:delete",
            _ => "",
        },
        _ => match module {
            "assessments" => "assessments:write",
            "asset" => "asset:write",
            "attackchain" => "attackchain:write",
            "audit" => "audit:write",
            "c2" => "c2:write",
            "chat" => "chat:write",
            "config" => "config:write",
            "files" => "files:write",
            "knowledge" => "knowledge:write",
            "markdown-agents" | "agents" => "agents:write",
            "monitor" => "monitor:write",
            "project" => "project:write",
            "roles" => "roles:write",
            "skills" => "skills:write",
            "storage" => "storage:write",
            "tasks" => "tasks:write",
            "vulnerability" => "vulnerability:write",
            "workflow" => "workflow:write",
            "webshell" => "webshell:write",
            _ => "",
        },
    }
}

pub(crate) fn permission_alternatives_for_request(
    method: &Method,
    matched_path: &str,
) -> Vec<&'static str> {
    if !matches!(*method, Method::GET | Method::HEAD) {
        return Vec::new();
    }
    let path = matched_path.strip_prefix("/api").unwrap_or(matched_path);
    if path.starts_with("/config/tools") {
        return vec!["mcp:read", "config:read"];
    }
    Vec::new()
}

pub(crate) fn permission_for_request(method: &Method, matched_path: &str) -> Option<&'static str> {
    let path = matched_path.strip_prefix("/api")?;
    let read = matches!(*method, Method::GET | Method::HEAD);
    Some(match path {
        "/evidence/request" | "/evidence/import" => "agent:execute",
        "/evidence/{id}/bind" => "vulnerability:write",
        "/methodology/coverage" => "vulnerability:read",
        "/methodology/coverage/marks" => "vulnerability:write",
        _ if path.starts_with("/evidence") => {
            if *method == Method::DELETE {
                "monitor:delete"
            } else {
                "monitor:read"
            }
        }
        "/rbac/me" => "auth:self",
        "/rbac/resources" => "rbac:write",
        _ if path.starts_with("/rbac") => {
            if read {
                "rbac:read"
            } else {
                "rbac:write"
            }
        }
        _ if path.starts_with("/system/update") => {
            if read {
                "update:read"
            } else {
                "update:apply"
            }
        }
        "/robot/wechat/status" | "/robot/wechat/qrcode/status" => "robot:read",
        _ if path.starts_with("/robot") => "robot:write",
        _ if path.starts_with("/auth/change-")
            || path.starts_with("/auth/robot-binding") =>
        {
            "auth:self"
        }
        _ if path == "/agent"
            || path.starts_with("/agent/")
            || path == "/multi-agent"
            || path.starts_with("/multi-agent") =>
        {
            if path.contains("/markdown-agents") {
                crud_permission(method, "agents")
            } else {
                "agent:execute"
            }
        }
        _ if path.starts_with("/runtime") => {
            if read {
                if path.starts_with("/runtime/missions") {
                    "agent:execute"
                } else {
                    "chat:read"
                }
            } else {
                "agent:execute"
            }
        }
        _ if path.starts_with("/hitl") => {
            if read {
                "hitl:read"
            } else {
                "hitl:write"
            }
        }
        "/deep-assessments/{id}/question" if *method == Method::POST => "assessments:read",
        _ if path.starts_with("/deep-assessments") => crud_permission(method, "assessments"),
        _ if path.starts_with("/agent-loop") || path.starts_with("/batch-tasks") => {
            crud_permission(method, "tasks")
        }
        "/usage/tokens" => "dashboard:read",
        _ if path.starts_with("/conversations")
            || path.starts_with("/messages")
            || path.starts_with("/process-details") =>
        {
            crud_permission(method, "chat")
        }
        _ if path.starts_with("/monitor") => crud_permission(method, "monitor"),
        _ if path.starts_with("/notifications") => {
            if read {
                "notification:read"
            } else {
                "notification:write"
            }
        }
        "/tool-guard/test" if *method == Method::POST => "config:read",
        "/tool-guard" => crud_permission(method, "config"),
        _ if path.starts_with("/config") => {
            if read {
                "config:read"
            } else {
                "config:write"
            }
        }
        _ if path.starts_with("/storage") => crud_permission(method, "storage"),
        _ if path.starts_with("/terminal") => "terminal:execute",
        _ if path.starts_with("/audit") => crud_permission(method, "audit"),
        "/mcp" => "mcp:execute",
        _ if path.starts_with("/external-mcp") => {
            if read {
                "mcp:read"
            } else {
                "mcp:write"
            }
        }
        "/asm/tasks/{id}/import-assets" => "asset:write",
        "/asm/tasks/{id}/import-vulnerabilities" => "vulnerability:write",
        _ if path.starts_with("/asm") => {
            if read {
                "mcp:read"
            } else {
                "mcp:write"
            }
        }
        _ if path.starts_with("/attack-chain") => crud_permission(method, "attackchain"),
        "/knowledge/search" => "knowledge:read",
        _ if path.starts_with("/knowledge") => crud_permission(method, "knowledge"),
        "/memory/atoms/{id}" if *method == Method::DELETE => "knowledge:write",
        _ if path.starts_with("/memory") => "knowledge:read",
        _ if path.starts_with("/vulnerabilities") => crud_permission(method, "vulnerability"),
        "/assets/batch-delete" | "/assets/merge" => "asset:delete",
        _ if path.starts_with("/assets") => crud_permission(method, "asset"),
        _ if path.starts_with("/vulnerability-alerts") => "vulnerability:read",
        _ if path.starts_with("/projects") => crud_permission(method, "project"),
        _ if path.starts_with("/webshell") => crud_permission(method, "webshell"),
        _ if path.starts_with("/c2") => crud_permission(method, "c2"),
        _ if path.starts_with("/chat-uploads") => crud_permission(method, "files"),
        _ if path.starts_with("/roles") => crud_permission(method, "roles"),
        "/workflows/{id}/package" => "workflow:read",
        _ if path.starts_with("/workflow-package-inspections")
            || path.starts_with("/workflow-package-imports") =>
        {
            "workflow:write"
        }
        "/workflows/generate-draft" => "workflow:write",
        _ if path.starts_with("/workflows") => {
            if path == "/workflows/validate"
                || path == "/workflows/dry-run"
                || path.ends_with("/resume")
            {
                "workflow:execute"
            } else {
                crud_permission(method, "workflow")
            }
        }
        _ if path.starts_with("/skills") => crud_permission(method, "skills"),
        _ if path.starts_with("/openapi") => "openapi:read",
        _ if path.starts_with("/fofa") => "fofa:execute",
        _ => return None,
    })
}

fn is_public_or_external(path: &str) -> bool {
    path == "/api/auth/login"
        || path == "/api/auth/logout"
        || path == "/api/auth/validate"
        || path == "/api/robot/wecom"
        || path == "/api/robot/dingtalk"
        || path == "/api/robot/lark"
        || path.starts_with("/api/plugins/gateway/")
        || path.starts_with("/api/plugins/embed/")
        || path.starts_with("/api/plugins/proxy/")
        || path.starts_with("/api/plugins/")
}

pub async fn enforce(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let matched_path = request
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str)
        .unwrap_or_default();
    if !matched_path.starts_with("/api/") || matched_path == "/api/{*path}" {
        return Ok(next.run(request).await);
    }
    if is_public_or_external(matched_path) {
        return Ok(next.run(request).await);
    }

    let method = request.method().clone();
    let alternatives = permission_alternatives_for_request(&method, matched_path);
    let permission = if alternatives.is_empty() {
        permission_for_request(&method, matched_path)
            .ok_or_else(|| ApiError::Forbidden("route permission is not configured".into()))?
            .to_owned()
    } else {
        alternatives[0].to_owned()
    };
    let (mut parts, body) = request.into_parts();
    let authenticated = Authenticated::from_request_parts(&mut parts, &state).await?;
    let allowed = if alternatives.is_empty() {
        authenticated.0.has_permission(&permission)
    } else {
        alternatives
            .iter()
            .any(|candidate| authenticated.0.has_permission(candidate))
    };
    if !allowed {
        return Err(ApiError::Forbidden(format!(
            "missing permission: {permission}"
        )));
    }
    Ok(next
        .run(Request::from_parts(parts, body))
        .await)
}

#[cfg(test)]
mod tests {
    use axum::http::Method;

    use super::{permission_alternatives_for_request, permission_for_request};

    #[test]
    fn maps_critical_routes_to_their_contract_permissions() {
        assert_eq!(
            permission_for_request(&Method::GET, "/api/roles"),
            Some("roles:read")
        );
        assert_eq!(
            permission_for_request(&Method::PUT, "/api/roles/{name}"),
            Some("roles:write")
        );
        assert_eq!(
            permission_for_request(&Method::GET, "/api/skills"),
            Some("skills:read")
        );
        assert_eq!(
            permission_for_request(&Method::POST, "/api/multi-agent/markdown-agents"),
            Some("agents:write")
        );
        assert_eq!(
            permission_for_request(&Method::POST, "/api/workflows/validate"),
            Some("workflow:execute")
        );
        assert_eq!(
            permission_for_request(&Method::GET, "/api/openapi/spec"),
            Some("openapi:read")
        );
        assert_eq!(
            permission_for_request(&Method::POST, "/api/fofa/search"),
            Some("fofa:execute")
        );
        assert_eq!(
            permission_for_request(&Method::GET, "/api/chat-uploads"),
            Some("files:read")
        );
        assert_eq!(
            permission_for_request(&Method::GET, "/api/usage/tokens"),
            Some("dashboard:read")
        );
        assert_eq!(
            permission_for_request(&Method::GET, "/api/tool-guard"),
            Some("config:read")
        );
        assert_eq!(
            permission_for_request(&Method::PUT, "/api/tool-guard"),
            Some("config:write")
        );
        assert_eq!(
            permission_for_request(&Method::POST, "/api/tool-guard/test"),
            Some("config:read")
        );
        assert_eq!(
            permission_for_request(&Method::GET, "/api/config"),
            Some("config:read")
        );
    }

    #[test]
    fn config_tools_accepts_mcp_or_config_read() {
        assert_eq!(
            permission_alternatives_for_request(&Method::GET, "/api/config/tools"),
            vec!["mcp:read", "config:read"]
        );
        assert_eq!(
            permission_alternatives_for_request(&Method::PUT, "/api/config/tools"),
            Vec::<&str>::new()
        );
    }
}
