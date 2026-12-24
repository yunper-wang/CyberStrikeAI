use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use base64::Engine;
use csai_server::db::{AgentRunRecord, Database};
use csai_server::{AppConfig, AppState, router};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tower::ServiceExt;

struct TestApp {
    _temp: TempDir,
    router: Router,
    state: AppState,
}

struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn test_app() -> TestApp {
    test_app_with_channel("echo", "echo", "http://127.0.0.1:9/v1").await
}

async fn test_app_with_channel(provider: &str, model: &str, base_url: &str) -> TestApp {
    test_app_with_channel_and_extra_recipes(provider, model, base_url, &[]).await
}

async fn test_app_with_channel_and_extra_recipes(
    provider: &str,
    model: &str,
    base_url: &str,
    extra_recipes: &[(&str, &str)],
) -> TestApp {
    let temp = tempfile::tempdir().expect("tempdir");
    let database_path = temp.path().join("conversations.db").display().to_string();
    let knowledge_path = temp.path().join("knowledge").display().to_string();
    let workspace_path = temp.path().join("workspace").display().to_string();
    let tools_path = temp.path().join("tools");
    std::fs::create_dir_all(&tools_path).expect("tools dir");
    std::fs::write(
        tools_path.join("recipe_echo.yaml"),
        r#"name: "recipe_echo"
command: "sh"
args: ["-c", "printf '%s' \"$1\"", "recipe_echo"]
enabled: true
short_description: "test recipe"
description: "test recipe"
parameters:
  - name: "text"
    type: "string"
    description: "text"
    required: true
    format: "positional"
    position: 0
"#,
    )
    .expect("write recipe");
    for (name, content) in extra_recipes {
        std::fs::write(tools_path.join(name), content).expect("write extra recipe");
    }
    let quoted_tools =
        serde_json::to_string(&tools_path.display().to_string()).expect("quoted tools path");
    let plugin_path = temp.path().join("plugins").display().to_string();
    let static_path = temp.path().join("static");
    std::fs::create_dir_all(static_path.join("app")).expect("static app dir");
    std::fs::write(
        static_path.join("app").join("index.html"),
        "<!doctype html><title>CyberStrikeAI test shell</title>",
    )
    .expect("static index");
    std::fs::write(static_path.join("favicon.ico"), b"icon").expect("static favicon");
    let quoted_static =
        serde_json::to_string(&static_path.display().to_string()).expect("quoted static path");
    let config_path = temp.path().join("config.yaml");
    let quoted_database = serde_json::to_string(&database_path).expect("quoted path");
    let quoted_knowledge = serde_json::to_string(&knowledge_path).expect("quoted knowledge path");
    let quoted_workspace = serde_json::to_string(&workspace_path).expect("quoted workspace path");
    let quoted_plugins = serde_json::to_string(&plugin_path).expect("quoted plugins path");
    std::fs::write(
        &config_path,
        format!(
            "version: test\n\
             server:\n  static_dir: {quoted_static}\n\
             database:\n  path: {quoted_database}\n\
             ai:\n  default_channel: primary\n  channels:\n    primary:\n      provider: {provider}\n      api_key: \"stored-secret\"\n      base_url: \"{base_url}\"\n      model: {model}\n\
             plugins:\n  directory: {quoted_plugins}\n\
             agent:\n  workspace_root_dir: {quoted_workspace}\n\
             security:\n  tools_dir: {quoted_tools}\n  tool_description_mode: full\n\
             knowledge:\n  enabled: true\n  base_path: {quoted_knowledge}\n\
             unknown_legacy_module:\n  enabled: true\n"
        ),
    )
    .expect("write config");
    let config = AppConfig::load(&config_path).expect("load config");
    let state = AppState::new(config).await.expect("app state");
    let created = state
        .auth
        .bootstrap_admin(Some("admin-password"))
        .await
        .expect("bootstrap admin");
    assert!(created.is_some());
    TestApp {
        _temp: temp,
        router: router(state.clone()),
        state,
    }
}

fn provider_tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .expect("provider tools array")
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

fn assert_valid_unique_tool_names(names: &[String]) {
    let mut seen = HashSet::new();
    for name in names {
        assert!(
            agent_core::is_valid_tool_name(name),
            "provider received invalid tool name: {name:?}"
        );
        assert!(
            seen.insert(name.as_str()),
            "provider received duplicate tool name: {name:?}"
        );
    }
}

async fn call(
    app: &TestApp,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .router
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .expect("response");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("response body");
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("JSON response")
    };
    (status, value)
}

async fn call_text(
    app: &TestApp,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .router
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("response body");
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

async fn call_json_bytes(
    app: &TestApp,
    method: Method,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .router
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 64 * 1024 * 1024)
        .await
        .expect("response body")
        .to_vec();
    (status, headers, bytes)
}

async fn call_bytes(
    app: &TestApp,
    method: Method,
    uri: &str,
    token: &str,
) -> (StatusCode, Vec<u8>) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.router.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("response body")
        .to_vec();
    (status, bytes)
}

async fn call_with_headers(
    app: &TestApp,
    method: Method,
    uri: &str,
    token: &str,
    body: Option<Value>,
    extra_headers: &[(&str, &str)],
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    for (name, value) in extra_headers {
        builder = builder.header(*name, *value);
    }
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .router
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("response body");
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("JSON response")
    };
    (status, headers, value)
}

async fn login(app: &TestApp, username: &str, password: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(json!({ "username": username, "password": password })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["token"].as_str().expect("token").to_owned()
}

#[tokio::test]
async fn boots_complete_schema_and_serves_health_and_auth() {
    let app = test_app().await;
    let (status, body) = call(&app, Method::GET, "/healthz", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["backend"], "rust");

    let (status, body) = call(&app, Method::GET, "/readyz", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ready");
    assert_eq!(body["database"], "ok");

    // BE-023: /metrics 默认需鉴权，未登录 401；登录后可读。
    let (status, _, _) = call_text(&app, Method::GET, "/metrics", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let metrics_token = login(&app, "admin", "admin-password").await;
    let (status, headers, metrics) =
        call_text(&app, Method::GET, "/metrics", Some(&metrics_token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/plain"))
    );
    assert!(metrics.contains("csai_up 1"));
    assert!(metrics.contains("csai_db_up 1"));
    assert!(metrics.contains("csai_http_requests_total "));
    assert!(metrics.contains("csai_tool_executions_total "));

    let table_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
    )
    .fetch_one(app.state.db.pool())
    .await
    .expect("table count");
    assert!(
        table_count >= 100,
        "expected full product schema, got {table_count}"
    );

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(json!({ "username": "admin", "password": "wrong-password" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let token = login(&app, "admin", "admin-password").await;
    let (status, body) = call(&app, Method::GET, "/api/auth/validate", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["user"]["username"], "admin");
    assert_eq!(body["scope"], "all");
    assert!(
        body["permissions"]
            .as_array()
            .is_some_and(|permissions| permissions.iter().any(|value| value == "agent:execute"))
    );

    let (status, body) = call(&app, Method::GET, "/api/rbac/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["roles"][0], "管理员");
}

#[tokio::test]
async fn serves_static_frontend_and_requests_graceful_restart() {
    let app = test_app().await;
    let (status, headers, body) = call_text(&app, Method::GET, "/", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/html"))
    );
    assert!(body.contains("CyberStrikeAI test shell"));

    let (status, headers, _) = call_text(&app, Method::GET, "/api-docs", None, None).await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(
        headers
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok()),
        Some("/#/api-docs")
    );
    let (status, _, body) = call_text(&app, Method::GET, "/api/not-a-real-route", None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("API route not found"));
    let (status, _, body) = call_text(&app, Method::GET, "/static/favicon.ico", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "icon");

    let token = login(&app, "admin", "admin-password").await;
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/system/update/restart",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["restartSupported"], true);
    assert!(app.state.lifecycle.restart_requested());
}

#[tokio::test]
async fn authenticates_session_and_changes_password() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/auth/change-password",
        Some(&token),
        Some(json!({
            "oldPassword": "admin-password",
            "newPassword": "new-admin-password"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = call(&app, Method::GET, "/api/auth/validate", Some(&token), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(json!({ "username": "admin", "password": "admin-password" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let new_token = login(&app, "admin", "new-admin-password").await;
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/auth/logout",
        Some(&new_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        Method::GET,
        "/api/auth/validate",
        Some(&new_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn crud_conversation_respects_resource_scope() {
    let app = test_app().await;
    let admin_token = login(&app, "admin", "admin-password").await;
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&admin_token),
        Some(json!({ "title": "私有会话" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let conversation_id = created["id"].as_str().unwrap().to_owned();

    let now = csai_server::db::sqlite_time_now();
    let password_hash = bcrypt::hash("user-password", 4).expect("hash");
    sqlx::query(
        r#"
        INSERT INTO rbac_users
            (id, username, display_name, password_hash, enabled, is_builtin, created_at, updated_at)
        VALUES ('user-2', 'user', '普通用户', ?, 1, 0, ?, ?)
        "#,
    )
    .bind(password_hash)
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert user");
    sqlx::query(
        r#"
        INSERT INTO rbac_roles
            (id, name, description, scope, is_system, created_at, updated_at)
        VALUES ('viewer-role', '用户', '', 'assigned', 0, ?, ?)
        "#,
    )
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert role");
    sqlx::query("INSERT INTO rbac_user_roles (user_id, role_id, created_at) VALUES ('user-2', 'viewer-role', ?)")
        .bind(&now)
        .execute(app.state.db.pool())
        .await
        .expect("assign role");
    for permission in ["chat:read", "chat:write", "chat:delete"] {
        sqlx::query(
            "INSERT INTO rbac_role_permissions (role_id, permission_key, created_at) VALUES ('viewer-role', ?, ?)",
        )
        .bind(permission)
        .bind(&now)
        .execute(app.state.db.pool())
        .await
        .expect("grant permission");
    }
    sqlx::query(
        r#"
        INSERT INTO projects
            (id, name, status, created_at, updated_at, owner_user_id)
        VALUES ('project-admin', '管理员项目', 'active', ?, ?, 'admin-user')
        "#,
    )
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert project");
    let admin_id: String = sqlx::query_scalar("SELECT id FROM rbac_users WHERE username = 'admin'")
        .fetch_one(app.state.db.pool())
        .await
        .expect("admin id");
    sqlx::query("UPDATE projects SET owner_user_id = ? WHERE id = 'project-admin'")
        .bind(admin_id)
        .execute(app.state.db.pool())
        .await
        .expect("project owner");

    let user_token = login(&app, "user", "user-password").await;
    let (status, listed) = call(
        &app,
        Method::GET,
        "/api/conversations",
        Some(&user_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["total"], 0);
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&user_token),
        Some(json!({ "title": "越权项目会话", "projectId": "project-admin" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let uri = format!("/api/conversations/{conversation_id}");
    let (status, _) = call(&app, Method::GET, &uri, Some(&user_token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(
        &app,
        Method::PUT,
        &uri,
        Some(&user_token),
        Some(json!({ "title": "越权修改" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, renamed) = call(
        &app,
        Method::PUT,
        &uri,
        Some(&admin_token),
        Some(json!({ "title": "已重命名" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(renamed["title"], "已重命名");
    let (status, _) = call(
        &app,
        Method::PUT,
        &format!("{uri}/pinned"),
        Some(&admin_token),
        Some(json!({ "pinned": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, fetched) = call(&app, Method::GET, &uri, Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["pinned"], true);
    let (status, _) = call(&app, Method::DELETE, &uri, Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn conversation_list_returns_project_groups_and_inherits_project_access() {
    let app = test_app().await;
    let admin_token = login(&app, "admin", "admin-password").await;

    let (status, first_project) = call(
        &app,
        Method::POST,
        "/api/projects",
        Some(&admin_token),
        Some(json!({ "name": "Conversation group A" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first_project}");
    let first_project_id = first_project["id"].as_str().expect("first project id");

    let (status, second_project) = call(
        &app,
        Method::POST,
        "/api/projects",
        Some(&admin_token),
        Some(json!({ "name": "Conversation group B" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second_project}");
    let second_project_id = second_project["id"].as_str().expect("second project id");

    let (status, unbound) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&admin_token),
        Some(json!({ "title": "Unbound conversation" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unbound}");
    let unbound_id = unbound["id"].as_str().expect("unbound conversation id");

    for (title, project_id) in [
        ("First project conversation", first_project_id),
        ("First project follow-up", first_project_id),
        ("Second project conversation", second_project_id),
    ] {
        let (status, created) = call(
            &app,
            Method::POST,
            "/api/conversations",
            Some(&admin_token),
            Some(json!({ "title": title, "projectId": project_id })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
    }

    let (status, grouped) = call(
        &app,
        Method::GET,
        "/api/conversations?group_by_project=1&limit=100",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{grouped}");
    let groups = grouped["projectGroups"]
        .as_array()
        .expect("projectGroups array");
    let totals = groups
        .iter()
        .map(|group| {
            (
                group["projectId"].as_str().unwrap_or_default().to_owned(),
                group["total"].as_i64().expect("group total"),
            )
        })
        .collect::<std::collections::HashMap<_, _>>();
    assert_eq!(totals.get("").copied(), Some(1), "{grouped}");
    assert_eq!(totals.get(first_project_id).copied(), Some(2), "{grouped}");
    assert_eq!(totals.get(second_project_id).copied(), Some(1), "{grouped}");

    let (status, filtered) = call(
        &app,
        Method::GET,
        &format!(
            "/api/conversations?group_by_project=1&project_id={first_project_id}&limit=100"
        ),
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    assert_eq!(filtered["total"], 2);
    assert_eq!(filtered["conversations"].as_array().unwrap().len(), 2);
    assert!(filtered["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .all(|conversation| conversation["projectId"] == first_project_id));
    let (status, unassigned) = call(
        &app,
        Method::GET,
        "/api/conversations?group_by_project=1&project_unassigned=true&limit=100",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unassigned}");
    assert_eq!(unassigned["total"], 1, "{unassigned}");
    assert_eq!(unassigned["conversations"].as_array().unwrap().len(), 1);
    assert_eq!(unassigned["conversations"][0]["id"], unbound_id);
    assert_eq!(
        unassigned["projectGroups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|group| group["projectId"] == "")
            .and_then(|group| group["total"].as_i64()),
        Some(1)
    );
    let first_conversation_id = filtered["conversations"][0]["id"]
        .as_str()
        .expect("first project conversation id")
        .to_owned();

    let (status, plain) = call(
        &app,
        Method::GET,
        "/api/conversations",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plain}");
    assert!(plain.get("projectGroups").is_none());

    let (status, role_response) = call(
        &app,
        Method::POST,
        "/api/rbac/roles",
        Some(&admin_token),
        Some(json!({
            "name": "Conversation project reader",
            "description": "Read conversations through project assignment",
            "scope": "assigned",
            "permissions": ["chat:read"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{role_response}");
    let role_id = role_response["role"]["id"].as_str().unwrap();

    let (status, user_response) = call(
        &app,
        Method::POST,
        "/api/rbac/users",
        Some(&admin_token),
        Some(json!({
            "username": "conversation-project-reader",
            "display_name": "Conversation project reader",
            "password": "reader-password",
            "roles": [role_id]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{user_response}");
    let user_id = user_response["user"]["id"].as_str().unwrap();

    let (status, assigned) = call(
        &app,
        Method::POST,
        "/api/rbac/resource-assignments",
        Some(&admin_token),
        Some(json!({
            "user_id": user_id,
            "resource_type": "project",
            "resource_ids": [first_project_id]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{assigned}");

    let reader_token = login(
        &app,
        "conversation-project-reader",
        "reader-password",
    )
    .await;
    let (status, reader_groups) = call(
        &app,
        Method::GET,
        "/api/conversations?group_by_project=1&limit=100",
        Some(&reader_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reader_groups}");
    assert_eq!(reader_groups["total"], 2);
    assert_eq!(reader_groups["projectGroups"][0]["projectId"], first_project_id);
    assert_eq!(reader_groups["projectGroups"][0]["total"], 2);

    let (status, fetched) = call(
        &app,
        Method::GET,
        &format!("/api/conversations/{first_conversation_id}"),
        Some(&reader_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    let (status, _) = call(
        &app,
        Method::GET,
        &format!("/api/conversations/{unbound_id}"),
        Some(&reader_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn conversation_project_changes_sync_inherited_vulnerabilities() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, project_a) = call(
        &app,
        Method::POST,
        "/api/projects",
        Some(&token),
        Some(json!({ "name": "Vulnerability sync A" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{project_a}");
    let project_a = project_a["id"].as_str().expect("project A id").to_owned();

    let (status, project_b) = call(
        &app,
        Method::POST,
        "/api/projects",
        Some(&token),
        Some(json!({ "name": "Vulnerability sync B" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{project_b}");
    let project_b = project_b["id"].as_str().expect("project B id").to_owned();

    let (status, conversation) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&token),
        Some(json!({ "title": "Project sync conversation" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conversation}");
    let conversation_id = conversation["id"].as_str().expect("conversation id").to_owned();

    let (status, inherited) = call(
        &app,
        Method::POST,
        "/api/vulnerabilities",
        Some(&token),
        Some(json!({
            "title": "Inherited vulnerability",
            "severity": "high",
            "conversation_id": conversation_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{inherited}");
    let inherited_id = inherited["id"]
        .as_str()
        .expect("inherited vulnerability id")
        .to_owned();
    assert!(inherited["project_id"].is_null(), "{inherited}");

    let (status, manual) = call(
        &app,
        Method::POST,
        "/api/vulnerabilities",
        Some(&token),
        Some(json!({
            "title": "Manually assigned vulnerability",
            "severity": "medium",
            "conversation_id": conversation_id,
            "project_id": project_b
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{manual}");
    let manual_id = manual["id"]
        .as_str()
        .expect("manual vulnerability id")
        .to_owned();
    assert_eq!(manual["project_id"], project_b);

    let (status, imported) = call(
        &app,
        Method::POST,
        "/api/assets/import",
        Some(&token),
        Some(json!({
            "assets": [{
                "host": "sync.example.com",
                "ip": "203.0.113.10"
            }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    let asset_id = imported["applied_ids"][0]
        .as_str()
        .expect("imported asset id")
        .to_owned();
    sqlx::query("UPDATE assets SET last_scan_conversation_id = ? WHERE id = ?")
        .bind(&conversation_id)
        .bind(&asset_id)
        .execute(app.state.db.pool())
        .await
        .expect("bind asset scan conversation");
    sqlx::query(
        "INSERT INTO vulnerability_cases(id, project_id, title, reason) VALUES('case-sync', ?, 'Case sync', 'test')",
    )
    .bind(&project_a)
    .execute(app.state.db.pool())
    .await
    .expect("create vulnerability case");
    sqlx::query("UPDATE vulnerabilities SET case_id = 'case-sync' WHERE id = ?")
        .bind(&inherited_id)
        .execute(app.state.db.pool())
        .await
        .expect("bind vulnerability case");

    let (status, _) = call(
        &app,
        Method::PUT,
        &format!("/api/conversations/{conversation_id}/project"),
        Some(&token),
        Some(json!({ "projectId": project_a })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, inherited) = call(
        &app,
        Method::GET,
        &format!("/api/vulnerabilities/{inherited_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{inherited}");
    assert_eq!(inherited["project_id"], project_a);
    let asset_project: String =
        sqlx::query_scalar("SELECT COALESCE(project_id, '') FROM assets WHERE id = ?")
            .bind(&asset_id)
            .fetch_one(app.state.db.pool())
            .await
            .expect("asset project query");
    assert_eq!(asset_project, project_a);
    let case_id: Option<String> =
        sqlx::query_scalar("SELECT case_id FROM vulnerabilities WHERE id = ?")
            .bind(&inherited_id)
            .fetch_one(app.state.db.pool())
            .await
            .expect("vulnerability case query");
    assert!(case_id.unwrap_or_default().is_empty());
    let detach_events: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM vulnerability_case_events WHERE case_id = 'case-sync' AND action = 'detach'",
    )
    .fetch_one(app.state.db.pool())
    .await
    .expect("case detach event query");
    assert_eq!(detach_events, 1);
    let (status, manual) = call(
        &app,
        Method::GET,
        &format!("/api/vulnerabilities/{manual_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{manual}");
    assert_eq!(manual["project_id"], project_b);

    let (status, created) = call(
        &app,
        Method::POST,
        "/api/vulnerabilities",
        Some(&token),
        Some(json!({
            "title": "Late inherited vulnerability",
            "severity": "low",
            "conversation_id": conversation_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let late_id = created["id"]
        .as_str()
        .expect("late vulnerability id")
        .to_owned();
    assert_eq!(created["project_id"], project_a);

    let (status, _) = call(
        &app,
        Method::PUT,
        &format!("/api/conversations/{conversation_id}/project"),
        Some(&token),
        Some(json!({ "projectId": project_b })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    for id in [&inherited_id, &late_id] {
        let (status, vulnerability) = call(
            &app,
            Method::GET,
            &format!("/api/vulnerabilities/{id}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{vulnerability}");
        assert_eq!(vulnerability["project_id"], project_b, "{vulnerability}");
    }

    let (status, list) = call(
        &app,
        Method::GET,
        &format!("/api/vulnerabilities?project_id={project_b}&limit=20"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["total"], 3, "{list}");

    let (status, _) = call(
        &app,
        Method::PUT,
        &format!("/api/conversations/{conversation_id}/project"),
        Some(&token),
        Some(json!({ "projectId": "" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    for id in [&inherited_id, &late_id] {
        let (status, vulnerability) = call(
            &app,
            Method::GET,
            &format!("/api/vulnerabilities/{id}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{vulnerability}");
        assert!(vulnerability["project_id"].is_null(), "{vulnerability}");
    }
    let (status, manual) = call(
        &app,
        Method::GET,
        &format!("/api/vulnerabilities/{manual_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{manual}");
    assert!(manual["project_id"].is_null(), "{manual}");

    let (status, stats) = call(
        &app,
        Method::GET,
        &format!("/api/projects/{project_a}/stats"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["vuln_count"], 0, "{stats}");
    let (status, stats) = call(
        &app,
        Method::GET,
        &format!("/api/projects/{project_b}/stats"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["vuln_count"], 0, "{stats}");
}

#[tokio::test]
async fn rust_runtime_chat_persists_transcript_across_runs() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, first) = call(
        &app,
        Method::POST,
        "/api/runtime/chat",
        Some(&token),
        Some(json!({ "message": "第一条消息" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["assistantMessage"]["content"], "第一条消息");
    let conversation_id = first["conversationId"].as_str().unwrap();

    let (status, second) = call(
        &app,
        Method::POST,
        "/api/runtime/chat",
        Some(&token),
        Some(json!({
            "conversationId": conversation_id,
            "message": "第二条消息"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["assistantMessage"]["content"], "第二条消息");
    assert_ne!(second["runId"], first["runId"]);

    let uri = format!("/api/conversations/{conversation_id}");
    let (status, conversation) = call(&app, Method::GET, &uri, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let messages = conversation["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[2]["content"], "第二条消息");
    assert_eq!(messages[3]["content"], "第二条消息");
}

#[tokio::test]
async fn async_run_streams_events_and_lists_real_tools() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, tools) = call(&app, Method::GET, "/api/runtime/tools", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let names = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&"read_file"));
    assert!(names.contains(&"write_file"));
    assert!(names.contains(&"grep"));
    assert!(!names.contains(&"shell"));

    let (status, _, started) = call_with_headers(
        &app,
        Method::POST,
        "/api/runtime/runs",
        &token,
        Some(json!({ "message": "异步运行" })),
        &[("Idempotency-Key", "async-run-stream-test")],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let run_id = started["runId"].as_str().unwrap();
    let (status, bytes) = call_bytes(
        &app,
        Method::GET,
        &format!("/api/runtime/runs/{run_id}/events"),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let records = String::from_utf8(bytes)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert!(records.iter().any(|record| record["type"] == "event"));
    let terminal = records.last().unwrap();
    assert_eq!(terminal["type"], "completed");
    assert_eq!(
        terminal["response"]["assistantMessage"]["content"],
        "异步运行"
    );
}

#[tokio::test]
async fn rust_runtime_executes_yaml_tool_recipes() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, tools) = call(&app, Method::GET, "/api/runtime/tools", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "recipe_echo")
    );
    let result = app
        .state
        .runtime
        .execute_tool("recipe_echo", json!({ "text": "recipe-ok" }))
        .await
        .expect("recipe execution");
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(result.content, "recipe-ok");
    let invalid = app
        .state
        .runtime
        .execute_tool("recipe_echo", json!({}))
        .await
        .expect_err("missing required parameter");
    assert!(invalid.contains("recipe_echo") || invalid.contains("text"));
}

#[tokio::test]
async fn runtime_runs_are_idempotent_and_recover_interrupted_receipts() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    // The key is required on every async submission alias: missing,
    // blank, or overlong keys are rejected with 400 and create no run.
    for uri in ["/api/agent/runs", "/api/multi-agent/runs", "/api/runtime/runs"] {
        let (status, error) = call(
            &app,
            Method::POST,
            uri,
            Some(&token),
            Some(json!({ "message": "缺少幂等键" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {error}");
        assert!(error.to_string().contains("Idempotency-Key"), "{error}");
    }
    let overlong = "k".repeat(201);
    for bad_key in ["   ", overlong.as_str()] {
        let (status, _, error) = call_with_headers(
            &app,
            Method::POST,
            "/api/agent/runs",
            &token,
            Some(json!({ "message": "无效幂等键" })),
            &[("Idempotency-Key", bad_key)],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert!(error.to_string().contains("Idempotency-Key"), "{error}");
    }

    let key = uuid::Uuid::new_v4().to_string();
    let payload = json!({ "message": "持久化幂等运行" });
    let (status, _, started) = call_with_headers(
        &app,
        Method::POST,
        "/api/runtime/runs",
        &token,
        Some(payload.clone()),
        &[("Idempotency-Key", key.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let run_id = started["runId"].as_str().unwrap().to_owned();
    let conversation_id = started["conversationId"].as_str().unwrap().to_owned();
    let (status, _, replayed) = call_with_headers(
        &app,
        Method::POST,
        "/api/runtime/runs",
        &token,
        Some(payload),
        &[("Idempotency-Key", key.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{replayed}");
    assert_eq!(replayed["runId"], run_id);

    let (status, _, conflict) = call_with_headers(
        &app,
        Method::POST,
        "/api/runtime/runs",
        &token,
        Some(json!({ "message": "不同请求" })),
        &[("Idempotency-Key", key.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");

    let (status, bytes) = call_bytes(
        &app,
        Method::GET,
        &format!("/api/runtime/runs/{run_id}/events"),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let terminal = String::from_utf8(bytes)
        .unwrap()
        .lines()
        .last()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .unwrap();
    assert_eq!(terminal["type"], "completed");
    let persisted = app
        .state
        .db
        .get_agent_run(&run_id)
        .await
        .unwrap()
        .expect("persisted run");
    assert_eq!(persisted.status, "completed");
    assert!(
        !app.state
            .db
            .list_agent_run_events(&run_id)
            .await
            .unwrap()
            .is_empty()
    );

    let interrupted_id = format!("restart-{}", uuid::Uuid::new_v4());
    app.state
        .db
        .create_agent_run(&AgentRunRecord {
            run_id: interrupted_id.clone(),
            user_id: "admin".into(),
            idempotency_key: interrupted_id.clone(),
            fingerprint: "restart-fingerprint".into(),
            conversation_id: conversation_id.clone(),
            assistant_message_id: String::new(),
            status: "running".into(),
            result: json!({}),
            created_at: String::new(),
            updated_at: String::new(),
        })
        .await
        .unwrap();
    app.state
        .db
        .append_agent_run_event(
            &interrupted_id,
            1,
            &json!({ "type": "run_started", "run_id": interrupted_id }),
        )
        .await
        .unwrap();
    let database_path = app._temp.path().join("conversations.db");
    // BE-033: 模拟旧实例已退出（租约心跳过期）后新实例接管回收
    sqlx::query("UPDATE instance_lease SET heartbeat_at = heartbeat_at - 3600")
        .execute(app.state.db.pool())
        .await
        .unwrap();
    let _reopened = Database::connect(&database_path).await.unwrap();

    let (status, run) = call(
        &app,
        Method::GET,
        &format!("/api/agent/runs/{interrupted_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(run["status"], "interrupted");
    assert_eq!(run["events"][0]["type"], "run_started");
    let (status, _, body) = call_text(
        &app,
        Method::GET,
        &format!("/api/runtime/runs/{interrupted_id}/events"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let records = body
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(records[0]["type"], "event");
    assert_eq!(records[0]["event"]["type"], "run_started");
    assert_eq!(records.last().unwrap()["type"], "failed");
}

#[tokio::test]
async fn rbac_admin_manages_users_roles_and_resource_assignments() {
    let app = test_app().await;
    let mut admin_token = login(&app, "admin", "admin-password").await;

    let (status, metadata) = call(
        &app,
        Method::GET,
        "/api/rbac/metadata",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(metadata["permissions"]["rbac:write"].is_string());
    assert!(!metadata["roles"].as_array().unwrap().is_empty());

    let (status, role_response) = call(
        &app,
        Method::POST,
        "/api/rbac/roles",
        Some(&admin_token),
        Some(json!({
            "name": "审计员",
            "description": "只读审计",
            "scope": "assigned",
            "permissions": ["chat:read"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{role_response}");
    let role_id = role_response["role"]["id"].as_str().unwrap().to_owned();

    let (status, user_response) = call(
        &app,
        Method::POST,
        "/api/rbac/users",
        Some(&admin_token),
        Some(json!({
            "username": "Alice",
            "display_name": "Alice",
            "password": "alice-password",
            "roles": [role_id]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{user_response}");
    let user_id = user_response["user"]["id"].as_str().unwrap().to_owned();
    let mut alice_token = login(&app, "alice", "alice-password").await;
    let (status, _) = call(
        &app,
        Method::GET,
        "/api/conversations",
        Some(&alice_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&alice_token),
        Some(json!({ "title": "无权创建" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let now = csai_server::db::sqlite_time_now();
    sqlx::query(
        r#"
        INSERT INTO projects
            (id, name, status, created_at, updated_at, owner_user_id)
        VALUES ('rbac-project', 'RBAC 测试项目', 'active', ?, ?, ?)
        "#,
    )
    .bind(&now)
    .bind(&now)
    .bind(
        sqlx::query_scalar::<_, String>("SELECT id FROM rbac_users WHERE username = 'admin'")
            .fetch_one(app.state.db.pool())
            .await
            .unwrap(),
    )
    .execute(app.state.db.pool())
    .await
    .expect("project");
    let (status, assigned) = call(
        &app,
        Method::POST,
        "/api/rbac/resource-assignments",
        Some(&admin_token),
        Some(json!({
            "user_id": user_id,
            "resource_type": "project",
            "resource_ids": ["rbac-project"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{assigned}");
    assert_eq!(assigned["created"], 1);
    let (status, resources) = call(
        &app,
        Method::GET,
        "/api/rbac/resources?type=project&q=RBAC",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resources}");
    assert_eq!(resources["total"], 1);
    assert_eq!(resources["resources"][0]["id"], "rbac-project");

    let (status, updated_role) = call(
        &app,
        Method::PUT,
        &format!("/api/rbac/roles/{role_id}"),
        Some(&admin_token),
        Some(json!({
            "name": "审计员",
            "scope": "assigned",
            "permissions": ["chat:read", "chat:write"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated_role}");
    let (status, _) = call(
        &app,
        Method::GET,
        "/api/auth/validate",
        Some(&alice_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    alice_token = login(&app, "alice", "alice-password").await;
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&alice_token),
        Some(json!({ "title": "授权后创建" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");

    admin_token = login(&app, "admin", "admin-password").await;
    let (status, updated_user) = call(
        &app,
        Method::PUT,
        &format!("/api/rbac/users/{user_id}"),
        Some(&admin_token),
        Some(json!({
            "display_name": "Alice Updated",
            "password": "new-alice-password",
            "enabled": true,
            "roles": [role_id]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated_user}");
    assert_eq!(updated_user["user"]["displayName"], "Alice Updated");
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(json!({ "username": "alice", "password": "alice-password" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    login(&app, "alice", "new-alice-password").await;

    let (status, _) = call(
        &app,
        Method::DELETE,
        &format!("/api/rbac/users/{user_id}"),
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        Method::DELETE,
        &format!("/api/rbac/roles/{role_id}"),
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        Method::DELETE,
        "/api/rbac/roles/builtin-admin",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

async fn insert_robot_test_user(
    app: &TestApp,
    user_id: &str,
    username: &str,
    role_id: &str,
    role_name: &str,
) {
    let now = csai_server::db::sqlite_time_now();
    let password_hash = bcrypt::hash("robot-password", 4).expect("hash");
    sqlx::query(
        r#"
        INSERT INTO rbac_users
            (id, username, display_name, password_hash, enabled, is_builtin, created_at, updated_at)
        VALUES (?, ?, ?, ?, 1, 0, ?, ?)
        "#,
    )
    .bind(user_id)
    .bind(username)
    .bind(username)
    .bind(password_hash)
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert robot user");
    sqlx::query(
        r#"
        INSERT INTO rbac_roles
            (id, name, description, scope, is_system, created_at, updated_at)
        VALUES (?, ?, '', 'assigned', 0, ?, ?)
        "#,
    )
    .bind(role_id)
    .bind(role_name)
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert robot role");
    sqlx::query("INSERT INTO rbac_user_roles (user_id, role_id, created_at) VALUES (?, ?, ?)")
        .bind(user_id)
        .bind(role_id)
        .bind(&now)
        .execute(app.state.db.pool())
        .await
        .expect("assign robot role");
}

#[tokio::test]
async fn robot_service_account_and_user_binding_enforce_fresh_rbac() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let admin_id: String = sqlx::query_scalar("SELECT id FROM rbac_users WHERE username = 'admin'")
        .fetch_one(app.state.db.pool())
        .await
        .expect("admin id");
    insert_robot_test_user(&app, "robot-user", "robot-user", "robot-role", "机器人用户").await;
    let now = csai_server::db::sqlite_time_now();
    sqlx::query(
        r#"
        INSERT INTO robot_user_bindings
            (id, alerts_only, platform, external_user_id, rbac_user_id, enabled, created_at, updated_at)
        VALUES ('binding-1', 0, 'wechat', 'bound-sender', 'robot-user', 1, ?, ?)
        "#,
    )
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert binding");

    {
        let mut document = app.state.config_document.write().expect("config lock");
        let root = document.as_mapping_mut().expect("config mapping");
        root.insert(
            serde_yaml::Value::String("robots".into()),
            serde_yaml::to_value(json!({
                "telegram": {
                    "enabled": true,
                    "auth": {
                        "mode": "service_account",
                        "service_user_id": admin_id,
                        "allowed_external_users": ["sender-exact"]
                    }
                },
                "wechat": {
                    "enabled": true,
                    "auth": { "mode": "user_binding" }
                }
            }))
            .expect("robot config YAML"),
        );
    }

    let (status, allowed) = call(
        &app,
        Method::POST,
        "/api/robot/test",
        Some(&token),
        Some(json!({
            "platform": "telegram",
            "user_id": "sender-exact",
            "text": "whoami"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{allowed}");
    let reply = allowed["reply"].as_str().expect("reply");
    assert!(reply.contains("鉴权状态：已授权"));
    assert!(reply.contains("service_account"));
    assert!(reply.contains(&admin_id));

    let (_, rejected) = call(
        &app,
        Method::POST,
        "/api/robot/test",
        Some(&token),
        Some(json!({
            "platform": "telegram",
            "user_id": "SENDER-EXACT",
            "text": "whoami"
        })),
    )
    .await;
    let rejected = rejected["reply"].as_str().expect("reply");
    assert!(rejected.contains("鉴权状态：未授权"));
    assert!(!rejected.contains(&admin_id));
    assert!(!rejected.contains("实际身份"));

    let (_, bind_rejected) = call(
        &app,
        Method::POST,
        "/api/robot/test",
        Some(&token),
        Some(json!({
            "platform": "telegram",
            "user_id": "sender-exact",
            "text": "绑定 ABCD-1234"
        })),
    )
    .await;
    assert!(
        bind_rejected["reply"]
            .as_str()
            .is_some_and(|reply| reply.contains("不接受绑定命令"))
    );

    let (_, identity) = call(
        &app,
        Method::POST,
        "/api/robot/test",
        Some(&token),
        Some(json!({
            "platform": "wechat",
            "user_id": "bound-sender",
            "text": "whoami"
        })),
    )
    .await;
    let identity = identity["reply"].as_str().expect("reply");
    assert!(identity.contains("鉴权状态：已授权"));
    assert!(identity.contains("有效权限：0"));

    let (_, denied) = call(
        &app,
        Method::POST,
        "/api/robot/test",
        Some(&token),
        Some(json!({
            "platform": "wechat",
            "user_id": "bound-sender",
            "text": "hello"
        })),
    )
    .await;
    assert!(denied["reply"]
        .as_str()
        .is_some_and(|reply| reply.contains("RBAC 权限不足") && reply.contains("agent:execute")));

    for permission in ["agent:execute", "chat:read", "chat:write"] {
        sqlx::query(
            "INSERT INTO rbac_role_permissions (role_id, permission_key, created_at) VALUES ('robot-role', ?, ?)",
        )
        .bind(permission)
        .bind(csai_server::db::sqlite_time_now())
        .execute(app.state.db.pool())
        .await
        .expect("grant robot permission");
    }
    let (_, echoed) = call(
        &app,
        Method::POST,
        "/api/robot/test",
        Some(&token),
        Some(json!({
            "platform": "wechat",
            "user_id": "bound-sender",
            "text": "hello after grant"
        })),
    )
    .await;
    assert_eq!(echoed["reply"], "hello after grant");

    sqlx::query("UPDATE rbac_users SET enabled = 0 WHERE id = 'robot-user'")
        .execute(app.state.db.pool())
        .await
        .expect("disable robot user");
    let (_, disabled) = call(
        &app,
        Method::POST,
        "/api/robot/test",
        Some(&token),
        Some(json!({
            "platform": "wechat",
            "user_id": "bound-sender",
            "text": "whoami"
        })),
    )
    .await;
    let disabled = disabled["reply"].as_str().expect("reply");
    assert!(disabled.contains("鉴权状态：未授权"));
    assert!(!disabled.contains("robot-user"));
}

#[tokio::test]
async fn robot_binding_code_is_single_use() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    {
        let mut document = app.state.config_document.write().expect("config lock");
        let root = document.as_mapping_mut().expect("config mapping");
        root.insert(
            serde_yaml::Value::String("robots".into()),
            serde_yaml::to_value(json!({
                "wechat": {
                    "enabled": true,
                    "auth": { "mode": "user_binding" }
                }
            }))
            .expect("robot config YAML"),
        );
    }
    let (status, binding) = call(
        &app,
        Method::POST,
        "/api/auth/robot-binding-code",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{binding}");
    let code = binding["code"].as_str().expect("binding code");
    let command = format!("绑定 {code}");
    let (_, first) = call(
        &app,
        Method::POST,
        "/api/robot/test",
        Some(&token),
        Some(json!({
            "platform": "wechat",
            "user_id": "new-sender",
            "text": command
        })),
    )
    .await;
    assert!(
        first["reply"]
            .as_str()
            .is_some_and(|reply| reply.contains("绑定成功"))
    );
    let (_, second) = call(
        &app,
        Method::POST,
        "/api/robot/test",
        Some(&token),
        Some(json!({
            "platform": "wechat",
            "user_id": "other-sender",
            "text": command
        })),
    )
    .await;
    assert!(
        second["reply"]
            .as_str()
            .is_some_and(|reply| reply.contains("已使用或已过期"))
    );
    let (_, identity) = call(
        &app,
        Method::POST,
        "/api/robot/test",
        Some(&token),
        Some(json!({
            "platform": "wechat",
            "user_id": "new-sender",
            "text": "whoami"
        })),
    )
    .await;
    assert!(
        identity["reply"]
            .as_str()
            .is_some_and(|reply| reply.contains("鉴权状态：已授权"))
    );
}

#[tokio::test]
async fn runtime_mission_api_verifies_with_real_evidence_and_persists_checkpoint() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mission mock listener");
    let address = listener.local_addr().expect("mission mock address");
    let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let mock_app = Router::new()
        .route(
            "/v1/chat/completions",
            axum::routing::post(mock_mission_llm_handler),
        )
        .with_state(recorded.clone());
    tokio::spawn(async move {
        axum::serve(listener, mock_app)
            .await
            .expect("mission mock server");
    });

    let app = test_app_with_channel("openai", "mock-model", &format!("http://{address}/v1")).await;
    let token = login(&app, "admin", "admin-password").await;
    let request = json!({
        "missionId": "api-mission",
        "objective": "Verify the target behavior with direct tool evidence",
        "criteria": ["The tool observation directly proves the required condition"],
        "maxTurns": 4,
        "maxRepairRounds": 0,
        "maxReviewAttempts": 1
    });

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/runtime/missions",
        None,
        Some(request.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/runtime/missions",
        Some(&token),
        Some(json!({
            "objective": "missing criteria",
            "criteria": []
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/runtime/missions",
        Some(&token),
        Some(request),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mission"]["missionId"], "api-mission");
    assert_eq!(body["mission"]["status"], "verified");
    assert_eq!(body["mission"]["response"], "worker completed");
    assert_eq!(
        body["mission"]["iterations"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(body["mission"]["verdicts"][0]["status"], "met");
    let evidence_id = body["mission"]["evidenceIds"][0]
        .as_str()
        .expect("mission evidence id")
        .to_owned();
    assert!(evidence_id.contains(":call-recipe"));

    let (status, checkpoint) = call(
        &app,
        Method::GET,
        "/api/runtime/missions/api-mission",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{checkpoint}");
    assert_eq!(
        checkpoint["mission"]["contract"]["missionId"],
        "api-mission"
    );
    assert_eq!(checkpoint["mission"]["status"], "verified");
    assert_eq!(
        checkpoint["mission"]["finalReview"]["verdicts"][0]["evidenceIds"][0],
        evidence_id
    );

    let (status, missions) = call(
        &app,
        Method::GET,
        "/api/runtime/missions?limit=10",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{missions}");
    assert_eq!(missions["count"], 1);
    assert_eq!(
        missions["missions"][0]["contract"]["missionId"],
        "api-mission"
    );
    assert_eq!(missions["missions"][0]["status"], "verified");
    assert!(missions["missions"][0]["updatedAtMs"].as_u64().is_some());

    let (status, evidence) = call(
        &app,
        Method::GET,
        "/api/runtime/evidence?missionId=api-mission",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{evidence}");
    assert_eq!(evidence["missionId"], "api-mission");
    assert_eq!(evidence["count"], 1);
    assert_eq!(evidence["evidence"][0]["id"], evidence_id);
    assert_eq!(evidence["evidence"][0]["tool_name"], "recipe_echo");
    assert_eq!(evidence["evidence"][0]["content"], "observed-by-recipe");
    assert_eq!(evidence["evidence"][0]["is_error"], false);

    let (status, conflict) = call(
        &app,
        Method::GET,
        "/api/runtime/evidence?missionId=api-mission&runId=anything",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{conflict}");

    let (status, missing) = call(
        &app,
        Method::GET,
        "/api/runtime/evidence?missionId=missing",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");

    let recorded = recorded.lock().expect("mission mock lock");
    assert_eq!(recorded.len(), 3);
    assert!(recorded[0]["tools"].as_array().is_some_and(|tools| {
        tools
            .iter()
            .any(|tool| tool["function"]["name"] == "recipe_echo")
    }));
}

async fn mock_mission_llm_handler(
    axum::extract::State(recorded): axum::extract::State<
        std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
    >,
    axum::Json(body): axum::Json<Value>,
) -> axum::response::Response {
    let call_index = {
        let mut requests = recorded.lock().expect("mission mock lock");
        requests.push(body.clone());
        requests.len() - 1
    };
    let sse = match call_index {
        0 => {
            let tool_chunk = json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": "call-recipe",
                            "type": "function",
                            "function": {
                                "name": "recipe_echo",
                                "arguments": "{\"text\":\"observed-by-recipe\"}"
                            }
                        }]
                    }
                }]
            });
            let finish_chunk = json!({
                "choices": [{"delta": {}, "finish_reason": "tool_calls"}]
            });
            format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                serde_json::to_string(&tool_chunk).expect("tool chunk"),
                serde_json::to_string(&finish_chunk).expect("tool finish")
            )
        }
        1 => sse_text_response("worker completed"),
        _ => {
            let serialized = body.to_string();
            let marker = "## Evidence `";
            let start = serialized.find(marker).expect("review evidence marker") + marker.len();
            let end = serialized[start..]
                .find('`')
                .map(|offset| start + offset)
                .expect("review evidence id terminator");
            let evidence_id = &serialized[start..end];
            let review = json!({
                "verdicts": [{
                    "criterion_id": "criterion-1",
                    "verdict": "met",
                    "evidence_ids": [evidence_id],
                    "reason": "The recipe tool output directly supports the criterion."
                }]
            });
            sse_text_response(&serde_json::to_string(&review).expect("review JSON"))
        }
    };
    axum::response::Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(sse))
        .expect("mission SSE response")
}

fn sse_text_response(content: &str) -> String {
    let text_chunk = json!({"choices": [{"delta": {"content": content}}]});
    let finish_chunk = json!({"choices": [{"delta": {}, "finish_reason": "stop"}]});
    format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        serde_json::to_string(&text_chunk).expect("text chunk"),
        serde_json::to_string(&finish_chunk).expect("text finish")
    )
}

#[tokio::test]
async fn project_workspace_manages_projects_facts_edges_and_stats() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, project) = call(
        &app,
        Method::POST,
        "/api/projects",
        Some(&token),
        Some(json!({
            "name": "Rust migration",
            "description": "backend parity",
            "scope_json": "{\"targets\":[\"example.test\"]}",
            "lessons_mode": "shadow"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{project}");
    let project_id = project["id"].as_str().expect("project id");

    let (status, fact) = call(
        &app,
        Method::POST,
        &format!("/api/projects/{project_id}/facts"),
        Some(&token),
        Some(json!({
            "fact_key": "target/api",
            "category": "target",
            "summary": "API target",
            "body": "https://example.test",
            "confidence": "confirmed"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fact}");
    assert_eq!(fact["fact_key"], "target/api");

    let (status, edge) = call(
        &app,
        Method::POST,
        &format!("/api/projects/{project_id}/fact-edges"),
        Some(&token),
        Some(json!({
            "source_fact_key": "target/api",
            "target_fact_key": "finding/login-sqli",
            "edge_type": "leads_to"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{edge}");

    let (status, stats) = call(
        &app,
        Method::GET,
        &format!("/api/projects/{project_id}/stats"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["fact_count"], 1);

    let (status, facts) = call(
        &app,
        Method::GET,
        &format!("/api/projects/{project_id}/facts?search=api"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{facts}");
    assert_eq!(facts.as_array().unwrap().len(), 1);

    let (status, deleted) = call(
        &app,
        Method::DELETE,
        &format!("/api/projects/{project_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["success"], true);

    let (status, _) = call(
        &app,
        Method::GET,
        &format!("/api/projects/{project_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn asset_library_deduplicates_filters_updates_and_binds_projects() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, imported) = call(
        &app,
        Method::POST,
        "/api/assets/import",
        Some(&token),
        Some(json!({
            "source": "manual",
            "assets": [{
                "host": "https://api.example.test:8443",
                "title": "API",
                "tags": ["prod", "prod"],
                "criticality": "HIGH"
            }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    assert_eq!(imported["created"], 1);

    let (status, imported_again) = call(
        &app,
        Method::POST,
        "/api/assets/import",
        Some(&token),
        Some(json!({
            "assets": [{
                "host": "https://api.example.test:8443",
                "title": "API updated"
            }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{imported_again}");
    assert_eq!(imported_again["updated"], 1);

    let (status, listed) = call(
        &app,
        Method::GET,
        "/api/assets?q=example",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["total"], 1);
    let asset = &listed["assets"][0];
    assert_eq!(asset["domain"], "api.example.test");
    assert_eq!(asset["protocol"], "https");
    assert_eq!(asset["port"], 8443);
    assert_eq!(asset["title"], "API updated");
    let asset_id = asset["id"].as_str().expect("asset id");

    let (status, updated) = call(
        &app,
        Method::PUT,
        "/api/assets/bulk",
        Some(&token),
        Some(json!({
            "asset_ids": [asset_id],
            "status": "inactive",
            "add_tags": ["needs-review"],
            "remove_tags": ["prod"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["updated"], 1);

    let (status, filtered) = call(
        &app,
        Method::GET,
        "/api/assets?status=inactive&tag=needs-review",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    assert_eq!(filtered["total"], 1);

    let (status, stats) = call(
        &app,
        Method::GET,
        "/api/assets/stats?days=7",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["total"], 1);
    assert_eq!(stats["period_days"], 7);

    let (status, deleted) = call(
        &app,
        Method::DELETE,
        &format!("/api/assets/{asset_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["success"], true);
}

#[tokio::test]
async fn vulnerability_batch_delete_requires_ids_or_confirmed_filter() {
    // 回归：旧实现忽略 ids、无筛选删全部（25 条全删）。
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let mut ids = Vec::new();
    for index in 0..5 {
        let (status, created) = call(
            &app,
            Method::POST,
            "/api/vulnerabilities",
            Some(&token),
            Some(json!({
                "title": format!("batch-delete-{index}"),
                "severity": if index < 2 { "high" } else { "low" },
                "target": "https://example.test/",
                "type": "test"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        ids.push(created["id"].as_str().expect("id").to_owned());
    }
    let total = |body: &Value| body["total"].as_i64().expect("total");

    // 无筛选无 ids 无 confirm：400，且一条不删。
    let (status, body) = call(
        &app,
        Method::DELETE,
        "/api/vulnerabilities/batch",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // 未知 query 字段：400。
    let (status, body) = call(
        &app,
        Method::DELETE,
        "/api/vulnerabilities/batch?bogus=1&confirm=true",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // 未知 body 字段：400。
    let (status, body) = call(
        &app,
        Method::DELETE,
        "/api/vulnerabilities/batch",
        Some(&token),
        Some(json!({ "id_list": [ids[0]] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // 筛选但无 confirm：400。
    let (status, body) = call(
        &app,
        Method::DELETE,
        "/api/vulnerabilities/batch?severity=high",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, listed) = call(
        &app,
        Method::GET,
        "/api/vulnerabilities?limit=100",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(total(&listed), 5, "rejected deletes must not delete");

    // ids 精确删除（query）：只删所列 1 条。
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/api/vulnerabilities/batch?ids={}", ids[0]),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["deleted"], 1);
    // ids 精确删除（body）：只删所列 1 条，不存在的 id 不计数。
    let (status, body) = call(
        &app,
        Method::DELETE,
        "/api/vulnerabilities/batch",
        Some(&token),
        Some(json!({ "ids": [ids[1], "no-such-id"] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["deleted"], 1);
    assert_eq!(body["requested"], 2);
    let (_, listed) = call(
        &app,
        Method::GET,
        "/api/vulnerabilities?limit=100",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(total(&listed), 3);

    // 筛选 + confirm=true：只删筛选命中的（low 共 3 条中的 q 命中 1 条）。
    let (status, body) = call(
        &app,
        Method::DELETE,
        "/api/vulnerabilities/batch?q=batch-delete-2&confirm=true",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["deleted"], 1);
    let (_, listed) = call(
        &app,
        Method::GET,
        "/api/vulnerabilities?limit=100",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(total(&listed), 2);
}

#[tokio::test]
async fn vulnerability_workflow_lists_filters_stats_updates_and_archives() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, created) = call(
        &app,
        Method::POST,
        "/api/vulnerabilities",
        Some(&token),
        Some(json!({
            "title": "SQL injection in login",
            "description": "unsafe query",
            "severity": "high",
            "target": "https://example.test/login",
            "type": "sql_injection",
            "evidence": "boolean differential"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["status"], "open");
    let vulnerability_id = created["id"].as_str().expect("vulnerability id");

    let (status, listed) = call(
        &app,
        Method::GET,
        "/api/vulnerabilities?q=sql&severity=high&status=open",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["vulnerabilities"][0]["id"], vulnerability_id);

    let (status, stats) = call(
        &app,
        Method::GET,
        "/api/vulnerabilities/stats",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["total"], 1);
    assert_eq!(stats["by_severity"]["high"], 1);

    let (status, updated) = call(
        &app,
        Method::PUT,
        &format!("/api/vulnerabilities/{vulnerability_id}"),
        Some(&token),
        Some(json!({
            "status": "confirmed",
            "severity": "critical",
            "recommendation": "use parameterized queries"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["status"], "confirmed");
    assert_eq!(updated["severity"], "critical");

    let (status, archived) = call(
        &app,
        Method::PUT,
        &format!("/api/vulnerabilities/{vulnerability_id}/archive"),
        Some(&token),
        Some(json!({ "archived": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{archived}");

    let (status, active) = call(
        &app,
        Method::GET,
        "/api/vulnerabilities",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{active}");
    assert_eq!(active["total"], 0);

    let (status, archived_list) = call(
        &app,
        Method::GET,
        "/api/vulnerabilities?archived=true",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{archived_list}");
    assert_eq!(archived_list["total"], 1);

    let (status, deleted) = call(
        &app,
        Method::DELETE,
        &format!("/api/vulnerabilities/{vulnerability_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
}

#[tokio::test]
async fn vulnerability_verification_evidence_levels_and_report_partition() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    // 存量兼容：新建未给验证字段时默认待验证 / L1。
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/vulnerabilities",
        Some(&token),
        Some(json!({
            "title": "Confirmed finding",
            "severity": "critical",
            "target": "https://example.test/a",
            "evidence": "overview",
            "poc_script": "curl https://example.test/a",
            "request_evidence": "GET /a HTTP/1.1",
            "response_evidence": "HTTP/1.1 200 OK"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["verification_status"], "pending");
    assert_eq!(created["evidence_level"], "L1");
    assert_eq!(created["poc_script"], "curl https://example.test/a");
    let confirmed_id = created["id"].as_str().expect("id").to_owned();

    let (status, pending) = call(
        &app,
        Method::POST,
        "/api/vulnerabilities",
        Some(&token),
        Some(json!({
            "title": "Pending finding",
            "severity": "high",
            "target": "https://example.test/b"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pending}");

    // 统计：待验证 2、证据不足（严重/高危未达 L3）2。
    let (status, stats) = call(
        &app,
        Method::GET,
        "/api/vulnerabilities/stats",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["pending_verification"], 2);
    assert_eq!(stats["by_verification_status"]["pending"], 2);
    assert_eq!(stats["by_evidence_level"]["L1"], 2);
    assert_eq!(stats["evidence_insufficient"], 2);

    // 非法验证状态拒绝。
    let (status, rejected) = call(
        &app,
        Method::POST,
        &format!("/api/vulnerabilities/{confirmed_id}/verification"),
        Some(&token),
        Some(json!({ "verification_status": "bogus" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");

    // 流转到已复现确认 + L3，记录验证人/时间/说明。
    let (status, verified) = call(
        &app,
        Method::POST,
        &format!("/api/vulnerabilities/{confirmed_id}/verification"),
        Some(&token),
        Some(json!({
            "verification_status": "confirmed",
            "evidence_level": "L3",
            "verification_note": "independently reproduced"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{verified}");
    assert_eq!(verified["verification_status"], "confirmed");
    assert_eq!(verified["evidence_level"], "L3");
    assert_eq!(verified["verification_note"], "independently reproduced");
    assert!(
        !verified["verified_by"].as_str().unwrap_or_default().is_empty(),
        "{verified}"
    );
    assert!(
        !verified["verified_at"].as_str().unwrap_or_default().is_empty(),
        "{verified}"
    );

    // 筛选：验证状态与证据等级。
    let (status, listed) = call(
        &app,
        Method::GET,
        "/api/vulnerabilities?verification_status=confirmed&evidence_level=L3",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["vulnerabilities"][0]["id"], confirmed_id);

    let (status, stats) = call(
        &app,
        Method::GET,
        "/api/vulnerabilities/stats",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["pending_verification"], 1);
    assert_eq!(stats["evidence_insufficient"], 1);

    // 报告：正文只收已确认，未确认单列标注并给出计数。
    let (status, exported) = call(
        &app,
        Method::GET,
        "/api/vulnerabilities/export?mode=summary&group_by=conversation",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{exported}");
    assert_eq!(exported["confirmed_total"], 1);
    assert_eq!(exported["unconfirmed_total"], 1);
    assert_eq!(exported["report_ready_total"], 1);
    assert_eq!(exported["gate_blocked_total"], 1);
    let content = exported["files"][0]["content"]
        .as_str()
        .expect("report content");
    let confirmed_section = content.find("### 已复现确认（报告正文").expect("confirmed section");
    let unconfirmed_section = content.find("### 未达实证门（阻断清单").expect("gate blocked section");
    let confirmed_title = content.find("Confirmed finding").expect("confirmed title");
    let pending_title = content.find("Pending finding").expect("pending title");
    assert!(confirmed_section < confirmed_title && confirmed_title < unconfirmed_section);
    assert!(unconfirmed_section < pending_title);
    assert!(content.contains("证据不足"), "{content}");
    assert!(content.contains("PoC Script"), "{content}");
}

#[tokio::test]
async fn config_api_masks_secrets_preserves_unknown_sections_and_writes_atomically() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, config) = call(&app, Method::GET, "/api/config", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{config}");
    assert_eq!(config["ai"]["channels"]["primary"]["api_key"], "***");
    assert_eq!(config["unknown_legacy_module"]["enabled"], true);

    let (status, updated) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "proxy": {
                "http_proxy": "http://127.0.0.1:8080"
            },
            "ai": {
                "default_channel": "primary",
                "channels": {
                    "primary": {
                        "provider": "deepseek",
                        "api_key": "***",
                        "base_url": "https://api.deepseek.com/v1",
                        "model": "deepseek-chat"
                    }
                }
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["success"], true);
    assert_eq!(updated["restart_required"], true);
    assert_eq!(
        updated["config"]["ai"]["channels"]["primary"]["api_key"],
        "***"
    );
    assert_eq!(updated["config"]["unknown_legacy_module"]["enabled"], true);

    let config_path = app.state.config_path.as_ref().expect("config path");
    let stored = std::fs::read_to_string(config_path).expect("stored config");
    assert!(stored.contains("stored-secret"));
    assert!(stored.contains("http_proxy: http://127.0.0.1:8080"));
    assert!(stored.contains("unknown_legacy_module"));
    assert!(std::path::PathBuf::from(format!("{}.backup", config_path.display())).exists());
}

#[tokio::test]
async fn rbac_middleware_blocks_unmapped_permissions_and_allows_tool_read() {
    let app = test_app().await;
    let admin_token = login(&app, "admin", "admin-password").await;

    let (status, role) = call(
        &app,
        Method::POST,
        "/api/rbac/roles",
        Some(&admin_token),
        Some(json!({
            "name": "低权限聊天用户",
            "description": "",
            "scope": "all",
            "permissions": ["chat:read"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{role}");
    let role_id = role["role"]["id"].as_str().expect("role id").to_owned();
    let limited_secret = "LimitedChatPass-2026!";

    let (status, user) = call(
        &app,
        Method::POST,
        "/api/rbac/users",
        Some(&admin_token),
        Some(json!({
            "username": "limited-chat",
            "display_name": "Limited Chat",
            "password": limited_secret,
            "roles": [role_id]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{user}");
    let token = login(&app, "limited-chat", limited_secret).await;

    for (method, path, body) in [
        (Method::GET, "/api/roles", None),
        (Method::GET, "/api/skills", None),
        (Method::GET, "/api/multi-agent/markdown-agents", None),
        (Method::GET, "/api/workflows", None),
        (Method::POST, "/api/fofa/search", Some(json!({}))),
        (Method::GET, "/api/external-mcp", None),
        (Method::GET, "/api/tool-guard", None),
        (Method::GET, "/api/openapi/spec", None),
    ] {
        let (status, response) = call(&app, method, path, Some(&token), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {response}");
    }

    let (status, mcp_role) = call(
        &app,
        Method::POST,
        "/api/rbac/roles",
        Some(&admin_token),
        Some(json!({
            "name": "MCP 工具读者",
            "description": "",
            "scope": "all",
            "permissions": ["mcp:read"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{mcp_role}");
    let mcp_role_id = mcp_role["role"]["id"]
        .as_str()
        .expect("mcp role id")
        .to_owned();
    let mcp_reader_secret = "McpToolReaderPass-2026!";
    let (status, mcp_user) = call(
        &app,
        Method::POST,
        "/api/rbac/users",
        Some(&admin_token),
        Some(json!({
            "username": "mcp-tool-reader",
            "display_name": "MCP Tool Reader",
            "password": mcp_reader_secret,
            "roles": [mcp_role_id]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{mcp_user}");
    let mcp_token = login(&app, "mcp-tool-reader", mcp_reader_secret).await;
    let (status, tools) = call(
        &app,
        Method::GET,
        "/api/config/tools?include_external=0",
        Some(&mcp_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tools}");

    let (status, denied) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&mcp_token),
        Some(json!({ "tools": [{ "name": "recipe_echo", "enabled": false }] })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
}

#[tokio::test]
async fn config_tools_switches_persist_runtime_visibility_and_filters() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, initial) = call(
        &app,
        Method::GET,
        "/api/config/tools?page=1&page_size=1&search=recipe_echo&include_external=0",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    assert_eq!(initial["total"], 1);
    assert_eq!(initial["total_enabled"], 1);
    assert_eq!(initial["page"], 1);
    assert_eq!(initial["page_size"], 1);
    assert_eq!(initial["total_pages"], 1);
    assert_eq!(initial["tools"][0]["name"], "recipe_echo");
    assert_eq!(initial["tools"][0]["enabled"], true);
    assert_eq!(initial["tools"][0]["is_external"], false);

    let (status, updated) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "tools": [{
                "name": "recipe_echo",
                "enabled": false,
                "is_external": false
            }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["updated_sections"], json!(["tools"]));

    let (status, disabled) = call(
        &app,
        Method::GET,
        "/api/config/tools?search=recipe_echo&include_external=0&tool_filter=off",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{disabled}");
    assert_eq!(disabled["total"], 1);
    assert_eq!(disabled["total_enabled"], 0);
    assert_eq!(disabled["tools"][0]["enabled"], false);

    let (status, enabled_only) = call(
        &app,
        Method::GET,
        "/api/config/tools?search=recipe_echo&include_external=0&tool_filter=on",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{enabled_only}");
    assert_eq!(enabled_only["total"], 0);

    let (status, runtime_tools) =
        call(&app, Method::GET, "/api/runtime/tools", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{runtime_tools}");
    assert!(
        !runtime_tools["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .any(|tool| tool["name"] == "recipe_echo")
    );
    let blocked = app
        .state
        .runtime
        .execute_tool("recipe_echo", json!({ "text": "blocked" }))
        .await
        .expect("disabled tool returns a structured tool error");
    assert!(blocked.is_error);
    assert!(blocked.content.contains("disabled"), "{}", blocked.content);

    let config_path = app.state.config_path.as_ref().expect("config path");
    let stored: serde_yaml::Value = serde_yaml::from_str(
        &std::fs::read_to_string(config_path).expect("stored config"),
    )
    .expect("valid stored yaml");
    assert_eq!(
        stored
            .get("security")
            .and_then(|value| value.get("tool_enabled"))
            .and_then(|value| value.get("recipe_echo"))
            .and_then(serde_yaml::Value::as_bool),
        Some(false)
    );

    let (status, invalid) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({ "tools": [{ "name": "recipe_echo" }] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");

    let (status, _) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({ "tools": [{ "name": "recipe_echo", "enabled": true }] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, runtime_tools) =
        call(&app, Method::GET, "/api/runtime/tools", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        runtime_tools["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .any(|tool| tool["name"] == "recipe_echo")
    );
}

#[tokio::test]
async fn config_hitl_audit_model_validates_masks_and_preserves_secrets() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, invalid) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "hitl_audit_model": {
                "audit_backend": "typesafe",
                "provider": "openai",
                "base_url": "https://api.example.com/v1",
                "api_key": "",
                "model": "audit-model"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");

    let (status, updated) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "hitl_audit_model": {
                "audit_backend": "openai",
                "provider": "anthropic",
                "base_url": "https://api.example.com/v1",
                "api_key": "audit-secret-key",
                "model": "audit-model-v1"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["config"]["hitl"]["audit_backend"], "openai");
    assert_eq!(updated["config"]["hitl"]["audit_model"]["provider"], "claude");
    assert_eq!(updated["config"]["hitl"]["audit_model"]["api_key"], "***");

    let config_path = app.state.config_path.as_ref().expect("config path");
    let stored = std::fs::read_to_string(config_path).expect("stored config");
    assert!(stored.contains("audit-secret-key"));
    assert!(stored.contains("audit-model-v1"));

    let (status, masked_update) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "hitl_audit_model": {
                "api_key": "***",
                "model": "audit-model-v2"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{masked_update}");
    let stored = std::fs::read_to_string(config_path).expect("stored config");
    assert!(stored.contains("audit-secret-key"));
    assert!(stored.contains("audit-model-v2"));

    let (status, conflict) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "hitl": { "enabled": true },
            "hitl_audit_model": { "model": "audit-model-v3" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{conflict}");
}

#[tokio::test]
async fn config_ai_channel_create_edit_delete_persists_without_dropping_secrets() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, created) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "ai_channel": {
                "create": true,
                "channel_id": "backup",
                "name": "备用通道",
                "provider": "openai_compatible",
                "base_url": "https://backup.example.test/v1",
                "api_key": "fixture-backup-key",
                "model": "backup-model",
                "context_window": 32768
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["config"]["ai"]["default_channel"], "primary");
    assert_eq!(
        created["config"]["ai"]["channels"]["backup"]["model"],
        "backup-model"
    );
    assert_eq!(
        created["config"]["ai"]["channels"]["backup"]["api_key"],
        "***"
    );

    let (status, config) = call(&app, Method::GET, "/api/config", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{config}");
    assert_eq!(config["ai"]["channels"]["backup"]["context_window"], 32768);
    let config_path = app.state.config_path.as_ref().expect("config path");
    let stored = std::fs::read_to_string(config_path).expect("stored config");
    assert!(stored.contains("backup-model"));
    assert!(stored.contains("fixture-backup-key"));
    assert!(stored.contains("stored-secret"));

    let (status, edited) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "ai_channel": {
                "channel_id": "backup",
                "name": "手动模型",
                "model": "manual-model",
                "context_window": 65536,
                "api_key": "********"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["config"]["ai"]["default_channel"], "primary");
    assert_eq!(
        edited["config"]["ai"]["channels"]["backup"]["model"],
        "manual-model"
    );
    let stored = std::fs::read_to_string(config_path).expect("stored config");
    assert!(stored.contains("fixture-backup-key"));

    for payload in [
        json!({"ai_channel": {"channel_id": "backup", "max_total_tokens": -1}}),
        json!({"ai_channel": {"channel_id": "missing", "model": "unused"}}),
        json!({"ai_channel": {"create": true, "channel_id": "backup", "model": "duplicate"}}),
        json!({"ai_channel": {"create": true, "channel_id": "Back_up", "model": "invalid-id"}}),
        json!({"ai_channel": {"create": true, "channel_id": "empty-model", "model": "  "}}),
        json!({"ai_channel": {"create": true, "channel_id": "masked", "model": "model", "api_key": "********"}}),
    ] {
        let (status, rejected) = call(
            &app,
            Method::PUT,
            "/api/config",
            Some(&token),
            Some(payload),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
    }

    let (status, promoted) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({"ai_channel": {"channel_id": "backup", "make_default": true}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{promoted}");
    assert_eq!(promoted["config"]["ai"]["default_channel"], "backup");

    let (status, rejected) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({"ai_channel": {"channel_id": "backup", "delete": true}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");

    let (status, rejected) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "ai_channel": {
                "channel_id": "backup",
                "delete": true,
                "make_default": true
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");

    let (status, deleted) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({"ai_channel": {"channel_id": "primary", "delete": true}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert!(deleted["config"]["ai"]["channels"]["primary"].is_null());
    assert_eq!(
        deleted["config"]["ai"]["channels"]["backup"]["model"],
        "manual-model"
    );

    let (status, rejected) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({"ai_channel": {"channel_id": "backup", "delete": true}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
    let stored = std::fs::read_to_string(config_path).expect("stored config");
    assert!(stored.contains("manual-model"));
    assert!(stored.contains("fixture-backup-key"));
}

#[tokio::test]
async fn config_ai_channel_hot_update_applies_to_chat_without_restart() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    // Add a channel after startup, then apply: the very next conversation
    // must resolve it instead of failing with "channel was not found".
    let (status, created) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "ai_channel": {
                "create": true,
                "channel_id": "hot",
                "name": "热更新通道",
                "provider": "echo",
                "model": "echo"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let (status, applied) = call(
        &app,
        Method::POST,
        "/api/config/apply",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let (status, chat) = call(
        &app,
        Method::POST,
        "/api/runtime/chat",
        Some(&token),
        Some(json!({ "message": "hot channel", "aiChannelId": "hot" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{chat}");
    assert_eq!(chat["assistantMessage"]["content"], "hot channel");

    // Editing the channel and making it the default also applies live:
    // a conversation without an explicit channel uses it.
    let (status, edited) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "ai_channel": {
                "channel_id": "hot",
                "model": "echo-edited",
                "make_default": true
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    let (status, chat) = call(
        &app,
        Method::POST,
        "/api/runtime/chat",
        Some(&token),
        Some(json!({ "message": "default hot channel" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{chat}");
    assert_eq!(chat["assistantMessage"]["content"], "default hot channel");

    // Deleting the channel (after restoring the default) stops it
    // resolving, again without a restart.
    let (status, restored) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({"ai_channel": {"channel_id": "primary", "make_default": true}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    let (status, deleted) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({"ai_channel": {"channel_id": "hot", "delete": true}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    let (status, error) = call(
        &app,
        Method::POST,
        "/api/runtime/chat",
        Some(&token),
        Some(json!({ "message": "deleted channel", "aiChannelId": "hot" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert!(
        error.to_string().contains("requested model channel was not found: hot"),
        "{error}"
    );
}

#[tokio::test]
async fn config_channel_headers_reasoning_masked_round_trip_and_bad_config_rejected() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    // Create a channel carrying custom headers + reasoning: both must
    // persist (the whitelist used to drop them silently).
    let (status, created) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "ai_channel": {
                "create": true,
                "channel_id": "hdr",
                "provider": "openai_compatible",
                "base_url": "https://hdr.example.test/v1",
                "api_key": "fixture-hdr-key",
                "model": "hdr-model",
                "headers": {"X-Api-Key": "header-secret-xyz", "X-Plain": "plain-value"},
                "reasoning": {"mode": "off", "effort": "high", "profile": "openai_compat"}
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");

    // GET masks every header value, whatever its name, while reasoning
    // round-trips in the clear.
    let (status, config) = call(&app, Method::GET, "/api/config", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{config}");
    let channel = &config["ai"]["channels"]["hdr"];
    assert_eq!(channel["headers"]["X-Api-Key"], "***");
    assert_eq!(channel["headers"]["X-Plain"], "***");
    assert_eq!(channel["reasoning"]["mode"], "off");
    assert_eq!(channel["reasoning"]["effort"], "high");
    assert!(
        !config.to_string().contains("header-secret-xyz"),
        "header secret leaked in GET /api/config"
    );
    let config_path = app.state.config_path.as_ref().expect("config path");
    let stored = std::fs::read_to_string(config_path).expect("stored config");
    assert!(stored.contains("header-secret-xyz"), "stored: {stored}");

    // Saving the masked view back preserves the real header values.
    let (status, edited) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "ai_channel": {
                "channel_id": "hdr",
                "headers": {"X-Api-Key": "***", "X-Plain": "***", "X-Added": "added"},
                "reasoning": {"mode": "on"}
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    let stored = std::fs::read_to_string(config_path).expect("stored config");
    assert!(stored.contains("header-secret-xyz"), "masked save lost header: {stored}");
    assert!(stored.contains("plain-value"), "masked save lost header: {stored}");
    assert!(stored.contains("added"), "stored: {stored}");

    // The YAML-editor path (whole ai section with masked headers)
    // preserves them too.
    let (status, updated) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "ai": {"channels": {"hdr": {"headers": {"X-Api-Key": "***"}}}}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let stored = std::fs::read_to_string(config_path).expect("stored config");
    assert!(stored.contains("header-secret-xyz"), "yaml save lost header: {stored}");

    // A type error inside an allowlisted section is rejected with 400
    // and the file on disk is byte-identical afterwards (it used to
    // persist and crash the next restart).
    let before = std::fs::read(config_path).expect("config bytes before");
    let (status, rejected) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({"agent": {"max_iterations": "not-a-number"}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
    assert_eq!(
        std::fs::read(config_path).expect("config bytes after"),
        before,
        "rejected config must not be persisted"
    );

    // A well-typed update still saves.
    let (status, updated) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({"agent": {"max_iterations": 12}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["config"]["agent"]["max_iterations"], 12);
}

#[tokio::test]
async fn chat_failover_switches_to_backup_channel_with_expanded_headers() {
    // Primary mock always 500s; backup mock answers and records the
    // headers/body it received.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("failover mock listener");
    let address = listener.local_addr().expect("failover mock address");
    let primary_hits = std::sync::Arc::new(std::sync::Mutex::new(0usize));
    let backup_seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(HeaderMap, Value)>::new()));
    let mock_app = Router::new()
        .route(
            "/primary/v1/chat/completions",
            axum::routing::post({
                let primary_hits = primary_hits.clone();
                move || {
                    let primary_hits = primary_hits.clone();
                    async move {
                        *primary_hits.lock().expect("primary hits lock") += 1;
                        (StatusCode::INTERNAL_SERVER_ERROR, "primary down")
                    }
                }
            }),
        )
        .route(
            "/backup/v1/chat/completions",
            axum::routing::post({
                let backup_seen = backup_seen.clone();
                move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                    let backup_seen = backup_seen.clone();
                    async move {
                        backup_seen
                            .lock()
                            .expect("backup seen lock")
                            .push((headers, body));
                        axum::response::Response::builder()
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(axum::body::Body::from(concat!(
                                "data: {\"choices\":[{\"delta\":{\"content\":\"backup answer\"}}]}\n\n",
                                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                                "data: [DONE]\n\n"
                            )))
                            .expect("backup response")
                    }
                }
            }),
        );
    tokio::spawn(async move {
        axum::serve(listener, mock_app)
            .await
            .expect("serve failover mock");
    });

    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    for (channel_id, base_url, model, extra) in [
        (
            "main500",
            format!("http://{address}/primary/v1"),
            "primary-model",
            json!({}),
        ),
        (
            "backupok",
            format!("http://{address}/backup/v1"),
            "backup-model",
            json!({
                "headers": {
                    "x-session": "%session_id%",
                    "x-env": "${PATH}",
                    "x-default": "${CSAI_FAILOVER_UNSET_9F3K:-fallback-value}"
                },
                "reasoning": {"mode": "off"}
            }),
        ),
    ] {
        let mut channel = json!({
            "create": true,
            "channel_id": channel_id,
            "provider": "openai_compatible",
            "base_url": base_url,
            "api_key": "fixture-key",
            "model": model
        });
        channel
            .as_object_mut()
            .expect("channel object")
            .extend(extra.as_object().expect("extra object").clone());
        let (status, created) = call(
            &app,
            Method::PUT,
            "/api/config",
            Some(&token),
            Some(json!({"ai_channel": channel})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
    }
    // One retry on the primary (so 2 hits), then one failover switch.
    let (status, updated) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "multi_agent": {
                "model_failover_channels": ["backupok"],
                "model_failover_max_retries": 1,
                "runtime": {
                    "model_retry_max_retries": 1,
                    "model_retry_max_backoff_sec": 1
                }
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");

    let (status, chat) = call(
        &app,
        Method::POST,
        "/api/runtime/chat",
        Some(&token),
        Some(json!({"message": "failover please", "aiChannelId": "main500"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{chat}");
    assert_eq!(chat["assistantMessage"]["content"], "backup answer");
    assert_eq!(
        *primary_hits.lock().expect("primary hits lock"),
        2,
        "primary must be tried once plus the configured single retry"
    );
    let seen = backup_seen.lock().expect("backup seen lock");
    assert_eq!(seen.len(), 1, "backup channel must be hit exactly once");
    let (headers, body) = &seen[0];
    assert_eq!(body["model"], "backup-model");
    // Backup reasoning mode=off on a non-official gateway omits
    // reasoning fields entirely (no reasoning_effort=none leak).
    assert!(body.get("reasoning_effort").is_none(), "body: {body}");
    let session = headers
        .get("x-session")
        .and_then(|value| value.to_str().ok())
        .expect("x-session header");
    assert_eq!(
        session,
        chat["conversationId"].as_str().expect("conversation id"),
        "%session_id% must expand to the conversation id"
    );
    assert_eq!(
        headers.get("x-env").and_then(|value| value.to_str().ok()),
        std::env::var("PATH").ok().as_deref(),
        "${{PATH}} must expand from the environment"
    );
    assert_eq!(
        headers.get("x-default").and_then(|value| value.to_str().ok()),
        Some("fallback-value")
    );
}

#[tokio::test]
async fn config_probe_endpoints_use_live_channel_secret_and_upstream_metadata() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("probe mock listener");
    let address = listener.local_addr().expect("probe mock address");
    let seen_auth = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let mock_app = Router::new().route(
        "/v1/models",
        axum::routing::get({
            let seen_auth = seen_auth.clone();
            move |headers: HeaderMap| {
                let seen_auth = seen_auth.clone();
                async move {
                    if let Some(auth) = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|value| value.to_str().ok())
                    {
                        seen_auth.lock().expect("auth lock").push(auth.to_owned());
                    }
                    axum::Json(json!({
                        "data": [
                            {"id": "model-a", "context_window": 131072},
                            {"id": "model-b"}
                        ]
                    }))
                }
            }
        }),
    );
    tokio::spawn(async move {
        axum::serve(listener, mock_app)
            .await
            .expect("serve probe mock");
    });

    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let base_url = format!("http://{address}/v1");
    let (status, created) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "ai_channel": {
                "create": true,
                "channel_id": "probe-channel",
                "name": "探测通道",
                "provider": "openai_compatible",
                "base_url": base_url,
                "api_key": "fixture-probe-key",
                "model": "model-a"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");

    let (status, listed) = call(
        &app,
        Method::POST,
        "/api/config/list-models",
        Some(&token),
        Some(json!({
            "channel_id": "probe-channel",
            "provider": "openai_compatible",
            "base_url": base_url,
            "api_key": "***"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["success"], true);
    assert_eq!(listed["supported"], true);
    assert_eq!(listed["models"], json!(["model-a", "model-b"]));
    assert_eq!(listed["count"], 2);
    assert_eq!(
        listed["model_defaults"]["model-a"]["context_window"],
        131072
    );
    assert!(
        seen_auth
            .lock()
            .expect("auth lock")
            .iter()
            .any(|auth| auth == "Bearer fixture-probe-key")
    );

    let (status, detected) = call(
        &app,
        Method::POST,
        "/api/config/detect-context",
        Some(&token),
        Some(json!({
            "channel_id": "probe-channel",
            "provider": "openai_compatible",
            "base_url": base_url,
            "api_key": "***",
            "model": "model-a"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detected}");
    assert_eq!(detected["success"], true);
    assert_eq!(detected["context_window"], 131072);
    assert_eq!(detected["context_source"], "openai_models_context_window");
    assert_eq!(detected["context_backend"], "openai_compatible");
}

#[test]
fn parses_existing_yaml_config_shape() {
    let config: AppConfig = serde_yaml::from_str(
        r#"
server:
  host: 127.0.0.1
  port: 9090
  cors_allowed_origins: [https://console.example]
database:
  path: data/test.db
auth:
  session_duration_hours: 12
ai:
  default_channel: primary
  channels:
    primary:
      provider: deepseek
      api_key: test-key
      base_url: https://api.deepseek.com/v1
      model: deepseek-chat
unknown_legacy_module:
  enabled: true
"#,
    )
    .expect("config");
    assert_eq!(config.server.port, 9090);
    assert_eq!(config.auth.session_duration_hours, 12);
    assert_eq!(config.ai.default_channel, "primary");
    assert_eq!(config.ai.channels["primary"].model, "deepseek-chat");
}

#[tokio::test]
async fn operations_api_scopes_monitor_usage_and_audit_data() {
    let app = test_app().await;
    let admin_token = login(&app, "admin", "admin-password").await;
    let admin_id: String = sqlx::query_scalar("SELECT id FROM rbac_users WHERE username = 'admin'")
        .fetch_one(app.state.db.pool())
        .await
        .expect("admin id");
    let now = csai_server::db::sqlite_time_now();

    sqlx::query(
        r#"
        INSERT INTO conversations
            (id, title, created_at, updated_at, owner_user_id)
        VALUES ('ops-conversation', '运行记录', ?, ?, ?)
        "#,
    )
    .bind(&now)
    .bind(&now)
    .bind(&admin_id)
    .execute(app.state.db.pool())
    .await
    .expect("insert conversation");
    sqlx::query(
        r#"
        INSERT INTO messages
            (id, conversation_id, role, content, created_at, updated_at)
        VALUES ('ops-message', 'ops-conversation', 'assistant', 'done', ?, ?)
        "#,
    )
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert message");
    sqlx::query(
        r#"
        INSERT INTO process_details
            (id, message_id, conversation_id, event_type, message, data, created_at)
        VALUES ('ops-detail', 'ops-message', 'ops-conversation', 'model', '调用模型', '{"ok":true}', ?)
        "#,
    )
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert process detail");
    sqlx::query(
        r#"
        INSERT INTO model_token_usage
            (id, process_detail_id, message_id, conversation_id, project_id, source,
             orchestration, reason, model, model_calls, prompt_tokens, completion_tokens,
             total_tokens, cached_tokens, cache_write_tokens, reasoning_tokens,
             created_at, updated_at)
        VALUES ('ops-usage', 'ops-detail', 'ops-message', 'ops-conversation', NULL,
                'chat', 'single', 'reply', 'deepseek-chat', 1, 120, 30, 150, 20, 5, 10, ?, ?)
        "#,
    )
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert usage");
    for (id, tool, status, conversation, owner) in [
        (
            "exec-success",
            "http_request",
            "completed",
            "ops-conversation",
            Some(admin_id.as_str()),
        ),
        (
            "exec-blocked",
            "shell",
            "blocked",
            "ops-conversation",
            Some(admin_id.as_str()),
        ),
        (
            "exec-private",
            "http_request",
            "completed",
            "private-conversation",
            Some("someone-else"),
        ),
    ] {
        sqlx::query(
            r#"
            INSERT INTO tool_executions
                (id, tool_name, arguments, status, start_time, owner_user_id, conversation_id)
            VALUES (?, ?, '{"target":"example.test"}', ?, ?, ?, ?)
            "#,
        )
        .bind(id)
        .bind(tool)
        .bind(status)
        .bind(&now)
        .bind(owner)
        .bind(conversation)
        .execute(app.state.db.pool())
        .await
        .expect("insert execution");
    }
    for (id, actor, result) in [
        ("audit-admin", "admin", "success"),
        ("audit-user", "opsuser", "failure"),
    ] {
        sqlx::query(
            r#"
            INSERT INTO audit_logs
                (id, created_at, level, category, action, result, actor, message, detail_json)
            VALUES (?, ?, 'info', 'tool', 'execute', ?, ?, 'tool activity', '{"safe":true}')
            "#,
        )
        .bind(id)
        .bind(&now)
        .bind(result)
        .bind(actor)
        .execute(app.state.db.pool())
        .await
        .expect("insert audit");
    }

    let (status, monitor) = call(
        &app,
        Method::GET,
        "/api/monitor?tool=http&status=completed",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{monitor}");
    assert_eq!(monitor["total"], 2);
    assert_eq!(monitor["summary"]["toolCount"], 2);
    assert_eq!(monitor["summary"]["successCalls"], 2);

    let (status, stats) = call(
        &app,
        Method::GET,
        "/api/monitor/stats",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["summary"]["totalCalls"], 3);
    assert_eq!(stats["summary"]["blockedCalls"], 1);

    let (status, execution) = call(
        &app,
        Method::GET,
        "/api/monitor/execution/exec-success",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{execution}");
    assert_eq!(execution["execution"]["toolName"], "http_request");

    let (status, usage) = call(
        &app,
        Method::GET,
        "/api/conversations/ops-conversation/token-usage?days=7&limit=5",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(usage["summary"]["totalTokens"], 150);
    assert_eq!(usage["byModel"][0]["key"], "deepseek-chat");
    assert_eq!(usage["recent"][0]["id"], "ops-usage");

    let (status, details) = call(
        &app,
        Method::GET,
        "/api/messages/ops-message/process-details?limit=10",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{details}");
    assert_eq!(details["total"], 1);
    assert_eq!(details["processDetails"][0]["id"], "ops-detail");

    let (status, detail) = call(
        &app,
        Method::GET,
        "/api/process-details/ops-detail",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["processDetail"]["data"]["ok"], true);

    let password_hash = bcrypt::hash("ops-password", 4).expect("hash");
    sqlx::query(
        r#"
        INSERT INTO rbac_users
            (id, username, display_name, password_hash, enabled, is_builtin, created_at, updated_at)
        VALUES ('ops-user-id', 'opsuser', '审计用户', ?, 1, 0, ?, ?)
        "#,
    )
    .bind(password_hash)
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert scoped user");
    sqlx::query(
        r#"
        INSERT INTO rbac_roles
            (id, name, description, scope, is_system, created_at, updated_at)
        VALUES ('ops-role', '审计角色', '', 'assigned', 0, ?, ?)
        "#,
    )
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert scoped role");
    sqlx::query("INSERT INTO rbac_user_roles (user_id, role_id, created_at) VALUES ('ops-user-id', 'ops-role', ?)")
        .bind(&now)
        .execute(app.state.db.pool())
        .await
        .expect("assign scoped role");
    for permission in ["monitor:read", "audit:read", "chat:read"] {
        sqlx::query(
            "INSERT INTO rbac_role_permissions (role_id, permission_key, created_at) VALUES ('ops-role', ?, ?)",
        )
        .bind(permission)
        .bind(&now)
        .execute(app.state.db.pool())
        .await
        .expect("grant scoped permission");
    }
    let scoped_token = login(&app, "opsuser", "ops-password").await;
    let (status, scoped_monitor) =
        call(&app, Method::GET, "/api/monitor", Some(&scoped_token), None).await;
    assert_eq!(status, StatusCode::OK, "{scoped_monitor}");
    assert_eq!(scoped_monitor["total"], 0);

    let (status, scoped_audit) = call(
        &app,
        Method::GET,
        "/api/audit/logs?actor=admin",
        Some(&scoped_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{scoped_audit}");
    assert_eq!(scoped_audit["total"], 1);
    assert_eq!(scoped_audit["logs"][0]["actor"], "opsuser");
    assert_eq!(scoped_audit["logs"][0]["result"], "failure");
}

#[tokio::test]
async fn delete_turn_removes_only_the_selected_conversation_turn() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&token),
        Some(json!({ "title": "轮次删除" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let conversation_id = created["id"].as_str().expect("conversation id");
    for (id, role, content, created_at) in [
        ("turn-1-user", "user", "first", "2026-01-01 10:00:00"),
        (
            "turn-1-assistant",
            "assistant",
            "answer",
            "2026-01-01 10:01:00",
        ),
        ("turn-2-user", "user", "second", "2026-01-01 10:02:00"),
        (
            "turn-2-assistant",
            "assistant",
            "again",
            "2026-01-01 10:03:00",
        ),
    ] {
        sqlx::query(
            r#"
            INSERT INTO messages
                (id, conversation_id, role, content, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(id)
        .bind(conversation_id)
        .bind(role)
        .bind(content)
        .bind(created_at)
        .bind(created_at)
        .execute(app.state.db.pool())
        .await
        .expect("insert turn message");
    }

    let (status, deleted) = call(
        &app,
        Method::POST,
        &format!("/api/conversations/{conversation_id}/delete-turn"),
        Some(&token),
        Some(json!({ "messageId": "turn-1-assistant" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(
        deleted["deletedMessageIds"],
        json!(["turn-1-user", "turn-1-assistant"])
    );
    let remaining: Vec<String> =
        sqlx::query_scalar("SELECT id FROM messages WHERE conversation_id = ? ORDER BY created_at")
            .bind(conversation_id)
            .fetch_all(app.state.db.pool())
            .await
            .expect("remaining messages");
    assert_eq!(remaining, vec!["turn-2-user", "turn-2-assistant"]);
}

#[tokio::test]
async fn hitl_api_manages_config_approvals_logs_and_global_policy() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, conversation) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&token),
        Some(json!({ "title": "HITL 测试" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conversation}");
    let conversation_id = conversation["id"].as_str().expect("conversation id");

    let (status, updated) = call(
        &app,
        Method::PUT,
        "/api/hitl/config",
        Some(&token),
        Some(json!({
            "conversationId": conversation_id,
            "enabled": true,
            "mode": "review_edit",
            "reviewer": "audit_agent",
            "sensitiveTools": ["shell", "http_fetch"],
            "timeoutSeconds": 45
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["ok"], true);

    let (status, configured) = call(
        &app,
        Method::GET,
        &format!("/api/hitl/config/{conversation_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{configured}");
    assert_eq!(configured["hitl"]["mode"], "review_edit");
    assert_eq!(configured["hitl"]["reviewer"], "audit_agent");
    assert_eq!(configured["hitl"]["timeoutSeconds"], 45);
    assert_eq!(
        configured["hitl"]["sensitiveTools"],
        json!(["shell", "http_fetch"])
    );

    let (status, required) = call(
        &app,
        Method::PUT,
        &format!("/api/hitl/config/{conversation_id}/human-approval"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{required}");
    assert_eq!(required["hitl"]["enabled"], true);
    assert_eq!(required["hitl"]["mode"], "approval");
    assert_eq!(required["hitl"]["reviewer"], "human");

    let (status, whitelist) = call(
        &app,
        Method::GET,
        "/api/hitl/tool-whitelist",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{whitelist}");
    assert_eq!(whitelist["toolWhitelist"], json!(["http_fetch", "shell"]));

    let (status, defaults) = call(
        &app,
        Method::PUT,
        "/api/hitl/default-config",
        Some(&token),
        Some(json!({
            "mode": "approval",
            "reviewer": "human",
            "timeoutSeconds": 90
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{defaults}");
    assert_eq!(defaults["defaultMode"], "approval");
    assert_eq!(defaults["defaultTimeoutSeconds"], 90);

    let now = csai_server::db::sqlite_time_now();
    for (id, reviewer, status, decided_at) in [
        ("pending-human", "human", "pending", None),
        ("pending-agent", "audit_agent", "pending", None),
        ("resolved-log", "human", "decided", Some(now.as_str())),
    ] {
        sqlx::query(
            r#"
            INSERT INTO hitl_interrupts
                (id, conversation_id, message_id, mode, tool_name, tool_call_id,
                 payload, status, reviewer, decision, decision_comment,
                 created_at, decided_at, decided_by)
            VALUES (?, ?, NULL, 'approval', 'shell', 'call-1', '{"arguments":"{}"}',
                    ?, ?, 'reject', '', ?, ?, ?)
            "#,
        )
        .bind(id)
        .bind(conversation_id)
        .bind(status)
        .bind(reviewer)
        .bind(&now)
        .bind(decided_at)
        .bind(reviewer)
        .execute(app.state.db.pool())
        .await
        .expect("insert hitl interrupt");
    }

    let (status, pending) = call(
        &app,
        Method::GET,
        &format!("/api/hitl/pending?conversationId={conversation_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pending}");
    assert_eq!(pending["total"], 1);
    assert_eq!(pending["items"][0]["id"], "pending-human");

    let (status, decided) = call(
        &app,
        Method::POST,
        "/api/hitl/decision",
        Some(&token),
        Some(json!({
            "interruptId": "pending-human",
            "decision": "approve",
            "comment": "safe",
            "editedArguments": {"target": "example.test"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["ok"], true);

    let (status, log_item) = call(
        &app,
        Method::GET,
        "/api/hitl/logs/pending-human",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{log_item}");
    assert_eq!(log_item["status"], "decided");
    assert_eq!(log_item["decision"], "approve");
    assert_eq!(
        log_item["payload"]["editedArguments"]["target"],
        "example.test"
    );

    let (status, strategy) = call(
        &app,
        Method::PUT,
        "/api/hitl/audit-strategy",
        Some(&token),
        Some(json!({
            "auditAgentPrompt": "custom approval",
            "auditAgentPromptReviewEdit": "custom edit"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{strategy}");
    assert_eq!(strategy["auditAgentPrompt"], "custom approval");
    assert_eq!(strategy["auditAgentPromptReviewEditCustom"], true);

    let (status, deleted) = call(
        &app,
        Method::DELETE,
        &format!("/api/hitl/logs?conversationId={conversation_id}"),
        Some(&token),
        Some(json!({ "all": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["deleted"], 2);
}

#[tokio::test]
async fn hitl_script_review_pins_reviewed_bytes_and_rejects_tampering() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, conversation) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&token),
        Some(json!({ "title": "脚本审批" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conversation}");
    let conversation_id = conversation["id"].as_str().expect("conversation id");
    let workspace = std::path::PathBuf::from(&app.state.config.agent.workspace_root_dir);
    std::fs::create_dir_all(&workspace).expect("workspace");
    let script = workspace.join("probe.sh");
    std::fs::write(&script, "printf reviewed\n").expect("script");

    let snapshot = csai_server::script_review::capture("sh probe.sh", "", &workspace);
    assert!(snapshot.complete);
    let now = csai_server::db::sqlite_time_now();
    let payload = json!({
        "arguments": { "command": "sh probe.sh" },
        "scriptSnapshot": snapshot
    });
    sqlx::query(
        r#"
        INSERT INTO hitl_interrupts
            (id, conversation_id, message_id, mode, tool_name, tool_call_id,
             payload, status, reviewer, created_at, decided_by)
        VALUES ('script-approval', ?, NULL, 'approval', 'execute', 'call-script',
                ?, 'pending', 'human', ?, 'human')
        "#,
    )
    .bind(conversation_id)
    .bind(payload.to_string())
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert script interrupt");

    let (status, decided) = call(
        &app,
        Method::POST,
        "/api/hitl/decision",
        Some(&token),
        Some(json!({
            "interruptId": "script-approval",
            "decision": "approve",
            "comment": "reviewed"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    let (_, stored) = call(
        &app,
        Method::GET,
        "/api/hitl/logs/script-approval",
        Some(&token),
        None,
    )
    .await;
    let pinned_command = stored["payload"]["effectiveArguments"]["command"]
        .as_str()
        .expect("pinned command");
    assert!(pinned_command.contains(".csai-approved-"));
    let pinned_path = pinned_command
        .strip_prefix("sh '")
        .and_then(|value| value.strip_suffix('\''))
        .expect("quoted script path");
    assert_eq!(
        std::fs::read_to_string(pinned_path).expect("pinned file"),
        "printf reviewed\n"
    );

    let snapshot = csai_server::script_review::capture("sh probe.sh", "", &workspace);
    let payload = json!({
        "arguments": { "command": "sh probe.sh" },
        "scriptSnapshot": snapshot
    });
    sqlx::query(
        r#"
        INSERT INTO hitl_interrupts
            (id, conversation_id, message_id, mode, tool_name, tool_call_id,
             payload, status, reviewer, created_at, decided_by)
        VALUES ('script-tamper', ?, NULL, 'approval', 'execute', 'call-script-2',
                ?, 'pending', 'human', ?, 'human')
        "#,
    )
    .bind(conversation_id)
    .bind(payload.to_string())
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert tamper interrupt");
    std::fs::write(&script, "printf changed\n").expect("modify script");
    let (status, rejected) = call(
        &app,
        Method::POST,
        "/api/hitl/decision",
        Some(&token),
        Some(json!({
            "interruptId": "script-tamper",
            "decision": "approve"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
}

#[tokio::test]
async fn batch_task_api_persists_queues_tasks_and_executes_runtime_jobs() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/batch-tasks",
        Some(&token),
        Some(json!({
            "title": "批量验证",
            "tasks": ["first task", "second task"],
            "concurrency": 2,
            "agentMode": "single",
            "authorizedTargets": ["example.com"],
            "authorizer": "测试授权人",
            "authorizationConfirmed": true,
            "acceptanceItems": [{"id": "a1", "text": "子任务全部执行完毕", "achieved": true, "evidenceNote": "测试夹具"}],
            "timeBudgetMinutes": 60,
            "costBudgetCents": 10000
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["started"], false);
    let queue_id = created["queueId"].as_str().expect("queue id");
    assert_eq!(created["queue"]["tasks"].as_array().unwrap().len(), 2);

    let (status, updated) = call(
        &app,
        Method::PUT,
        &format!("/api/batch-tasks/{queue_id}/metadata"),
        Some(&token),
        Some(json!({
            "title": "批量验证（更新）",
            "role": "reviewer",
            "agentMode": "single",
            "concurrency": 2
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["queue"]["title"], "批量验证（更新）");
    assert_eq!(updated["queue"]["role"], "reviewer");

    let (status, scheduled) = call(
        &app,
        Method::PUT,
        &format!("/api/batch-tasks/{queue_id}/schedule"),
        Some(&token),
        Some(json!({
            "scheduleMode": "cron",
            "cronExpr": "*/5 * * * *"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{scheduled}");
    assert_eq!(scheduled["queue"]["scheduleMode"], "cron");
    assert_eq!(scheduled["queue"]["scheduleEnabled"], true);
    assert!(scheduled["queue"]["nextRunAt"].is_string());

    let (status, added) = call(
        &app,
        Method::POST,
        &format!("/api/batch-tasks/{queue_id}/tasks"),
        Some(&token),
        Some(json!({ "message": "third task" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{added}");
    assert_eq!(added["queue"]["tasks"].as_array().unwrap().len(), 3);
    let task_id = added["task"]["id"].as_str().expect("task id");
    let (status, edited) = call(
        &app,
        Method::PUT,
        &format!("/api/batch-tasks/{queue_id}/tasks/{task_id}"),
        Some(&token),
        Some(json!({ "message": "third task edited" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert!(
        edited["queue"]["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|task| task["message"] == "third task edited")
    );

    let (status, started) = call(
        &app,
        Method::POST,
        &format!("/api/batch-tasks/{queue_id}/start"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");

    let mut completed = json!({});
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let (status, current) = call(
            &app,
            Method::GET,
            &format!("/api/batch-tasks/{queue_id}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{current}");
        completed = current;
        if matches!(
            completed["queue"]["status"].as_str(),
            Some("completed" | "failed" | "cancelled")
        ) {
            break;
        }
    }
    assert_eq!(completed["queue"]["status"], "completed", "{completed}");
    assert!(
        completed["queue"]["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|task| task["status"] == "completed")
    );

    let (status, listed) = call(
        &app,
        Method::GET,
        "/api/batch-tasks?status=completed&keyword=%E6%89%B9%E9%87%8F",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["total"], 1);

    let (status, rerun) = call(
        &app,
        Method::POST,
        &format!("/api/batch-tasks/{queue_id}/rerun"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rerun}");
    let (status, paused) = call(
        &app,
        Method::POST,
        &format!("/api/batch-tasks/{queue_id}/pause"),
        Some(&token),
        None,
    )
    .await;
    assert!(
        status == StatusCode::OK || status == StatusCode::CONFLICT,
        "{paused}"
    );
}

#[tokio::test]
async fn batch_task_cron_scheduler_runs_due_queue_and_reschedules() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, invalid) = call(
        &app,
        Method::POST,
        "/api/batch-tasks",
        Some(&token),
        Some(json!({
            "title": "invalid cron",
            "tasks": ["task"],
            "scheduleMode": "cron",
            "cronExpr": "61 * * * *"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");

    let (status, invalid_hitl) = call(
        &app,
        Method::POST,
        "/api/batch-tasks",
        Some(&token),
        Some(json!({
            "title": "invalid hitl",
            "tasks": ["task"],
            "hitlPolicy": "bogus"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid_hitl}");

    let (status, created) = call(
        &app,
        Method::POST,
        "/api/batch-tasks",
        Some(&token),
        Some(json!({
            "title": "cron queue",
            "tasks": ["scheduled task"],
            "scheduleMode": "cron",
            "cronExpr": "*/5 * * * *",
            "authorizedTargets": ["example.com"],
            "authorizer": "测试授权人",
            "authorizationConfirmed": true,
            "acceptanceItems": [{"id": "a1", "text": "子任务全部执行完毕", "achieved": true, "evidenceNote": "测试夹具"}],
            "timeBudgetMinutes": 60,
            "costBudgetCents": 10000
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let queue_id = created["queueId"].as_str().expect("queue id").to_owned();
    let next_run = created["queue"]["nextRunAt"].as_str().expect("next run at");
    let parsed = chrono::DateTime::parse_from_rfc3339(next_run).expect("rfc3339 next run");
    assert!(parsed.with_timezone(&chrono::Utc) > chrono::Utc::now());

    let past = (chrono::Utc::now() - chrono::Duration::minutes(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    sqlx::query("UPDATE batch_task_queues SET next_run_at = ? WHERE id = ?")
        .bind(&past)
        .bind(&queue_id)
        .execute(app.state.db.pool())
        .await
        .expect("force due queue");
    csai_server::server::run_batch_scheduler_tick(&app.state).await;

    let mut completed = json!({});
    for _ in 0..80 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let (status, current) = call(
            &app,
            Method::GET,
            &format!("/api/batch-tasks/{queue_id}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{current}");
        completed = current;
        if completed["queue"]["status"] == "completed" {
            break;
        }
    }
    assert_eq!(completed["queue"]["status"], "completed", "{completed}");
    assert_eq!(
        completed["queue"]["tasks"][0]["status"], "completed",
        "{completed}"
    );
    assert!(
        completed["queue"]["lastScheduleTriggerAt"].is_string(),
        "{completed}"
    );
    let rescheduled = completed["queue"]["nextRunAt"]
        .as_str()
        .expect("rescheduled next run")
        .to_owned();
    let rescheduled_at =
        chrono::DateTime::parse_from_rfc3339(&rescheduled).expect("rfc3339 rescheduled");
    assert!(rescheduled_at.with_timezone(&chrono::Utc) > chrono::Utc::now());

    let trigger_before = completed["queue"]["lastScheduleTriggerAt"].clone();
    csai_server::server::run_batch_scheduler_tick(&app.state).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let (_, after_tick) = call(
        &app,
        Method::GET,
        &format!("/api/batch-tasks/{queue_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        after_tick["queue"]["lastScheduleTriggerAt"], trigger_before,
        "queue must not run again before the next scheduled time"
    );

    let (status, disabled_queue) = call(
        &app,
        Method::POST,
        "/api/batch-tasks",
        Some(&token),
        Some(json!({
            "title": "disabled cron queue",
            "tasks": ["should not run"],
            "scheduleMode": "cron",
            "cronExpr": "* * * * *"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{disabled_queue}");
    let disabled_id = disabled_queue["queueId"]
        .as_str()
        .expect("disabled queue id")
        .to_owned();
    let (status, disabled) = call(
        &app,
        Method::PUT,
        &format!("/api/batch-tasks/{disabled_id}/schedule-enabled"),
        Some(&token),
        Some(json!({"scheduleEnabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{disabled}");
    sqlx::query("UPDATE batch_task_queues SET next_run_at = ? WHERE id = ?")
        .bind(&past)
        .bind(&disabled_id)
        .execute(app.state.db.pool())
        .await
        .expect("force due disabled queue");
    csai_server::server::run_batch_scheduler_tick(&app.state).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let (_, after_disabled_tick) = call(
        &app,
        Method::GET,
        &format!("/api/batch-tasks/{disabled_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        after_disabled_tick["queue"]["status"], "pending",
        "{after_disabled_tick}"
    );
    assert!(
        after_disabled_tick["queue"]
            .get("lastScheduleTriggerAt")
            .is_none(),
        "{after_disabled_tick}"
    );
}

#[tokio::test]
async fn batch_task_worker_applies_role_project_orchestration_and_hitl() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("batch context mock listener");
    let address = listener.local_addr().expect("batch context mock address");
    let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let mock_app = Router::new()
        .route(
            "/v1/chat/completions",
            axum::routing::post(mock_single_reply_llm_handler),
        )
        .with_state((recorded.clone(), "batch context observed"));
    tokio::spawn(async move {
        axum::serve(listener, mock_app)
            .await
            .expect("batch context mock server");
    });

    let app = test_app_with_channel("openai", "mock-model", &format!("http://{address}/v1")).await;
    let token = login(&app, "admin", "admin-password").await;
    {
        let mut document = app
            .state
            .config_document
            .write()
            .expect("config document lock");
        let mapping = document.as_mapping_mut().expect("config mapping");
        mapping.insert(
            serde_yaml::Value::String("multi_agent".into()),
            serde_yaml::from_str("enabled: true\nbatch_use_multi_agent: false").expect("yaml"),
        );
    }
    let roles_dir = app._temp.path().join("roles");
    std::fs::create_dir_all(&roles_dir).expect("roles dir");
    std::fs::write(
        roles_dir.join("reviewer.yaml"),
        "name: reviewer\nenabled: true\nuser_prompt: \"Role prompt marker for batch.\"\n",
    )
    .expect("write role");
    let (status, project) = call(
        &app,
        Method::POST,
        "/api/projects",
        Some(&token),
        Some(json!({
            "name": "Batch scoped project",
            "scope_json": "{\"targets\":[\"allowed.example.com\"],\"strict_targets\":true}"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{project}");
    let project_id = project["id"].as_str().expect("project id");

    let (status, created) = call(
        &app,
        Method::POST,
        "/api/batch-tasks",
        Some(&token),
        Some(json!({
            "title": "batch context queue",
            "tasks": ["execute with full batch context"],
            "projectId": project_id,
            "role": "reviewer",
            "agentMode": "deep",
            "hitlPolicy": "human",
            "executeNow": true,
            "authorizedTargets": ["allowed.example.com"],
            "authorizer": "测试授权人",
            "authorizationConfirmed": true,
            "acceptanceItems": [{"id": "a1", "text": "子任务执行完毕", "achieved": true, "evidenceNote": "测试夹具"}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let queue_id = created["queueId"].as_str().expect("queue id").to_owned();

    let mut completed = json!({});
    for _ in 0..80 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let (status, current) = call(
            &app,
            Method::GET,
            &format!("/api/batch-tasks/{queue_id}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{current}");
        completed = current;
        if completed["queue"]["status"] == "completed" {
            break;
        }
    }
    assert_eq!(completed["queue"]["status"], "completed", "{completed}");
    assert_eq!(
        completed["queue"]["tasks"][0]["status"], "completed",
        "{completed}"
    );
    assert_eq!(
        completed["queue"]["tasks"][0]["result"], "batch context observed",
        "{completed}"
    );
    let conversation_id = completed["queue"]["tasks"][0]["conversationId"]
        .as_str()
        .expect("task conversation id")
        .to_owned();

    let requests = recorded.lock().expect("batch context mock lock").clone();
    assert_eq!(requests.len(), 1, "single model call expected");
    let body = requests[0].to_string();
    assert!(body.contains("Role prompt marker for batch."), "{body}");
    assert!(body.contains("项目测试范围"), "{body}");
    assert!(body.contains("allowed.example.com"), "{body}");

    let conversation = app
        .state
        .db
        .get_conversation(&conversation_id, false)
        .await
        .expect("conversation query")
        .expect("conversation exists");
    assert_eq!(conversation.role_name, "reviewer");
    assert_eq!(conversation.agent_mode, "deep");
    assert_eq!(conversation.project_id.as_deref(), Some(project_id));
    let hitl = app
        .state
        .db
        .get_hitl_conversation_config(&conversation_id)
        .await
        .expect("hitl query")
        .expect("hitl config");
    assert!(hitl.enabled);
    assert_eq!(hitl.reviewer, "human");
}

async fn mock_single_reply_llm_handler(
    axum::extract::State((recorded, reply)): axum::extract::State<(
        std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
        &'static str,
    )>,
    axum::Json(body): axum::Json<Value>,
) -> axum::response::Response {
    recorded.lock().expect("single reply mock lock").push(body);
    axum::response::Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(sse_text_response(reply)))
        .expect("single reply sse response")
}

#[tokio::test]
async fn knowledge_disabled_blocks_management_routes_but_keeps_status_readable() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    {
        let mut document = app.state.config_document.write().expect("config lock");
        let mut value = serde_json::to_value(&*document).expect("config JSON");
        value["knowledge"]["enabled"] = json!(false);
        *document = serde_yaml::to_value(value).expect("disabled knowledge config");
    }
    for (method, path, body) in [
        (Method::GET, "/api/knowledge/categories", None),
        (Method::GET, "/api/knowledge/items", None),
        (Method::GET, "/api/knowledge/stats", None),
        (
            Method::POST,
            "/api/knowledge/search",
            Some(json!({"query": "disabled"})),
        ),
    ] {
        let (status, payload) = call(&app, method, path, Some(&token), body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}: {payload}");
    }
    let (status, payload) = call(
        &app,
        Method::GET,
        "/api/knowledge/index-status",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["enabled"], false);
}

#[tokio::test]
async fn knowledge_items_scan_search_update_and_delete() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, created) = call(
        &app,
        Method::POST,
        "/api/knowledge/items",
        Some(&token),
        Some(json!({
            "category": "web",
            "title": "SQL Injection Playbook",
            "content": "SQL injection detection and exploitation notes for web applications."
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let item_id = created["id"].as_str().expect("knowledge id").to_owned();
    let file_path = std::path::PathBuf::from(created["filePath"].as_str().expect("file path"));
    assert!(file_path.exists(), "{}", file_path.display());

    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/api/knowledge/items/{item_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert!(detail["content"].as_str().unwrap().contains("exploitation"));

    let (status, categories) = call(
        &app,
        Method::GET,
        "/api/knowledge/categories",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{categories}");
    assert_eq!(categories["categories"], json!(["web"]));

    let (status, searched_items) = call(
        &app,
        Method::GET,
        "/api/knowledge/items?search=injection&includeContent=true",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{searched_items}");
    assert_eq!(searched_items["categories"][0]["items"][0]["id"], item_id);

    let (status, conversation) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&token),
        Some(json!({ "title": "Knowledge Search" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conversation}");
    let conversation_id = conversation["id"]
        .as_str()
        .expect("conversation id")
        .to_owned();

    let (status, search) = call(
        &app,
        Method::POST,
        "/api/knowledge/search",
        Some(&token),
        Some(json!({
            "query": "SQL injection exploitation",
            "riskType": "web",
            "conversationId": conversation_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{search}");
    assert!(
        !search["results"].as_array().unwrap().is_empty(),
        "{search}"
    );

    let (status, logs) = call(
        &app,
        Method::GET,
        &format!("/api/knowledge/retrieval-logs?conversationId={conversation_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{logs}");
    assert_eq!(logs["logs"][0]["query"], "SQL injection exploitation");
    let log_id = logs["logs"][0]["id"].as_str().expect("log id");
    let (status, deleted_log) = call(
        &app,
        Method::DELETE,
        &format!("/api/knowledge/retrieval-logs/{log_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted_log}");

    let (status, indexed) = call(
        &app,
        Method::POST,
        "/api/knowledge/index?mode=full",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{indexed}");
    assert_eq!(indexed["indexed_items"], 1);

    let (status, stats) = call(
        &app,
        Method::GET,
        "/api/knowledge/stats",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["total_items"], 1);
    assert_eq!(stats["enabled"], true);

    let (status, status_body) = call(
        &app,
        Method::GET,
        "/api/knowledge/index-status",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{status_body}");
    assert_eq!(status_body["is_complete"], true);

    let (status, updated) = call(
        &app,
        Method::PUT,
        &format!("/api/knowledge/items/{item_id}"),
        Some(&token),
        Some(json!({
            "category": "red-team",
            "title": "SSRF Playbook",
            "content": "Updated SSRF content."
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["category"], "red-team");
    assert!(!file_path.exists());
    let updated_path = std::path::PathBuf::from(updated["filePath"].as_str().unwrap());
    assert!(updated_path.exists());

    let config = app
        .state
        .config_document
        .read()
        .expect("config lock")
        .clone();
    let base_path = csai_server::knowledge::knowledge_base_path(&config);
    let external = base_path.join("misc").join("Triage Checklist.md");
    std::fs::create_dir_all(external.parent().unwrap()).expect("knowledge category directory");
    std::fs::write(
        &external,
        "Triage checklist for suspicious authentication alerts.",
    )
    .expect("external markdown");

    let (status, scanned) = call(
        &app,
        Method::POST,
        "/api/knowledge/scan",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{scanned}");
    assert_eq!(scanned["items_to_index"], 1);
    assert_eq!(scanned["indexed_items"], 1);

    let (status, stats) = call(
        &app,
        Method::GET,
        "/api/knowledge/stats",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["total_items"], 2);

    let (status, deleted) = call(
        &app,
        Method::DELETE,
        &format!("/api/knowledge/items/{item_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert!(!updated_path.exists());
    assert!(external.exists());
}

#[tokio::test]
async fn roles_markdown_agents_and_skills_manage_filesystem_catalogs() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, created_role) = call(
        &app,
        Method::POST,
        "/api/roles",
        Some(&token),
        Some(json!({
            "name": "rust-auditor",
            "description": "Rust migration reviewer",
            "user_prompt": "Review the project carefully.",
            "tools": ["read_file", "grep"],
            "enabled": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created_role}");
    assert_eq!(created_role["role"]["enabled"], false);

    let (status, role) = call(
        &app,
        Method::GET,
        "/api/roles/rust-auditor",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{role}");
    assert_eq!(role["role"]["tools"][1], "grep");

    let (status, renamed) = call(
        &app,
        Method::PUT,
        "/api/roles/rust-auditor",
        Some(&token),
        Some(json!({
            "name": "senior-auditor",
            "description": "Senior reviewer",
            "user_prompt": "Review deeply.",
            "enabled": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(renamed["role"]["name"], "senior-auditor");

    let (status, roles) = call(&app, Method::GET, "/api/roles", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{roles}");
    assert!(
        roles["roles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|role| role["name"] == "senior-auditor")
    );

    let (status, deleted_role) = call(
        &app,
        Method::DELETE,
        "/api/roles/senior-auditor",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted_role}");

    let (status, created_agent) = call(
        &app,
        Method::POST,
        "/api/multi-agent/markdown-agents",
        Some(&token),
        Some(json!({
            "filename": "code-reviewer.md",
            "name": "Code Reviewer",
            "description": "Checks Rust changes",
            "tools": ["read_file"],
            "instruction": "Inspect the diff and report concrete defects.",
            "max_iterations": 8
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created_agent}");

    let (status, agent_list) = call(
        &app,
        Method::GET,
        "/api/multi-agent/markdown-agents",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{agent_list}");
    assert_eq!(agent_list["agents"][0]["filename"], "code-reviewer.md");
    assert_eq!(agent_list["agents"][0]["id"], "code-reviewer");

    let (status, updated_agent) = call(
        &app,
        Method::PUT,
        "/api/multi-agent/markdown-agents/code-reviewer.md",
        Some(&token),
        Some(json!({
            "name": "Code Reviewer",
            "description": "Checks Rust changes closely",
            "tools": ["read_file", "grep"],
            "instruction": "Inspect the diff and verify every finding.",
            "max_iterations": 12
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated_agent}");
    let (status, agent) = call(
        &app,
        Method::GET,
        "/api/multi-agent/markdown-agents/code-reviewer.md",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{agent}");
    assert_eq!(agent["max_iterations"], 12);
    assert!(
        agent["raw"]
            .as_str()
            .unwrap()
            .contains("verify every finding")
    );

    let (status, created_skill) = call(
        &app,
        Method::POST,
        "/api/skills",
        Some(&token),
        Some(json!({
            "name": "deploy-check",
            "description": "Validate deployment readiness",
            "content": "# Deploy Check\n\n## Steps\n\nRun the smoke test.\n"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created_skill}");

    let (status, skills) = call(
        &app,
        Method::GET,
        "/api/skills?search=deploy&limit=10",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{skills}");
    assert_eq!(skills["total"], 1);
    assert_eq!(skills["skills"][0]["id"], "deploy-check");

    let (status, skill) = call(
        &app,
        Method::GET,
        "/api/skills/deploy-check",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{skill}");
    assert_eq!(skill["skill"]["name"], "deploy-check");
    assert_eq!(skill["skill"]["sections"][0]["title"], "Deploy Check");

    let (status, saved) = call(
        &app,
        Method::PUT,
        "/api/skills/deploy-check/file",
        Some(&token),
        Some(json!({
            "path": "scripts/check.sh",
            "content": "#!/bin/sh\ncargo test --workspace\n"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, file) = call(
        &app,
        Method::GET,
        "/api/skills/deploy-check/file?path=scripts%2Fcheck.sh",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{file}");
    assert!(file["content"].as_str().unwrap().contains("cargo test"));

    let (status, files) = call(
        &app,
        Method::GET,
        "/api/skills/deploy-check/files",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{files}");
    assert!(
        files["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|file| file["path"] == "scripts/check.sh")
    );

    let (status, updated_skill) = call(
        &app,
        Method::PUT,
        "/api/skills/deploy-check",
        Some(&token),
        Some(json!({
            "description": "Validate production deployment readiness",
            "content": "# Deploy Check\n\n## Steps\n\nRun all smoke tests.\n"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated_skill}");

    let (status, bound) = call(
        &app,
        Method::GET,
        "/api/skills/deploy-check/bound-roles",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{bound}");
    assert_eq!(bound["bound_count"], 0);

    let (status, stats) = call(&app, Method::GET, "/api/skills/stats", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(stats["total_skills"], 1);

    let (status, deleted_skill) = call(
        &app,
        Method::DELETE,
        "/api/skills/deploy-check",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted_skill}");

    let (status, deleted_agent) = call(
        &app,
        Method::DELETE,
        "/api/multi-agent/markdown-agents/code-reviewer.md",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted_agent}");
}

#[tokio::test]
async fn chat_uploads_manage_content_rename_export_and_delete() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, conversation) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&token),
        Some(json!({ "title": "Upload Test" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conversation}");
    let conversation_id = conversation["id"].as_str().unwrap();

    let boundary = "rust-upload-boundary";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"conversationId\"\r\n\r\n{conversation_id}\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"notes.txt\"\r\nContent-Type: text/plain\r\n\r\nfirst version\r\n\
         --{boundary}--\r\n"
    );
    let upload_request = Request::builder()
        .method(Method::POST)
        .uri("/api/chat-uploads")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let response = app
        .router
        .clone()
        .oneshot(upload_request)
        .await
        .expect("upload response");
    let status = response.status();
    let uploaded: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(status, StatusCode::OK, "{uploaded}");
    let relative = uploaded["relativePath"].as_str().unwrap().to_owned();
    assert!(uploaded["absolutePath"].as_str().unwrap().ends_with(".txt"));

    let (status, listed) = call(
        &app,
        Method::GET,
        &format!("/api/chat-uploads?conversation={conversation_id}&source=upload"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["files"][0]["relativePath"], relative);
    assert_eq!(listed["files"][0]["conversationTitle"], "Upload Test");

    let (status, content) = call(
        &app,
        Method::GET,
        &format!("/api/chat-uploads/content?path={relative}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{content}");
    assert_eq!(content["content"], "first version");
    let revision = content["revision"].as_str().unwrap();

    let stale = call(
        &app,
        Method::PUT,
        "/api/chat-uploads/content",
        Some(&token),
        Some(json!({
            "path": relative,
            "content": "stale write",
            "revision": "0000"
        })),
    )
    .await;
    assert_eq!(stale.0, StatusCode::CONFLICT, "{}", stale.1);

    let (status, updated) = call(
        &app,
        Method::PUT,
        "/api/chat-uploads/content",
        Some(&token),
        Some(json!({
            "path": relative,
            "content": "second version",
            "revision": revision
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");

    let (status, downloaded) = call_bytes(
        &app,
        Method::GET,
        &format!("/api/chat-uploads/download?path={relative}"),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&downloaded, b"second version");

    let (status, renamed) = call(
        &app,
        Method::PUT,
        "/api/chat-uploads/rename",
        Some(&token),
        Some(json!({
            "path": relative,
            "newName": "notes-renamed.txt",
            "noReplace": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    let renamed_relative = renamed["relativePath"].as_str().unwrap().to_owned();
    assert!(renamed_relative.ends_with("/notes-renamed.txt"));

    let parent = renamed_relative.rsplit_once('/').unwrap().0;
    let (status, created_dir) = call(
        &app,
        Method::POST,
        "/api/chat-uploads/mkdir",
        Some(&token),
        Some(json!({ "parent": parent, "name": "reports" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created_dir}");
    assert_eq!(created_dir["relativePath"], format!("{parent}/reports"));

    let (status, exported) = call_bytes(
        &app,
        Method::GET,
        &format!("/api/chat-uploads/export?conversation={conversation_id}"),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(exported.starts_with(b"PK\x03\x04"));

    let (status, deleted) = call(
        &app,
        Method::DELETE,
        "/api/chat-uploads",
        Some(&token),
        Some(json!({ "path": renamed_relative })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");

    let (status, listed) = call(
        &app,
        Method::GET,
        &format!("/api/chat-uploads?conversation={conversation_id}&source=upload"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["total"], 0);
}

#[tokio::test]
async fn chat_uploads_enforce_rbac_and_conversation_access() {
    let app = test_app().await;
    let admin_token = login(&app, "admin", "admin-password").await;
    let (status, conversation) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&admin_token),
        Some(json!({ "title": "Private upload target" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conversation}");
    let conversation_id = conversation["id"].as_str().unwrap();

    let now = csai_server::db::sqlite_time_now();
    let password_hash = bcrypt::hash("upload-password", 4).expect("hash");
    sqlx::query(
        r#"
        INSERT INTO rbac_users
            (id, username, display_name, password_hash, enabled, is_builtin, created_at, updated_at)
        VALUES ('upload-user', 'uploader', 'Uploader', ?, 1, 0, ?, ?)
        "#,
    )
    .bind(password_hash)
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert upload user");
    sqlx::query(
        r#"
        INSERT INTO rbac_roles
            (id, name, description, scope, is_system, created_at, updated_at)
        VALUES ('upload-role', 'Uploader', '', 'assigned', 0, ?, ?)
        "#,
    )
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert upload role");
    sqlx::query(
        "INSERT INTO rbac_user_roles (user_id, role_id, created_at) VALUES ('upload-user', 'upload-role', ?)",
    )
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("assign upload role");
    sqlx::query(
        "INSERT INTO rbac_role_permissions (role_id, permission_key, created_at) VALUES ('upload-role', 'chat:write', ?)",
    )
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("grant upload permission");
    let uploader_token = login(&app, "uploader", "upload-password").await;

    let boundary = "upload-access-boundary";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"conversationId\"\r\n\r\n{conversation_id}\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"private.txt\"\r\nContent-Type: text/plain\r\n\r\nprivate\r\n\
         --{boundary}--\r\n"
    );
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/chat-uploads")
        .header(header::AUTHORIZATION, format!("Bearer {uploader_token}"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let response = app
        .router
        .clone()
        .oneshot(request)
        .await
        .expect("upload response");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let (status, _) = call(
        &app,
        Method::GET,
        "/api/chat-uploads",
        Some(&uploader_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn workflows_validate_dry_run_crud_and_resume_runs() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let graph = json!({
        "nodes": [
            {
                "id": "start",
                "type": "start",
                "label": "开始",
                "config": {}
            },
            {
                "id": "agent",
                "type": "agent",
                "label": "分析",
                "config": {
                    "instruction": "分析目标",
                    "output_key": "analysis",
                    "agent_mode": "single"
                }
            },
            {
                "id": "output",
                "type": "output",
                "label": "输出",
                "config": { "output_key": "summary" }
            }
        ],
        "edges": [
            { "id": "e1", "source": "start", "target": "agent", "config": {} },
            { "id": "e2", "source": "agent", "target": "output", "config": {} }
        ],
        "config": {}
    });

    let (status, validated) = call(
        &app,
        Method::POST,
        "/api/workflows/validate",
        Some(&token),
        Some(json!({ "graph": graph })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{validated}");
    assert_eq!(validated["ok"], true);

    let (status, dry_run) = call(
        &app,
        Method::POST,
        "/api/workflows/dry-run",
        Some(&token),
        Some(json!({ "graph": graph, "inputs": { "message": "scan target" } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{dry_run}");
    assert_eq!(dry_run["result"]["executed"].as_array().unwrap().len(), 3);
    assert_eq!(dry_run["result"]["trace"][1]["status"], "simulated");
    assert!(!dry_run["result"]["outputs"]["summary"].is_null());

    let (status, draft) = call(
        &app,
        Method::POST,
        "/api/workflows/generate-draft",
        Some(&token),
        Some(json!({ "prompt": "发现高危漏洞后执行命令并生成报告" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{draft}");
    assert_eq!(draft["result"]["stats"]["nodes"], 3);
    assert_eq!(draft["result"]["audit"]["high_risk"], true);

    let (status, created) = call(
        &app,
        Method::POST,
        "/api/workflows",
        Some(&token),
        Some(json!({
            "id": "scan-flow",
            "name": "Scan Flow",
            "description": "A test workflow",
            "graph": graph
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["workflow"]["version"], 1);

    let (status, updated) = call(
        &app,
        Method::PUT,
        "/api/workflows/scan-flow",
        Some(&token),
        Some(json!({
            "name": "Scan Flow Updated",
            "description": "Updated",
            "enabled": false,
            "graph": graph
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["workflow"]["version"], 2);
    assert_eq!(updated["workflow"]["enabled"], false);

    let (status, enabled_only) =
        call(&app, Method::GET, "/api/workflows", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{enabled_only}");
    assert!(enabled_only["workflows"].as_array().unwrap().is_empty());

    let (status, all) = call(
        &app,
        Method::GET,
        "/api/workflows?includeDisabled=true",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert_eq!(all["workflows"].as_array().unwrap().len(), 1);

    let now = csai_server::db::sqlite_time_now();
    sqlx::query(
        r#"
        INSERT INTO workflow_runs
            (id, workflow_id, workflow_version, status, input_json, started_at)
        VALUES ('run-1', 'scan-flow', 2, 'awaiting_hitl', '{}', ?)
        "#,
    )
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO workflow_node_runs
            (id, run_id, node_id, status, input_json, output_json, started_at, finished_at)
        VALUES ('node-run-1', 'run-1', 'start', 'completed', '{}', '{"ok":true}', ?, ?)
        "#,
    )
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .unwrap();

    let (status, run) = call(
        &app,
        Method::GET,
        "/api/workflows/runs/run-1",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(run["nodeRuns"][0]["node_id"], "start");

    let (status, replay) = call(
        &app,
        Method::GET,
        "/api/workflows/runs/run-1/replay",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["steps"][0]["output"]["ok"], true);

    let (status, pending) = call(
        &app,
        Method::GET,
        "/api/workflows/runs/pending",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pending}");
    assert_eq!(pending["runs"][0]["id"], "run-1");

    let (status, resumed) = call(
        &app,
        Method::POST,
        "/api/workflows/runs/run-1/resume",
        Some(&token),
        Some(json!({ "approved": true, "comment": "approved in test" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["status"], "completed");

    let (status, deleted) = call(
        &app,
        Method::DELETE,
        "/api/workflows/scan-flow",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
}

#[tokio::test]
async fn notifications_aggregate_events_and_persist_read_state() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let now = csai_server::db::sqlite_time_now();
    sqlx::query(
        r#"
        INSERT INTO hitl_interrupts
            (id, conversation_id, mode, tool_name, status, created_at)
        VALUES ('hitl-1', 'conversation-1', 'ask', 'shell', 'pending', ?)
        "#,
    )
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO vulnerabilities
            (id, title, severity, status, created_at, updated_at)
        VALUES ('vuln-1', 'Critical RCE', 'critical', 'open', ?, ?)
        "#,
    )
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO tool_executions
            (id, tool_name, arguments, status, start_time, created_at)
        VALUES ('exec-1', 'nmap', '{}', 'failed', ?, ?)
        "#,
    )
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO c2_events
            (id, level, category, session_id, message, created_at)
        VALUES ('event-1', 'info', 'session_online', 'session-1', 'beacon online', ?)
        "#,
    )
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .unwrap();

    let (status, summary) = call(
        &app,
        Method::GET,
        "/api/notifications/summary?limit=50",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(summary["counts"]["hitlPending"], 1);
    assert_eq!(summary["counts"]["newCriticalVulns"], 1);
    assert_eq!(summary["counts"]["failedExecutions"], 1);
    assert_eq!(summary["counts"]["c2SessionOnline"], 1);
    assert_eq!(summary["items"].as_array().unwrap().len(), 4);
    assert_eq!(summary["p0Count"], 4);

    let (status, marked) = call(
        &app,
        Method::POST,
        "/api/notifications/read",
        Some(&token),
        Some(json!({
            "eventIds": ["vuln:vuln-1", "exec_failed:exec-1", "c2evt:event-1", "hitl:hitl-1"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{marked}");
    assert_eq!(marked["marked"], 3);

    let (status, summary) = call(
        &app,
        Method::GET,
        "/api/notifications/summary?limit=50",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(summary["items"].as_array().unwrap().len(), 1);
    assert_eq!(summary["items"][0]["id"], "hitl:hitl-1");
    assert_eq!(summary["unreadCount"], 1);
}

#[tokio::test]
async fn openapi_exposes_core_contract_and_conversation_results_are_scoped() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, unauthorized) = call(&app, Method::GET, "/api/openapi/spec", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{unauthorized}");

    let (status, spec) = call(&app, Method::GET, "/api/openapi/spec", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{spec}");
    assert_eq!(spec["openapi"], "3.0.0");
    assert_eq!(spec["info"]["title"], "CyberStrikeAI API");
    assert_eq!(
        spec["components"]["securitySchemes"]["bearerAuth"]["scheme"],
        "bearer"
    );
    assert!(spec["paths"]["/api/conversations/{id}/results"].is_object());
    assert!(spec["paths"]["/api/runtime/runs"].is_object());

    let (status, conversation) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&token),
        Some(json!({ "title": "Results test" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conversation}");
    let conversation_id = conversation["id"].as_str().expect("conversation id");
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query(
        r#"
        INSERT INTO vulnerabilities
            (id, conversation_id, title, severity, status, created_at, updated_at)
        VALUES ('result-vuln', ?, 'Result finding', 'high', 'open', ?, ?)
        "#,
    )
    .bind(conversation_id)
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .unwrap();

    let (status, results) = call(
        &app,
        Method::GET,
        &format!("/api/conversations/{conversation_id}/results"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{results}");
    assert_eq!(results["conversationId"], conversation_id);
    assert_eq!(results["messages"], json!([]));
    assert_eq!(results["vulnerabilities"][0]["id"], "result-vuln");
    assert_eq!(results["executionResults"], json!([]));
}

async fn mock_mcp_endpoint(axum::Json(payload): axum::Json<Value>) -> axum::response::Response {
    use axum::response::IntoResponse;

    if payload.get("id").is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let id = payload["id"].clone();
    let result = match payload["method"].as_str().unwrap_or_default() {
        "initialize" => json!({
            "protocolVersion": "2025-11-25",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "mock-mcp", "version": "1.0.0" }
        }),
        "tools/list" => json!({
            "tools": [
                {
                    "name": "lookup",
                    "description": "Look up an indicator",
                    "inputSchema": {
                        "type": "object",
                        "properties": { "query": { "type": "string" } }
                    }
                },
                {
                    "name": "summarize",
                    "description": "Summarize evidence",
                    "inputSchema": { "type": "object" }
                }
            ]
        }),
        _ => {
            return axum::Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": "method not found" }
            }))
            .into_response();
        }
    };
    axum::Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
}

#[tokio::test]
async fn external_mcp_manages_lifecycle_and_trust_baseline() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    for path in ["/api/external-mcp/stats", "/api/external-mcp/mock/trust"] {
        let (status, body) = call(&app, Method::GET, path, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}: {body}");
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock MCP");
    let address = listener.local_addr().expect("mock MCP address");
    let mock = Router::new().route("/mcp", axum::routing::post(mock_mcp_endpoint));
    let server = tokio::spawn(async move {
        axum::serve(listener, mock).await.expect("serve mock MCP");
    });

    let (status, body) = call(
        &app,
        Method::PUT,
        "/api/external-mcp/mock",
        Some(&token),
        Some(json!({
            "config": {
                "type": "http",
                "url": format!("http://{address}/mcp"),
                "headers": { "Authorization": "Bearer secret-value" },
                "description": "Mock MCP",
                "timeout": 5
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut connected = false;
    for _ in 0..100 {
        let (status, body) = call(
            &app,
            Method::GET,
            "/api/external-mcp/mock",
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["config"]["description"], "Mock MCP");
        if body["status"] == "connected" {
            assert_eq!(body["tool_count"], 2);
            connected = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        connected,
        "external MCP did not auto-connect after configuration"
    );

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/external-mcp/mock/start",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "connecting");
    for _ in 0..50 {
        let (_, detail) = call(
            &app,
            Method::GET,
            "/api/external-mcp/mock",
            Some(&token),
            None,
        )
        .await;
        if detail["status"] == "connected" {
            assert_eq!(detail["tool_count"], 2);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let (status, detail) = call(
        &app,
        Method::GET,
        "/api/external-mcp/mock",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["status"], "connected", "{detail}");

    let (status, trust) = call(
        &app,
        Method::GET,
        "/api/external-mcp/mock/trust",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{trust}");
    assert_eq!(trust["status"], "unreviewed");
    assert_eq!(trust["tool_count"], 2);

    let (status, approved) = call(
        &app,
        Method::POST,
        "/api/external-mcp/mock/trust/approve",
        Some(&token),
        Some(json!({ "note": "reviewed in test" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["status"], "trusted");
    assert_eq!(approved["approved_by"], "admin");

    let (status, stopped) = call(
        &app,
        Method::POST,
        "/api/external-mcp/mock/stop",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    let (status, detail) = call(
        &app,
        Method::GET,
        "/api/external-mcp/mock",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["status"], "disabled");

    // Editing a stopped server (enable fields omitted, as the UI sends)
    // must not restart it.
    let (status, body) = call(
        &app,
        Method::PUT,
        "/api/external-mcp/mock",
        Some(&token),
        Some(json!({
            "config": {
                "type": "http",
                "url": format!("http://{address}/mcp"),
                "description": "Mock MCP edited while stopped",
                "timeout": 5
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let (status, detail) = call(
        &app,
        Method::GET,
        "/api/external-mcp/mock",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["status"], "disabled", "{detail}");
    assert_eq!(detail["config"]["external_mcp_enable"], false, "{detail}");
    assert_eq!(
        detail["config"]["description"], "Mock MCP edited while stopped",
        "{detail}"
    );

    let (status, deleted) = call(
        &app,
        Method::DELETE,
        "/api/external-mcp/mock",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");

    // Creating with `enabled: false` must land disabled (not enabled and
    // connecting), exactly like `disabled: true`.
    let (status, body) = call(
        &app,
        Method::PUT,
        "/api/external-mcp/disabled-one",
        Some(&token),
        Some(json!({
            "config": {
                "type": "http",
                "url": format!("http://{address}/mcp"),
                "description": "Created disabled via enabled alias",
                "enabled": false
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let (status, detail) = call(
        &app,
        Method::GET,
        "/api/external-mcp/disabled-one",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["status"], "disabled", "{detail}");
    assert_eq!(detail["config"]["external_mcp_enable"], false, "{detail}");
    assert_eq!(detail["config"]["disabled"], true, "{detail}");
    assert!(detail["config"].get("enabled").is_none(), "{detail}");

    // Conflicting fields prefer stopped: enabled:false beats
    // external_mcp_enable:true, and disabled:true beats enabled:true.
    for config in [
        json!({
            "type": "http",
            "url": format!("http://{address}/mcp"),
            "enabled": false,
            "external_mcp_enable": true
        }),
        json!({
            "type": "http",
            "url": format!("http://{address}/mcp"),
            "enabled": true,
            "disabled": true
        }),
    ] {
        let (status, body) = call(
            &app,
            Method::PUT,
            "/api/external-mcp/disabled-one",
            Some(&token),
            Some(json!({ "config": config })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, detail) = call(
            &app,
            Method::GET,
            "/api/external-mcp/disabled-one",
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        assert_eq!(detail["status"], "disabled", "{detail}");
    }

    // Editing the stopped server without activation fields keeps it stopped.
    let (status, body) = call(
        &app,
        Method::PUT,
        "/api/external-mcp/disabled-one",
        Some(&token),
        Some(json!({
            "config": {
                "type": "http",
                "url": format!("http://{address}/mcp"),
                "description": "Edited while disabled via alias"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, detail) = call(
        &app,
        Method::GET,
        "/api/external-mcp/disabled-one",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["status"], "disabled", "{detail}");
    assert_eq!(
        detail["config"]["description"], "Edited while disabled via alias",
        "{detail}"
    );
    server.abort();
}

#[tokio::test]
async fn attack_chain_builds_and_replays_from_real_execution_evidence() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, conversation) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&token),
        Some(json!({ "title": "Attack chain test" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conversation}");
    let conversation_id = conversation["id"].as_str().expect("conversation id");
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query(
        r#"
        INSERT INTO tool_executions
            (id, tool_name, arguments, status, result, start_time, conversation_id, created_at)
        VALUES
            ('chain-exec-1', 'recon', '{"target":"example.test"}', 'completed', '{"ok":true}', ?, ?, ?),
            ('chain-exec-2', 'check', '{"target":"example.test"}', 'completed', '{"found":true}', ?, ?, ?)
        "#,
    )
    .bind(&now)
    .bind(conversation_id)
    .bind(&now)
    .bind(&now)
    .bind(conversation_id)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO vulnerabilities
            (id, conversation_id, title, severity, status, target, created_at, updated_at)
        VALUES ('chain-vuln', ?, 'Confirmed finding', 'high', 'open', 'example.test', ?, ?)
        "#,
    )
    .bind(conversation_id)
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .unwrap();

    let (status, chain) = call(
        &app,
        Method::GET,
        &format!("/api/attack-chain/{conversation_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{chain}");
    let nodes = chain["nodes"].as_array().expect("nodes");
    assert_eq!(nodes.len(), 4, "{chain}");
    assert!(nodes.iter().any(|node| node["id"] == "tool:chain-exec-1"));
    assert!(nodes.iter().any(|node| node["id"] == "vuln:chain-vuln"));
    assert!(nodes.iter().any(|node| node["type"] == "target"));
    let edges = chain["edges"].as_array().expect("edges");
    assert!(edges.iter().any(|edge| edge["type"] == "exploits"));
    assert!(edges.iter().any(|edge| edge["type"] == "depends_on"));

    let (status, regenerated) = call(
        &app,
        Method::POST,
        &format!("/api/attack-chain/{conversation_id}/regenerate"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{regenerated}");
    assert_eq!(regenerated["nodes"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn tool_guard_requires_version_and_matches_encoded_arguments() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, headers, initial) =
        call_with_headers(&app, Method::GET, "/api/tool-guard", &token, None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    assert_eq!(initial["rules"].as_array().unwrap().len(), 3);
    let initial_etag = headers
        .get(header::ETAG)
        .and_then(|value| value.to_str().ok())
        .expect("tool guard ETag")
        .to_owned();
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");

    let config = json!({
        "enabled": true,
        "rules": [{
            "id": "example",
            "name": "Example protection",
            "enabled": true,
            "pattern": "example\\.test",
            "message": "blocked {match} by {rule}"
        }]
    });
    let (status, _, missing_version) = call_with_headers(
        &app,
        Method::PUT,
        "/api/tool-guard",
        &token,
        Some(config.clone()),
        &[],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::PRECONDITION_REQUIRED,
        "{missing_version}"
    );

    let (status, headers, updated) = call_with_headers(
        &app,
        Method::PUT,
        "/api/tool-guard",
        &token,
        Some(config.clone()),
        &[("If-Match", &initial_etag)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let updated_etag = headers
        .get(header::ETAG)
        .and_then(|value| value.to_str().ok())
        .expect("updated ETag")
        .to_owned();
    assert_ne!(updated_etag, initial_etag);

    let (status, _, stale) = call_with_headers(
        &app,
        Method::PUT,
        "/api/tool-guard",
        &token,
        Some(config.clone()),
        &[("If-Match", &initial_etag)],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");

    let (status, matched) = call(
        &app,
        Method::POST,
        "/api/tool-guard/test",
        Some(&token),
        Some(json!({
            "config": config,
            "toolName": "http_fetch",
            "arguments": {
                "url": "https://sub.example.test/%64elete"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{matched}");
    assert_eq!(matched["blocked"], true);
    assert_eq!(matched["match"]["ruleId"], "example");
    assert_eq!(matched["match"]["matchedText"], "example.test");
    assert_eq!(
        matched["match"]["message"],
        "blocked example.test by Example protection"
    );

    let (status, persisted) = call(&app, Method::GET, "/api/config", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{persisted}");
    assert_eq!(persisted["tool_guard"]["rules"][0]["id"], "example");
}

#[tokio::test]
async fn web_search_settings_preserve_secrets_mask_views_and_clear_keys() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, initial) = call(
        &app,
        Method::GET,
        "/api/config/web-search",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    assert_eq!(initial["enabled"], false);
    assert_eq!(initial["provider"], "duckduckgo");
    assert_eq!(initial["max_results"], 5);

    let test_brave_key = ["test", "brave", "key"].join("-");
    let (status, updated) = call(
        &app,
        Method::PUT,
        "/api/config/web-search",
        Some(&token),
        Some(json!({
            "enabled": true,
            "provider": "brave",
            "max_results": 7,
            "timeout_seconds": 15,
            "brave_api_key": test_brave_key,
            "proxy_url": "http://127.0.0.1:7890"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["enabled"], true);
    assert_eq!(updated["provider"], "brave");
    assert_eq!(updated["brave_key_set"], true);
    assert_eq!(updated["proxy_url"], "***");
    assert!(!updated.to_string().contains("test-brave-key"));

    let (status, cleared) = call(
        &app,
        Method::PUT,
        "/api/config/web-search",
        Some(&token),
        Some(json!({
            "enabled": false,
            "provider": "brave",
            "max_results": 7,
            "timeout_seconds": 15,
            "clear_keys": ["brave"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["brave_key_set"], false);
    assert_eq!(cleared["proxy_url"], "***");

    let (status, invalid) = call(
        &app,
        Method::PUT,
        "/api/config/web-search",
        Some(&token),
        Some(json!({
            "enabled": true,
            "provider": "tavily",
            "max_results": 5,
            "timeout_seconds": 15
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
}

async fn mock_fofa_search(
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> axum::Json<Value> {
    axum::Json(json!({
        "error": false,
        "size": query.get("size").and_then(|value| value.parse::<i64>().ok()).unwrap_or(0),
        "page": query.get("page").and_then(|value| value.parse::<i64>().ok()).unwrap_or(0),
        "total": 1,
        "results": [["https://service.example.test", "203.0.113.10", "443"]]
    }))
}

#[tokio::test]
async fn fofa_parse_and_proxy_search_use_configured_provider() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, parsed) = call(
        &app,
        Method::POST,
        "/api/fofa/parse",
        Some(&token),
        Some(json!({
            "provider": "fofa",
            "text": "查找美国端口 443 的 nginx 服务"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{parsed}");
    let query = parsed["query"].as_str().expect("parsed query");
    assert!(query.contains("country=\"US\""), "{parsed}");
    assert!(query.contains("port=443"), "{parsed}");
    assert!(query.contains("app=\"nginx\""), "{parsed}");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock FOFA");
    let address = listener.local_addr().expect("mock FOFA address");
    let mock = Router::new().route("/fofa", axum::routing::get(mock_fofa_search));
    let server = tokio::spawn(async move {
        axum::serve(listener, mock).await.expect("serve mock FOFA");
    });
    let (status, configured) = call(
        &app,
        Method::PUT,
        "/api/config",
        Some(&token),
        Some(json!({
            "fofa": {
                "api_key": "test-fofa-key",
                "base_url": format!("http://{address}/fofa")
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{configured}");

    let (status, searched) = call(
        &app,
        Method::POST,
        "/api/fofa/search",
        Some(&token),
        Some(json!({
            "provider": "fofa",
            "query": "app=\"nginx\"",
            "fields": "host,ip,port",
            "size": 5,
            "page": 1
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{searched}");
    assert_eq!(searched["provider"], "fofa");
    assert_eq!(searched["results_count"], 1);
    assert_eq!(
        searched["results"][0]["host"],
        "https://service.example.test"
    );
    assert_eq!(searched["results"][0]["ip"], "203.0.113.10");
    assert_eq!(searched["results"][0]["port"], "443");
    server.abort();
}

#[tokio::test]
async fn workflow_package_exports_inspects_and_imports_idempotently() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let workflow = json!({
        "id": "package-roundtrip",
        "name": "Package roundtrip",
        "description": "Portable workflow",
        "enabled": true,
        "graph": {
            "nodes": [
                { "id": "start", "type": "start", "label": "Start" },
                {
                    "id": "output",
                    "type": "output",
                    "label": "Output",
                    "config": { "output_key": "summary", "static_value": "done" }
                }
            ],
            "edges": [
                { "id": "edge-1", "source": "start", "target": "output" }
            ]
        }
    });
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/workflows",
        Some(&token),
        Some(workflow),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");

    let request = Request::builder()
        .method(Method::GET)
        .uri("/api/workflows/package-roundtrip/package")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/zip");
    assert!(response.headers().contains_key("x-workflow-package-sha256"));
    let archive = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();

    let (status, deleted) = call(
        &app,
        Method::DELETE,
        "/api/workflows/package-roundtrip",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");

    let boundary = "----cyberstrike-workflow-package";
    let mut multipart = Vec::new();
    multipart.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"workflow.csapkg.zip\"\r\nContent-Type: application/zip\r\n\r\n"
        )
        .as_bytes(),
    );
    multipart.extend_from_slice(&archive);
    multipart.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/workflow-package-inspections")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(multipart))
        .unwrap();
    let response = app.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let inspected: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(
        inspected["inspection"]["workflow"]["source_id"],
        "package-roundtrip"
    );
    assert_eq!(inspected["inspection"]["conflict"]["state"], "none");
    let inspection_id = inspected["inspection"]["id"]
        .as_str()
        .expect("inspection id");

    let idempotency_key = uuid::Uuid::new_v4().to_string();
    let (status, _, imported) = call_with_headers(
        &app,
        Method::POST,
        "/api/workflow-package-imports",
        &token,
        Some(json!({
            "inspection_id": inspection_id,
            "resolution": { "action": "create" }
        })),
        &[("Idempotency-Key", idempotency_key.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{imported}");
    assert_eq!(imported["import"]["result"], "created");
    assert_eq!(
        imported["import"]["target_workflow_id"],
        "package-roundtrip"
    );

    let (status, _, replayed) = call_with_headers(
        &app,
        Method::POST,
        "/api/workflow-package-imports",
        &token,
        Some(json!({
            "inspection_id": inspection_id,
            "resolution": { "action": "create" }
        })),
        &[("Idempotency-Key", idempotency_key.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    assert_eq!(replayed["import"]["id"], imported["import"]["id"]);

    let (status, restored) = call(
        &app,
        Method::GET,
        "/api/workflows/package-roundtrip",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["workflow"]["name"], "Package roundtrip");
}

#[tokio::test]
async fn workflow_package_rename_uses_the_canonical_workflow_id_rule() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let admin_id: String = sqlx::query_scalar("SELECT id FROM rbac_users WHERE username = 'admin'")
        .fetch_one(app.state.db.pool())
        .await
        .expect("admin id");
    let now = csai_server::db::sqlite_time_now();
    let workflow_document = json!({
        "id": "rename-source",
        "name": "Rename source",
        "description": "",
        "version": 1,
        "graph_json": "{\"nodes\":[],\"edges\":[]}",
        "enabled": true
    });
    sqlx::query(
        r#"
        INSERT INTO workflow_package_inspections
            (id, package_hash, manifest_json, workflow_payload_json, inspection_json,
             source_workflow_id, source_revision, source_content_hash, source_graph_hash,
             local_conflict_state, created_by, status, created_at, expires_at)
        VALUES (?, 'sha256:test', '{}', ?, '{}', 'rename-source', 1,
                'sha256:test', 'sha256:test', 'none', ?, 'ready', ?, '2099-01-01T00:00:00Z')
        "#,
    )
    .bind("wpi_rename_validation")
    .bind(workflow_document.to_string())
    .bind(&admin_id)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert package inspection");
    let idempotency_key = uuid::Uuid::new_v4().to_string();
    let (status, _, rejected) = call_with_headers(
        &app,
        Method::POST,
        "/api/workflow-package-imports",
        &token,
        Some(json!({
            "inspection_id": "wpi_rename_validation",
            "resolution": {
                "action": "rename",
                "new_workflow_id": "rename source.v2"
            }
        })),
        &[("Idempotency-Key", idempotency_key.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
    assert_eq!(rejected["error"]["code"], "WFPKG_INVALID_RENAME_ID");
}

#[tokio::test]
async fn workflow_executes_real_nodes_and_resumes_after_hitl_approval() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let graph = json!({
        "nodes": [
            {
                "id": "start",
                "type": "start",
                "label": "Start",
                "config": {}
            },
            {
                "id": "probe",
                "type": "tool",
                "label": "List workspace",
                "config": {
                    "tool_name": "list_files",
                    "arguments": { "path": ".", "max_depth": 1, "limit": 5 },
                    "output_key": "files"
                }
            },
            {
                "id": "approval",
                "type": "hitl",
                "label": "Approve",
                "config": { "prompt": "Continue?" }
            },
            {
                "id": "answer",
                "type": "agent",
                "label": "Answer",
                "config": {
                    "instruction": "Summarize {{previous}}",
                    "output_key": "summary"
                }
            },
            {
                "id": "output",
                "type": "output",
                "label": "Output",
                "config": { "output_key": "result", "source": "summary" }
            }
        ],
        "edges": [
            { "id": "e1", "source": "start", "target": "probe" },
            { "id": "e2", "source": "probe", "target": "approval" },
            { "id": "e3", "source": "approval", "target": "answer" },
            { "id": "e4", "source": "answer", "target": "output" }
        ]
    });
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/workflows",
        Some(&token),
        Some(json!({
            "id": "runtime-flow",
            "name": "Runtime flow",
            "graph": graph
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");

    let (status, started) = call(
        &app,
        Method::POST,
        "/api/workflows/runtime-flow/run",
        Some(&token),
        Some(json!({ "inputs": { "message": "inspect workspace" } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    assert_eq!(started["status"], "awaiting_hitl", "{started}");
    let run_id = started["workflowRunId"].as_str().expect("run id");

    let (status, resumed) = call(
        &app,
        Method::POST,
        &format!("/api/workflows/runs/{run_id}/resume"),
        Some(&token),
        Some(json!({ "approved": true, "comment": "verified" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["status"], "completed", "{resumed}");

    let (status, run) = call(
        &app,
        Method::GET,
        &format!("/api/workflows/runs/{run_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(run["run"]["status"], "completed");
    let steps = run["nodeRuns"].as_array().expect("node runs");
    assert!(steps.iter().any(|step| {
        step["node_id"] == "probe"
            && step["status"] == "completed"
            && step["output_json"]
                .as_str()
                .unwrap_or_default()
                .contains("entries")
    }));
    let output: Value =
        serde_json::from_str(run["run"]["output_json"].as_str().expect("output JSON"))
            .expect("decode output");
    assert_eq!(output["status"], "completed");
    assert!(
        output["executedNodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| node == "List workspace")
    );
    assert!(
        output["executedNodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| node == "Answer")
    );
}

#[tokio::test]
async fn asm_manages_resources_tasks_results_and_imports() {
    use axum::Json;
    use axum::extract::Query;
    use axum::routing::{get, post};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let login_count = Arc::new(AtomicUsize::new(0));
    let login_counter = login_count.clone();
    let mock = Router::new()
        .route(
            "/api/user/login",
            post(move || {
                let counter = login_counter.clone();
                async move {
                    let count = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    Json(json!({
                        "code": 200,
                        "data": { "token": format!("token-{count}") }
                    }))
                }
            }),
        )
        .route(
            "/api/console/info",
            get(|| async {
                Json(json!({
                    "code": 200,
                    "data": { "version": "2.6.3" }
                }))
            }),
        )
        .route(
            "/api/task/",
            get(|Query(_query): Query<Vec<(String, String)>>| async {
                Json(json!({
                    "code": 200,
                    "data": {
                        "items": [{
                            "_id": "aaaaaaaaaaaaaaaaaaaaaaaa",
                            "name": "External benchmark",
                            "target": "example.test",
                            "status": "done",
                            "progress": 100,
                            "service": [{ "name": "http" }]
                        }]
                    }
                }))
            })
            .post(|Json(_payload): Json<Value>| async {
                Json(json!({
                    "code": 200,
                    "data": { "task_id": "aaaaaaaaaaaaaaaaaaaaaaaa" }
                }))
            }),
        )
        .route(
            "/api/site/",
            get(|| async {
                Json(json!({
                    "code": 200,
                    "data": {
                        "items": [{
                            "_id": "site-1",
                            "site": "https://example.test",
                            "host": "example.test",
                            "port": 443,
                            "protocol": "https",
                            "title": "Example"
                        }]
                    }
                }))
            }),
        )
        .route(
            "/api/vuln/",
            get(|| async {
                Json(json!({
                    "code": 200,
                    "data": {
                        "items": [{
                            "_id": "vuln-1",
                            "title": "Weak TLS policy",
                            "severity": "medium",
                            "target": "example.test:443"
                        }]
                    }
                }))
            }),
        )
        .route(
            "/api/task/stop/{id}",
            get(|| async { Json(json!({ "code": 200, "message": "stopped" })) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ARL mock");
    let address = listener.local_addr().expect("ARL mock address");
    tokio::spawn(async move {
        axum::serve(listener, mock).await.expect("serve ARL mock");
    });

    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, body) = call(
        &app,
        Method::GET,
        "/api/asm/resources/missing/task-options",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    let (status, resource) = call(
        &app,
        Method::POST,
        "/api/asm/resources",
        Some(&token),
        Some(json!({
            "name": "Primary ARL",
            "provider": "arl",
            "base_url": format!("http://{address}"),
            "username": "admin",
            "auth_type": "password",
            "credential": "secret-value"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{resource}");
    assert_eq!(resource["secret_set"], true);
    assert!(resource.get("credential").is_none());
    let resource_id = resource["id"].as_str().expect("resource id");

    let (status, profile) = call(
        &app,
        Method::GET,
        &format!("/api/asm/resources/{resource_id}/task-profile"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{profile}");
    assert_eq!(profile["supports_templates"], true);

    let (status, created) = call(
        &app,
        Method::POST,
        &format!("/api/asm/resources/{resource_id}/tasks"),
        Some(&token),
        Some(json!({
            "name": "External benchmark",
            "target": "example.test",
            "options": { "site_identify": true, "port_scan": true }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let task_id = created["task"]["id"].as_str().expect("task id");
    assert_eq!(
        created["task"]["remote_task_id"],
        "aaaaaaaaaaaaaaaaaaaaaaaa"
    );

    let (status, synced) = call(
        &app,
        Method::POST,
        &format!("/api/asm/tasks/{task_id}/sync"),
        Some(&token),
        Some(json!({
            "asset_types": ["site", "vulnerability"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{synced}");
    assert_eq!(synced["result_counts"]["site"], 1);
    assert_eq!(synced["result_counts"]["vulnerability"], 1);
    assert_eq!(login_count.load(Ordering::SeqCst), 1);

    let (status, assets) = call(
        &app,
        Method::POST,
        &format!("/api/asm/tasks/{task_id}/import-assets"),
        Some(&token),
        Some(json!({ "asset_types": ["site"] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{assets}");
    assert_eq!(assets["imported"], 1);

    let (status, vulns) = call(
        &app,
        Method::POST,
        &format!("/api/asm/tasks/{task_id}/import-vulnerabilities"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{vulns}");
    assert_eq!(vulns["imported"], 1);
    assert_eq!(vulns["created"], 1);
    assert_eq!(vulns["skipped_duplicate"], 0);
    assert_eq!(vulns["created_ids"].as_array().unwrap().len(), 1);

    let (status, duplicate) = call(
        &app,
        Method::POST,
        &format!("/api/asm/tasks/{task_id}/import-vulnerabilities"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{duplicate}");
    assert_eq!(duplicate["created"], 0);
    assert_eq!(duplicate["skipped_duplicate"], 1);

    let (status, filtered) = call(
        &app,
        Method::POST,
        &format!("/api/asm/tasks/{task_id}/import-vulnerabilities"),
        Some(&token),
        Some(json!({ "min_severity": "high" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    assert_eq!(filtered["created"], 0);
    assert_eq!(filtered["skipped_severity"], 1);

    let (status, results) = call(
        &app,
        Method::GET,
        &format!("/api/asm/tasks/{task_id}/results?asset_type=site"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{results}");
    assert_eq!(results["items"].as_array().unwrap().len(), 1);
    assert_eq!(results["items"][0]["payload"]["port"], 443);

    let (status, stopped) = call(
        &app,
        Method::POST,
        &format!("/api/asm/tasks/{task_id}/stop"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    assert_eq!(stopped["status"], "completed");
    assert_eq!(login_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn asm_screenshot_content_enforces_cache_headers_and_path_scope() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let user_id: String = sqlx::query_scalar("SELECT id FROM rbac_users WHERE username = 'admin'")
        .fetch_one(app.state.db.pool())
        .await
        .expect("admin user");
    let db_dir = std::path::Path::new(&app.state.config.database.path)
        .parent()
        .expect("database directory")
        .to_path_buf();
    let allowed_dir = db_dir.join("asm_screenshots").join("asmtask_shot");
    std::fs::create_dir_all(&allowed_dir).expect("screenshot directory");
    let allowed_file = allowed_dir.join("shot.png");
    std::fs::write(&allowed_file, b"PNGDATA").expect("write allowed screenshot");
    let outside_file = db_dir.join("outside.txt");
    std::fs::write(&outside_file, b"SECRET").expect("write outside file");
    let now = "2026-01-01T00:00:00Z";
    sqlx::query(
        "INSERT INTO asm_tasks (id, resource_id, resource_name, provider, owner_user_id, remote_task_id, created_at, updated_at) VALUES ('asmtask_shot', 'asmres_shot', 'Shot', 'arl', ?, 'remote-shot', ?, ?)",
    )
    .bind(&user_id)
    .bind(now)
    .bind(now)
    .execute(app.state.db.pool())
    .await
    .expect("insert asm task");
    for (id, source, path, content_type) in [
        (
            "asmshot_ok",
            "https://example.test/shot",
            allowed_file.to_string_lossy().to_string(),
            "image/png",
        ),
        (
            "asmshot_escape",
            "https://example.test/escape",
            outside_file.to_string_lossy().to_string(),
            "text/plain",
        ),
    ] {
        sqlx::query(
            "INSERT INTO asm_screenshots (id, task_id, source_url, label, file_path, content_type, size_bytes, sha256, created_at) VALUES (?, 'asmtask_shot', ?, 'Shot', ?, ?, 6, '', ?)",
        )
        .bind(id)
        .bind(source)
        .bind(path)
        .bind(content_type)
        .bind(now)
        .execute(app.state.db.pool())
        .await
        .expect("insert screenshot");
    }
    let (status, headers, body) = call_text(
        &app,
        Method::GET,
        "/api/asm/screenshots/asmshot_ok/content",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get(header::CONTENT_TYPE).unwrap(), "image/png");
    assert_eq!(headers.get(header::CONTENT_DISPOSITION).unwrap(), "inline");
    assert_eq!(
        headers.get(header::CACHE_CONTROL).unwrap(),
        "private, max-age=3600"
    );
    assert_eq!(
        headers.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );
    assert_eq!(body, "PNGDATA");

    let (status, _, _) = call_text(
        &app,
        Method::GET,
        "/api/asm/screenshots/asmshot_escape/content",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, _) = call_text(
        &app,
        Method::GET,
        "/api/asm/screenshots/asmshot_ok/content",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn asm_imports_enforce_project_access_for_scoped_users() {
    let app = test_app().await;
    let now = "2026-01-01T00:00:00Z";
    let admin_id: String = sqlx::query_scalar("SELECT id FROM rbac_users WHERE username = 'admin'")
        .fetch_one(app.state.db.pool())
        .await
        .expect("admin user");
    let password_hash = bcrypt::hash("ops-password", 4).expect("hash");
    sqlx::query(
        "INSERT INTO rbac_users (id, username, display_name, password_hash, enabled, is_builtin, created_at, updated_at) VALUES ('asm-ops-user', 'asmops', 'ASM Ops', ?, 1, 0, ?, ?)",
    )
    .bind(password_hash)
    .bind(now)
    .bind(now)
    .execute(app.state.db.pool())
    .await
    .expect("insert scoped user");
    sqlx::query(
        "INSERT INTO rbac_roles (id, name, description, scope, is_system, created_at, updated_at) VALUES ('asm-ops-role', 'ASM Ops', '', 'assigned', 0, ?, ?)",
    )
    .bind(now)
    .bind(now)
    .execute(app.state.db.pool())
    .await
    .expect("insert scoped role");
    sqlx::query(
        "INSERT INTO rbac_user_roles (user_id, role_id, created_at) VALUES ('asm-ops-user', 'asm-ops-role', ?)",
    )
    .bind(now)
    .execute(app.state.db.pool())
    .await
    .expect("assign scoped role");
    for permission in ["asset:write", "vulnerability:write", "mcp:read"] {
        sqlx::query(
            "INSERT INTO rbac_role_permissions (role_id, permission_key, created_at) VALUES ('asm-ops-role', ?, ?)",
        )
        .bind(permission)
        .bind(now)
        .execute(app.state.db.pool())
        .await
        .expect("grant scoped permission");
    }
    for (id, name, owner) in [
        ("project-denied", "Denied", admin_id.as_str()),
        ("project-allowed", "Allowed", "asm-ops-user"),
    ] {
        sqlx::query(
            "INSERT INTO projects (id, name, description, scope_json, lessons_mode, status, pinned, created_at, updated_at, owner_user_id) VALUES (?, ?, '', '{}', 'off', 'active', 0, ?, ?, ?)",
        )
        .bind(id)
        .bind(name)
        .bind(now)
        .bind(now)
        .bind(owner)
        .execute(app.state.db.pool())
        .await
        .expect("insert project");
    }
    sqlx::query(
        "INSERT INTO asm_tasks (id, resource_id, resource_name, provider, owner_user_id, remote_task_id, created_at, updated_at) VALUES ('asmtask_scope', 'asmres_scope', 'Scope', 'arl', 'asm-ops-user', 'remote-scope', ?, ?)",
    )
    .bind(now)
    .bind(now)
    .execute(app.state.db.pool())
    .await
    .expect("insert asm task");
    let token = login(&app, "asmops", "ops-password").await;

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/asm/tasks/asmtask_scope/import-assets",
        Some(&token),
        Some(json!({ "project_id": "project-denied" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, allowed) = call(
        &app,
        Method::POST,
        "/api/asm/tasks/asmtask_scope/import-assets",
        Some(&token),
        Some(json!({ "project_id": "project-allowed" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{allowed}");

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/asm/tasks/asmtask_scope/import-vulnerabilities",
        Some(&token),
        Some(json!({ "project_id": "project-denied", "skip_sync_trigger": true })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, allowed) = call(
        &app,
        Method::POST,
        "/api/asm/tasks/asmtask_scope/import-vulnerabilities",
        Some(&token),
        Some(json!({ "project_id": "project-allowed", "skip_sync_trigger": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{allowed}");
    assert_eq!(allowed["created"], 0);
}

#[tokio::test]
async fn deep_assessment_persists_workbench_state_and_controls() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, body) = call(
        &app,
        Method::GET,
        "/api/deep-assessments/options",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    let (status, options) = call(
        &app,
        Method::GET,
        "/api/deep-assessments/options",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{options}");
    assert_eq!(options["default_language"], "zh-CN");

    let (status, created) = call(
        &app,
        Method::POST,
        "/api/deep-assessments",
        Some(&token),
        Some(json!({
            "name": "API assessment",
            "objective": "Evaluate the authorized API",
            "scope": "https://api.example.test",
            "criteria": "Authentication reviewed\nAuthorization boundaries reviewed"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["task"]["id"].as_str().expect("assessment id");
    assert_eq!(created["task"]["status"], "draft");

    let (status, surface) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/surface-items"),
        Some(&token),
        Some(json!({
            "kind": "api_token",
            "summary": "Test token discovered in fixture",
            "location": "fixture.env"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{surface}");

    let (status, credential) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/credentials"),
        Some(&token),
        Some(json!({
            "label": "Test account",
            "auth_kind": "password",
            "username": "tester",
            "secret": "fixture-secret-1234"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{credential}");
    assert_eq!(credential["secret_hint"], "****1234");
    assert!(credential.get("secret").is_none());

    let (status, linked) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/acceptance/auto-link"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    assert_eq!(linked["linked"], 2);

    let (status, paused) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/pause"),
        Some(&token),
        Some(json!({ "revision": 0 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    assert_eq!(paused["task"]["status"], "paused");

    let (status, report) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}/report"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(
        report["summary"]["objective"],
        "Evaluate the authorized API"
    );
    assert_eq!(report["summary"]["status"], "paused");

    let (status, deleted) = call(
        &app,
        Method::DELETE,
        &format!("/api/deep-assessments/{id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
}

#[tokio::test]
async fn agent_stream_returns_real_sse_with_response_and_done() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, headers, body) = call_text(
        &app,
        Method::POST,
        "/api/agent/stream",
        Some(&token),
        Some(json!({"message": "stream this answer"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"))
    );
    let events = body
        .split("\n\n")
        .filter_map(|frame| frame.strip_prefix("data: "))
        .map(|payload| serde_json::from_str::<Value>(payload).expect("SSE JSON"))
        .collect::<Vec<_>>();
    assert!(
        events
            .iter()
            .any(|event| event["type"] == "conversation" && event["data"]["runId"].is_string())
    );
    assert!(events.iter().any(|event| {
        event["type"] == "response"
            && event["data"]["finalized"] == true
            && event["message"]
                .as_str()
                .is_some_and(|message| !message.is_empty())
    }));
    assert!(events.iter().any(|event| event["type"] == "done"));
}

#[tokio::test]
async fn c2_disabled_configuration_blocks_the_rest_surface() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    {
        let mut document = app.state.config_document.write().expect("config lock");
        *document = serde_yaml::from_str("c2:\n  enabled: false\n").expect("disabled c2 config");
    }
    let (status, payload) = call(
        &app,
        Method::GET,
        "/api/c2/listeners",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(payload["error"], "c2_disabled");
    assert_eq!(payload["enabled"], false);
}

#[tokio::test]
async fn c2_webshell_robot_and_encrypted_credentials_persist_securely() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, project) = call(
        &app,
        Method::POST,
        "/api/projects",
        Some(&token),
        Some(json!({"name": "Productization", "description": "Rust parity"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{project}");
    let project_id = project["id"].as_str().expect("project id");

    let secret = "credential-secret-value";
    let (status, created_credential) = call(
        &app,
        Method::POST,
        &format!("/api/projects/{project_id}/credentials"),
        Some(&token),
        Some(json!({
            "label": "Admin account",
            "role_tag": "operator",
            "auth_kind": "password",
            "username": "root",
            "secret": secret,
            "allowed_purposes": ["login"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created_credential}");
    assert_eq!(created_credential["credential"]["secret_set"], true);
    assert!(!created_credential.to_string().contains(secret));
    let credential_id = created_credential["credential"]["id"]
        .as_str()
        .expect("credential id");
    let encrypted =
        sqlx::query_scalar::<_, String>("SELECT secret_enc FROM project_credentials WHERE id = ?")
            .bind(credential_id)
            .fetch_one(app.state.db.pool())
            .await
            .expect("encrypted secret");
    assert!(encrypted.starts_with("v1:"));
    assert!(!encrypted.contains(secret));
    assert_eq!(
        csai_server::secrets::decrypt_for_state(&app.state, &encrypted).expect("decrypt"),
        secret
    );

    let (status, updated_credential) = call(
        &app,
        Method::PUT,
        &format!("/api/projects/{project_id}/credentials/{credential_id}"),
        Some(&token),
        Some(json!({"label": "Admin account updated"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated_credential}");
    assert_eq!(updated_credential["credential"]["revision"], 2);
    let encrypted_after =
        sqlx::query_scalar::<_, String>("SELECT secret_enc FROM project_credentials WHERE id = ?")
            .bind(credential_id)
            .fetch_one(app.state.db.pool())
            .await
            .expect("encrypted secret after update");
    assert_eq!(encrypted_after, encrypted);

    let (status, profile) = call(
        &app,
        Method::POST,
        "/api/c2/profiles",
        Some(&token),
        Some(json!({
            "name": "Malleable default",
            "user_agent": "RustParity/1.0",
            "uris": ["/api/status"],
            "jitter_min_ms": 100,
            "jitter_max_ms": 250
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{profile}");
    let profile_id = profile["profile"]["id"].as_str().expect("profile id");
    let listener_port = reserve_port().await;

    let (status, listener) = call(
        &app,
        Method::POST,
        "/api/c2/listeners",
        Some(&token),
        Some(json!({
            "project_id": project_id,
            "name": "HTTP listener",
            "type": "http",
            "bind_host": "127.0.0.1",
            "bind_port": listener_port,
            "profile_id": profile_id,
            "config": {"path": "/beacon"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listener}");
    let listener_id = listener["listener"]["id"].as_str().expect("listener id");
    let raw_token = listener["implant_token"].as_str().expect("implant token");
    assert!(!raw_token.is_empty());
    assert_eq!(listener["listener"]["secret_set"], true);
    let stored_token =
        sqlx::query_scalar::<_, String>("SELECT implant_token FROM c2_listeners WHERE id = ?")
            .bind(listener_id)
            .fetch_one(app.state.db.pool())
            .await
            .expect("stored implant token");
    assert_ne!(stored_token, raw_token);

    let (status, started) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{listener_id}/start"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    assert_eq!(started["listener"]["status"], "running");
    let (status, stopped) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{listener_id}/stop"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    assert_eq!(stopped["stopped"], true);
    let (_, listener_after_stop) = call(
        &app,
        Method::GET,
        &format!("/api/c2/listeners/{listener_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(listener_after_stop["listener"]["status"], "stopped");

    sqlx::query(
        "INSERT INTO c2_sessions (id, listener_id, implant_uuid, hostname, username, os, arch, pid, is_admin, internal_ip, status, first_seen_at, last_check_in, metadata_json, note) VALUES ('session-1', ?, 'implant-1', 'host-1', 'alice', 'linux', 'x86_64', 42, 0, '10.0.0.8', 'active', datetime('now'), datetime('now'), '{}', '')",
    )
    .bind(listener_id)
    .execute(app.state.db.pool())
    .await
    .expect("insert c2 session");
    let (status, task) = call(
        &app,
        Method::POST,
        "/api/c2/sessions/session-1/tasks",
        Some(&token),
        Some(json!({"task_type": "shell", "payload": {"command": "id"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{task}");
    let task_id = task["task"]["id"].as_str().expect("task id");
    assert_eq!(task["task"]["status"], "queued");
    let (status, cancelled) = call(
        &app,
        Method::POST,
        &format!("/api/c2/tasks/{task_id}/cancel"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["cancelled"], true);
    let (_, events) = call(
        &app,
        Method::GET,
        "/api/c2/events?category=listener",
        Some(&token),
        None,
    )
    .await;
    assert!(
        events["events"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );

    let (status, connection) = call(
        &app,
        Method::POST,
        "/api/webshell/connections",
        Some(&token),
        Some(json!({
            "project_id": project_id,
            "url": "http://example.test/shell.php",
            "password": "webshell-secret",
            "type": "php",
            "method": "post",
            "cmd_param": "cmd",
            "encoding": "gbk",
            "os": "linux"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{connection}");
    assert_eq!(connection["password"], "***");
    assert!(!connection.to_string().contains("webshell-secret"));
    let connection_id = connection["id"].as_str().expect("connection id");
    let (status, saved_state) = call(
        &app,
        Method::PUT,
        &format!("/api/webshell/connections/{connection_id}/state"),
        Some(&token),
        Some(json!({"state": {"cwd": "/tmp", "history": ["id"]}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved_state}");
    let (status, loaded_state) = call(
        &app,
        Method::GET,
        &format!("/api/webshell/connections/{connection_id}/state"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{loaded_state}");
    assert_eq!(loaded_state["state"]["cwd"], "/tmp");
    let (status, updated_connection) = call(
        &app,
        Method::PUT,
        &format!("/api/webshell/connections/{connection_id}"),
        Some(&token),
        Some(json!({
            "url": "http://example.test/shell.php",
            "password": "***",
            "type": "php",
            "method": "post",
            "cmd_param": "cmd",
            "encoding": "gbk",
            "os": "linux",
            "remark": "kept secret"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated_connection}");
    let stored_password =
        sqlx::query_scalar::<_, String>("SELECT password FROM webshell_connections WHERE id = ?")
            .bind(connection_id)
            .fetch_one(app.state.db.pool())
            .await
            .expect("stored webshell password");
    assert!(stored_password.starts_with("v1:"), "BE-037 密码应加密落盘: {stored_password}");
    assert!(!stored_password.contains("webshell-secret"));

    let (status, binding_code) = call(
        &app,
        Method::POST,
        "/api/auth/robot-binding-code",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{binding_code}");
    let code = binding_code["code"].as_str().expect("binding code");
    let (status, bound) = call(
        &app,
        Method::POST,
        "/api/robot/test",
        Some(&token),
        Some(json!({
            "platform": "test",
            "user_id": "external-user",
            "text": format!("绑定 {code}")
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{bound}");
    assert!(
        bound["reply"]
            .as_str()
            .unwrap_or_default()
            .contains("绑定成功")
    );
    let (status, bindings) = call(
        &app,
        Method::GET,
        "/api/auth/robot-bindings",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{bindings}");
    assert_eq!(bindings["bindings"].as_array().unwrap().len(), 1);
    let binding_id = bindings["bindings"][0]["id"].as_str().expect("binding id");
    let (status, _) = call(
        &app,
        Method::DELETE,
        &format!("/api/auth/robot-bindings/{binding_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn migration_helpers_cover_mcp_vulnerability_cases_alerts_and_terminal() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, initialize) = call(
        &app,
        Method::POST,
        "/api/mcp",
        Some(&token),
        Some(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2024-11-05"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{initialize}");
    assert_eq!(initialize["result"]["serverInfo"]["name"], "cyberstrike-ai");
    let (status, tools) = call(
        &app,
        Method::POST,
        "/api/mcp",
        Some(&token),
        Some(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tools}");
    assert!(
        tools["result"]["tools"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );
    let (status, unknown) = call(
        &app,
        Method::POST,
        "/api/mcp",
        Some(&token),
        Some(json!({"jsonrpc": "2.0", "id": 3, "method": "unknown/method"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unknown}");
    assert_eq!(unknown["error"]["code"], -32601);
    let (status, notification) = call(
        &app,
        Method::POST,
        "/api/mcp",
        Some(&token),
        Some(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert!(notification.is_null());

    let mut finding_ids = Vec::new();
    for title in ["Duplicate one", "Duplicate two"] {
        let (status, finding) = call(
            &app,
            Method::POST,
            "/api/vulnerabilities",
            Some(&token),
            Some(json!({
                "title": title,
                "description": "same root cause",
                "severity": "high",
                "target": "https://example.test",
                "type": "access_control"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{finding}");
        finding_ids.push(finding["id"].as_str().expect("finding id").to_owned());
    }
    let (status, merged) = call(
        &app,
        Method::POST,
        "/api/vulnerabilities/cases",
        Some(&token),
        Some(json!({
            "ids": &finding_ids,
            "title": "Broken object authorization",
            "reason": "same endpoint and root cause"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{merged}");
    let case_id = merged["id"].as_str().expect("case id");
    let (status, context) = call(
        &app,
        Method::GET,
        &format!("/api/vulnerabilities/{}/context", finding_ids[0]),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{context}");
    assert_eq!(context["members"].as_array().unwrap().len(), 2);
    assert_eq!(context["history"][0]["action"], "merge");
    let (status, split) = call(
        &app,
        Method::POST,
        &format!("/api/vulnerabilities/cases/{case_id}/split"),
        Some(&token),
        Some(json!({"reason": "different exploit paths"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{split}");
    assert_eq!(split["ok"], true);
    let (_, after_split) = call(
        &app,
        Method::GET,
        &format!("/api/vulnerabilities/{case_id}/context"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        after_split["error"].as_str(),
        Some("vulnerability not found")
    );

    let (status, default_subscription) = call(
        &app,
        Method::GET,
        "/api/vulnerability-alerts/subscription",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{default_subscription}");
    assert_eq!(default_subscription["enabled"], false);
    let (status, updated_subscription) = call(
        &app,
        Method::PUT,
        "/api/vulnerability-alerts/subscription",
        Some(&token),
        Some(json!({"enabled": true, "min_severity": "critical"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated_subscription}");
    assert_eq!(updated_subscription["enabled"], true);
    assert_eq!(updated_subscription["min_severity"], "critical");

    #[cfg(unix)]
    {
        let (status, terminal) = call(
            &app,
            Method::POST,
            "/api/terminal/run",
            Some(&token),
            Some(json!({"command": "printf terminal-ok", "shell": "sh"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{terminal}");
        assert_eq!(terminal["stdout"], "terminal-ok");
        assert_eq!(terminal["exit_code"], 0);
    }
}

#[tokio::test]
async fn storage_cleanup_uses_product_paths_deduplicates_and_requires_confirmation() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let old_modified = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(90 * 86_400))
        .expect("old timestamp");

    let payload_file = std::path::PathBuf::from(&app.state.config.agent.workspace_root_dir)
        .join("c2-payloads/old-payload.txt");
    std::fs::create_dir_all(payload_file.parent().unwrap()).expect("payload directory");
    std::fs::write(&payload_file, b"old payload").expect("payload file");
    let file = std::fs::File::options()
        .write(true)
        .open(&payload_file)
        .expect("open payload file");
    file.set_times(std::fs::FileTimes::new().set_modified(old_modified))
        .expect("set payload mtime");

    let (status, dry_run) = call(
        &app,
        Method::POST,
        "/api/storage/cleanup",
        Some(&token),
        Some(json!({
            "dry_run": true,
            "categories": ["workspace", "c2_artifacts"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{dry_run}");
    assert_eq!(dry_run["matched_files"], 1);
    assert_eq!(dry_run["deleted_files"], 0);
    assert!(payload_file.exists());

    let (status, rejected) = call(
        &app,
        Method::POST,
        "/api/storage/cleanup",
        Some(&token),
        Some(json!({
            "dry_run": false,
            "categories": ["workspace", "c2_artifacts"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
    assert!(payload_file.exists());

    let (status, cleaned) = call(
        &app,
        Method::POST,
        "/api/storage/cleanup",
        Some(&token),
        Some(json!({
            "dry_run": false,
            "confirm": true,
            "categories": ["workspace", "c2_artifacts"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cleaned}");
    assert_eq!(cleaned["deleted_files"], 1);
    assert!(!payload_file.exists());

    let plantask_file = app
        .state
        .config_path
        .as_deref()
        .and_then(std::path::Path::parent)
        .unwrap()
        .join("skills/.agent/plantask/conversation/board.json");
    std::fs::create_dir_all(plantask_file.parent().unwrap()).expect("plantask directory");
    std::fs::write(&plantask_file, b"{}").expect("plantask file");
    let file = std::fs::File::options()
        .write(true)
        .open(&plantask_file)
        .expect("open plantask file");
    file.set_times(std::fs::FileTimes::new().set_modified(old_modified))
        .expect("set plantask mtime");
    let (status, plantask_cleanup) = call(
        &app,
        Method::POST,
        "/api/storage/cleanup",
        Some(&token),
        Some(json!({
            "dry_run": false,
            "confirm": true,
            "categories": ["plantask"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plantask_cleanup}");
    assert_eq!(plantask_cleanup["deleted_files"], 1);
    assert!(!plantask_file.exists());
}

#[tokio::test]
async fn http_beacon_listener_binds_authenticates_and_completes_tasks() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("probe port");
    let port = probe.local_addr().expect("probe address").port();
    drop(probe);

    let (status, listener) = call(
        &app,
        Method::POST,
        "/api/c2/listeners",
        Some(&token),
        Some(json!({
            "name": "Live HTTP beacon",
            "type": "http_beacon",
            "bind_host": "127.0.0.1",
            "bind_port": port,
            "config": {
                "beacon_check_in_path": "/check_in",
                "beacon_tasks_path": "/tasks",
                "beacon_result_path": "/result"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listener}");
    let listener_id = listener["listener"]["id"].as_str().expect("listener id");
    let implant_token = listener["implant_token"].as_str().expect("implant token");
    let session_token = ["c2", "test", "identity", "live-http", "0000000001"].join("-");
    let (status, oneliner) = call(
        &app,
        Method::POST,
        "/api/c2/payloads/oneliner",
        Some(&token),
        Some(json!({
            "listener_id": listener_id,
            "kind": "curl_beacon",
            "host": "127.0.0.1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{oneliner}");
    let oneliner_text = oneliner["oneliner"].as_str().expect("oneliner");
    assert!(oneliner_text.contains(implant_token));
    assert!(oneliner_text.contains("X-Implant-Token"));
    assert!(oneliner_text.contains("X-Session-Token"));
    assert!(oneliner_text.ends_with(" &"));
    let (status, artifact) = call(
        &app,
        Method::POST,
        "/api/c2/payloads/build",
        Some(&token),
        Some(json!({
            "listener_id": listener_id,
            "os": "linux",
            "arch": "x86_64",
            "host": "127.0.0.1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{artifact}");
    let artifact_path = artifact["payload"]["output_path"]
        .as_str()
        .expect("artifact path");
    let artifact_body = std::fs::read_to_string(artifact_path).expect("artifact body");
    assert!(artifact_body.contains(implant_token));
    assert!(artifact_body.contains("CHECK_IN = \"http://127.0.0.1"));
    assert!(artifact_body.contains("urllib.request"));
    assert_eq!(artifact["payload"]["format"], "python");
    let (status, started) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{listener_id}/start"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    assert_eq!(started["listener"]["status"], "running");

    let client = reqwest::Client::new();
    let endpoint = format!("http://127.0.0.1:{port}");
    let unauthorized = client
        .post(format!("{endpoint}/check_in"))
        .json(&json!({"implant_uuid": "implant-live"}))
        .send()
        .await
        .expect("unauthorized beacon response");
    assert_eq!(unauthorized.status(), reqwest::StatusCode::UNAUTHORIZED);

    let checkin = client
        .post(format!("{endpoint}/check_in"))
        .bearer_auth(implant_token)
        .header("x-session-token", &session_token)
        .json(&json!({
            "implant_uuid": "implant-live",
            "hostname": "live-host",
            "username": "operator",
            "os": "linux",
            "arch": "x86_64",
            "pid": 1234,
            "internal_ip": "127.0.0.1",
            "sleep_seconds": 2
        }))
        .send()
        .await
        .expect("beacon check-in");
    assert_eq!(checkin.status(), reqwest::StatusCode::OK);
    let checkin = checkin.json::<Value>().await.expect("check-in JSON");
    let session_id = checkin["session_id"].as_str().expect("session id");
    assert_eq!(checkin["has_tasks"], false);

    let (status, task) = call(
        &app,
        Method::POST,
        &format!("/api/c2/sessions/{session_id}/tasks"),
        Some(&token),
        Some(json!({"task_type": "shell", "payload": {"command": "id"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{task}");
    let task_id = task["task"]["id"].as_str().expect("task id");

    let poll = client
        .post(format!("{endpoint}/check_in"))
        .bearer_auth(implant_token)
        .header("x-session-token", &session_token)
        .json(&json!({"implant_uuid": "implant-live"}))
        .send()
        .await
        .expect("beacon poll");
    assert_eq!(poll.status(), reqwest::StatusCode::OK);
    let poll = poll.json::<Value>().await.expect("poll JSON");
    assert_eq!(poll["has_tasks"], true);
    assert_eq!(poll["task"]["id"], task_id);
    assert_eq!(poll["task"]["status"], "running");

    let result = client
        .post(format!("{endpoint}/result"))
        .header("x-implant-token", implant_token)
        .header("x-session-token", &session_token)
        .json(&json!({
            "task_id": task_id,
            "status": "success",
            "result": {"stdout": "uid=0"},
            "duration_ms": 12
        }))
        .send()
        .await
        .expect("beacon result");
    assert_eq!(result.status(), reqwest::StatusCode::OK);
    let (_, completed) = call(
        &app,
        Method::GET,
        &format!("/api/c2/tasks/{task_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(completed["task"]["status"], "success");
    assert!(
        completed["task"]["result_text"]
            .as_str()
            .is_some_and(|value| value.contains("uid=0"))
    );

    let (status, stopped) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{listener_id}/stop"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    assert_eq!(stopped["stopped"], true);
}

#[tokio::test]
#[ignore = "builds and runs a native Rust C2 beacon payload"]
async fn native_rust_beacon_runs_real_encrypted_http_task() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let port = reserve_port().await;
    let (status, listener) = call(
        &app,
        Method::POST,
        "/api/c2/listeners",
        Some(&token),
        Some(json!({
            "name": "Native HTTP beacon",
            "type": "http_beacon",
            "bind_host": "127.0.0.1",
            "bind_port": port
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listener}");
    let listener_id = listener["listener"]["id"].as_str().expect("listener id");
    let (status, started) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{listener_id}/start"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        other => panic!("unsupported test architecture: {other}"),
    };
    let (status, artifact) = call(
        &app,
        Method::POST,
        "/api/c2/payloads/build",
        Some(&token),
        Some(json!({
            "listener_id": listener_id,
            "os": std::env::consts::OS,
            "arch": arch,
            "host": "127.0.0.1",
            "format": "native"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{artifact}");
    assert_eq!(artifact["payload"]["format"], "rust-native");
    let artifact_path = artifact["payload"]["output_path"]
        .as_str()
        .expect("artifact path");
    let child = std::process::Command::new(artifact_path)
        .spawn()
        .expect("spawn native beacon");
    let _guard = ChildGuard(child);
    let mut session_id = String::new();
    for _ in 0..120 {
        if let Ok(Some(value)) = sqlx::query_scalar::<_, String>(
            "SELECT id FROM c2_sessions WHERE listener_id = ? ORDER BY last_check_in DESC LIMIT 1",
        )
        .bind(listener_id)
        .fetch_optional(app.state.db.pool())
        .await
        {
            session_id = value;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    assert!(!session_id.is_empty(), "native beacon did not check in");
    let (status, task) = call(
        &app,
        Method::POST,
        &format!("/api/c2/sessions/{session_id}/tasks"),
        Some(&token),
        Some(json!({
            "task_type": "shell",
            "payload": {"command": "echo native-rust-beacon-ok"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{task}");
    let task_id = task["task"]["id"].as_str().expect("task id");
    let mut completed = false;
    for _ in 0..120 {
        let row = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT status, result_text FROM c2_tasks WHERE id = ?",
        )
        .bind(task_id)
        .fetch_one(app.state.db.pool())
        .await
        .expect("task row");
        if matches!(row.0.as_str(), "success" | "failed" | "cancelled") {
            assert_eq!(row.0, "success", "{row:?}");
            assert!(
                row.1.unwrap_or_default().contains("native-rust-beacon-ok"),
                "native beacon result was not captured"
            );
            completed = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    assert!(completed, "native beacon task did not complete");
    let (status, stopped) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{listener_id}/stop"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
}

#[tokio::test]
async fn http_beacon_encrypted_protocol_identity_files_and_profile_headers_work() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, profile) = call(
        &app,
        Method::POST,
        "/api/c2/profiles",
        Some(&token),
        Some(json!({
            "name": "Stealth HTTP",
            "response_headers": {"X-Beacon-Profile": "stealth"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{profile}");
    let profile_id = profile["profile"]["id"].as_str().expect("profile id");
    let port = reserve_port().await;
    let (status, listener) = call(
        &app,
        Method::POST,
        "/api/c2/listeners",
        Some(&token),
        Some(json!({
            "name": "Encrypted HTTP beacon",
            "type": "http_beacon",
            "bind_host": "127.0.0.1",
            "bind_port": port,
            "profile_id": profile_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listener}");
    let listener_id = listener["listener"]["id"].as_str().expect("listener id");
    let implant_token = listener["implant_token"].as_str().expect("implant token");
    let encryption_key =
        sqlx::query_scalar::<_, String>("SELECT encryption_key FROM c2_listeners WHERE id = ?")
            .bind(listener_id)
            .fetch_one(app.state.db.pool())
            .await
            .expect("listener encryption key");
    let (status, started) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{listener_id}/start"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");

    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");
    let session_token = ["c2", "test", "identity", "encrypted-http", "0000000001"].join("-");
    let checkin_body = encrypt_beacon_frame(
        &encryption_key,
        &json!({
            "implant_uuid": "encrypted-http-implant",
            "hostname": "encrypted-host",
            "username": "operator",
            "os": "linux",
            "arch": "x86_64",
            "internal_ip": "127.0.0.1",
            "sleep_seconds": 7
        }),
    );
    let checkin = client
        .post(format!("{base}/check_in"))
        .header("x-implant-token", implant_token)
        .header("x-session-token", &session_token)
        .body(checkin_body)
        .send()
        .await
        .expect("encrypted check-in");
    let checkin_status = checkin.status();
    let profile_header = checkin
        .headers()
        .get("x-beacon-profile")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let content_type = checkin
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let checkin_body = checkin.text().await.expect("encrypted check-in body");
    assert_eq!(checkin_status, reqwest::StatusCode::OK, "{checkin_body}");
    assert_eq!(profile_header.as_deref(), Some("stealth"));
    assert_eq!(content_type.as_deref(), Some("application/octet-stream"));
    let checkin = decrypt_beacon_frame(&encryption_key, &checkin_body);
    let session_id = checkin["session_id"].as_str().expect("session id");
    assert_eq!(checkin["next_sleep"], 7);
    assert_eq!(checkin["has_tasks"], false);
    assert!(checkin.get("task").is_none_or(Value::is_null));

    let (status, download_task) = call(
        &app,
        Method::POST,
        &format!("/api/c2/sessions/{session_id}/tasks"),
        Some(&token),
        Some(json!({
            "task_type": "download",
            "payload": {"remote_path": "/tmp/evidence.bin"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{download_task}");
    let download_task_id = download_task["task"]["id"]
        .as_str()
        .expect("download task id");
    let boundary = "----csai-c2-upload";
    let mut upload_body = Vec::new();
    upload_body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"session_id\"\r\n\r\n{session_id}\r\n"
        )
        .as_bytes(),
    );
    upload_body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"remote_path\"\r\n\r\n/tmp/from-server.bin\r\n"
        )
        .as_bytes(),
    );
    upload_body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"from-server.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    upload_body.extend_from_slice(b"server-to-implant");
    upload_body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let upload_response = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/c2/files/upload")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(upload_body))
                .unwrap(),
        )
        .await
        .expect("operator upload response");
    assert_eq!(upload_response.status(), StatusCode::OK);
    let uploaded: Value = serde_json::from_slice(
        &to_bytes(upload_response.into_body(), 1024 * 1024)
            .await
            .expect("operator upload body"),
    )
    .expect("operator upload JSON");
    let staged_file_id = uploaded["file_id"].as_str().expect("uploaded file id");
    assert_eq!(uploaded["filename"], "from-server.bin");
    assert_eq!(uploaded["size"], 17);
    let (status, listed_files) = call(
        &app,
        Method::GET,
        &format!("/api/c2/files?session_id={session_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed_files}");
    assert!(listed_files["files"].as_array().is_some_and(|files| {
        files
            .iter()
            .any(|file| file["id"].as_str() == Some(staged_file_id))
    }));
    let (status, upload_task) = call(
        &app,
        Method::POST,
        &format!("/api/c2/sessions/{session_id}/tasks"),
        Some(&token),
        Some(json!({
            "task_type": "upload",
            "payload": {
                "remote_path": "/tmp/from-server.bin",
                "file_id": staged_file_id
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{upload_task}");
    let upload_task_id = upload_task["task"]["id"].as_str().expect("upload task id");

    let poll = client
        .post(format!("{base}/check_in"))
        .header("x-implant-token", implant_token)
        .header("x-session-token", &session_token)
        .body(encrypt_beacon_frame(
            &encryption_key,
            &json!({"implant_uuid": "encrypted-http-implant"}),
        ))
        .send()
        .await
        .expect("encrypted check-in poll");
    let poll = decrypt_beacon_frame(
        &encryption_key,
        &poll.text().await.expect("encrypted poll body"),
    );
    assert_eq!(poll["has_tasks"], true);
    assert!(poll.get("task").is_none_or(Value::is_null));

    let wrong_identity = client
        .get(format!("{base}/tasks?session_id={session_id}"))
        .header("x-implant-token", implant_token)
        .header(
            "x-session-token",
            ["c2", "test", "wrong-identity", "0000000001"].join("-"),
        )
        .send()
        .await
        .expect("wrong identity poll");
    assert_eq!(wrong_identity.status(), reqwest::StatusCode::UNAUTHORIZED);

    let tasks_response = client
        .get(format!("{base}/tasks?session_id={session_id}"))
        .header("x-implant-token", implant_token)
        .header("x-session-token", &session_token)
        .send()
        .await
        .expect("encrypted tasks poll");
    assert_eq!(tasks_response.status(), reqwest::StatusCode::OK);
    let tasks = decrypt_beacon_frame(
        &encryption_key,
        &tasks_response.text().await.expect("encrypted tasks body"),
    );
    let task_ids = tasks["tasks"]
        .as_array()
        .expect("tasks array")
        .iter()
        .filter_map(|task| task["task_id"].as_str())
        .collect::<Vec<_>>();
    assert!(task_ids.contains(&download_task_id));
    assert!(task_ids.contains(&upload_task_id));

    let blob = base64::engine::general_purpose::STANDARD.encode(b"result-bytes");
    let result = client
        .post(format!("{base}/result"))
        .header("x-implant-token", implant_token)
        .header("x-session-token", &session_token)
        .body(encrypt_beacon_frame(
            &encryption_key,
            &json!({
                "task_id": download_task_id,
                "success": true,
                "output": "downloaded 12 bytes",
                "blob_b64": blob,
                "blob_suffix": ".bin",
                "started_at": 1000,
                "ended_at": 1125
            }),
        ))
        .send()
        .await
        .expect("encrypted task result");
    assert_eq!(result.status(), reqwest::StatusCode::OK);
    let result = decrypt_beacon_frame(
        &encryption_key,
        &result.text().await.expect("encrypted result body"),
    );
    assert_eq!(result["ok"], true);
    let (_, completed) = call(
        &app,
        Method::GET,
        &format!("/api/c2/tasks/{download_task_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(completed["task"]["duration_ms"], 125);
    let blob_path = completed["task"]["result_blob_path"]
        .as_str()
        .expect("result blob path");
    assert_eq!(
        std::fs::read(blob_path).expect("result blob"),
        b"result-bytes"
    );

    let upload = client
        .post(format!("{base}/upload?task_id={upload_task_id}"))
        .header("x-implant-token", implant_token)
        .header("x-session-token", &session_token)
        .body(encrypt_beacon_bytes(&encryption_key, b"uploaded-bytes"))
        .send()
        .await
        .expect("encrypted upload");
    assert_eq!(upload.status(), reqwest::StatusCode::OK);
    let upload = decrypt_beacon_frame(
        &encryption_key,
        &upload.text().await.expect("encrypted upload body"),
    );
    assert_eq!(upload["ok"], 1);
    assert_eq!(upload["size"], 14);
    let uploaded_path = std::path::PathBuf::from(&app.state.config.agent.workspace_root_dir)
        .join("c2-payloads/uploads")
        .join(format!("{upload_task_id}.bin"));
    assert_eq!(
        std::fs::read(uploaded_path).expect("uploaded beacon file"),
        b"uploaded-bytes"
    );

    let file = client
        .get(format!("{base}/file/{staged_file_id}"))
        .header("x-implant-token", implant_token)
        .header("x-session-token", &session_token)
        .send()
        .await
        .expect("encrypted file download");
    assert_eq!(file.status(), reqwest::StatusCode::OK);
    let file = decrypt_beacon_frame(
        &encryption_key,
        &file.text().await.expect("encrypted file body"),
    );
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(file["file_data"].as_str().expect("file data"))
        .expect("decode file data");
    assert_eq!(decoded, b"server-to-implant");

    let event_stream = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/c2/events/stream")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("event stream response");
    assert_eq!(event_stream.status(), StatusCode::OK);
    assert_eq!(
        event_stream
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/event-stream")
    );
    drop(event_stream);

    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{listener_id}/stop"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

fn yaml_child<'a>(value: &'a mut serde_yaml::Value, key: &str) -> &'a mut serde_yaml::Value {
    let mapping = value.as_mapping_mut().expect("yaml mapping");
    if !mapping.contains_key(key) {
        mapping.insert(
            serde_yaml::Value::String(key.to_owned()),
            serde_yaml::Value::Mapping(Default::default()),
        );
    }
    mapping.get_mut(key).expect("yaml child")
}

async fn mock_plugin_hello() -> &'static str {
    "plugin-hello"
}

async fn mock_plugin_page() -> axum::response::Html<&'static str> {
    axum::response::Html("<script src=\"/assets/app.js\"></script>")
}

async fn mock_plugin_asset() -> &'static str {
    "console.log('plugin');"
}

async fn mock_llm_handler(
    axum::extract::State(recorded): axum::extract::State<
        std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
    >,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> axum::Json<Value> {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    recorded.lock().expect("llm lock").push(json!({
        "authorization": authorization,
        "body": body,
    }));
    axum::Json(json!({"ok": true}))
}

#[tokio::test]
async fn plugin_hub_manages_catalog_logs_embed_proxy_gateway_and_llm_bindings() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, _) = call(&app, Method::GET, "/api/plugins/catalog", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, catalog) = call(
        &app,
        Method::GET,
        "/api/plugins/catalog",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    assert!(
        catalog["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["id"] == "artex"))
    );

    let (status, saved) = call(
        &app,
        Method::POST,
        "/api/plugins/catalog",
        Some(&token),
        Some(json!({
            "id": "demo-plugin",
            "title": "Demo Plugin",
            "repository": "https://github.com/example/demo-plugin",
            "summary": "demo entry"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["item"]["id"], "demo-plugin");
    assert_eq!(saved["item"]["availability"], "inspection_only");
    let (status, _) = call(
        &app,
        Method::DELETE,
        "/api/plugins/catalog/demo-plugin",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = call(
        &app,
        Method::DELETE,
        "/api/plugins/catalog/artex",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, hidden) = call(
        &app,
        Method::GET,
        "/api/plugins/catalog",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(hidden["hidden_builtins"], 1);
    let (_, restored) = call(
        &app,
        Method::POST,
        "/api/plugins/catalog/restore",
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(restored["restored"], 1);

    let (status, headers, schema) = call_text(
        &app,
        Method::GET,
        "/api/plugins/schemas/manifest-v1",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("application/schema+json"))
    );
    assert!(schema.contains("plugins.csai.io/v1"));

    let plugin_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("plugin listener");
    let plugin_port = plugin_listener.local_addr().expect("plugin addr").port();
    let plugin_app = Router::new()
        .route("/hello", axum::routing::get(mock_plugin_hello))
        .route("/page", axum::routing::get(mock_plugin_page))
        .route("/assets/app.js", axum::routing::get(mock_plugin_asset));
    tokio::spawn(async move {
        axum::serve(plugin_listener, plugin_app)
            .await
            .expect("plugin mock server");
    });

    let llm_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("llm listener");
    let llm_port = llm_listener.local_addr().expect("llm addr").port();
    let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let llm_app = Router::new()
        .route(
            "/v1/chat/completions",
            axum::routing::post(mock_llm_handler),
        )
        .with_state(recorded.clone());
    tokio::spawn(async move {
        axum::serve(llm_listener, llm_app)
            .await
            .expect("llm mock server");
    });
    {
        let mut document = app.state.config_document.write().expect("config lock");
        let channel = yaml_child(
            yaml_child(yaml_child(&mut document, "ai"), "channels"),
            "primary",
        );
        let mapping = channel.as_mapping_mut().expect("channel mapping");
        mapping.insert(
            serde_yaml::Value::String("base_url".into()),
            serde_yaml::Value::String(format!("http://127.0.0.1:{llm_port}/v1")),
        );
        mapping.insert(
            serde_yaml::Value::String("api_key".into()),
            serde_yaml::Value::String("upstream-secret".into()),
        );
        mapping.insert(
            serde_yaml::Value::String("model".into()),
            serde_yaml::Value::String("upstream-model".into()),
        );
    }
    let (status, channels) = call(
        &app,
        Method::GET,
        "/api/plugins/llm/channels",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{channels}");
    assert_eq!(channels["channels"][0]["protocol"], "openai_chat");

    let install_id = "11111111-1111-4111-8111-111111111111";
    let version_id = "22222222-2222-4222-8222-222222222222";
    let admin_id = app
        .state
        .auth
        .validate(&token)
        .await
        .expect("session")
        .user
        .id;
    let manifest = json!({
        "apiVersion": "plugins.csai.io/v1",
        "kind": "WebPlugin",
        "metadata": {
            "id": "demo-plugin",
            "title": "Demo Plugin",
            "version": "1.0.0",
            "repository": "https://github.com/example/demo-plugin"
        },
        "distribution": [{"type": "release", "assets": []}],
        "web": {"route": "root", "entryPath": "/", "healthPath": "/"},
        "access": {"mode": "plugin_login"},
        "permissions": {"persistentData": true, "modelGateway": true, "egress": []},
        "llm": {
            "selection": "single_active",
            "bindings": [{
                "protocol": "openai_chat",
                "env": {"OPENAI_API_KEY": "gateway_token"}
            }]
        }
    });
    let version_dir = app._temp.path().join("demo-version");
    std::fs::create_dir_all(&version_dir).expect("version dir");
    let now = csai_server::db::sqlite_time_now();
    sqlx::query(
        "INSERT INTO plugin_installs (id, catalog_id, plugin_id, source_identity, title, owner_user_id, desired_state, observed_state, active_version_id, generation, driver, endpoint_ref, observed_port, created_at, updated_at) VALUES (?, '', 'demo-plugin', 'https://github.com/example/demo-plugin', 'Demo Plugin', ?, 'running', 'healthy', ?, 1, 'release', ?, ?, ?, ?)",
    )
    .bind(install_id)
    .bind(&admin_id)
    .bind(version_id)
    .bind(format!("http://127.0.0.1:{plugin_port}"))
    .bind(i64::from(plugin_port))
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert plugin install");
    sqlx::query(
        "INSERT INTO plugin_versions (id, install_id, version, manifest_json, manifest_digest, artifact_identity, artifact_digest, driver, storage_key, approval_json, plan_json, created_at) VALUES (?, ?, '1.0.0', ?, 'manifest-digest', 'artifact-identity', 'artifact-digest', 'release', ?, '{}', '{}', ?)",
    )
    .bind(version_id)
    .bind(install_id)
    .bind(manifest.to_string())
    .bind(version_dir.display().to_string())
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert plugin version");
    sqlx::query(
        "INSERT INTO plugin_llm_bindings (install_id, protocol, mode, channel_id, concurrency, rpm, token_budget) VALUES (?, 'openai_chat', 'follow_default', '', 4, 60, 2000000)",
    )
    .bind(install_id)
    .execute(app.state.db.pool())
    .await
    .expect("insert llm binding");
    sqlx::query(
        "INSERT INTO plugin_runtime_logs (install_id, message, created_at) VALUES (?, 'first log line', ?), (?, 'second log line', ?)",
    )
    .bind(install_id)
    .bind(&now)
    .bind(install_id)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert plugin logs");

    let (status, logs) = call(
        &app,
        Method::GET,
        &format!("/api/plugins/installs/{install_id}/logs?after=0&limit=10"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{logs}");
    assert_eq!(logs["items"].as_array().map(Vec::len), Some(2));
    let cursor = logs["next_cursor"].as_i64().expect("log cursor");
    let (_, tail) = call(
        &app,
        Method::GET,
        &format!("/api/plugins/installs/{install_id}/logs?after={cursor}&limit=10"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(tail["items"].as_array().map(Vec::len), Some(0));
    assert_eq!(tail["next_cursor"], cursor);

    let (status, patched) = call(
        &app,
        Method::PATCH,
        &format!("/api/plugins/installs/{install_id}/llm"),
        Some(&token),
        Some(json!({
            "mode": "channel",
            "channel_id": "primary",
            "limits": {"concurrency": 4, "rpm": 60, "token_budget": 2000000}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["bindings"][0]["mode"], "channel");
    assert_eq!(patched["bindings"][0]["protocol"], "openai_chat");
    assert_eq!(patched["restart_required"], true);

    let gateway_token = "gateway-token";
    let gateway_digest = hex::encode(Sha256::digest(gateway_token.as_bytes()));
    sqlx::query(
        "INSERT INTO plugin_gateway_keys (digest, install_id, generation, protocol, created_at) VALUES (?, ?, 1, 'openai_chat', ?)",
    )
    .bind(&gateway_digest)
    .bind(install_id)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert gateway key");
    let (status, gateway_response) = call(
        &app,
        Method::POST,
        &format!("/api/plugins/gateway/{install_id}/v1/chat/completions"),
        Some(gateway_token),
        Some(json!({"model": "alias", "messages": []})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{gateway_response}");
    assert_eq!(gateway_response["ok"], true);
    let captured = recorded.lock().expect("llm lock").clone();
    assert_eq!(captured[0]["authorization"], "Bearer upstream-secret");
    assert_eq!(captured[0]["body"]["model"], "upstream-model");

    let (status, embed) = call(
        &app,
        Method::POST,
        &format!("/api/plugins/installs/{install_id}/embed-sessions"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{embed}");
    let action = embed["action"].as_str().expect("embed action");
    let ticket = embed["ticket"].as_str().expect("embed ticket");
    let ticket_hash = format!("{:x}", Sha256::digest(ticket.as_bytes()));
    let stored_ticket = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM plugin_embed_tickets WHERE ticket_hash = ?",
    )
    .bind(&ticket_hash)
    .fetch_one(app.state.db.pool())
    .await
    .expect("stored embed ticket count");
    assert_eq!(stored_ticket, 1);
    let plaintext_ticket = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM plugin_embed_tickets WHERE ticket_hash = ?",
    )
    .bind(ticket)
    .fetch_one(app.state.db.pool())
    .await
    .expect("plaintext embed ticket count");
    assert_eq!(plaintext_ticket, 0);
    let form_body = format!("ticket={ticket}");
    let exchange = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(action)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(form_body))
                .unwrap(),
        )
        .await
        .expect("embed exchange");
    assert_eq!(exchange.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        exchange
            .headers()
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok()),
        Some(format!("/api/plugins/proxy/{install_id}/").as_str())
    );
    let set_cookie = exchange
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .expect("embed cookie");
    let cookie = set_cookie.split(';').next().expect("cookie pair");
    let remaining_ticket = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM plugin_embed_tickets WHERE ticket_hash = ?",
    )
    .bind(&ticket_hash)
    .fetch_one(app.state.db.pool())
    .await
    .expect("consumed embed ticket count");
    assert_eq!(remaining_ticket, 0);
    let replay = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(action)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("ticket={ticket}")))
                .unwrap(),
        )
        .await
        .expect("embed replay");
    assert_eq!(replay.status(), StatusCode::FORBIDDEN);

    let (status, _, hello) = call_text(
        &app,
        Method::GET,
        &format!("/api/plugins/proxy/{install_id}/hello"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(!hello.contains("plugin-hello"));
    let proxy = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/plugins/proxy/{install_id}/hello"))
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("proxy response");
    assert_eq!(proxy.status(), StatusCode::OK);
    let proxy_body = to_bytes(proxy.into_body(), 1024 * 1024)
        .await
        .expect("proxy body");
    assert_eq!(&proxy_body[..], b"plugin-hello");
    let page = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/plugins/proxy/{install_id}/page"))
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("proxy page");
    assert_eq!(page.status(), StatusCode::OK);
    let page_body = String::from_utf8(
        to_bytes(page.into_body(), 1024 * 1024)
            .await
            .expect("page body")
            .to_vec(),
    )
    .expect("page text");
    assert!(page_body.contains(&format!(
        "src=\"/api/plugins/proxy/{install_id}/assets/app.js\""
    )));
    let session_token = cookie
        .split_once('=')
        .map(|(_, value)| value)
        .expect("embed cookie value");
    let session_hash = format!("{:x}", Sha256::digest(session_token.as_bytes()));
    let stored_sessions = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM plugin_embed_sessions WHERE token_hash = ? AND expires_at > strftime('%s', 'now')",
    )
    .bind(&session_hash)
    .fetch_one(app.state.db.pool())
    .await
    .expect("stored embed session count");
    assert_eq!(stored_sessions, 1);
    let plaintext_sessions = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM plugin_embed_sessions WHERE token_hash = ?",
    )
    .bind(session_token)
    .fetch_one(app.state.db.pool())
    .await
    .expect("plaintext embed session count");
    assert_eq!(plaintext_sessions, 0);
    sqlx::query("UPDATE plugin_embed_sessions SET expires_at = 0 WHERE token_hash = ?")
        .bind(&session_hash)
        .execute(app.state.db.pool())
        .await
        .expect("expire embed session");
    let expired = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/plugins/proxy/{install_id}/hello"))
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("expired proxy response");
    assert_eq!(expired.status(), StatusCode::UNAUTHORIZED);

    let (status, operation) = call(
        &app,
        Method::POST,
        &format!("/api/plugins/installs/{install_id}/operations"),
        Some(&token),
        Some(json!({"kind": "stop", "idempotency_key": "stop-demo-1"})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{operation}");
    let operation_id = operation["id"].as_str().expect("operation id");
    let mut operation_status = String::new();
    for _ in 0..40 {
        let (_, current) = call(
            &app,
            Method::GET,
            &format!("/api/plugins/operations/{operation_id}"),
            Some(&token),
            None,
        )
        .await;
        operation_status = current["status"].as_str().unwrap_or_default().to_owned();
        if operation_status == "succeeded" || operation_status == "failed" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(operation_status, "succeeded");
    let (_, repeated) = call(
        &app,
        Method::POST,
        &format!("/api/plugins/installs/{install_id}/operations"),
        Some(&token),
        Some(json!({"kind": "stop", "idempotency_key": "stop-demo-1"})),
    )
    .await;
    assert_eq!(repeated["id"], operation_id);
}

fn encrypt_beacon_frame(key_b64: &str, value: &Value) -> String {
    encrypt_beacon_bytes(key_b64, value.to_string().as_bytes())
}

fn encrypt_beacon_bytes(key_b64: &str, plaintext: &[u8]) -> String {
    let key = base64::engine::general_purpose::STANDARD
        .decode(key_b64)
        .expect("key base64");
    let cipher = Aes256Gcm::new_from_slice(&key).expect("cipher");
    let mut nonce = [0u8; 12];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut nonce);
    let mut output = nonce.to_vec();
    output.extend(
        cipher
            .encrypt(Nonce::from_slice(&nonce), plaintext)
            .expect("encrypt"),
    );
    base64::engine::general_purpose::STANDARD.encode(output)
}

fn decrypt_beacon_frame(key_b64: &str, encoded: &str) -> Value {
    let key = base64::engine::general_purpose::STANDARD
        .decode(key_b64)
        .expect("key base64");
    let raw = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .expect("frame base64");
    let cipher = Aes256Gcm::new_from_slice(&key).expect("cipher");
    let plaintext = cipher
        .decrypt(Nonce::from_slice(&raw[..12]), &raw[12..])
        .expect("decrypt");
    serde_json::from_slice(&plaintext).expect("frame json")
}

async fn write_tcp_test_frame(stream: &mut tokio::net::TcpStream, encoded: &str) {
    let bytes = encoded.as_bytes();
    stream
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .await
        .expect("write frame length");
    stream.write_all(bytes).await.expect("write frame body");
}

async fn read_tcp_test_frame(stream: &mut tokio::net::TcpStream) -> String {
    let mut header = [0u8; 4];
    stream
        .read_exact(&mut header)
        .await
        .expect("read frame length");
    let length = u32::from_be_bytes(header) as usize;
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).await.expect("read frame body");
    String::from_utf8(body).expect("frame utf8")
}

async fn reserve_port() -> u16 {
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("probe port");
    let port = probe.local_addr().expect("probe addr").port();
    drop(probe);
    port
}

async fn create_c2_listener(
    app: &TestApp,
    token: &str,
    listener_type: &str,
    port: u16,
    config: Value,
) -> (String, String) {
    let (status, created) = call(
        app,
        Method::POST,
        "/api/c2/listeners",
        Some(token),
        Some(json!({
            "name": format!("live {listener_type}"),
            "type": listener_type,
            "bind_host": "127.0.0.1",
            "bind_port": port,
            "config": config
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    (
        created["listener"]["id"]
            .as_str()
            .expect("listener id")
            .to_owned(),
        created["implant_token"]
            .as_str()
            .expect("implant token")
            .to_owned(),
    )
}

#[tokio::test]
async fn https_websocket_and_tcp_c2_transports_encrypt_and_exchange_tasks() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let https_port = reserve_port().await;
    let (https_id, https_token) =
        create_c2_listener(&app, &token, "https_beacon", https_port, json!({})).await;
    let (status, started) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{https_id}/start"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let https_client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .expect("https client");
    let https_base = format!("https://127.0.0.1:{https_port}");
    let https_session_token = ["c2", "test", "identity", "https-http", "0000000001"].join("-");
    let checkin = https_client
        .post(format!("{https_base}/check_in"))
        .bearer_auth(&https_token)
        .header("x-session-token", &https_session_token)
        .json(&json!({
            "implant_uuid": "https-implant",
            "hostname": "https-host",
            "username": "operator",
            "os": "linux",
            "arch": "x86_64",
            "internal_ip": "127.0.0.1"
        }))
        .send()
        .await
        .expect("https check-in");
    assert_eq!(checkin.status(), reqwest::StatusCode::OK);
    let checkin = checkin.json::<Value>().await.expect("https check-in json");
    let session_id = checkin["session_id"].as_str().expect("https session");
    let (status, task) = call(
        &app,
        Method::POST,
        &format!("/api/c2/sessions/{session_id}/tasks"),
        Some(&token),
        Some(json!({"task_type": "shell", "payload": {"command": "id"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{task}");
    let https_task_id = task["task"]["id"].as_str().expect("https task id");
    let poll = https_client
        .post(format!("{https_base}/check_in"))
        .bearer_auth(&https_token)
        .header("x-session-token", &https_session_token)
        .json(&json!({"implant_uuid": "https-implant"}))
        .send()
        .await
        .expect("https poll");
    assert_eq!(poll.status(), reqwest::StatusCode::OK);
    let poll = poll.json::<Value>().await.expect("https poll json");
    assert_eq!(poll["has_tasks"], true);
    assert_eq!(poll["task"]["id"], https_task_id);
    let result = https_client
        .post(format!("{https_base}/result"))
        .header("x-implant-token", &https_token)
        .header("x-session-token", &https_session_token)
        .json(&json!({
            "task_id": https_task_id,
            "status": "success",
            "result": {"stdout": "https-ok"}
        }))
        .send()
        .await
        .expect("https result");
    assert_eq!(result.status(), reqwest::StatusCode::OK);
    let (_, completed) = call(
        &app,
        Method::GET,
        &format!("/api/c2/tasks/{https_task_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(completed["task"]["status"], "success");
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{https_id}/stop"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let ws_port = reserve_port().await;
    let (ws_id, ws_token) = create_c2_listener(
        &app,
        &token,
        "websocket",
        ws_port,
        json!({"beacon_ws_path": "/ws"}),
    )
    .await;
    let (status, started) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{ws_id}/start"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let ws_key: String = sqlx::query_scalar("SELECT encryption_key FROM c2_listeners WHERE id = ?")
        .bind(&ws_id)
        .fetch_one(app.state.db.pool())
        .await
        .expect("ws key");
    let mut ws_request = format!("ws://127.0.0.1:{ws_port}/ws")
        .into_client_request()
        .expect("ws request");
    ws_request.headers_mut().insert(
        "authorization",
        format!("Bearer {ws_token}")
            .parse()
            .expect("ws auth header"),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_request)
        .await
        .expect("ws connect");
    let checkin_frame = encrypt_beacon_frame(
        &ws_key,
        &json!({
            "type": "checkin",
            "data": {
                "implant_uuid": "ws-implant",
                "hostname": "ws-host",
                "username": "operator",
                "os": "linux",
                "arch": "x86_64",
                "internal_ip": "127.0.0.1"
            }
        }),
    );
    ws.send(tokio_tungstenite::tungstenite::Message::Text(
        checkin_frame.into(),
    ))
    .await
    .expect("ws checkin");
    let mut ws_session_id = None;
    for _ in 0..40 {
        ws_session_id = sqlx::query_scalar::<_, String>(
            "SELECT id FROM c2_sessions WHERE listener_id = ? AND implant_uuid = 'ws-implant' LIMIT 1",
        )
        .bind(&ws_id)
        .fetch_optional(app.state.db.pool())
        .await
        .expect("ws session query");
        if ws_session_id.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let ws_session_id = ws_session_id.expect("ws session registered");
    let (status, ws_task) = call(
        &app,
        Method::POST,
        &format!("/api/c2/sessions/{ws_session_id}/tasks"),
        Some(&token),
        Some(json!({"task_type": "shell", "payload": {"command": "whoami"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ws_task}");
    let ws_task_id = ws_task["task"]["id"]
        .as_str()
        .expect("ws task id")
        .to_owned();
    let message = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
        .await
        .expect("ws task timeout")
        .expect("ws stream ended")
        .expect("ws message");
    let encoded = match message {
        tokio_tungstenite::tungstenite::Message::Text(value) => value.to_string(),
        other => panic!("unexpected ws message: {other:?}"),
    };
    let decoded = decrypt_beacon_frame(&ws_key, &encoded);
    assert_eq!(decoded["type"], "task");
    assert_eq!(decoded["data"]["task_id"], ws_task_id);
    let result_frame = encrypt_beacon_frame(
        &ws_key,
        &json!({
            "type": "result",
            "data": {
                "task_id": ws_task_id,
                "status": "success",
                "result": {"stdout": "ws-ok"}
            }
        }),
    );
    ws.send(tokio_tungstenite::tungstenite::Message::Text(
        result_frame.into(),
    ))
    .await
    .expect("ws result");
    let mut ws_status = String::new();
    for _ in 0..40 {
        let (_, task) = call(
            &app,
            Method::GET,
            &format!("/api/c2/tasks/{ws_task_id}"),
            Some(&token),
            None,
        )
        .await;
        ws_status = task["task"]["status"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if ws_status == "success" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(ws_status, "success");
    let _ = ws.close(None).await;
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{ws_id}/stop"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let tcp_port = reserve_port().await;
    let (tcp_id, tcp_token) =
        create_c2_listener(&app, &token, "tcp_reverse", tcp_port, json!({})).await;
    let (status, started) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{tcp_id}/start"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let tcp_key: String =
        sqlx::query_scalar("SELECT encryption_key FROM c2_listeners WHERE id = ?")
            .bind(&tcp_id)
            .fetch_one(app.state.db.pool())
            .await
            .expect("tcp key");
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", tcp_port))
        .await
        .expect("tcp connect");
    stream.write_all(b"CSB1").await.expect("tcp magic");
    let checkin = encrypt_beacon_frame(
        &tcp_key,
        &json!({
            "op": "check_in",
            "token": tcp_token,
            "check": {
                "implant_uuid": "tcp-implant",
                "hostname": "tcp-host",
                "username": "operator",
                "os": "linux",
                "arch": "x86_64",
                "internal_ip": "127.0.0.1"
            }
        }),
    );
    write_tcp_test_frame(&mut stream, &checkin).await;
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        read_tcp_test_frame(&mut stream),
    )
    .await
    .expect("tcp checkin timeout");
    let checkin = decrypt_beacon_frame(&tcp_key, &response);
    let tcp_session_id = checkin["session_id"].as_str().expect("tcp session");
    let (status, tcp_task) = call(
        &app,
        Method::POST,
        &format!("/api/c2/sessions/{tcp_session_id}/tasks"),
        Some(&token),
        Some(json!({"task_type": "shell", "payload": {"command": "uname -a"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tcp_task}");
    let tcp_task_id = tcp_task["task"]["id"]
        .as_str()
        .expect("tcp task id")
        .to_owned();
    let tasks_request = encrypt_beacon_frame(
        &tcp_key,
        &json!({"op": "tasks", "token": tcp_token, "session_id": tcp_session_id}),
    );
    write_tcp_test_frame(&mut stream, &tasks_request).await;
    let tasks_response = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        read_tcp_test_frame(&mut stream),
    )
    .await
    .expect("tcp tasks timeout");
    let tasks = decrypt_beacon_frame(&tcp_key, &tasks_response);
    assert_eq!(tasks["tasks"][0]["task_id"], tcp_task_id);
    let result_request = encrypt_beacon_frame(
        &tcp_key,
        &json!({
            "op": "result",
            "token": tcp_token,
            "result": {
                "task_id": tcp_task_id,
                "status": "success",
                "result": {"stdout": "tcp-ok"}
            }
        }),
    );
    write_tcp_test_frame(&mut stream, &result_request).await;
    let result_response = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        read_tcp_test_frame(&mut stream),
    )
    .await
    .expect("tcp result timeout");
    let _ = decrypt_beacon_frame(&tcp_key, &result_response);
    let (_, completed) = call(
        &app,
        Method::GET,
        &format!("/api/c2/tasks/{tcp_task_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(completed["task"]["status"], "success");
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{tcp_id}/stop"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn operations_and_evidence_api_records_redacted_http_requests_and_round_trips_exports() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, operations) = call(
        &app,
        Method::PUT,
        "/api/config/operations",
        Some(&token),
        Some(json!({
            "fetch_enabled": false,
            "http_enabled": true,
            "record_http": true,
            "record_llm": false,
            "retention_days": 7,
            "max_body_bytes": 65536,
            "allow_private_http": true,
            "script_review": false,
            "sandbox": {
                "enabled": false,
                "image": "ghcr.io/sycun/cyberstrikeai:kali",
                "network": "none",
                "memory_mib": 1024,
                "cpus": 1.0,
                "pids": 128
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{operations}");
    assert_eq!(operations["http_enabled"], true);

    let (status, health) = call(
        &app,
        Method::GET,
        "/api/config/operations/health",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{health}");
    assert_eq!(health["switches"]["http_enabled"], true);
    assert_eq!(health["backup_posture"]["secret_key_excluded"], true);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local evidence server");
    let address = listener.local_addr().expect("local evidence address");
    let server = tokio::spawn(async move {
        let app = Router::new().route(
            "/probe",
            axum::routing::post(|| async {
                (
                    StatusCode::CREATED,
                    [(header::HeaderName::from_static("x-probe"), "ok")],
                    "pong",
                )
            }),
        );
        axum::serve(listener, app)
            .await
            .expect("local evidence server");
    });

    let (status, conversation) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&token),
        Some(json!({"title": "Evidence QA"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conversation}");
    let conversation_id = conversation["id"].as_str().expect("conversation id");

    let (status, sent) = call(
        &app,
        Method::POST,
        "/api/evidence/request",
        Some(&token),
        Some(json!({
            "url": format!("http://{address}/probe?token=secret"),
            "method": "POST",
            "headers": {
                "Authorization": "Bearer must-not-persist",
                "X-Test": "visible"
            },
            "body": "request-body",
            "conversation_id": conversation_id,
            "timeout_seconds": 5
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(sent["status"], 201);
    let manual_id = sent["evidence_id"].as_str().expect("manual evidence id");

    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/api/evidence/{manual_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["response_text"], "pong");
    assert_eq!(
        detail["record"]["payload"]["request_headers"]["Authorization"][0],
        "[REDACTED]"
    );
    assert_eq!(
        detail["record"]["payload"]["request_headers"]["X-Test"][0],
        "visible"
    );
    assert!(
        !detail["record"]["url"]
            .as_str()
            .unwrap_or_default()
            .contains("secret")
    );
    assert_eq!(detail["record"]["provenance"]["headers_redacted"], true);

    let (status, imported) = call(
        &app,
        Method::POST,
        "/api/evidence/import",
        Some(&token),
        Some(json!({
            "source": "burp_suite",
            "method": "GET",
            "url": "http://example.test/login?api_key=hidden",
            "status": 200,
            "duration_ms": 12,
            "request_headers": {"Cookie": "session=secret"},
            "response_headers": {"Content-Type": "text/html"},
            "response_body": "login page",
            "conversation_id": conversation_id,
            "note": "captured from QA"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{imported}");
    let imported_id = imported["evidence_id"]
        .as_str()
        .expect("imported evidence id");

    let (status, vulnerability) = call(
        &app,
        Method::POST,
        "/api/vulnerabilities",
        Some(&token),
        Some(json!({
            "conversation_id": conversation_id,
            "title": "Evidence binding QA",
            "description": "verifies evidence references",
            "severity": "high",
            "target": "https://example.test",
            "type": "other"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{vulnerability}");
    let vulnerability_id = vulnerability["id"].as_str().expect("vulnerability id");

    let (status, bound) = call(
        &app,
        Method::POST,
        &format!("/api/evidence/{imported_id}/bind"),
        Some(&token),
        Some(json!({
            "vulnerability_id": vulnerability_id,
            "role": "proof",
            "note": "manual verification"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{bound}");
    assert_eq!(bound["success"], true);

    let (status, listed) = call(
        &app,
        Method::GET,
        &format!("/api/evidence?kind=http&vulnerability_id={vulnerability_id}&limit=30"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["items"][0]["id"], imported_id);
    assert_eq!(listed["items"][0]["bindings"][0]["role"], "proof");

    let (status, _, exported) = call_json_bytes(
        &app,
        Method::GET,
        &format!("/api/evidence/{manual_id}/export"),
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let exported: Value = serde_json::from_slice(&exported).expect("exported evidence JSON");
    assert_eq!(exported["id"], manual_id);

    let (status, _) = call(
        &app,
        Method::DELETE,
        &format!("/api/evidence/{manual_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        Method::DELETE,
        &format!("/api/evidence/{imported_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    server.abort();
}

#[tokio::test]
async fn evidence_pagination_filters_visibility_before_slicing_pages() {
    let app = test_app().await;
    let admin_token = login(&app, "admin", "admin-password").await;
    let now = csai_server::db::sqlite_time_now();
    let password_hash = bcrypt::hash("user-password", 4).expect("hash");
    sqlx::query(
        r#"
        INSERT INTO rbac_users
            (id, username, display_name, password_hash, enabled, is_builtin, created_at, updated_at)
        VALUES ('evidence-user', 'evidence', '证据用户', ?, 1, 0, ?, ?)
        "#,
    )
    .bind(password_hash)
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert user");
    sqlx::query(
        r#"
        INSERT INTO rbac_roles
            (id, name, description, scope, is_system, created_at, updated_at)
        VALUES ('evidence-role', '证据角色', '', 'assigned', 0, ?, ?)
        "#,
    )
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert role");
    sqlx::query("INSERT INTO rbac_user_roles (user_id, role_id, created_at) VALUES ('evidence-user', 'evidence-role', ?)")
        .bind(&now)
        .execute(app.state.db.pool())
        .await
        .expect("assign role");
    for permission in ["chat:read", "chat:write", "monitor:read", "agent:execute"] {
        sqlx::query(
            "INSERT INTO rbac_role_permissions (role_id, permission_key, created_at) VALUES ('evidence-role', ?, ?)",
        )
        .bind(permission)
        .bind(&now)
        .execute(app.state.db.pool())
        .await
        .expect("grant permission");
    }
    let user_token = login(&app, "evidence", "user-password").await;

    let (status, admin_conversation) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&admin_token),
        Some(json!({"title": "Admin evidence"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{admin_conversation}");
    let admin_conversation_id = admin_conversation["id"]
        .as_str()
        .expect("admin conversation id");
    let (status, user_conversation) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&user_token),
        Some(json!({"title": "User evidence"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{user_conversation}");
    let user_conversation_id = user_conversation["id"]
        .as_str()
        .expect("user conversation id");

    let mut admin_ids = Vec::new();
    for index in 0..3 {
        let (status, imported) = call(
            &app,
            Method::POST,
            "/api/evidence/import",
            Some(&admin_token),
            Some(json!({
                "url": format!("http://admin.example/{index}"),
                "status": 200,
                "conversation_id": admin_conversation_id
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{imported}");
        admin_ids.push(
            imported["evidence_id"]
                .as_str()
                .expect("admin evidence id")
                .to_owned(),
        );
    }
    let mut user_ids = Vec::new();
    for index in 0..2 {
        let (status, imported) = call(
            &app,
            Method::POST,
            "/api/evidence/import",
            Some(&user_token),
            Some(json!({
                "url": format!("http://user.example/{index}"),
                "status": 200,
                "conversation_id": user_conversation_id
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{imported}");
        user_ids.push(
            imported["evidence_id"]
                .as_str()
                .expect("user evidence id")
                .to_owned(),
        );
    }
    for (id, timestamp) in [
        (&admin_ids[0], "2026-12-19T00:00:05Z"),
        (&user_ids[0], "2026-12-19T00:00:04Z"),
        (&admin_ids[1], "2026-12-19T00:00:03Z"),
        (&user_ids[1], "2026-12-19T00:00:02Z"),
        (&admin_ids[2], "2026-12-19T00:00:01Z"),
    ] {
        sqlx::query("UPDATE operation_evidence SET created_at = ? WHERE id = ?")
            .bind(timestamp)
            .bind(id)
            .execute(app.state.db.pool())
            .await
            .expect("set evidence timestamp");
    }

    let (status, first) = call(
        &app,
        Method::GET,
        "/api/evidence?kind=http&limit=1",
        Some(&user_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(first["items"][0]["id"], user_ids[0]);
    assert_eq!(first["next_offset"], 1);
    assert_eq!(first["has_more"], true);

    let (status, second) = call(
        &app,
        Method::GET,
        "/api/evidence?kind=http&limit=1&offset=1",
        Some(&user_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(second["items"][0]["id"], user_ids[1]);
    assert_eq!(second["has_more"], false);
}

#[tokio::test]
async fn backup_api_exports_and_inspects_encrypted_archives_without_secret_keys() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let workspace = std::path::PathBuf::from(&app.state.config.agent.workspace_root_dir);
    std::fs::create_dir_all(&workspace).expect("workspace");
    std::fs::write(
        workspace.join("backup-note.txt"),
        "preserved workspace data",
    )
    .expect("workspace note");
    std::fs::write(workspace.join("secrets.key"), "must-not-be-archived").expect("test secret key");

    let (status, configuration) =
        call(&app, Method::GET, "/api/config/backup", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{configuration}");
    assert_eq!(configuration["encrypted"], true);
    assert_eq!(configuration["secret_key_excluded"], true);
    assert_eq!(configuration["min_passphrase_length"], 8);

    let passphrase = "correct-horse-battery";
    let (status, headers, backup) = call_json_bytes(
        &app,
        Method::POST,
        "/api/config/backup/export",
        &token,
        Some(json!({"passphrase": passphrase})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&backup[..8], b"CSAIBKP1");
    assert!(
        headers
            .get(header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains(".csai-backup"))
    );

    let inspect = |backup: Vec<u8>, supplied: &'static str| {
        let boundary = "----csai-backup-qa";
        let mut body = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"passphrase\"\r\n\r\n{supplied}\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"backup.csai-backup\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(&backup);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        Request::builder()
            .method(Method::POST)
            .uri("/api/config/backup/inspect")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap()
    };

    let response = app
        .router
        .clone()
        .oneshot(inspect(backup.clone(), passphrase))
        .await
        .expect("inspect response");
    assert_eq!(response.status(), StatusCode::OK);
    let inspected: Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("inspect body"),
    )
    .expect("inspect JSON");
    assert_eq!(inspected["manifest"]["format"], 1);
    assert_eq!(inspected["manifest"]["secret_key_excluded"], true);
    let entries = inspected["manifest"]["entries"]
        .as_array()
        .expect("manifest entries");
    assert!(entries.iter().any(|entry| {
        entry["name"]
            .as_str()
            .is_some_and(|name| name == "data/conversations.db")
    }));
    assert!(entries.iter().any(|entry| {
        entry["name"]
            .as_str()
            .is_some_and(|name| name.ends_with("backup-note.txt"))
    }));
    assert!(entries.iter().all(|entry| {
        !entry["name"]
            .as_str()
            .unwrap_or_default()
            .ends_with("secrets.key")
    }));

    let response = app
        .router
        .clone()
        .oneshot(inspect(backup.clone(), "wrong-passphrase"))
        .await
        .expect("wrong-passphrase response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let (status, _, _) = call_json_bytes(
        &app,
        Method::POST,
        "/api/config/backup/export",
        &token,
        Some(json!({"passphrase": "short"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let backup_path = app._temp.path().join("offline-restore.csai-backup");
    std::fs::write(&backup_path, &backup).expect("write backup for restore");
    let restore_dir = app._temp.path().join("offline-restore");
    let restored = csai_server::backup::restore_backup_file(&backup_path, passphrase, &restore_dir)
        .expect("offline restore");
    assert_eq!(restored.manifest.format, 1);
    assert!(restored.restored_entries >= 2);
    assert!(restore_dir.join("data/conversations.db").is_file());
    let restored_note = restored
        .manifest
        .entries
        .iter()
        .find(|entry| entry.name.ends_with("backup-note.txt"))
        .expect("backup note entry");
    assert!(restore_dir.join(&restored_note.name).is_file());
    assert!(restore_dir.join("manifest.json").is_file());
    assert!(
        restored
            .manifest
            .entries
            .iter()
            .all(|entry| !entry.name.ends_with("secrets.key"))
    );
    let second_restore =
        csai_server::backup::restore_backup_file(&backup_path, passphrase, &restore_dir);
    assert!(
        second_restore.is_err(),
        "restore must refuse a non-empty destination"
    );
}

#[tokio::test]
async fn runtime_tool_scope_guard_blocks_out_of_scope_project_targets() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("scope guard mock listener");
    let address = listener.local_addr().expect("scope guard mock address");
    let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let mock_app = Router::new()
        .route(
            "/v1/chat/completions",
            axum::routing::post(mock_scope_guard_llm_handler),
        )
        .with_state(recorded.clone());
    tokio::spawn(async move {
        axum::serve(listener, mock_app)
            .await
            .expect("scope guard mock server");
    });

    let app = test_app_with_channel("openai", "mock-model", &format!("http://{address}/v1")).await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, project) = call(
        &app,
        Method::POST,
        "/api/projects",
        Some(&token),
        Some(json!({
            "name": "Scoped project",
            "scope_json": "{\"targets\":[\"allowed.example.com\"],\"strict_targets\":true}"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{project}");
    let project_id = project["id"].as_str().expect("project id");

    let (status, response) = call(
        &app,
        Method::POST,
        "/api/agent",
        Some(&token),
        Some(json!({
            "message": "probe the target",
            "projectId": project_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        response["assistantMessage"]["content"],
        "scope block observed"
    );

    let requests = recorded.lock().expect("scope guard mock lock");
    assert_eq!(requests.len(), 2, "expected tool call plus follow-up");
    let second = requests[1].to_string();
    assert!(
        second.contains("目标范围硬门禁拦截"),
        "blocked tool result should be fed back to the model: {second}"
    );
    assert!(
        second.contains("blocked.example.net"),
        "blocked host should be named: {second}"
    );
}

async fn mock_scope_guard_llm_handler(
    axum::extract::State(recorded): axum::extract::State<
        std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
    >,
    axum::Json(body): axum::Json<Value>,
) -> axum::response::Response {
    let call_index = {
        let mut requests = recorded.lock().expect("scope guard mock lock");
        requests.push(body);
        requests.len() - 1
    };
    if call_index == 0 {
        let tool_chunk = json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "call-http",
                        "type": "function",
                        "function": {
                            "name": "http_request",
                            "arguments": "{\"url\":\"https://blocked.example.net/\"}"
                        }
                    }]
                }
            }]
        });
        let finish_chunk = json!({
            "choices": [{"delta": {}, "finish_reason": "tool_calls"}]
        });
        axum::response::Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                serde_json::to_string(&tool_chunk).expect("tool chunk"),
                serde_json::to_string(&finish_chunk).expect("tool finish")
            )))
            .expect("sse response")
    } else {
        axum::response::Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(sse_text_response("scope block observed")))
            .expect("scope guard follow-up response")
    }
}

#[tokio::test]
async fn runtime_chat_honors_frontend_camel_case_fields() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let admin_id: String = sqlx::query_scalar("SELECT id FROM rbac_users WHERE username = 'admin'")
        .fetch_one(app.state.db.pool())
        .await
        .expect("admin id");

    let roles_dir = app._temp.path().join("roles");
    std::fs::create_dir_all(&roles_dir).expect("roles dir");
    std::fs::write(
        roles_dir.join("CTF.yaml"),
        "name: CTF\nenabled: true\nuser_prompt: \"Solve with verified evidence.\"\n",
    )
    .expect("write role");

    let uploads_dir = app._temp.path().join("chat_uploads");
    std::fs::create_dir_all(&uploads_dir).expect("uploads dir");
    let upload_path = uploads_dir.join("evidence.txt");
    std::fs::write(&upload_path, "observed evidence").expect("write upload");
    sqlx::query(
        "INSERT INTO chat_upload_owners (relative_path, owner_user_id, created_at) VALUES (?, ?, ?)",
    )
    .bind("evidence.txt")
    .bind(&admin_id)
    .bind(csai_server::db::sqlite_time_now())
    .execute(app.state.db.pool())
    .await
    .expect("record upload owner");

    let payload = json!({
        "message": "inspect the uploaded evidence",
        "conversationId": "",
        "aiChannelId": "primary",
        "role": "CTF",
        "reasoning": { "mode": "off", "effort": "high" },
        "hitl": {
            "enabled": true,
            "mode": "review_edit",
            "reviewer": "human",
            "sensitiveTools": ["write_file", "shell"],
            "timeoutSeconds": 120
        },
        "requireHumanApproval": true,
        "orchestration": "deep",
        "attachments": [{
            "fileName": "evidence.txt",
            "mimeType": "text/plain",
            "serverPath": upload_path.display().to_string()
        }]
    });
    let (status, response) = call(
        &app,
        Method::POST,
        "/api/agent",
        Some(&token),
        Some(payload),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let conversation_id = response["conversationId"]
        .as_str()
        .expect("conversation id")
        .to_owned();
    assert!(
        response["assistantMessage"]["content"]
            .as_str()
            .is_some_and(
                |content| content.contains("evidence.txt") && content.contains("serverPath")
            )
    );

    let conversation = app
        .state
        .db
        .get_conversation(&conversation_id, false)
        .await
        .expect("conversation")
        .expect("conversation exists");
    assert_eq!(conversation.role_name, "CTF");
    let hitl = app
        .state
        .db
        .get_hitl_conversation_config(&conversation_id)
        .await
        .expect("hitl query")
        .expect("hitl config");
    assert!(hitl.enabled);
    assert_eq!(hitl.mode, "approval");
    assert_eq!(hitl.reviewer, "human");
    assert_eq!(hitl.sensitive_tools, ["shell", "write_file"]);
    assert_eq!(hitl.timeout_seconds, 120);

    let (status, second) = call(
        &app,
        Method::POST,
        "/api/agent",
        Some(&token),
        Some(json!({
            "message": "continue",
            "conversationId": conversation_id,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["conversationId"], conversation_id);
    assert_eq!(
        app.state
            .db
            .get_messages(&conversation_id)
            .await
            .expect("messages")
            .len(),
        4
    );

    let (status, error) = call(
        &app,
        Method::POST,
        "/api/agent",
        Some(&token),
        Some(json!({
            "message": "missing channel",
            "aiChannelId": "does-not-exist"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error.to_string().contains("does-not-exist"));

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/agent",
        Some(&token),
        Some(json!({
            "message": "invalid orchestration",
            "orchestration": "not-a-mode"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn runtime_provider_tool_catalog_is_valid_and_unique_with_recipe_shadowing() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("tool catalog mock listener");
    let address = listener
        .local_addr()
        .expect("tool catalog mock address");
    let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let mock_app = Router::new()
        .route(
            "/v1/chat/completions",
            axum::routing::post(mock_single_reply_llm_handler),
        )
        .with_state((recorded.clone(), "tool catalog accepted"));
    tokio::spawn(async move {
        axum::serve(listener, mock_app)
            .await
            .expect("tool catalog mock server");
    });

    let duplicate_recipe = r#"name: "query_execution_result"
command: "internal:query_execution_result"
enabled: true
short_description: "shadowing duplicate recipe"
description: "shadowing duplicate recipe"
parameters: []
"#;
    let app = test_app_with_channel_and_extra_recipes(
        "openai",
        "mock-model",
        &format!("http://{address}/v1"),
        &[("duplicate_query_execution_result.yaml", duplicate_recipe)],
    )
    .await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, response) = call(
        &app,
        Method::POST,
        "/api/agent",
        Some(&token),
        Some(json!({ "message": "verify the tool catalog" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");

    let recorded = recorded.lock().expect("tool catalog mock lock");
    assert_eq!(recorded.len(), 1);
    let names = provider_tool_names(&recorded[0]);
    assert_valid_unique_tool_names(&names);
    assert_eq!(
        names
            .iter()
            .filter(|name| name.as_str() == "query_execution_result")
            .count(),
        1
    );
    let query_tool = recorded[0]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .find(|tool| tool["function"]["name"] == "query_execution_result")
        .expect("query_execution_result");
    assert!(
        query_tool["function"]["description"]
            .as_str()
            .is_some_and(|description| description.contains("stored output")),
        "runtime tool spec must win over shadowing recipe: {query_tool}"
    );
}

#[tokio::test]
async fn runtime_chat_keeps_record_vulnerability_visible_and_persists_it() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("vulnerability recording mock listener");
    let address = listener
        .local_addr()
        .expect("vulnerability recording mock address");
    let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let mock_app = Router::new()
        .route(
            "/v1/chat/completions",
            axum::routing::post(mock_vulnerability_recording_llm_handler),
        )
        .with_state(recorded.clone());
    tokio::spawn(async move {
        axum::serve(listener, mock_app)
            .await
            .expect("vulnerability recording mock server");
    });

    let app = test_app_with_channel("openai", "mock-model", &format!("http://{address}/v1")).await;
    let token = login(&app, "admin", "admin-password").await;
    {
        let mut document = app
            .state
            .config_document
            .write()
            .expect("config document lock");
        let mapping = document.as_mapping_mut().expect("config mapping");
        mapping.insert(
            serde_yaml::Value::String("multi_agent".into()),
            serde_yaml::from_str(
                "enabled: true\nruntime:\n  tool_search_enable: true\n  tool_search_min_tools: 1\n  tool_search_always_visible: 0\n  tool_search_include_builtins: true\n",
            )
            .expect("multi-agent tool search yaml"),
        );
    }

    let (status, response) = call(
        &app,
        Method::POST,
        "/api/agent",
        Some(&token),
        Some(json!({
            "message": "verify the target and record confirmed vulnerabilities",
            "orchestration": "deep"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        response["assistantMessage"]["content"],
        "漏洞已写入漏洞库"
    );
    let conversation_id = response["conversationId"]
        .as_str()
        .expect("conversation id");

    {
        let recorded = recorded.lock().expect("vulnerability recording mock lock");
        assert_eq!(recorded.len(), 2, "expected tool call plus final reply");
        let tool_names = recorded[0]["tools"]
            .as_array()
            .expect("tool catalog")
            .iter()
            .filter_map(|tool| tool["function"]["name"].as_str())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_valid_unique_tool_names(&tool_names);
        for expected in [
            "record_vulnerability",
            "write_todos",
            "subagent",
            "tool_search",
        ] {
            assert!(
                tool_names.iter().any(|name| name == expected),
                "{expected} must be sent to the model under tool_search: {tool_names:?}"
            );
        }
        assert!(
            recorded[0]
                .to_string()
                .contains("Verified vulnerability persistence protocol"),
            "the model must receive the mandatory persistence instruction"
        );
        for request in recorded.iter().skip(1) {
            assert_valid_unique_tool_names(&provider_tool_names(request));
        }
    }

    let (status, listed) = call(
        &app,
        Method::GET,
        &format!("/api/vulnerabilities?conversation_id={conversation_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["total"], 1, "{listed}");
    assert_eq!(listed["vulnerabilities"][0]["title"], "命令注入导致远程代码执行");
    assert_eq!(listed["vulnerabilities"][0]["conversation_id"], conversation_id);
    assert_eq!(listed["vulnerabilities"][0]["severity"], "critical");
}

async fn mock_vulnerability_recording_llm_handler(
    axum::extract::State(recorded): axum::extract::State<
        std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
    >,
    axum::Json(body): axum::Json<Value>,
) -> axum::response::Response {
    let call_index = {
        let mut requests = recorded.lock().expect("vulnerability recording mock lock");
        requests.push(body);
        requests.len() - 1
    };
    let sse = if call_index == 0 {
        sse_tool_response(
            "call-record-vulnerability",
            "record_vulnerability",
            json!({
                "title": "命令注入导致远程代码执行",
                "description": "目标参数直接进入系统命令执行。",
                "severity": "critical",
                "vulnerability_type": "command_injection",
                "target": "https://dvwa.example.test/vulnerabilities/exec/",
                "reproduction_steps": "提交 ip=127.0.0.1;id 并观察命令输出。",
                "evidence": "响应中出现 uid=33(www-data) 的命令执行输出。",
                "impact": "攻击者可在目标服务器执行任意系统命令。",
                "recommendation": "使用参数化接口执行命令并严格校验输入。"
            }),
        )
    } else {
        sse_text_response("漏洞已写入漏洞库")
    };
    axum::response::Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(sse))
        .expect("vulnerability recording SSE response")
}

#[tokio::test]
async fn plan_execute_persists_plan_board_and_finishes_only_through_exit() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("orchestration mock listener");
    let address = listener.local_addr().expect("orchestration mock address");
    let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let mock_app = Router::new()
        .route(
            "/v1/chat/completions",
            axum::routing::post(mock_orchestration_llm_handler),
        )
        .with_state(recorded.clone());
    tokio::spawn(async move {
        axum::serve(listener, mock_app)
            .await
            .expect("orchestration mock server");
    });

    let app = test_app_with_channel("openai", "mock-model", &format!("http://{address}/v1")).await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, response) = call(
        &app,
        Method::POST,
        "/api/agent",
        Some(&token),
        Some(json!({
            "message": "run a persisted plan",
            "orchestration": "plan_execute"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        response["assistantMessage"]["content"],
        "orchestrated result"
    );
    assert_eq!(response["stopReason"], "end_turn");
    let conversation_id = response["conversationId"]
        .as_str()
        .expect("conversation id");

    let (status, plan) = call(
        &app,
        Method::GET,
        &format!("/api/conversations/{conversation_id}/plan-tasks"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["runId"], response["runId"]);
    assert_eq!(plan["total"], 1);
    assert_eq!(plan["completed"], 1);
    assert_eq!(plan["allCompleted"], true);
    assert_eq!(plan["tasks"][0]["subject"], "Inspect");
    assert_eq!(plan["tasks"][0]["status"], "completed");
    assert_eq!(plan["revision"], 1);

    let (status, conversation) = call(
        &app,
        Method::GET,
        &format!("/api/conversations/{conversation_id}?include_process_details=summary"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conversation}");
    let assistant = conversation["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant message");
    let details = assistant["processDetails"]
        .as_array()
        .expect("persisted process details");
    let tool_calls = details
        .iter()
        .filter(|detail| detail["eventType"] == "tool_call")
        .filter_map(|detail| detail["data"]["toolName"].as_str())
        .collect::<Vec<_>>();
    assert!(tool_calls.contains(&"write_todos"), "{tool_calls:?}");
    assert!(tool_calls.contains(&"exit"), "{tool_calls:?}");
    assert!(
        details
            .iter()
            .filter(|detail| detail["eventType"] == "tool_result")
            .count()
            >= 2
    );
    assert!(
        details
            .iter()
            .any(|detail| detail["eventType"] == "iteration")
    );

    sqlx::query("DELETE FROM process_details WHERE conversation_id = ?")
        .bind(conversation_id)
        .execute(app.state.db.pool())
        .await
        .expect("clear persisted process details");
    let (status, restored) = call(
        &app,
        Method::GET,
        &format!("/api/conversations/{conversation_id}?include_process_details=summary"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    let restored_assistant = restored["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant message");
    let restored_details = restored_assistant["processDetails"]
        .as_array()
        .expect("synthesized process details");
    assert!(
        restored_details
            .iter()
            .any(|detail| detail["eventType"] == "tool_call"
                && detail["data"]["toolName"] == "write_todos")
    );
    assert!(
        restored_details.iter().all(|detail| {
            detail
                .pointer("/data/_payloadDeferred")
                .and_then(Value::as_bool)
                != Some(true)
        }),
        "synthesized details are not backed by rows and must not advertise deferred payloads"
    );

    let recorded = recorded.lock().expect("orchestration mock lock");
    assert_eq!(recorded.len(), 2);
    let tool_names = recorded[0]["tools"]
        .as_array()
        .expect("tool catalog")
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect::<Vec<_>>();
    assert!(tool_names.contains(&"write_todos"));
    assert!(tool_names.contains(&"TaskUpdate"));
    assert!(tool_names.contains(&"subagent"));
    assert!(tool_names.contains(&"exit"));
}

async fn mock_orchestration_llm_handler(
    axum::extract::State(recorded): axum::extract::State<
        std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
    >,
    axum::Json(body): axum::Json<Value>,
) -> axum::response::Response {
    let call_index = {
        let mut requests = recorded.lock().expect("orchestration mock lock");
        requests.push(body);
        requests.len() - 1
    };
    let sse = match call_index {
        0 => sse_tool_response(
            "call-write-todos",
            "write_todos",
            json!({
                "todos": [{
                    "id": "1",
                    "subject": "Inspect",
                    "status": "completed"
                }]
            }),
        ),
        _ => sse_tool_response(
            "call-exit",
            "exit",
            json!({
                "status": "completed",
                "summary": "orchestrated result",
                "planRevision": 1
            }),
        ),
    };
    axum::response::Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(sse))
        .expect("orchestration SSE response")
}

fn sse_tool_response(id: &str, name: &str, arguments: Value) -> String {
    let tool_chunk = json!({
        "choices": [{
            "delta": {
                "tool_calls": [{
                    "index": 0,
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": arguments.to_string()
                    }
                }]
            }
        }]
    });
    let finish_chunk = json!({
        "choices": [{"delta": {}, "finish_reason": "tool_calls"}]
    });
    format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        serde_json::to_string(&tool_chunk).expect("tool chunk"),
        serde_json::to_string(&finish_chunk).expect("tool finish")
    )
}

#[tokio::test]
async fn supervisor_transfer_runs_isolated_child_and_persists_terminal_state() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("supervisor mock listener");
    let address = listener.local_addr().expect("supervisor mock address");
    let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let mock_app = Router::new()
        .route(
            "/v1/chat/completions",
            axum::routing::post(mock_supervisor_llm_handler),
        )
        .with_state(recorded.clone());
    tokio::spawn(async move {
        axum::serve(listener, mock_app)
            .await
            .expect("supervisor mock server");
    });

    let app = test_app_with_channel("openai", "mock-model", &format!("http://{address}/v1")).await;
    let agents_directory = app._temp.path().join("agents");
    std::fs::create_dir_all(&agents_directory).expect("agents directory");
    std::fs::write(
        agents_directory.join("recon.md"),
        "---\nid: recon\ndescription: Inspect the supplied target\n---\nInspect the supplied target and return verified evidence.\n",
    )
    .expect("recon specialist");
    let token = login(&app, "admin", "admin-password").await;
    let (status, response) = call(
        &app,
        Method::POST,
        "/api/agent",
        Some(&token),
        Some(json!({
            "message": "supervise a specialist investigation",
            "orchestration": "supervisor"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        response["assistantMessage"]["content"],
        "supervisor completed"
    );
    assert_eq!(response["stopReason"], "end_turn");
    let conversation_id = response["conversationId"]
        .as_str()
        .expect("conversation id");
    let run_id = response["runId"].as_str().expect("run id");

    let state_path = app
        ._temp
        .path()
        .join("workspace")
        .join(".runtime")
        .join("coordination")
        .join(conversation_id)
        .join("coordination-runs.json");
    let state: Value =
        serde_json::from_slice(&std::fs::read(&state_path).expect("coordination state file"))
            .expect("coordination state json");
    let run_state = &state["runs"][run_id];
    assert_eq!(run_state["transfers"][0]["status"], "completed");
    assert_eq!(run_state["transfers"][0]["specialist"], "recon");
    assert_eq!(run_state["transfers"][0]["objective"], "Inspect target");
    assert_eq!(
        run_state["transfers"][0]["childRunId"],
        format!("{run_id}:sub:call-transfer")
    );
    assert_eq!(
        run_state["transfers"][0]["responseExcerpt"],
        "specialist finding"
    );
    assert_eq!(run_state["exit"]["status"], "completed");
    assert_eq!(run_state["exit"]["transferCount"], 1);
    let vulnerability_count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM vulnerabilities WHERE conversation_id = ?",
    )
    .bind(conversation_id)
    .fetch_one(app.state.db.pool())
    .await
    .expect("subagent vulnerability count");
    assert_eq!(
        vulnerability_count, 1,
        "subagent business tools must bind to the parent conversation"
    );
    let partial_output = sqlx::query_scalar::<_, Option<String>>(
        "SELECT partial_output FROM tool_executions WHERE conversation_id = ? AND tool_name = 'transfer' ORDER BY start_time DESC LIMIT 1",
    )
    .bind(conversation_id)
    .fetch_one(app.state.db.pool())
    .await
    .expect("transfer execution row")
    .unwrap_or_default();
    assert!(
        partial_output.contains("subagent"),
        "parent tool execution must retain child progress: {partial_output}"
    );

    let recorded = recorded.lock().expect("supervisor mock lock");
    assert_eq!(recorded.len(), 4);
    let child_request = recorded
        .iter()
        .find(|request| {
            request["tools"].as_array().is_some_and(|tools| {
                !tools
                    .iter()
                    .any(|tool| tool["function"]["name"] == "transfer")
            })
        })
        .expect("child request");
    let child_tools = child_request["tools"]
        .as_array()
        .expect("child tool catalog")
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect::<Vec<_>>();
    assert!(!child_tools.contains(&"transfer"));
    assert!(!child_tools.contains(&"exit"));
    assert!(!child_tools.contains(&"write_todos"));
}

async fn mock_supervisor_llm_handler(
    axum::extract::State(recorded): axum::extract::State<
        std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
    >,
    axum::Json(body): axum::Json<Value>,
) -> axum::response::Response {
    let supervisor_call = body["tools"].as_array().is_some_and(|tools| {
        tools
            .iter()
            .any(|tool| tool["function"]["name"] == "transfer")
    });
    let (supervisor_index, child_index) = {
        let mut requests = recorded.lock().expect("supervisor mock lock");
        let supervisor_index = requests
            .iter()
            .filter(|request| {
                request["tools"].as_array().is_some_and(|tools| {
                    tools
                        .iter()
                        .any(|tool| tool["function"]["name"] == "transfer")
                })
            })
            .count();
        let child_index = requests.len() - supervisor_index;
        requests.push(body);
        (supervisor_index, child_index)
    };
    let sse = if supervisor_call {
        match supervisor_index {
            0 => sse_tool_response(
                "call-transfer",
                "transfer",
                json!({
                    "specialist": "recon",
                    "objective": "Inspect target",
                    "scope": ["target"],
                    "expected_outputs": ["findings"]
                }),
            ),
            _ => sse_tool_response(
                "call-supervisor-exit",
                "exit",
                json!({
                    "status": "completed",
                    "summary": "supervisor completed"
                }),
            ),
        }
    } else {
        match child_index {
            0 => sse_tool_response(
                "call-record-vulnerability",
                "record_vulnerability",
                json!({
                    "title": "Subagent confirmed finding",
                    "description": "A verified vulnerability was recorded by the child agent.",
                    "severity": "high",
                    "vulnerability_type": "command_injection",
                    "target": "target.example",
                    "reproduction_steps": "Run the recorded verification command.",
                    "evidence": "Verified HTTP response from the target.",
                    "impact": "Remote command execution.",
                    "recommendation": "Stop passing untrusted input to the shell."
                }),
            ),
            _ => sse_text_response("specialist finding"),
        }
    };
    axum::response::Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(sse))
        .expect("supervisor SSE response")
}

#[tokio::test]
async fn database_upgrade_recreates_new_tables_and_keeps_existing_indexes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("legacy.db");
    let legacy = Database::connect(&path).await.expect("legacy database");
    for table in [
        "vulnerability_assets",
        "vulnerability_evidence_receipts",
        "asm_templates",
        "asm_screenshot_sync_states",
    ] {
        sqlx::query(&format!("DROP TABLE IF EXISTS {table}"))
            .execute(legacy.pool())
            .await
            .expect("drop table");
    }
    drop(legacy);
    let upgraded = Database::connect(&path).await.expect("upgraded database");
    for table in [
        "vulnerability_assets",
        "vulnerability_evidence_receipts",
        "asm_templates",
        "asm_screenshot_sync_states",
    ] {
        let count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
        )
        .bind(table)
        .fetch_one(upgraded.pool())
        .await
        .expect("table check");
        assert_eq!(count, 1, "missing table after upgrade: {table}");
    }
    let _again = Database::connect(&path)
        .await
        .expect("second upgrade must be idempotent");
}

#[tokio::test]
async fn asm_task_center_agent_trigger_creates_conversation_and_continuation() {
    use axum::Json;
    use axum::extract::Query;
    use axum::routing::{get, post};
    use sqlx::Row;

    let mock = Router::new()
        .route(
            "/api/user/login",
            post(|| async { Json(json!({ "code": 200, "data": { "token": "mock-token" } })) }),
        )
        .route(
            "/api/console/info",
            get(|| async { Json(json!({ "code": 200, "data": { "version": "2.6.3" } })) }),
        )
        .route(
            "/api/task/",
            get(|Query(_query): Query<Vec<(String, String)>>| async {
                Json(json!({
                    "code": 200,
                    "data": {
                        "items": [{
                            "_id": "aaaaaaaaaaaaaaaaaaaaaaaa",
                            "name": "Agent audit",
                            "target": "example.test",
                            "status": "running",
                            "progress": 40
                        }]
                    }
                }))
            })
            .post(|Json(_payload): Json<Value>| async {
                Json(json!({
                    "code": 200,
                    "data": { "task_id": "aaaaaaaaaaaaaaaaaaaaaaaa" }
                }))
            }),
        )
        .fallback(|| async { Json(json!({ "code": 200, "data": { "items": [] } })) });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ASM mock");
    let address = listener.local_addr().expect("ASM mock address");
    tokio::spawn(async move {
        axum::serve(listener, mock).await.expect("serve ASM mock");
    });

    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, resource) = call(
        &app,
        Method::POST,
        "/api/asm/resources",
        Some(&token),
        Some(json!({
            "name": "Task center ARL",
            "provider": "arl",
            "base_url": format!("http://{address}"),
            "username": "admin",
            "auth_type": "password",
            "credential": "paassword"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{resource}");
    let resource_id = resource["id"].as_str().expect("resource id");

    let (status, plain) = call(
        &app,
        Method::POST,
        &format!("/api/asm/resources/{resource_id}/tasks"),
        Some(&token),
        Some(json!({
            "name": "Plain scan",
            "target": "example.test",
            "options": {}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{plain}");
    assert_eq!(plain["agent_continuation"]["status"], "not_linked");
    assert_eq!(plain["agent_continuation"]["behavior"], "auto");
    assert_eq!(
        plain["agent_continuation"]["wait_strategy"],
        "manual_follow_up"
    );
    assert_eq!(plain["local_task_id"], plain["task"]["id"]);
    assert_eq!(plain["local_task_ids"].as_array().unwrap().len(), 1);

    let (status, triggered) = call(
        &app,
        Method::POST,
        &format!("/api/asm/resources/{resource_id}/tasks"),
        Some(&token),
        Some(json!({
            "name": "Agent audit",
            "target": "example.test",
            "options": {},
            "agent_trigger": {
                "enabled": true,
                "project_id": "",
                "role_name": "默认",
                "agent_mode": "single",
                "review_mode": "approval",
                "reviewer": "human",
                "timeout_seconds": 120,
                "prompt": "audit the localized results"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{triggered}");
    assert_eq!(triggered["agent_continuation"]["status"], "waiting");
    assert_eq!(
        triggered["agent_continuation"]["trigger_source"],
        "task_center"
    );
    assert_eq!(triggered["agent_continuation"]["behavior"], "auto");
    assert_eq!(
        triggered["agent_continuation"]["delivery_mode"],
        "after_turn"
    );
    assert_eq!(
        triggered["task"]["creation_source"],
        "task_center_auto_agent"
    );
    let continuation_id = triggered["agent_continuation"]["id"]
        .as_str()
        .expect("continuation id")
        .to_owned();
    let conversation_id = triggered["agent_continuation"]["conversation_id"]
        .as_str()
        .expect("conversation id")
        .to_owned();
    let task_id = triggered["task"]["id"].as_str().expect("task id");

    let admin_row = sqlx::query("SELECT id FROM rbac_users WHERE username = 'admin'")
        .fetch_one(app.state.db.pool())
        .await
        .expect("admin row");
    let admin_id: String = admin_row.get("id");
    let conversation = app
        .state
        .db
        .get_conversation(&conversation_id, false)
        .await
        .expect("conversation lookup")
        .expect("conversation exists");
    assert_eq!(conversation.title, "ASM 自动分析 · Agent audit");
    assert_eq!(conversation.role_name, "默认");

    let owner: String = sqlx::query_scalar("SELECT owner_user_id FROM conversations WHERE id = ?")
        .bind(&conversation_id)
        .fetch_one(app.state.db.pool())
        .await
        .expect("conversation owner");
    assert_eq!(owner, admin_id);

    let hitl_mode: String =
        sqlx::query_scalar("SELECT mode FROM hitl_conversation_configs WHERE conversation_id = ?")
            .bind(&conversation_id)
            .fetch_one(app.state.db.pool())
            .await
            .expect("hitl config");
    assert_eq!(hitl_mode, "approval");

    let stored = sqlx::query(
        "SELECT trigger_source, behavior, delivery_mode, status, task_ids_json FROM asm_agent_continuations WHERE id = ?",
    )
    .bind(&continuation_id)
    .fetch_one(app.state.db.pool())
    .await
    .expect("continuation row");
    assert_eq!(stored.get::<String, _>("trigger_source"), "task_center");
    assert_eq!(stored.get::<String, _>("behavior"), "auto");
    assert_eq!(stored.get::<String, _>("delivery_mode"), "after_turn");
    assert_eq!(stored.get::<String, _>("status"), "waiting");
    let task_ids: Vec<String> =
        serde_json::from_str(&stored.get::<String, _>("task_ids_json")).expect("task ids");
    assert_eq!(task_ids, vec![task_id.to_owned()]);

    let (status, history) = call(
        &app,
        Method::GET,
        "/api/asm/agent-continuations?status=waiting",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(history["total"], 1);
    assert_eq!(history["page"], 1);
    assert_eq!(history["page_size"], 50);
    assert_eq!(history["status_counts"]["waiting"], 1);
    let item = &history["items"][0];
    assert_eq!(item["id"], continuation_id);
    assert_eq!(item["conversation_title"], "ASM 自动分析 · Agent audit");
    assert_eq!(item["trigger_source"], "task_center");
    assert_eq!(item["interaction_mode"], "system_push");
    assert_eq!(item["phase"], "scanning");
    assert_eq!(item["tasks"][0]["id"], task_id);
    assert_eq!(item["tasks"][0]["status"], "submitted");

    let (status, profile) = call(
        &app,
        Method::GET,
        &format!("/api/asm/resources/{resource_id}/task-profile"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{profile}");
    assert_eq!(profile["template_presets"].as_array().unwrap().len(), 4);
    assert!(
        profile["dynamic_option_kinds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|kind| kind == "template_presets")
    );
    assert_eq!(profile["task_option_query_modes"], json!(["single", "all"]));

    let (status, presets) = call(
        &app,
        Method::GET,
        &format!("/api/asm/resources/{resource_id}/task-options?kind=template_presets"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{presets}");
    assert_eq!(presets["kind"], "template_presets");
    assert_eq!(presets["options"]["total"], 4);
    assert_eq!(presets["options"]["items"][0]["id"], "quick_discovery");
    assert!(
        presets["options"]["items"][0]
            .get("provider_config")
            .is_some()
    );

    let (status, all) = call(
        &app,
        Method::GET,
        &format!("/api/asm/resources/{resource_id}/task-options?kind=all"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert_eq!(all["kind"], "all");
    assert_eq!(all["options"]["template_presets"]["total"], 4);
    assert!(
        all["skipped_kinds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "policy_detail")
    );
}

#[tokio::test]
async fn asm_continuation_worker_resumes_and_protects_terminal_states() {
    use axum::Json;
    use axum::extract::Query;
    use axum::routing::{get, post};
    use sqlx::Row;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    let llm_calls = Arc::new(AtomicUsize::new(0));
    let llm_counter = llm_calls.clone();
    let llm = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let counter = llm_counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(sse_text_response("continuation handled")))
                    .expect("LLM SSE")
            }
        }),
    );
    let llm_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind LLM mock");
    let llm_address = llm_listener.local_addr().expect("LLM mock address");
    tokio::spawn(async move {
        axum::serve(llm_listener, llm)
            .await
            .expect("serve LLM mock");
    });

    let asm = Router::new()
        .route(
            "/api/user/login",
            post(|| async { Json(json!({ "code": 200, "data": { "token": "mock-token" } })) }),
        )
        .route(
            "/api/console/info",
            get(|| async { Json(json!({ "code": 200, "data": { "version": "2.6.3" } })) }),
        )
        .route(
            "/api/task/",
            get(|Query(_query): Query<Vec<(String, String)>>| async {
                Json(json!({
                    "code": 200,
                    "data": {
                        "items": [{
                            "_id": "aaaaaaaaaaaaaaaaaaaaaaaa",
                            "name": "Continuation scan",
                            "target": "example.test",
                            "status": "done",
                            "progress": 100
                        }]
                    }
                }))
            })
            .post(|Json(_payload): Json<Value>| async {
                Json(json!({
                    "code": 200,
                    "data": { "task_id": "aaaaaaaaaaaaaaaaaaaaaaaa" }
                }))
            }),
        )
        .fallback(|| async { Json(json!({ "code": 200, "data": { "items": [] } })) });
    let asm_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ASM mock");
    let asm_address = asm_listener.local_addr().expect("ASM mock address");
    tokio::spawn(async move {
        axum::serve(asm_listener, asm)
            .await
            .expect("serve ASM mock");
    });

    let app =
        test_app_with_channel("openai", "mock-model", &format!("http://{llm_address}/v1")).await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, resource) = call(
        &app,
        Method::POST,
        "/api/asm/resources",
        Some(&token),
        Some(json!({
            "name": "Continuation ARL",
            "provider": "arl",
            "base_url": format!("http://{asm_address}"),
            "username": "admin",
            "auth_type": "password",
            "credential": "password",
            "agent_continuation": {
                "behavior": "auto",
                "delivery_mode": "after_turn"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{resource}");
    let resource_id = resource["id"].as_str().expect("resource id");
    let (status, created) = call(
        &app,
        Method::POST,
        &format!("/api/asm/resources/{resource_id}/tasks"),
        Some(&token),
        Some(json!({
            "name": "Continuation scan",
            "target": "example.test",
            "options": {}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let task_id = created["task"]["id"].as_str().expect("task id").to_owned();
    let admin_id: String = sqlx::query_scalar("SELECT id FROM rbac_users WHERE username = 'admin'")
        .fetch_one(app.state.db.pool())
        .await
        .expect("admin id");
    let conversation = app
        .state
        .db
        .create_conversation(&admin_id, "Continuation source", "")
        .await
        .expect("conversation");

    let timestamp = csai_server::db::sqlite_time_now();
    sqlx::query(
        r#"
        INSERT INTO asm_agent_continuations
            (id, task_ids_json, conversation_id, owner_user_id, trigger_source, behavior,
             delivery_mode, running_prompt, idle_prompt, status, consumed_task_ids_json,
             created_at, updated_at)
        VALUES (?, ?, ?, ?, 'agent_mcp', 'auto', 'after_turn',
                'scan finished while running', 'scan finished while idle', 'waiting', '[]', ?, ?)
        "#,
    )
    .bind("asmcont_auto_resume")
    .bind(json!([task_id]).to_string())
    .bind(&conversation.id)
    .bind(&admin_id)
    .bind(&timestamp)
    .bind(&timestamp)
    .execute(app.state.db.pool())
    .await
    .expect("insert continuation");

    csai_server::asm::reconcile_asm_once(&app.state).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut status_value = String::new();
    while Instant::now() < deadline {
        status_value =
            sqlx::query_scalar("SELECT status FROM asm_agent_continuations WHERE id = ?")
                .bind("asmcont_auto_resume")
                .fetch_one(app.state.db.pool())
                .await
                .expect("continuation status");
        if status_value == "completed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(status_value, "completed", "continuation should auto-resume");
    assert_eq!(llm_calls.load(Ordering::SeqCst), 1);
    let messages = app
        .state
        .db
        .get_messages(&conversation.id)
        .await
        .expect("messages");
    assert!(
        messages
            .iter()
            .any(|message| message.role == "user" && message.content.contains("scan finished"))
    );
    assert!(
        messages.iter().any(|message| message.role == "assistant"
            && message.content.contains("continuation handled"))
    );
    let sync_state: String =
        sqlx::query_scalar("SELECT status FROM asm_screenshot_sync_states WHERE task_id = ?")
            .bind(&task_id)
            .fetch_one(app.state.db.pool())
            .await
            .expect("screenshot sync state");
    assert_eq!(sync_state, "completed");

    let notify_conversation = app
        .state
        .db
        .create_conversation(&admin_id, "Notify only", "")
        .await
        .expect("notify conversation");
    sqlx::query(
        r#"
        INSERT INTO asm_agent_continuations
            (id, task_ids_json, conversation_id, owner_user_id, trigger_source, behavior,
             delivery_mode, running_prompt, idle_prompt, status, consumed_task_ids_json,
             created_at, updated_at)
        VALUES (?, ?, ?, ?, 'agent_mcp', 'notify_only', 'after_turn', 'p', 'p', 'waiting', '[]', ?, ?)
        "#,
    )
    .bind("asmcont_notify_only")
    .bind(json!([task_id]).to_string())
    .bind(&notify_conversation.id)
    .bind(&admin_id)
    .bind(&timestamp)
    .bind(&timestamp)
    .execute(app.state.db.pool())
    .await
    .expect("insert notify continuation");
    csai_server::asm::reconcile_asm_once(&app.state).await;
    let notify_status: String =
        sqlx::query_scalar("SELECT status FROM asm_agent_continuations WHERE id = ?")
            .bind("asmcont_notify_only")
            .fetch_one(app.state.db.pool())
            .await
            .expect("notify status");
    assert_eq!(notify_status, "completed");
    assert_eq!(llm_calls.load(Ordering::SeqCst), 1);

    let second_task_id = "asmtask_second_manual".to_owned();
    sqlx::query(
        r#"
        INSERT INTO asm_tasks
            (id, resource_id, resource_name, provider, project_id, owner_user_id,
             auto_ingest, remote_task_id, name, target, options_json, status,
             created_at, updated_at)
        VALUES (?, ?, 'Continuation ARL', 'arl', '', ?, 0, 'bbbbbbbbbbbbbbbbbbbbbbbb',
                'Second scan', 'example.test', '{}', 'completed', ?, ?)
        "#,
    )
    .bind(&second_task_id)
    .bind(resource_id)
    .bind(&admin_id)
    .bind(&timestamp)
    .bind(&timestamp)
    .execute(app.state.db.pool())
    .await
    .expect("insert second task");
    sqlx::query(
        r#"
        INSERT INTO asm_agent_continuations
            (id, task_ids_json, conversation_id, owner_user_id, trigger_source, behavior,
             delivery_mode, running_prompt, idle_prompt, status, consumed_task_ids_json,
             created_at, updated_at)
        VALUES (?, ?, ?, ?, 'agent_mcp', 'auto', 'after_turn', 'p', 'p', 'waiting', '[]', ?, ?)
        "#,
    )
    .bind("asmcont_consumption")
    .bind(json!([task_id, second_task_id]).to_string())
    .bind(&conversation.id)
    .bind(&admin_id)
    .bind(&timestamp)
    .bind(&timestamp)
    .execute(app.state.db.pool())
    .await
    .expect("insert consumption continuation");
    let partial = csai_server::asm::consume_continuation_task(
        &app.state,
        &conversation.id,
        &task_id,
        "asm_list_assets",
    )
    .await
    .expect("partial consume");
    assert!(partial.consumed);
    assert!(partial.suppressed_continuation_ids.is_empty());
    let partial_row = sqlx::query(
        "SELECT status, consumed_task_ids_json FROM asm_agent_continuations WHERE id = ?",
    )
    .bind("asmcont_consumption")
    .fetch_one(app.state.db.pool())
    .await
    .expect("partial row");
    assert_eq!(partial_row.get::<String, _>("status"), "waiting");
    let consumed: Vec<String> =
        serde_json::from_str(&partial_row.get::<String, _>("consumed_task_ids_json"))
            .expect("consumed ids");
    assert_eq!(consumed, vec![task_id.clone()]);
    let final_consume = csai_server::asm::consume_continuation_task(
        &app.state,
        &conversation.id,
        &second_task_id,
        "asm_list_assets",
    )
    .await
    .expect("final consume");
    assert!(final_consume.consumed);
    assert_eq!(
        final_consume.suppressed_continuation_ids,
        vec!["asmcont_consumption".to_owned()]
    );
    let consumed_status: String =
        sqlx::query_scalar("SELECT status FROM asm_agent_continuations WHERE id = ?")
            .bind("asmcont_consumption")
            .fetch_one(app.state.db.pool())
            .await
            .expect("consumed status");
    assert_eq!(consumed_status, "agent_consumed");

    sqlx::query(
        r#"
        INSERT INTO asm_agent_continuations
            (id, task_ids_json, conversation_id, owner_user_id, trigger_source, behavior,
             delivery_mode, running_prompt, idle_prompt, status, consumed_task_ids_json,
             created_at, updated_at)
        VALUES (?, ?, ?, ?, 'agent_mcp', 'auto', 'after_turn', 'p', 'p', 'waiting', '[]', ?, ?)
        "#,
    )
    .bind("asmcont_user_stopped")
    .bind(json!([task_id]).to_string())
    .bind(&notify_conversation.id)
    .bind(&admin_id)
    .bind(&timestamp)
    .bind(&timestamp)
    .execute(app.state.db.pool())
    .await
    .expect("insert stopped continuation");
    let _ = call(
        &app,
        Method::POST,
        "/api/agent-loop/cancel",
        Some(&token),
        Some(json!({ "conversationId": notify_conversation.id })),
    )
    .await;
    let stopped_status: String =
        sqlx::query_scalar("SELECT status FROM asm_agent_continuations WHERE id = ?")
            .bind("asmcont_user_stopped")
            .fetch_one(app.state.db.pool())
            .await
            .expect("stopped status");
    assert_eq!(stopped_status, "user_stopped");
    csai_server::asm::reconcile_asm_once(&app.state).await;
    let still_stopped: String =
        sqlx::query_scalar("SELECT status FROM asm_agent_continuations WHERE id = ?")
            .bind("asmcont_user_stopped")
            .fetch_one(app.state.db.pool())
            .await
            .expect("stopped status after reconcile");
    assert_eq!(still_stopped, "user_stopped");
}

#[tokio::test]
async fn deep_assessment_control_state_machine_and_intent_views() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/deep-assessments",
        Some(&token),
        Some(json!({
            "name": "Control machine",
            "objective": "Validate the deep assessment state machine",
            "scope": "https://state.example.test",
            "criteria": "Step A done\nStep B done",
            "steps": [
                {"id": "step-a", "title": "A", "instruction": "do a", "depends_on": [], "status": "pending", "priority": 50},
                {"id": "step-b", "title": "B", "instruction": "do b", "depends_on": ["step-a"], "status": "pending", "priority": 10},
                {"id": "step-c", "title": "C", "instruction": "do c", "depends_on": ["step-b"], "status": "failed", "priority": 100},
                {"id": "step-d", "title": "D", "instruction": "do d", "depends_on": ["step-missing"], "status": "pending", "priority": 60},
                {"id": "step-r", "title": "R", "instruction": "do r", "depends_on": [], "status": "failed", "priority": 70},
                {"id": "step-u", "title": "U", "instruction": "do u", "depends_on": [], "status": "uncertain", "priority": 80}
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["task"]["id"]
        .as_str()
        .expect("assessment id")
        .to_owned();
    let mut revision = created["task"]["revision"].as_i64().unwrap_or_default();

    let (status, intents) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}/intents?status=pending"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{intents}");
    assert_eq!(intents["total"], 3);
    assert_eq!(intents["has_more"], false);
    let pending = intents["intents"].as_array().expect("intents array");
    assert_eq!(pending[0]["id"], "step-b");
    assert_eq!(pending[1]["id"], "step-a");
    assert_eq!(pending[0]["ready"], false);
    assert_eq!(pending[1]["ready"], true);
    assert_eq!(pending[0]["unmet_depends_on"][0]["id"], "step-a");
    assert_eq!(intents["counts"]["pending"], 3);
    assert_eq!(intents["stall"]["ready_count"], 1);
    assert_eq!(intents["stall"]["deadlocked_pending"][0]["id"], "step-d");

    let (status, page) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}?step_limit=2&step_order=queue&step_status=pending"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["step_total"], 3);
    assert_eq!(page["step_has_more"], true);
    assert_eq!(page["step_next_offset"], 2);
    assert_eq!(page["task"]["steps"].as_array().expect("steps").len(), 2);
    assert_eq!(page["task"]["steps"][0]["id"], "step-b");
    assert_eq!(page["review_count"], 1);

    let (status, prioritized) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/intent-priority"),
        Some(&token),
        Some(json!({"revision": revision, "step_id": "step-a", "priority": 5})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{prioritized}");
    revision = prioritized["task"]["revision"].as_i64().unwrap_or_default();
    assert_eq!(prioritized["step"]["priority"], 5);

    let (status, paused) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/intent-pause"),
        Some(&token),
        Some(json!({"revision": revision, "step_id": "step-a"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    revision = paused["task"]["revision"].as_i64().unwrap_or_default();
    assert_eq!(paused["step"]["status"], "paused");
    assert_eq!(paused["step"]["user_paused"], true);
    assert_eq!(paused["stall"]["ready_count"], 0);

    let (status, resumed) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/intent-resume"),
        Some(&token),
        Some(json!({"revision": revision, "step_id": "step-a"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    revision = resumed["task"]["revision"].as_i64().unwrap_or_default();
    assert_eq!(resumed["step"]["status"], "pending");
    assert_eq!(resumed["step"]["user_paused"], false);

    let (status, unblocked) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/intent-unblock"),
        Some(&token),
        Some(json!({"revision": revision, "step_id": "step-d"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unblocked}");
    revision = unblocked["task"]["revision"].as_i64().unwrap_or_default();
    assert_eq!(
        unblocked["step"]["depends_on"]
            .as_array()
            .expect("deps")
            .len(),
        0
    );

    let (status, conflict) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/intent-unblock"),
        Some(&token),
        Some(json!({"revision": revision, "step_id": "step-b"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(
        conflict["error"],
        "此意图没有受阻、失败或已撤下的直接前置依赖"
    );

    let (status, retired) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/intent-retire"),
        Some(&token),
        Some(json!({"revision": revision, "step_id": "step-c"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retired}");
    revision = retired["task"]["revision"].as_i64().unwrap_or_default();
    assert_eq!(retired["step"]["status"], "retired");

    let (status, resolved) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/resolve-deadlock"),
        Some(&token),
        Some(json!({"revision": revision, "auto_start": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resolved}");
    revision = resolved["task"]["revision"].as_i64().unwrap_or_default();
    assert_eq!(resolved["task"]["status"], "draft");
    assert!(!resolved["retired"].as_array().expect("retired").is_empty());

    let (status, retried) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/retry"),
        Some(&token),
        Some(json!({"revision": revision, "step_id": "step-r"})),
    )
    .await;
    assert!(
        status == StatusCode::CONFLICT || status == StatusCode::OK,
        "{retried}"
    );
    if status == StatusCode::OK {
        revision = retried["task"]["revision"].as_i64().unwrap_or_default();
    }

    let (status, reconciled) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/reconcile"),
        Some(&token),
        Some(json!({
            "revision": revision,
            "step_id": "step-u",
            "reconciled": true,
            "cleanup_confirmed": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reconciled}");
    revision = reconciled["task"]["revision"].as_i64().unwrap_or_default();
    assert_eq!(reconciled["step"]["status"], "pending");
    assert_eq!(reconciled["task"]["status"], "paused");

    let (status, step_view) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}/steps/step-a"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{step_view}");
    assert_eq!(step_view["revision"], revision);
    assert_eq!(step_view["task_status"], "paused");

    let (status, guidance_error) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/guidance"),
        Some(&token),
        Some(json!({"revision": revision, "message": ""})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{guidance_error}");

    let (status, guidance) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/guidance"),
        Some(&token),
        Some(json!({"revision": revision, "message": "Focus on auth boundaries"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{guidance}");
    revision = guidance["task"]["revision"].as_i64().unwrap_or_default();
    assert_eq!(
        guidance["task"]["guidance"]
            .as_array()
            .expect("guidance")
            .len(),
        1
    );

    let (status, archived) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/archive"),
        Some(&token),
        Some(json!({"revision": revision})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    revision = archived["task"]["revision"].as_i64().unwrap_or_default();
    assert_eq!(archived["task"]["archived"], true);
    let (status, dened) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/guidance"),
        Some(&token),
        Some(json!({"revision": revision, "message": "blocked"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{dened}");

    let (status, restored) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/restore"),
        Some(&token),
        Some(json!({"revision": revision})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    revision = restored["task"]["revision"].as_i64().unwrap_or_default();
    assert_eq!(restored["task"]["archived"], false);

    let (status, reordered) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/runtime-config"),
        Some(&token),
        Some(json!({
            "revision": revision,
            "concurrency": 100,
            "language": "en-US",
            "fallback_models": ["model-a", "model-a", " ", "model-b"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reordered}");
    assert_eq!(reordered["task"]["concurrency"], 16);
    assert_eq!(reordered["task"]["language"], "en-US");
    assert_eq!(
        reordered["task"]["fallback_models"]
            .as_array()
            .expect("models")
            .len(),
        2
    );
}

#[tokio::test]
async fn deep_assessment_control_guards_reconciliation_reopen_and_event_noise() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/deep-assessments",
        Some(&token),
        Some(json!({
            "name": "Control guards",
            "objective": "Verify control guards",
            "criteria": "Verify control guards",
            "steps": [
                {
                    "id": "done",
                    "title": "Done",
                    "instruction": "Completed work",
                    "depends_on": [],
                    "status": "completed",
                    "attempts": 1,
                    "priority": 10
                },
                {
                    "id": "review",
                    "title": "Review",
                    "instruction": "Uncertain work",
                    "depends_on": [],
                    "status": "uncertain",
                    "attempts": 1,
                    "priority": 20
                }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["task"]["id"]
        .as_str()
        .expect("assessment id")
        .to_owned();
    let mut revision = created["task"]["revision"].as_i64().unwrap_or_default();

    let (status, reconciled) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/retry"),
        Some(&token),
        Some(json!({
            "revision": revision,
            "step_id": "review",
            "reconciled": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reconciled}");
    assert_eq!(reconciled["action"], "reconcile");
    assert_eq!(reconciled["step"]["status"], "pending");
    assert_eq!(reconciled["task"]["status"], "paused");
    revision = reconciled["task"]["revision"]
        .as_i64()
        .unwrap_or_default();

    let (status, events) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}/events?latest=true"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{events}");
    let kinds = events["events"]
        .as_array()
        .expect("events")
        .iter()
        .filter_map(|event| event["kind"].as_str())
        .collect::<Vec<_>>();
    assert!(!kinds.contains(&"control"), "{events}");
    assert!(kinds.contains(&"reconciled"), "{events}");

    let (status, duplicate_id) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/reopen"),
        Some(&token),
        Some(json!({
            "revision": revision,
            "auto_start": false,
            "new_step": {
                "id": "done",
                "title": "Duplicate",
                "instruction": "A different direction"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{duplicate_id}");

    let (status, missing_dependency) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/reopen"),
        Some(&token),
        Some(json!({
            "revision": revision,
            "auto_start": false,
            "new_step": {
                "id": "new-step",
                "title": "Invalid dependency",
                "instruction": "A different direction",
                "depends_on": ["missing"]
            }
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "{missing_dependency}"
    );

    let (status, duplicate_direction) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/reopen"),
        Some(&token),
        Some(json!({
            "revision": revision,
            "auto_start": false,
            "new_step": {
                "id": "new-step",
                "title": "Duplicate direction",
                "instruction": "  uncertain   work  "
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{duplicate_direction}");

    let (status, finished) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/intent-unblock"),
        Some(&token),
        Some(json!({
            "revision": revision,
            "step_id": "done"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{finished}");

    let (status, reopened) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/reopen"),
        Some(&token),
        Some(json!({
            "revision": revision,
            "auto_start": false,
            "new_step": {
                "id": "new-step",
                "title": "New direction",
                "instruction": "Validate a separate branch",
                "depends_on": ["done"],
                "status": "completed",
                "attempts": 9,
                "summary": "stale"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    revision = reopened["task"]["revision"]
        .as_i64()
        .unwrap_or_default();
    let new_step = reopened["task"]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|step| step["id"] == "new-step")
        .expect("new step");
    assert_eq!(new_step["status"], "pending");
    assert_eq!(new_step["attempts"], 0);
    assert_eq!(new_step["summary"], "");
    assert_eq!(new_step["user_paused"], false);

    sqlx::query(
        "UPDATE deep_assessments SET status = 'running', payload = json_set(payload, '$.executor_id', 'other-executor') WHERE id = ?",
    )
    .bind(&id)
    .execute(app.state.db.pool())
    .await
    .expect("mark assessment automatic under another executor");
    let (status, forbidden) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{id}/control/guidance"),
        Some(&token),
        Some(json!({
            "revision": revision,
            "message": "must not steer another executor"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{forbidden}");
}

async fn create_c2_listener_for_test(
    app: &TestApp,
    token: &str,
    listener_type: &str,
) -> (String, String) {
    let port = reserve_port().await;
    let (status, listener) = call(
        app,
        Method::POST,
        "/api/c2/listeners",
        Some(token),
        Some(json!({
            "name": format!("test-{listener_type}"),
            "type": listener_type,
            "bind_host": "127.0.0.1",
            "bind_port": port
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listener}");
    (
        listener["listener"]["id"]
            .as_str()
            .expect("listener id")
            .to_owned(),
        listener["implant_token"]
            .as_str()
            .expect("implant token")
            .to_owned(),
    )
}

#[allow(clippy::too_many_arguments)]
async fn insert_c2_session_for_test(
    app: &TestApp,
    listener_id: &str,
    session_id: &str,
    implant_uuid: &str,
    status: &str,
    sleep_seconds: i64,
    jitter_percent: i64,
    last_check_in: &str,
) {
    sqlx::query(
        "INSERT INTO c2_sessions (id, listener_id, implant_uuid, hostname, username, os, arch, pid, is_admin, internal_ip, sleep_seconds, jitter_percent, status, first_seen_at, last_check_in, metadata_json, note) VALUES (?, ?, ?, 'host', 'user', 'linux', 'x86_64', 1, 0, '10.0.0.1', ?, ?, ?, ?, ?, '{}', '')",
    )
    .bind(session_id)
    .bind(listener_id)
    .bind(implant_uuid)
    .bind(sleep_seconds)
    .bind(jitter_percent)
    .bind(status)
    .bind(last_check_in)
    .bind(last_check_in)
    .execute(app.state.db.pool())
    .await
    .expect("insert c2 session");
}

#[allow(clippy::too_many_arguments)]
async fn insert_c2_task_for_test(
    app: &TestApp,
    task_id: &str,
    session_id: &str,
    task_type: &str,
    payload: Value,
    status: &str,
    approval_status: Option<&str>,
    sent_at: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO c2_tasks (id, session_id, task_type, payload_json, status, source, approval_status, created_at, sent_at) VALUES (?, ?, ?, ?, ?, 'test', ?, ?, ?)",
    )
    .bind(task_id)
    .bind(session_id)
    .bind(task_type)
    .bind(payload.to_string())
    .bind(status)
    .bind(approval_status)
    .bind(sent_at.unwrap_or("2020-01-01T00:00:00Z"))
    .bind(sent_at)
    .execute(app.state.db.pool())
    .await
    .expect("insert c2 task");
}

async fn c2_task_status(app: &TestApp, task_id: &str) -> (String, Option<String>) {
    sqlx::query_as::<_, (String, Option<String>)>("SELECT status, error FROM c2_tasks WHERE id = ?")
        .bind(task_id)
        .fetch_one(app.state.db.pool())
        .await
        .expect("task status")
}

#[tokio::test]
async fn c2_watchdog_marks_stale_sessions_and_only_expired_offline_tasks() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (listener_id, _) = create_c2_listener_for_test(&app, &token, "http_beacon").await;
    let stale = "2020-01-01T00:00:00Z";
    let fresh = csai_server::db::sqlite_time_now();
    insert_c2_session_for_test(
        &app,
        &listener_id,
        "s-stale",
        "uuid-stale",
        "active",
        5,
        0,
        stale,
    )
    .await;
    insert_c2_session_for_test(
        &app,
        &listener_id,
        "s-live",
        "uuid-live",
        "active",
        60,
        0,
        &fresh,
    )
    .await;
    insert_c2_task_for_test(
        &app,
        "t-offline-expired",
        "s-stale",
        "exec",
        json!({"command": "id", "timeout_seconds": 60}),
        "sent",
        Some("approved"),
        Some(stale),
    )
    .await;
    insert_c2_task_for_test(
        &app,
        "t-offline-long",
        "s-stale",
        "exec",
        json!({"command": "id", "timeout_seconds": 999999999}),
        "sent",
        Some("approved"),
        Some(stale),
    )
    .await;
    insert_c2_task_for_test(
        &app,
        "t-offline-download",
        "s-stale",
        "download",
        json!({}),
        "sent",
        Some("approved"),
        Some(stale),
    )
    .await;
    insert_c2_task_for_test(
        &app,
        "t-offline-queued",
        "s-stale",
        "exec",
        json!({"command": "id", "timeout_seconds": 60}),
        "queued",
        Some("approved"),
        None,
    )
    .await;
    insert_c2_task_for_test(
        &app,
        "t-offline-success",
        "s-stale",
        "exec",
        json!({"command": "id", "timeout_seconds": 60}),
        "success",
        Some("approved"),
        Some(stale),
    )
    .await;
    insert_c2_task_for_test(
        &app,
        "t-live-expired",
        "s-live",
        "exec",
        json!({"command": "id", "timeout_seconds": 60}),
        "sent",
        Some("approved"),
        Some(stale),
    )
    .await;

    csai_server::c2::c2_watchdog_tick(&app.state).await;

    let stale_status: String =
        sqlx::query_scalar("SELECT status FROM c2_sessions WHERE id = 's-stale'")
            .fetch_one(app.state.db.pool())
            .await
            .expect("stale session");
    assert_eq!(stale_status, "dead");
    let live_status: String =
        sqlx::query_scalar("SELECT status FROM c2_sessions WHERE id = 's-live'")
            .fetch_one(app.state.db.pool())
            .await
            .expect("live session");
    assert_eq!(live_status, "active");

    let (status, error) = c2_task_status(&app, "t-offline-expired").await;
    assert_eq!(status, "failed");
    assert!(error.unwrap_or_default().contains("会话已离线"));
    assert_eq!(c2_task_status(&app, "t-offline-long").await.0, "sent");
    assert_eq!(c2_task_status(&app, "t-offline-download").await.0, "sent");
    assert_eq!(c2_task_status(&app, "t-offline-queued").await.0, "queued");
    assert_eq!(c2_task_status(&app, "t-offline-success").await.0, "success");
    assert_eq!(c2_task_status(&app, "t-live-expired").await.0, "sent");
}

#[tokio::test]
async fn c2_tcp_reverse_dispatches_serially_and_respects_approval() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (listener_id, _) = create_c2_listener_for_test(&app, &token, "tcp_reverse").await;
    let now = csai_server::db::sqlite_time_now();
    insert_c2_session_for_test(
        &app,
        &listener_id,
        "s-tcp",
        "uuid-tcp",
        "active",
        5,
        0,
        &now,
    )
    .await;
    insert_c2_task_for_test(
        &app,
        "t-tcp-1",
        "s-tcp",
        "shell",
        json!({"command": "id"}),
        "queued",
        Some("approved"),
        None,
    )
    .await;
    insert_c2_task_for_test(
        &app,
        "t-tcp-2",
        "s-tcp",
        "shell",
        json!({"command": "whoami"}),
        "queued",
        Some("approved"),
        None,
    )
    .await;
    insert_c2_task_for_test(
        &app,
        "t-tcp-pending",
        "s-tcp",
        "shell",
        json!({"command": "hostname"}),
        "queued",
        Some("pending"),
        None,
    )
    .await;

    let first = csai_server::c2::pop_tasks_for_beacon(&app.state, "s-tcp", 10)
        .await
        .expect("first pop");
    assert_eq!(first.len(), 1);
    assert_eq!(first[0]["id"], "t-tcp-1");
    let serial_blocked = csai_server::c2::pop_tasks_for_beacon(&app.state, "s-tcp", 10)
        .await
        .expect("serial pop");
    assert!(serial_blocked.is_empty(), "{serial_blocked:?}");

    sqlx::query("UPDATE c2_tasks SET status = 'success' WHERE id = 't-tcp-1'")
        .execute(app.state.db.pool())
        .await
        .expect("complete first task");
    let second = csai_server::c2::pop_tasks_for_beacon(&app.state, "s-tcp", 10)
        .await
        .expect("second pop");
    assert_eq!(second.len(), 1);
    assert_eq!(second[0]["id"], "t-tcp-2");
    assert_eq!(c2_task_status(&app, "t-tcp-pending").await.0, "queued");
}

#[tokio::test]
async fn c2_enqueue_enforces_concurrency_deny_regex_and_inactive_session() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (listener_id, _) = create_c2_listener_for_test(&app, &token, "http_beacon").await;
    let now = csai_server::db::sqlite_time_now();
    sqlx::query("UPDATE c2_listeners SET config_json = ? WHERE id = ?")
        .bind(
            json!({
                "max_concurrent_tasks": 2,
                "command_deny_regex": ["rm\\s+-rf"]
            })
            .to_string(),
        )
        .bind(&listener_id)
        .execute(app.state.db.pool())
        .await
        .expect("listener config");
    insert_c2_session_for_test(
        &app,
        &listener_id,
        "s-limit",
        "uuid-limit",
        "active",
        5,
        0,
        &now,
    )
    .await;
    insert_c2_session_for_test(
        &app,
        &listener_id,
        "s-dead",
        "uuid-dead",
        "dead",
        5,
        0,
        &now,
    )
    .await;

    let (status, denied) = call(
        &app,
        Method::POST,
        "/api/c2/sessions/s-limit/tasks",
        Some(&token),
        Some(json!({"task_type": "shell", "payload": {"command": "rm -rf /tmp/x"}})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["error"], "command_denied");

    for command in ["echo one", "echo two"] {
        let (status, created) = call(
            &app,
            Method::POST,
            "/api/c2/sessions/s-limit/tasks",
            Some(&token),
            Some(json!({"task_type": "shell", "payload": {"command": command}})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
    }
    let (status, limited) = call(
        &app,
        Method::POST,
        "/api/c2/sessions/s-limit/tasks",
        Some(&token),
        Some(json!({"task_type": "shell", "payload": {"command": "echo three"}})),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{limited}");
    assert_eq!(limited["error"], "concurrent_limit");

    let (status, inactive) = call(
        &app,
        Method::POST,
        "/api/c2/sessions/s-dead/tasks",
        Some(&token),
        Some(json!({"task_type": "shell", "payload": {"command": "echo x"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{inactive}");
    assert_eq!(inactive["error"], "session_inactive");
}

#[tokio::test]
async fn c2_heartbeat_keeps_operator_sleep_and_terminal_task_results() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let port = reserve_port().await;
    let (status, listener) = call(
        &app,
        Method::POST,
        "/api/c2/listeners",
        Some(&token),
        Some(json!({
            "name": "http-sleep",
            "type": "http_beacon",
            "bind_host": "127.0.0.1",
            "bind_port": port
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listener}");
    let listener_id = listener["listener"]["id"].as_str().expect("listener id");
    let implant_token = listener["implant_token"].as_str().expect("implant token");
    let (status, started) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{listener_id}/start"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");

    let client = reqwest::Client::new();
    let endpoint = format!("http://127.0.0.1:{port}");
    let session_token_value = ["c2", "test", "sleep", "session", "0000000001"].join("-");
    let session_token = session_token_value.as_str();
    let checkin = client
        .post(format!("{endpoint}/check_in"))
        .bearer_auth(implant_token)
        .header("x-session-token", session_token)
        .json(&json!({"implant_uuid": "implant-sleep", "sleep_seconds": 5, "jitter_percent": 0}))
        .send()
        .await
        .expect("check-in");
    assert_eq!(checkin.status(), reqwest::StatusCode::OK);
    let checkin = checkin.json::<Value>().await.expect("check-in JSON");
    let session_id = checkin["session_id"]
        .as_str()
        .expect("session id")
        .to_owned();
    assert_eq!(checkin["sleep_seconds"], 5);

    let (status, updated) = call(
        &app,
        Method::PUT,
        &format!("/api/c2/sessions/{session_id}/sleep"),
        Some(&token),
        Some(json!({"sleep_seconds": 37, "jitter_percent": 12})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");

    let poll = client
        .post(format!("{endpoint}/check_in"))
        .bearer_auth(implant_token)
        .header("x-session-token", session_token)
        .json(&json!({
            "implant_uuid": "implant-sleep",
            "sleep_seconds": 3,
            "jitter_percent": 1
        }))
        .send()
        .await
        .expect("poll");
    assert_eq!(poll.status(), reqwest::StatusCode::OK);
    let poll = poll.json::<Value>().await.expect("poll JSON");
    assert_eq!(poll["sleep_seconds"], 37);
    assert_eq!(poll["jitter_percent"], 12);

    let (status, task) = call(
        &app,
        Method::POST,
        &format!("/api/c2/sessions/{session_id}/tasks"),
        Some(&token),
        Some(json!({"task_type": "shell", "payload": {"command": "id"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{task}");
    let task_id = task["task"]["id"].as_str().expect("task id").to_owned();
    let poll = client
        .post(format!("{endpoint}/check_in"))
        .bearer_auth(implant_token)
        .header("x-session-token", session_token)
        .json(&json!({"implant_uuid": "implant-sleep"}))
        .send()
        .await
        .expect("task poll");
    assert_eq!(poll.status(), reqwest::StatusCode::OK);
    let poll = poll.json::<Value>().await.expect("task poll JSON");
    assert_eq!(poll["task"]["id"], task_id);

    let first_result = client
        .post(format!("{endpoint}/result"))
        .header("x-implant-token", implant_token)
        .header("x-session-token", session_token)
        .json(&json!({
            "task_id": task_id,
            "status": "success",
            "result": {"stdout": "first"}
        }))
        .send()
        .await
        .expect("first result");
    assert_eq!(first_result.status(), reqwest::StatusCode::OK);
    let late_result = client
        .post(format!("{endpoint}/result"))
        .header("x-implant-token", implant_token)
        .header("x-session-token", session_token)
        .json(&json!({
            "task_id": task_id,
            "status": "failed",
            "result": {"stdout": "late"}
        }))
        .send()
        .await
        .expect("late result");
    assert_eq!(late_result.status(), reqwest::StatusCode::OK);
    let late_json = late_result.json::<Value>().await.expect("late JSON");
    assert_eq!(late_json["ignored"], true);
    assert_eq!(late_json["status"], "success");
    let (status, result) = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT status, result_text FROM c2_tasks WHERE id = ?",
    )
    .bind(&task_id)
    .fetch_one(app.state.db.pool())
    .await
    .expect("task row");
    assert_eq!(status, "success");
    assert!(result.unwrap_or_default().contains("first"));

    let second_port = reserve_port().await;
    let (status, second_listener) = call(
        &app,
        Method::POST,
        "/api/c2/listeners",
        Some(&token),
        Some(json!({
            "name": "http-sleep-2",
            "type": "http_beacon",
            "bind_host": "127.0.0.1",
            "bind_port": second_port
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second_listener}");
    let second_id = second_listener["listener"]["id"]
        .as_str()
        .expect("second listener id");
    let second_implant_token = second_listener["implant_token"]
        .as_str()
        .expect("second implant token");
    let (status, started) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{second_id}/start"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let conflict = client
        .post(format!("http://127.0.0.1:{second_port}/check_in"))
        .bearer_auth(second_implant_token)
        .header("x-session-token", "c2-test-conflict-session-00000001")
        .json(&json!({"implant_uuid": "implant-sleep"}))
        .send()
        .await
        .expect("conflict check-in");
    assert!(
        matches!(
            conflict.status(),
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::CONFLICT
        ),
        "cross-listener implant identity must be rejected"
    );

    let (status, stopped) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{listener_id}/stop"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    let (status, stopped) = call(
        &app,
        Method::POST,
        &format!("/api/c2/listeners/{second_id}/stop"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
}

#[tokio::test]
async fn deep_assessment_graph_receipts_and_evidence_path_match_workbench_contract() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/deep-assessments",
        Some(&token),
        Some(json!({
            "name": "Graph contract",
            "objective": "Validate graph and evidence path contracts",
            "scope": "https://api.example.test",
            "criteria": "Criterion A\nCriterion B",
            "steps": [
                {"id": "step-a", "title": "Step A", "instruction": "do a", "depends_on": [], "status": "completed", "priority": 50, "asset_ids": ["asset-1"]},
                {"id": "step-b", "title": "Step B", "instruction": "do b", "depends_on": ["step-a"], "status": "pending", "priority": 10}
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["task"]["id"]
        .as_str()
        .expect("assessment id")
        .to_owned();
    let pool = app.state.db.pool();
    sqlx::query(
        "INSERT INTO assets (id, dedup_key, host, title, first_seen_at, last_seen_at, created_at, updated_at) VALUES ('asset-1', 'asset-1', 'api.example.test', 'API Host', datetime('now'), datetime('now'), datetime('now'), datetime('now'))",
    )
    .execute(pool)
    .await
    .expect("insert asset");
    sqlx::query(
        "INSERT INTO deep_assessment_calls (id, task_id, step_id, tool, arguments, status, execution_id, result, updated_at) VALUES ('call-1', ?, 'step-a', 'curl', '{}', 'completed', 'exec-1', '200 OK', datetime('now'))",
    )
    .bind(&id)
    .execute(pool)
    .await
    .expect("insert call");
    let long_body = "x".repeat(9000);
    sqlx::query(
        "INSERT INTO deep_assessment_facts (id, task_id, step_id, confidence, summary, body, evidence_json, assets_json, sources_json, created_at) VALUES ('fact-1', ?, 'step-a', 'observed', 'Observed API fact', ?, '[\"call-1\"]', '[\"asset-1\"]', '[]', datetime('now'))",
    )
    .bind(&id)
    .bind(&long_body)
    .execute(pool)
    .await
    .expect("insert fact");
    sqlx::query(
        "INSERT INTO deep_assessment_acceptance (task_id, criterion, revision, mapping) VALUES (?, 1, 1, ?)",
    )
    .bind(&id)
    .bind(
        json!({
            "fact_ids": ["fact-1"],
            "receipt_ids": ["call-1"],
            "needs_review": false,
            "source": "manual"
        })
        .to_string(),
    )
    .execute(pool)
    .await
    .expect("insert acceptance");

    let (status, receipts) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}/receipts?step_id=step-a&limit=10"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{receipts}");
    assert_eq!(receipts["total"], 1, "{receipts}");
    assert_eq!(receipts["receipts"][0]["id"], "call-1");
    assert_eq!(receipts["next_offset"], 1);
    assert_eq!(receipts["has_more"], false);
    let (status, empty_receipts) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}/receipts?step_id=step-b"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{empty_receipts}");
    assert_eq!(empty_receipts["total"], 0);

    let (status, lineage) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}/graph?view=lineage"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{lineage}");
    let node_ids = lineage["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["id"].as_str().unwrap_or_default().to_owned())
        .collect::<Vec<_>>();
    for expected in [
        "goal",
        "step:step-a",
        "step:step-b",
        "fact:fact-1",
        "receipt:call-1",
    ] {
        assert!(node_ids.iter().any(|id| id == expected), "{lineage}");
    }
    let edges = lineage["edges"].as_array().unwrap();
    let has_edge = |source: &str, target: &str, relation: &str| {
        edges.iter().any(|edge| {
            edge["source"] == source && edge["target"] == target && edge["relation"] == relation
        })
    };
    assert!(has_edge("goal", "step:step-a", "plans"), "{lineage}");
    assert!(has_edge("step:step-a", "step:step-b", "depends_on"), "{lineage}");
    assert!(has_edge("step:step-a", "fact:fact-1", "produces"), "{lineage}");
    assert!(has_edge("fact:fact-1", "receipt:call-1", "backed_by"), "{lineage}");
    assert!(has_edge("step:step-a", "receipt:call-1", "executes"), "{lineage}");

    let (status, paged) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}/graph?limit=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{paged}");
    assert_eq!(paged["primary_count"], 1, "{paged}");
    assert_eq!(paged["next_offset"], 1);
    assert_eq!(paged["has_more"], true);
    assert!(paged["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|node| node["id"] == "goal"));

    let (status, node) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}/graph/node?node_id=step:step-a&links_offset=0"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{node}");
    assert_eq!(node["node"]["id"], "step:step-a");
    assert!(node["relations_total"].as_i64().unwrap_or_default() >= 3, "{node}");
    assert!(node["relations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|relation| relation["direction"] == "downstream" && relation["relation"] == "executes"));
    assert_eq!(node["relations_has_more"], false);

    let (status, first_page) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}/graph/node?node_id=fact:fact-1&offset=0"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first_page}");
    assert_eq!(first_page["has_more"], true, "{first_page}");
    assert_eq!(first_page["next_offset"], 8192);
    assert_eq!(first_page["node"]["body"].as_str().unwrap().chars().count(), 8192);
    let (status, second_page) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}/graph/node?node_id=fact:fact-1&offset=8192"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second_page}");
    assert_eq!(second_page["has_more"], false, "{second_page}");
    assert_eq!(second_page["next_offset"], 9000);
    assert_eq!(second_page["node"]["body"].as_str().unwrap().chars().count(), 808);

    let (status, path) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}/evidence-path?criterion=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{path}");
    assert_eq!(path["root"], "criterion:1", "{path}");
    assert_eq!(path["next_offset"], 1);
    assert_eq!(path["has_more"], false);
    let path_ids = path["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["id"].as_str().unwrap_or_default().to_owned())
        .collect::<Vec<_>>();
    for expected in ["criterion:1", "fact:fact-1", "receipt:call-1", "asset:asset-1"] {
        assert!(path_ids.iter().any(|id| id == expected), "{path}");
    }
    let path_edges = path["edges"].as_array().unwrap();
    assert!(path_edges.iter().any(|edge| {
        edge["source"] == "asset:asset-1"
            && edge["target"] == "fact:fact-1"
            && edge["relation"] == "observed_on"
    }));
    assert!(path_edges.iter().any(|edge| {
        edge["source"] == "fact:fact-1"
            && edge["target"] == "receipt:call-1"
            && edge["relation"] == "backed_by"
    }));
    assert!(path_edges.iter().any(|edge| {
        edge["source"] == "criterion:1"
            && edge["target"] == "fact:fact-1"
            && edge["relation"] == "review_link"
    }));

    let (status, fact_path) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}/evidence-path?fact_id=fact:fact-1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fact_path}");
    assert_eq!(fact_path["root"], "fact:fact-1", "{fact_path}");
    assert_eq!(fact_path["title"], "Observed API fact");

    let (status, asset_path) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}/evidence-path?asset_id=asset-1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{asset_path}");
    assert_eq!(asset_path["root"], "asset:asset-1", "{asset_path}");
    assert_eq!(asset_path["related_intent_count"], 1, "{asset_path}");
    assert!(asset_path["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|node| node["id"] == "fact:fact-1"));

    let (status, missing) = call(
        &app,
        Method::GET,
        &format!("/api/deep-assessments/{id}/evidence-path?criterion=99"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
}

#[tokio::test]
async fn asset_sync_promotes_project_targets_and_vulnerability_groups_filter_records() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, project) = call(
        &app,
        Method::POST,
        "/api/projects",
        Some(&token),
        Some(json!({ "name": "Sync project" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{project}");
    let project_id = project["id"].as_str().expect("project id");
    for (title, target) in [
        ("UK login", "https://api.example.co.uk/login"),
        ("Other login", "https://other.example.com/x"),
    ] {
        let (status, created) = call(
            &app,
            Method::POST,
            "/api/vulnerabilities",
            Some(&token),
            Some(json!({
                "title": title,
                "description": "long description that should be truncated only in summary mode",
                "severity": "high",
                "target": target,
                "type": "sql_injection",
                "project_id": project_id,
                "task_id": "task-1",
                "evidence": "raw evidence body",
                "impact": "high impact",
                "recommendation": "fix it",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
    }

    let (status, synced) = call(
        &app,
        Method::GET,
        &format!("/api/assets?project_id={project_id}&page=1&page_size=20&sync_project_scope=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{synced}");
    assert!(synced["synced_assets"].as_i64().unwrap_or_default() >= 1, "{synced}");
    assert!(synced["project_fact_count"].as_i64().is_some(), "{synced}");
    let hosts = synced["assets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|asset| {
            format!(
                "{}{}",
                asset["domain"].as_str().unwrap_or_default(),
                asset["host"].as_str().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>();
    assert!(hosts.iter().any(|host| host.contains("example")), "{synced}");

    let (status, grouped) = call(
        &app,
        Method::GET,
        "/api/vulnerabilities?group_by=host&pagination=records&summary=true&limit=10",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{grouped}");
    let navigation = grouped["navigation"].as_array().expect("navigation");
    assert!(!navigation.is_empty(), "{grouped}");
    let all_groups = navigation
        .iter()
        .flat_map(|node| {
            std::iter::once(node)
                .chain(node["children"].as_array().into_iter().flatten())
        })
        .collect::<Vec<_>>();
    let api_group = all_groups
        .iter()
        .copied()
        .find(|node| node["key"] == "host:api.example.co.uk")
        .unwrap_or_else(|| panic!("missing co.uk host group: {grouped}"));
    assert!(
        all_groups
            .iter()
            .any(|node| node["key"] == "domain:example.co.uk"),
        "PSL should group api.example.co.uk under example.co.uk: {grouped}"
    );
    assert!(api_group["count"].as_i64().unwrap_or_default() >= 1, "{grouped}");
    let summary_rows = grouped["vulnerabilities"].as_array().unwrap();
    assert!(!summary_rows.is_empty(), "{grouped}");
    assert_eq!(summary_rows[0]["evidence"], "");
    assert_eq!(summary_rows[0]["recommendation"], "");
    assert_eq!(summary_rows[0]["summary_only"], true);

    let group_key = api_group["key"].as_str().expect("group key");
    let (status, selected) = call(
        &app,
        Method::GET,
        &format!(
            "/api/vulnerabilities?group_by=host&pagination=records&selection={}&summary=true&limit=10",
            group_key
        ),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{selected}");
    assert_eq!(selected["total"], 1, "{selected}");
    assert_eq!(selected["selection"], group_key);
    assert_eq!(selected["vulnerabilities"].as_array().unwrap().len(), 1);

    let (status, options) = call(
        &app,
        Method::GET,
        "/api/vulnerabilities/filter-options",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{options}");
    for key in [
        "vulnerability_ids",
        "conversation_ids",
        "project_ids",
        "task_ids",
        "queue_ids",
        "assessment_ids",
    ] {
        assert!(options[key].is_array(), "missing plural option key {key}: {options}");
    }
}

#[tokio::test]
async fn memory_endpoints_are_disabled_by_default() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    let (status, body) = call(&app, Method::GET, "/api/memory/status", Some(&token), None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|error| error.contains("memory.enabled")),
        "{body}"
    );

    let (status, body) = call(
        &app,
        Method::GET,
        "/api/memory/atoms?projectId=phase1",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");

    let (status, body) = call(
        &app,
        Method::DELETE,
        "/api/memory/atoms/atom-1?projectId=phase1",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
}

#[tokio::test]
async fn scope_discipline_gates_batch_and_deep_assessment() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    // 存量兼容：无纪律字段可创建未确认草稿，但启动被拦截。
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/batch-tasks",
        Some(&token),
        Some(json!({ "title": "legacy", "tasks": ["check https://example.com/"] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["queue"]["authorizationConfirmed"], false);
    assert_eq!(created["queue"]["costTracking"], "not_connected");
    assert!(created["queue"]["costSpentCents"].is_null());
    let legacy_id = created["queueId"].as_str().unwrap().to_owned();
    let (status, blocked) = call(
        &app,
        Method::POST,
        &format!("/api/batch-tasks/{legacy_id}/start"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked}");
    assert!(blocked.to_string().contains("授权范围未确认"), "{blocked}");

    // 越界目标创建拦截并指出目标。
    let (status, outside) = call(
        &app,
        Method::POST,
        "/api/batch-tasks",
        Some(&token),
        Some(json!({
            "title": "outside",
            "tasks": ["check https://outside.example.org/"],
            "authorizedTargets": ["example.com"],
            "authorizer": "授权人甲",
            "authorizationConfirmed": true,
            "acceptanceItems": ["完成检查"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{outside}");
    assert!(outside.to_string().contains("outside.example.org"), "{outside}");

    // 确认范围后可启动；验收未达成时 worker 不标记完成，勾选后手动完成。
    let (status, updated) = call(
        &app,
        Method::PUT,
        &format!("/api/batch-tasks/{legacy_id}/scope-discipline"),
        Some(&token),
        Some(json!({
            "authorizedTargets": ["example.com"],
            "authorizer": "授权人甲",
            "authorizationConfirmed": true,
            "acceptanceItems": [
                { "id": "a1", "text": "登录页检查完成", "achieved": false },
                { "id": "a2", "text": "报告已交付", "achieved": false }
            ],
            "timeBudgetMinutes": 30,
            "costBudgetCents": 5000
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["queue"]["authorizationConfirmed"], true);
    assert_eq!(
        updated["queue"]["scopeHash"],
        updated["queue"]["currentScopeHash"]
    );
    assert!(!updated["queue"]["authorizationConfirmedBy"]
        .as_str()
        .unwrap()
        .is_empty());

    // 范围变更未重新确认 -> 确认失效，启动拦截。
    let (status, changed) = call(
        &app,
        Method::PUT,
        &format!("/api/batch-tasks/{legacy_id}/scope-discipline"),
        Some(&token),
        Some(json!({
            "authorizedTargets": ["example.com", "app.example.com"],
            "authorizer": "授权人甲",
            "authorizationConfirmed": false,
            "acceptanceItems": [
                { "id": "a1", "text": "登录页检查完成", "achieved": false },
                { "id": "a2", "text": "报告已交付", "achieved": false }
            ],
            "timeBudgetMinutes": 30,
            "costBudgetCents": 5000
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["queue"]["authorizationConfirmed"], false);
    let (status, blocked) = call(
        &app,
        Method::POST,
        &format!("/api/batch-tasks/{legacy_id}/start"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked}");

    // 重新确认后启动；子任务跑完但验收未达成 -> paused 而非 completed。
    let (status, _) = call(
        &app,
        Method::PUT,
        &format!("/api/batch-tasks/{legacy_id}/scope-discipline"),
        Some(&token),
        Some(json!({
            "authorizedTargets": ["example.com", "app.example.com"],
            "authorizer": "授权人甲",
            "authorizationConfirmed": true,
            "acceptanceItems": [
                { "id": "a1", "text": "登录页检查完成", "achieved": false },
                { "id": "a2", "text": "报告已交付", "achieved": false }
            ],
            "timeBudgetMinutes": 30,
            "costBudgetCents": 5000
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, started) = call(
        &app,
        Method::POST,
        &format!("/api/batch-tasks/{legacy_id}/start"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let mut current = json!({});
    for _ in 0..80 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let (_, body) = call(
            &app,
            Method::GET,
            &format!("/api/batch-tasks/{legacy_id}"),
            Some(&token),
            None,
        )
        .await;
        current = body;
        if current["queue"]["status"] == "paused" {
            break;
        }
    }
    assert_eq!(current["queue"]["status"], "paused", "{current}");
    assert!(
        current["queue"]["lastRunError"]
            .as_str()
            .unwrap()
            .contains("验收未达成"),
        "{current}"
    );

    // 未达成不许标记完成，说明缺哪几条。
    let (status, refused) = call(
        &app,
        Method::POST,
        &format!("/api/batch-tasks/{legacy_id}/complete"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert!(refused.to_string().contains("登录页检查完成"), "{refused}");
    assert!(refused.to_string().contains("报告已交付"), "{refused}");

    // 逐条达成（含证据说明）后可标记完成；仅改验收不需重新确认授权。
    let (status, achieved) = call(
        &app,
        Method::PUT,
        &format!("/api/batch-tasks/{legacy_id}/scope-discipline"),
        Some(&token),
        Some(json!({
            "authorizedTargets": ["example.com", "app.example.com"],
            "authorizer": "授权人甲",
            "authorizationConfirmed": false,
            "acceptanceItems": [
                { "id": "a1", "text": "登录页检查完成", "achieved": true, "evidenceNote": "见子任务结果" },
                { "id": "a2", "text": "报告已交付", "achieved": true, "evidenceNote": "报告链接已发送" }
            ],
            "timeBudgetMinutes": 30,
            "costBudgetCents": 5000
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{achieved}");
    assert_eq!(achieved["queue"]["authorizationConfirmed"], true);
    assert!(!achieved["queue"]["acceptanceItems"][0]["achievedBy"]
        .as_str()
        .unwrap()
        .is_empty());
    let (status, completed) = call(
        &app,
        Method::POST,
        &format!("/api/batch-tasks/{legacy_id}/complete"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{completed}");
    assert_eq!(completed["queue"]["status"], "completed");

    // 深度评估：未确认不可启动；越界创建拦截；验收未达成不可完成。
    let (status, deep) = call(
        &app,
        Method::POST,
        "/api/deep-assessments",
        Some(&token),
        Some(json!({
            "name": "范围纪律测评",
            "objective": "检查 https://example.com/ 登录页",
            "scope": "example.com",
            "criteria": "登录页检查完成\n报告已交付"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{deep}");
    assert_eq!(deep["task"]["authorization"]["confirmed"], false);
    assert_eq!(deep["task"]["authorization"]["legacy_unconfirmed"], true);
    let deep_id = deep["task"]["id"].as_str().unwrap().to_owned();
    let revision = deep["task"]["revision"].as_i64().unwrap();
    let (status, blocked) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{deep_id}/control/start"),
        Some(&token),
        Some(json!({ "revision": revision })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked}");
    assert!(blocked.to_string().contains("授权范围未确认"), "{blocked}");

    let (status, outside) = call(
        &app,
        Method::POST,
        "/api/deep-assessments",
        Some(&token),
        Some(json!({
            "objective": "检查 https://outside.example.org/",
            "authorized_targets": ["example.com"],
            "authorizer": "授权人甲",
            "authorization_confirmed": true,
            "acceptance_items": ["完成检查"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{outside}");
    assert!(outside.to_string().contains("outside.example.org"), "{outside}");

    // 确认范围后验收未达成仍不可标记完成；逐条达成后可完成。
    let (status, confirmed) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{deep_id}/control/scope-discipline"),
        Some(&token),
        Some(json!({
            "revision": revision,
            "authorized_targets": ["example.com"],
            "authorizer": "授权人甲",
            "authorization_confirmed": true,
            "acceptance_items": [
                { "id": "a1", "text": "登录页检查完成", "achieved": false },
                { "id": "a2", "text": "报告已交付", "achieved": false }
            ],
            "time_budget_minutes": 120,
            "cost_budget_cents": 20000
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{confirmed}");
    assert_eq!(confirmed["task"]["authorization"]["valid"], true);
    let revision = confirmed["task"]["revision"].as_i64().unwrap();
    let (status, refused) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{deep_id}/control/complete"),
        Some(&token),
        Some(json!({ "revision": revision })),
    )
    .await;
    // R3: 验收拦截 422（非 409 版本冲突）。
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert!(refused.to_string().contains("报告已交付"), "{refused}");

    let (status, achieved) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{deep_id}/control/acceptance-items"),
        Some(&token),
        Some(json!({
            "revision": revision,
            "acceptance_items": [
                { "id": "a1", "text": "登录页检查完成", "achieved": true, "evidenceNote": "事实已沉淀" },
                { "id": "a2", "text": "报告已交付", "achieved": true, "evidenceNote": "报告已生成" }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{achieved}");
    let revision = achieved["task"]["revision"].as_i64().unwrap();
    // BE-043: 完成还需每条验收的证据映射——插入 observed 事实并手动映射。
    sqlx::query(
        "INSERT INTO deep_assessment_facts(id, task_id, step_id, confidence, summary, body, evidence_json, assets_json, sources_json, created_at) VALUES ('fact-be043', ?, 'step-1', 'observed', '登录页检查完成', '报告已交付', '{}', '[]', '[]', '2026-01-01 00:00:00')",
    )
    .bind(&deep_id)
    .execute(app.state.db.pool())
    .await
    .unwrap();
    for criterion in [1, 2] {
        let (status, mapped) = call(
            &app,
            Method::PUT,
            &format!("/api/deep-assessments/{deep_id}/acceptance/{criterion}"),
            Some(&token),
            Some(json!({ "fact_ids": ["fact-be043"], "receipt_ids": [] })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{mapped}");
    }
    let (status, completed) = call(
        &app,
        Method::POST,
        &format!("/api/deep-assessments/{deep_id}/control/complete"),
        Some(&token),
        Some(json!({ "revision": revision })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{completed}");
    assert_eq!(completed["task"]["status"], "completed");
}

#[tokio::test]
async fn methodology_coverage_lineage_and_evidence_binding() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let pool = app.state.db.pool().clone();
    // 真实关联夹具：会话 + 项目 + 工具执行 + 漏洞 + 证据绑定。
    for sql in [
        "INSERT INTO projects(id, name, status, created_at, updated_at) VALUES ('p1', '示例项目', 'active', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO conversations(id, title, created_at, updated_at, project_id) VALUES ('c1', '示例会话', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'p1')",
        "INSERT INTO tool_executions(id, tool_name, arguments, status, start_time, conversation_id) VALUES ('exec1', 'sqlmap', '{\"url\":\"https://example.test/a\"}', 'completed', '2026-01-01T00:01:00Z', 'c1')",
        "INSERT INTO tool_executions(id, tool_name, arguments, status, start_time, conversation_id) VALUES ('exec2', 'http_request', '{\"url\":\"https://example.test/\"}', 'completed', '2026-01-01T00:02:00Z', 'c1')",
        "INSERT INTO vulnerabilities(id, conversation_id, title, severity, status, vulnerability_type, target, project_id, verification_status, evidence_level, request_evidence, created_at, updated_at) VALUES ('v1', 'c1', 'SQL注入示例', 'high', 'open', 'sql_injection', 'https://example.test/a', 'p1', 'pending', 'L2', 'GET /a HTTP/1.1', '2026-01-01T00:03:00Z', '2026-01-01T00:03:00Z')",
        "INSERT INTO operation_evidence(id, owner_id, project_id, conversation_id, execution_id, kind, source, method, url, status, sha256, created_at, payload) VALUES ('ev1', 'admin', 'p1', 'c1', 'exec1', 'http', 'http_request', 'GET', 'https://example.test/a', 200, 'sha1', '2026-01-01T00:04:00Z', '{}')",
        "INSERT INTO operation_evidence(id, owner_id, project_id, conversation_id, execution_id, kind, source, method, url, status, sha256, created_at, payload) VALUES ('ev2', 'admin', 'p1', 'c1', '', 'http', 'http_request', 'GET', 'https://example.test/b', 200, 'sha2', '2026-01-01T00:05:00Z', '{}')",
        "INSERT INTO operation_evidence_bindings(evidence_id, vulnerability_id, role, note) VALUES ('ev1', 'v1', 'proof', '证明')",
        "INSERT INTO attack_chain_nodes(id, conversation_id, node_type, node_name, metadata, risk_score, created_at) VALUES ('vuln:v1', 'c1', 'vulnerability', 'SQL注入示例', '{\"vulnerability_id\":\"v1\"}', 75, '2026-01-01T00:06:00Z')",
    ] {
        sqlx::query(sql).execute(&pool).await.expect("fixture insert");
    }

    // 覆盖：22 阶段，注入测过（工具+漏洞+绑定证据），其余未测不假装。
    let (status, coverage) = call(&app, Method::GET, "/api/methodology/coverage", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{coverage}");
    assert_eq!(coverage["total_stages"], 22);
    assert_eq!(coverage["stages"].as_array().map(Vec::len), Some(22));
    let injection = coverage["stages"].as_array().unwrap().iter()
        .find(|s| s["key"] == "injection").expect("injection stage");
    assert_eq!(injection["status"], "tested", "{injection}");
    assert_eq!(injection["tool_execution_count"], 1);
    assert_eq!(injection["vulnerability_count"], 1);
    assert_eq!(injection["bound_evidence_count"], 1);
    let ssrf = coverage["stages"].as_array().unwrap().iter()
        .find(|s| s["key"] == "ssrf").expect("ssrf stage");
    assert_eq!(ssrf["status"], "untested");

    // 已有证据的阶段不能标记不适用；无说明也不能标记。
    let (status, refused) = call(&app, Method::PUT, "/api/methodology/coverage/marks", Some(&token),
        Some(json!({ "stage_key": "injection", "not_applicable": true, "reason": "不适用" }))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let (status, refused) = call(&app, Method::PUT, "/api/methodology/coverage/marks", Some(&token),
        Some(json!({ "stage_key": "ssrf", "not_applicable": true, "reason": "  " }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (status, marked) = call(&app, Method::PUT, "/api/methodology/coverage/marks", Some(&token),
        Some(json!({ "stage_key": "ssrf", "not_applicable": true, "reason": "目标无服务端请求功能" }))).await;
    assert_eq!(status, StatusCode::OK, "{marked}");
    assert_eq!(marked["not_applicable"], 1);
    let ssrf = marked["stages"].as_array().unwrap().iter()
        .find(|s| s["key"] == "ssrf").expect("ssrf stage");
    assert_eq!(ssrf["status"], "not_applicable");
    assert_eq!(ssrf["not_applicable_reason"], "目标无服务端请求功能");
    assert!(!ssrf["marked_by"].as_str().unwrap_or_default().is_empty());
    // 取消标记恢复未测。
    let (status, unmarked) = call(&app, Method::PUT, "/api/methodology/coverage/marks", Some(&token),
        Some(json!({ "stage_key": "ssrf", "not_applicable": false }))).await;
    assert_eq!(status, StatusCode::OK, "{unmarked}");
    assert_eq!(unmarked["not_applicable"], 0);

    // 血缘：会话/项目/绑定证据/直连执行/攻击链节点真实关联，候选含 ev2。
    let (status, lineage) = call(&app, Method::GET, "/api/vulnerabilities/v1/lineage", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{lineage}");
    assert_eq!(lineage["conversation"]["id"], "c1");
    assert_eq!(lineage["project"]["id"], "p1");
    assert!(lineage["assessment_source"].is_null());
    assert_eq!(lineage["bound_evidence"].as_array().map(Vec::len), Some(1));
    assert_eq!(lineage["bound_evidence"][0]["id"], "ev1");
    assert_eq!(lineage["candidate_evidence"][0]["id"], "ev2");
    assert_eq!(lineage["tool_executions"][0]["id"], "exec1");
    assert_eq!(lineage["tool_executions"][0]["basis"], "evidence_execution");
    assert_eq!(lineage["attack_chain_nodes"][0]["id"], "vuln:v1");
    assert_eq!(lineage["evidence_binding"]["bound_count"], 1);
    assert!(lineage["evidence_binding"]["boundary"].as_str().unwrap_or_default().contains("未绑定"));

    // 新增绑定候选证据，再解除；重复解除 404 不假装成功。
    let (status, bound) = call(&app, Method::POST, "/api/evidence/ev2/bind", Some(&token),
        Some(json!({ "vulnerability_id": "v1", "role": "supporting", "note": "" }))).await;
    assert_eq!(status, StatusCode::OK, "{bound}");
    let (status, lineage) = call(&app, Method::GET, "/api/vulnerabilities/v1/lineage", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{lineage}");
    assert_eq!(lineage["evidence_binding"]["bound_count"], 2);
    let (status, unbound) = call(&app, Method::DELETE,
        "/api/evidence/ev2/bind?vulnerability_id=v1&role=supporting", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{unbound}");
    assert_eq!(unbound["removed"], 1);
    let (status, refused) = call(&app, Method::DELETE,
        "/api/evidence/ev2/bind?vulnerability_id=v1&role=supporting", Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{refused}");

    // 无关联漏洞：血缘各类别为空，不编造。
    sqlx::query("INSERT INTO vulnerabilities(id, title, severity, status, created_at, updated_at) VALUES ('v2', '孤立漏洞', 'low', 'open', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')")
        .execute(&pool).await.expect("orphan vuln");
    let (status, lineage) = call(&app, Method::GET, "/api/vulnerabilities/v2/lineage", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{lineage}");
    assert!(lineage["conversation"].is_null());
    assert_eq!(lineage["bound_evidence"].as_array().map(Vec::len), Some(0));
    assert_eq!(lineage["tool_executions"].as_array().map(Vec::len), Some(0));
    assert_eq!(lineage["evidence_binding"]["bound_count"], 0);
}

#[tokio::test]
async fn chat_uploads_delete_folder_empty_nonempty_and_recursive() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    // 空文件夹：直接删除（遗留 QA 空文件夹场景）
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/chat-uploads/mkdir",
        Some(&token),
        Some(json!({ "parent": "", "name": "QA-empty" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let (status, deleted) = call(
        &app,
        Method::DELETE,
        "/api/chat-uploads",
        Some(&token),
        Some(json!({ "path": "QA-empty" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    let (status, listed) = call(
        &app,
        Method::GET,
        "/api/chat-uploads?page=1&pageSize=all",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert!(
        !listed["folders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|folder| folder == "QA-empty"),
        "{listed}"
    );

    // 非空文件夹：无 recursive 必须 409 明示，且内容保留
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/chat-uploads/mkdir",
        Some(&token),
        Some(json!({ "parent": "", "name": "QA-full" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/chat-uploads/mkdir",
        Some(&token),
        Some(json!({ "parent": "QA-full", "name": "inner" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, refused) = call(
        &app,
        Method::DELETE,
        "/api/chat-uploads",
        Some(&token),
        Some(json!({ "path": "QA-full" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert!(
        refused.to_string().contains("文件夹非空"),
        "{refused}"
    );
    let (status, listed) = call(
        &app,
        Method::GET,
        "/api/chat-uploads?page=1&pageSize=all",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert!(
        listed["folders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|folder| folder == "QA-full/inner"),
        "{listed}"
    );

    // 显式 recursive：连同内容删除，owner 记录一并清理
    let (status, deleted) = call(
        &app,
        Method::DELETE,
        "/api/chat-uploads",
        Some(&token),
        Some(json!({ "path": "QA-full", "recursive": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    let owners: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM chat_upload_owners WHERE relative_path = 'QA-full' OR relative_path LIKE 'QA-full/%'",
    )
    .fetch_one(app.state.db.pool())
    .await
    .expect("count owners");
    assert_eq!(owners, 0);

    // 根目录不可删
    let (status, _) = call(
        &app,
        Method::DELETE,
        "/api/chat-uploads",
        Some(&token),
        Some(json!({ "path": "/", "recursive": true })),
    )
    .await;
    assert_ne!(status, StatusCode::OK);
}

#[tokio::test]
async fn project_permanent_delete_cascades_facts_and_orphans_cleaned() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, project) = call(
        &app,
        Method::POST,
        "/api/projects",
        Some(&token),
        Some(json!({ "name": "QA-orphan-project", "status": "active" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{project}");
    let project_id = project["id"].as_str().unwrap().to_owned();
    let (status, fact) = call(
        &app,
        Method::POST,
        &format!("/api/projects/{project_id}/facts"),
        Some(&token),
        Some(json!({
            "fact_key": "qa-20261222:fact",
            "category": "note",
            "summary": "QA 摘要",
            "body": "QA 正文",
            "confidence": "tentative"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fact}");
    // 事实边一条，验证级联
    sqlx::query(
        "INSERT INTO project_fact_edges (id, project_id, source_fact_key, target_fact_key, edge_type, confidence, created_at, updated_at)
         VALUES ('qa-edge', ?, 'qa-20261222:fact', 'qa:other', 'related', 'tentative', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(&project_id)
    .execute(app.state.db.pool())
    .await
    .expect("insert edge");

    let (status, summary) = call(
        &app,
        Method::GET,
        "/api/projects/dashboard-summary?fact_limit=6",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert!(
        summary["recent_facts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|fact| fact["fact_key"] == "qa-20261222:fact"),
        "{summary}"
    );

    let (status, deleted) = call(
        &app,
        Method::DELETE,
        &format!("/api/projects/{project_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");

    let facts: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM project_facts WHERE project_id = ?")
            .bind(&project_id)
            .fetch_one(app.state.db.pool())
            .await
            .expect("count facts");
    assert_eq!(facts, 0);
    let edges: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM project_fact_edges WHERE project_id = ?")
            .bind(&project_id)
            .fetch_one(app.state.db.pool())
            .await
            .expect("count edges");
    assert_eq!(edges, 0);
    let (status, summary) = call(
        &app,
        Method::GET,
        "/api/projects/dashboard-summary?fact_limit=6",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert!(
        !summary["recent_facts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|fact| fact["fact_key"] == "qa-20261222:fact"),
        "{summary}"
    );

    // 存量孤儿（模拟旧版本未级联）：查询不显示，启动清理回收
    let mut conn = app.state.db.pool().acquire().await.expect("conn");
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *conn)
        .await
        .expect("fk off");
    sqlx::query(
        "INSERT INTO project_facts (id, project_id, fact_key, category, summary, body, confidence, created_at, updated_at)
         VALUES ('qa-orphan-fact', 'gone-project', 'qa:orphan', 'note', '孤儿', '', 'tentative', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&mut *conn)
    .await
    .expect("insert orphan fact");
    sqlx::query(
        "INSERT INTO project_fact_edges (id, project_id, source_fact_key, target_fact_key, edge_type, confidence, created_at, updated_at)
         VALUES ('qa-orphan-edge', 'gone-project', 'qa:orphan', 'qa:other', 'related', 'tentative', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&mut *conn)
    .await
    .expect("insert orphan edge");
    drop(conn);
    let (status, summary) = call(
        &app,
        Method::GET,
        "/api/projects/dashboard-summary?fact_limit=6",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert!(
        !summary["recent_facts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|fact| fact["fact_key"] == "qa:orphan"),
        "{summary}"
    );
    let (cleaned_facts, cleaned_edges) = app
        .state
        .db
        .cleanup_orphan_project_facts()
        .await
        .expect("cleanup orphans");
    assert_eq!((cleaned_facts, cleaned_edges), (1, 1));
    // 幂等
    let again = app
        .state
        .db
        .cleanup_orphan_project_facts()
        .await
        .expect("cleanup again");
    assert_eq!(again, (0, 0));
}

#[tokio::test]
async fn business_logic_modeling_cases_checklist_and_convert_task() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let pool = app.state.db.pool().clone();
    for sql in [
        "INSERT INTO projects(id, name, status, created_at, updated_at) VALUES ('p1', '示例项目', 'active', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO conversations(id, title, created_at, updated_at, project_id) VALUES ('c1', '示例会话', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'p1')",
        "INSERT INTO assets(id, dedup_key, project_id, host, domain, port, protocol, title, business_system, first_seen_at, last_seen_at, created_at, updated_at) VALUES ('a1', 'example.test:443', 'p1', 'example.test', 'example.test', 443, 'https', '商城', '订单系统', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO asset_endpoints(id, asset_id, method, path, title, first_seen_at, last_seen_at) VALUES ('e1', 'a1', 'POST', '/api/orders/{id}/pay', '支付', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO project_facts(id, project_id, fact_key, category, summary, body, confidence, created_at, updated_at) VALUES ('f1', 'p1', 'business:order', 'business', '下单链路', '先 POST /api/orders 再 POST /api/orders/{id}/pay', 'confirmed', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO tool_executions(id, tool_name, arguments, status, start_time, conversation_id) VALUES ('exec1', 'http_request', '{\"url\":\"https://example.test/api/orders/9\"}', 'completed', '2026-01-01T00:01:00Z', 'c1')",
    ] {
        sqlx::query(sql).execute(&pool).await.expect("fixture insert");
    }

    // 总览：候选来自资产端点/事实/工具，未建模不计覆盖（18 条全未测）。
    let (status, overview) = call(&app, Method::GET,
        "/api/projects/p1/business-logic", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{overview}");
    assert_eq!(overview["coverage"]["total_items"], 18);
    assert_eq!(overview["coverage"]["covered_items"], 0);
    assert_eq!(overview["coverage"]["untested_items"], 18);
    assert_eq!(overview["derived"]["asset_endpoints"][0]["path"], "/api/orders/{id}/pay");
    assert!(overview["derived"]["fact_paths"].as_array().unwrap()
        .iter().any(|p| p["path"] == "/api/orders"), "{overview}");
    assert!(overview["derived"]["tool_paths"].as_array().unwrap()
        .iter().any(|p| p["path"] == "/api/orders/9"), "{overview}");
    assert_eq!(overview["scenarios"].as_array().map(Vec::len), Some(6));

    // 建模：链路 + 接口/角色/状态节点 + 权限与流转边；非法节点/边拒绝。
    let (status, created) = call(&app, Method::POST,
        "/api/projects/p1/business-logic/flows", Some(&token),
        Some(json!({ "name": "下单支付", "description": "下单到支付完成" }))).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let flow_id = created["id"].as_str().unwrap().to_owned();
    let mut node_ids = Vec::new();
    for body in [
        json!({ "kind": "endpoint", "name": "支付", "method": "POST",
                "path": "/api/orders/{id}/pay", "source": "asset", "source_ref": "e1" }),
        json!({ "kind": "role", "name": "普通用户", "role_name": "普通用户" }),
        json!({ "kind": "state", "name": "待支付", "state_name": "待支付" }),
        json!({ "kind": "state", "name": "已支付", "state_name": "已支付" }),
    ] {
        let (status, node) = call(&app, Method::POST,
            &format!("/api/projects/p1/business-logic/flows/{flow_id}/nodes"),
            Some(&token), Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{node}");
        node_ids.push(node["id"].as_str().unwrap().to_owned());
    }
    let (status, refused) = call(&app, Method::POST,
        &format!("/api/projects/p1/business-logic/flows/{flow_id}/nodes"),
        Some(&token), Some(json!({ "kind": "endpoint", "name": "无路径" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    for body in [
        json!({ "source_node_id": node_ids[1], "target_node_id": node_ids[0],
                "relation": "allows", "condition_text": "订单归属本人" }),
        json!({ "source_node_id": node_ids[2], "target_node_id": node_ids[3],
                "relation": "transitions", "condition_text": "支付成功回调" }),
    ] {
        let (status, edge) = call(&app, Method::POST,
            &format!("/api/projects/p1/business-logic/flows/{flow_id}/edges"),
            Some(&token), Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{edge}");
    }
    let (status, refused) = call(&app, Method::POST,
        &format!("/api/projects/p1/business-logic/flows/{flow_id}/edges"),
        Some(&token),
        Some(json!({ "source_node_id": node_ids[0], "target_node_id": node_ids[0],
                     "relation": "depends" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");

    // 按场景生成：六场景 12 条，重复生成幂等跳过。
    let (status, generated) = call(&app, Method::POST,
        "/api/projects/p1/business-logic/cases/generate", Some(&token),
        Some(json!({ "flow_id": flow_id, "scenarios": [],
                     "role_context": "普通用户A" }))).await;
    assert_eq!(status, StatusCode::OK, "{generated}");
    assert_eq!(generated["created"], 12, "{generated}");
    assert_eq!(generated["overview"]["coverage"]["case_count"], 12);
    assert_eq!(generated["overview"]["coverage"]["pending_cases"], 12);
    let (status, again) = call(&app, Method::POST,
        "/api/projects/p1/business-logic/cases/generate", Some(&token),
        Some(json!({ "flow_id": flow_id, "scenarios": [] }))).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["created"], 0);
    assert_eq!(again["skipped"], 12);

    // 结论无实际结果拒绝；回填后确认计数更新。
    let case_id = generated["overview"]["cases"][0]["id"].as_str().unwrap().to_owned();
    let mut case_body = generated["overview"]["cases"][0].clone();
    case_body["conclusion"] = json!("confirmed");
    let (status, refused) = call(&app, Method::PUT,
        &format!("/api/projects/p1/business-logic/cases/{case_id}"),
        Some(&token), Some(case_body.clone())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    case_body["actual"] = json!("替换他人订单 ID 返回 200 与他人订单详情");
    let (status, updated) = call(&app, Method::PUT,
        &format!("/api/projects/p1/business-logic/cases/{case_id}"),
        Some(&token), Some(case_body)).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["coverage"]["confirmed_cases"], 1);

    // 清单标记：不适用/发现问题须说明；覆盖如实计数。
    let (status, refused) = call(&app, Method::PUT,
        "/api/projects/p1/business-logic/checklist", Some(&token),
        Some(json!({ "scenario": "tenant_isolation", "item_key": "cross_tenant_read",
                     "status": "not_applicable", "note": "" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (status, marked) = call(&app, Method::PUT,
        "/api/projects/p1/business-logic/checklist", Some(&token),
        Some(json!({ "scenario": "privilege_escalation", "item_key": "idor_object",
                     "status": "issue_found", "note": "见已确认用例" }))).await;
    assert_eq!(status, StatusCode::OK, "{marked}");
    assert_eq!(marked["coverage"]["covered_items"], 1);
    assert_eq!(marked["coverage"]["issue_found_items"], 1);
    let (status, marked) = call(&app, Method::PUT,
        "/api/projects/p1/business-logic/checklist", Some(&token),
        Some(json!({ "scenario": "tenant_isolation", "item_key": "cross_tenant_read",
                     "status": "not_applicable", "note": "单租户部署" }))).await;
    assert_eq!(status, StatusCode::OK, "{marked}");
    assert_eq!(marked["coverage"]["applicable_items"], 17);
    assert_eq!(marked["coverage"]["untested_items"], 16);

    // 转任务：pending 未确认授权队列（不能直接启动），重复转 409。
    let (status, converted) = call(&app, Method::POST,
        &format!("/api/projects/p1/business-logic/cases/{case_id}/convert-task"),
        Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{converted}");
    let queue_id = converted["queue_id"].as_str().unwrap().to_owned();
    let (status, queue) = call(&app, Method::GET,
        &format!("/api/batch-tasks/{queue_id}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{queue}");
    let queue_text = queue.to_string();
    assert!(queue_text.contains("业务逻辑假设验证"), "{queue}");
    let (status, refused) = call(&app, Method::POST,
        &format!("/api/batch-tasks/{queue_id}/start"), Some(&token), None).await;
    assert_ne!(status, StatusCode::OK, "未确认授权不得启动: {refused}");
    let (status, refused) = call(&app, Method::POST,
        &format!("/api/projects/p1/business-logic/cases/{case_id}/convert-task"),
        Some(&token), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");

    // 删队列：用例回退待执行并清关联，可重新转任务（不指向已删队列）。
    let (status, deleted) = call(&app, Method::DELETE,
        &format!("/api/batch-tasks/{queue_id}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    let (status, _) = call(&app, Method::GET,
        &format!("/api/batch-tasks/{queue_id}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, overview) = call(&app, Method::GET,
        "/api/projects/p1/business-logic", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{overview}");
    let case = overview["cases"].as_array().unwrap().iter()
        .find(|c| c["id"] == case_id.as_str()).unwrap();
    assert_eq!(case["status"], "ready", "删队列后用例应回退: {case}");
    assert_eq!(case["converted_ref"], "", "删队列后应清关联: {case}");
    let (status, reconverted) = call(&app, Method::POST,
        &format!("/api/projects/p1/business-logic/cases/{case_id}/convert-task"),
        Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "回退后应可重新转任务: {reconverted}");
    let queue_id2 = reconverted["queue_id"].as_str().unwrap().to_owned();
    assert_ne!(queue_id2, queue_id);

    // 存量孤儿（队列已被旧版本直接删掉）：读总览自愈回退，不再卡已转任务。
    sqlx::query("DELETE FROM batch_task_queues WHERE id = ?")
        .bind(&queue_id2).execute(&pool).await.expect("orphan fixture");
    let (status, overview) = call(&app, Method::GET,
        "/api/projects/p1/business-logic", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{overview}");
    let case = overview["cases"].as_array().unwrap().iter()
        .find(|c| c["id"] == case_id.as_str()).unwrap();
    assert_eq!(case["status"], "ready", "孤儿用例应自愈回退: {case}");
    assert_eq!(case["converted_ref"], "", "孤儿用例应清关联: {case}");

    // 不存在项目 404，不泄露。
    let (status, _) = call(&app, Method::GET,
        "/api/projects/nope/business-logic", Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn evidence_graph_capabilities_calibration_review_and_lineage() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let pool = app.state.db.pool().clone();
    for sql in [
        "INSERT INTO projects(id, name, status, created_at, updated_at) VALUES ('p1', '证据图项目', 'active', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO conversations(id, title, created_at, updated_at, project_id) VALUES ('c1', '复核会话', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'p1')",
        "INSERT INTO deep_assessments(id, owner_user_id, project_id, name, status, payload, updated_at) VALUES ('da1', 'u-admin', 'p1', '深度测评一', 'completed', '{\"steps\":[{\"id\":\"step1\",\"title\":\"验证管理接口越权\",\"status\":\"completed\"}]}', '2026-01-01T00:00:00Z')",
        "INSERT INTO batch_task_queues(id, title, status, project_id, created_at) VALUES ('q1', '越权验证任务', 'pending', 'p1', '2026-01-01T00:00:00Z')",
        "INSERT INTO tool_executions(id, tool_name, arguments, status, start_time, conversation_id) VALUES ('exec1', 'http_request', '{}', 'completed', '2026-01-01T00:01:00Z', 'c1')",
    ] {
        sqlx::query(sql).execute(&pool).await.expect("fixture insert");
    }

    // 经事实接口写入：版本快照 + 矛盾自动生成校准待办。
    let mut fact_ids = std::collections::HashMap::new();
    for body in [
        json!({ "fact_key": "auth/admin-allowed", "category": "auth",
                "summary": "普通用户可访问管理接口，返回 200", "body": "GET /api/admin 200",
                "confidence": "confirmed", "confirmation_note": "实测确认" }),
        json!({ "fact_key": "auth/admin-denied", "category": "auth",
                "summary": "普通用户无权限访问管理接口，返回 403", "body": "GET /api/admin 403",
                "confidence": "tentative" }),
        json!({ "fact_key": "auth/baseline-user", "category": "auth",
                "summary": "基线：普通用户访问自身订单正常", "body": "GET /api/orders/mine 200",
                "confidence": "confirmed", "confirmation_note": "基线实测" }),
        json!({ "fact_key": "auth/negative-guest", "category": "auth",
                "summary": "负对照：未登录访问管理接口被拒绝", "body": "GET /api/admin 401",
                "confidence": "confirmed", "confirmation_note": "负对照实测" }),
    ] {
        let (status, fact) = call(&app, Method::POST,
            "/api/projects/p1/facts", Some(&token), Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{fact}");
        fact_ids.insert(
            fact["fact_key"].as_str().unwrap().to_owned(),
            fact["id"].as_str().unwrap().to_owned(),
        );
    }
    let (status, overview) = call(&app, Method::GET,
        "/api/projects/p1/evidence-graph", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{overview}");
    assert_eq!(overview["counts"]["fact_count"], 4, "{overview}");
    assert_eq!(overview["counts"]["open_calibrations"], 1,
        "矛盾事实应自动生成 1 条校准待办: {overview}");
    assert!(overview["calibrations"][0]["reason"].as_str().unwrap()
        .contains("极性相反"), "{overview}");
    // 手动扫描幂等，不重复生成。
    let (status, scanned) = call(&app, Method::POST,
        "/api/projects/p1/evidence-graph/calibrations/scan", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{scanned}");
    assert_eq!(scanned["new_calibrations"], 0);
    assert_eq!(scanned["counts"]["calibration_count"], 1);

    // 修订事实：原因/影响范围必填，版本递增且历史可查。
    let allowed_id = fact_ids["auth/admin-allowed"].clone();
    let (status, refused) = call(&app, Method::POST,
        &format!("/api/projects/p1/evidence-graph/facts/{allowed_id}/revise"),
        Some(&token),
        Some(json!({ "summary": "改摘要", "body": "x", "confidence": "confirmed" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (status, revised) = call(&app, Method::POST,
        &format!("/api/projects/p1/evidence-graph/facts/{allowed_id}/revise"),
        Some(&token),
        Some(json!({
            "category": "auth",
            "summary": "普通用户可访问管理接口（已复核，返回 200）",
            "body": "GET /api/admin 200，响应含用户列表",
            "confidence": "confirmed",
            "change_reason": "独立复核后补充响应细节",
            "impact_scope": "影响管理接口越权结论与能力登记"
        }))).await;
    assert_eq!(status, StatusCode::OK, "{revised}");
    let (status, versions) = call(&app, Method::GET,
        &format!("/api/projects/p1/evidence-graph/facts/{allowed_id}/versions"),
        Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{versions}");
    let versions = versions["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2, "{versions:?}");
    assert_eq!(versions[0]["version"], 2);
    assert_eq!(versions[0]["change_reason"], "独立复核后补充响应细节");
    assert!(versions[0]["impact_scope"].as_str().unwrap().contains("越权结论"));

    // 能力登记：无证据引用拒绝；带事实+执行引用成功，版本 1。
    let (status, refused) = call(&app, Method::POST,
        "/api/projects/p1/evidence-graph/capabilities", Some(&token),
        Some(json!({ "kind": "role", "name": "普通用户会话", "evidence_refs": [] }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (status, refused) = call(&app, Method::POST,
        "/api/projects/p1/evidence-graph/capabilities", Some(&token),
        Some(json!({ "kind": "role", "name": "普通用户会话",
                     "evidence_refs": [{ "kind": "fact", "id": "nope" }] }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (status, created) = call(&app, Method::POST,
        "/api/projects/p1/evidence-graph/capabilities", Some(&token),
        Some(json!({
            "kind": "role", "name": "普通用户会话",
            "description": "已验证普通用户登录态，可调用管理接口",
            "fact_id": allowed_id,
            "precondition": "会话未过期",
            "evidence_refs": [
                { "kind": "fact", "id": allowed_id },
                { "kind": "execution", "id": "exec1" }
            ]
        }))).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let capability_id = created["capability_id"].as_str().unwrap().to_owned();
    assert_eq!(created["capabilities"][0]["version"], 1);
    assert_eq!(created["capabilities"][0]["evidence_refs"].as_array().map(Vec::len), Some(2));
    // 重复登记 409；编辑须原因且版本递增。
    let (status, refused) = call(&app, Method::POST,
        "/api/projects/p1/evidence-graph/capabilities", Some(&token),
        Some(json!({ "kind": "role", "name": "普通用户会话",
                     "evidence_refs": [{ "kind": "fact", "id": allowed_id }] }))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let (status, updated) = call(&app, Method::PUT,
        &format!("/api/projects/p1/evidence-graph/capabilities/{capability_id}"),
        Some(&token),
        Some(json!({
            "kind": "role", "name": "普通用户会话",
            "description": "已验证普通用户登录态（复核后）", "status": "verified",
            "fact_id": allowed_id, "precondition": "会话未过期",
            "evidence_refs": [{ "kind": "fact", "id": allowed_id }],
            "change_reason": "复核后更新描述"
        }))).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["capabilities"][0]["version"], 2);

    // 能力引用：任务与深度测评显式引用前提，记录引用时版本；重复 409。
    for (kind, ref_id) in [("task_queue", "q1"), ("deep_assessment", "da1")] {
        let (status, referenced) = call(&app, Method::POST,
            &format!("/api/projects/p1/evidence-graph/capabilities/{capability_id}/references"),
            Some(&token),
            Some(json!({ "ref_kind": kind, "ref_id": ref_id, "note": "前提：普通用户会话" }))).await;
        assert_eq!(status, StatusCode::OK, "{referenced}");
    }
    let (status, overview) = call(&app, Method::GET,
        "/api/projects/p1/evidence-graph", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{overview}");
    assert_eq!(overview["counts"]["reference_count"], 2);
    assert!(overview["capability_references"].as_array().unwrap().iter()
        .all(|r| r["capability_version"] == 2), "{overview}");
    let (status, refused) = call(&app, Method::POST,
        &format!("/api/projects/p1/evidence-graph/capabilities/{capability_id}/references"),
        Some(&token),
        Some(json!({ "ref_kind": "task_queue", "ref_id": "q1" }))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let (status, refused) = call(&app, Method::POST,
        &format!("/api/projects/p1/evidence-graph/capabilities/{capability_id}/references"),
        Some(&token),
        Some(json!({ "ref_kind": "deep_assessment", "ref_id": "nope" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");

    // 漏洞 + 关联自证事实；独立复核负向校验。
    sqlx::query(
        "INSERT INTO vulnerabilities(id, conversation_id, project_id, title, severity, status, vulnerability_type, target, evidence, poc_script, created_at, updated_at) \
         VALUES ('v1', 'c1', 'p1', '管理接口越权', 'high', 'open', 'access_control', 'https://example.test/api/admin', '普通用户返回用户列表', 'curl -H Authorization:Bearer-user /api/admin', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    ).execute(&pool).await.expect("vuln insert");
    sqlx::query(
        "INSERT INTO vulnerability_assessment_sources(vulnerability_id, assessment_id, assessment_name, step_id, step_title, conversation_id) \
         VALUES ('v1', 'da1', '深度测评一', 'step1', '验证管理接口越权', 'c1')",
    ).execute(&pool).await.expect("source insert");
    let (status, self_fact) = call(&app, Method::POST,
        "/api/projects/p1/facts", Some(&token),
        Some(json!({ "fact_key": "finding/admin-idor", "category": "finding",
                     "summary": "管理接口越权发现", "body": "原始发现记录",
                     "confidence": "tentative", "related_vulnerability_id": "v1" }))).await;
    assert_eq!(status, StatusCode::OK, "{self_fact}");
    let self_fact_id = self_fact["id"].as_str().unwrap().to_owned();
    let baseline_id = fact_ids["auth/baseline-user"].clone();
    let negative_id = fact_ids["auth/negative-guest"].clone();
    // 缺负对照拒绝
    let (status, refused) = call(&app, Method::POST,
        "/api/projects/p1/evidence-graph/reviews", Some(&token),
        Some(json!({ "vulnerability_id": "v1", "verdict": "verified",
                     "baseline_fact_id": baseline_id, "note": "复现" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    // 基线=负对照拒绝
    let (status, refused) = call(&app, Method::POST,
        "/api/projects/p1/evidence-graph/reviews", Some(&token),
        Some(json!({ "vulnerability_id": "v1", "verdict": "verified",
                     "baseline_fact_id": baseline_id,
                     "negative_control_fact_id": baseline_id, "note": "复现" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    // 原始发现自证拒绝（关联事实作基线 / 漏洞 id 作引用）
    for baseline in [&self_fact_id, &"v1".to_owned()] {
        let (status, refused) = call(&app, Method::POST,
            "/api/projects/p1/evidence-graph/reviews", Some(&token),
            Some(json!({ "vulnerability_id": "v1", "verdict": "verified",
                         "baseline_fact_id": baseline,
                         "negative_control_fact_id": negative_id, "note": "复现" }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert!(refused.to_string().contains("自证"), "{refused}");
    }
    // 正常复核已验证 → confirmed + L4
    let (status, reviewed) = call(&app, Method::POST,
        "/api/projects/p1/evidence-graph/reviews", Some(&token),
        Some(json!({ "vulnerability_id": "v1", "verdict": "verified",
                     "baseline_fact_id": baseline_id,
                     "negative_control_fact_id": negative_id,
                     "method": "普通用户会话重放管理接口，未登录作负对照",
                     "note": "普通用户返回 200 用户列表，未登录 401，基线自身订单正常" }))).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert_eq!(reviewed["verification_status"], "confirmed");
    assert_eq!(reviewed["evidence_level"], "L4");
    assert_eq!(reviewed["counts"]["review_count"], 1);
    // 未复现 → excluded（经 manual_review 中转）
    let (status, reviewed) = call(&app, Method::POST,
        "/api/projects/p1/evidence-graph/reviews", Some(&token),
        Some(json!({ "vulnerability_id": "v1", "verdict": "not_reproduced",
                     "baseline_fact_id": baseline_id,
                     "negative_control_fact_id": negative_id,
                     "note": "修复后普通用户返回 403，未复现" }))).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert_eq!(reviewed["verification_status"], "excluded");
    // 待补证 → manual_review
    let (status, reviewed) = call(&app, Method::POST,
        "/api/projects/p1/evidence-graph/reviews", Some(&token),
        Some(json!({ "vulnerability_id": "v1", "verdict": "needs_evidence",
                     "baseline_fact_id": baseline_id,
                     "negative_control_fact_id": negative_id,
                     "note": "环境变更，待补新基线证据" }))).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert_eq!(reviewed["verification_status"], "manual_review");
    assert_eq!(reviewed["counts"]["review_count"], 3);

    // 校准关闭须结论。
    let calibration_id = overview["calibrations"][0]["id"].as_str().unwrap().to_owned();
    let (status, refused) = call(&app, Method::PUT,
        &format!("/api/projects/p1/evidence-graph/calibrations/{calibration_id}"),
        Some(&token), Some(json!({ "status": "resolved", "resolution": "" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (status, resolved) = call(&app, Method::PUT,
        &format!("/api/projects/p1/evidence-graph/calibrations/{calibration_id}"),
        Some(&token),
        Some(json!({ "status": "resolved",
                     "resolution": "以独立复核为准：普通用户可访问成立，403 为未登录负对照" }))).await;
    assert_eq!(status, StatusCode::OK, "{resolved}");
    assert_eq!(resolved["counts"]["open_calibrations"], 0);

    // 全链血缘：意图/能力/复核/报告环节，查不到明示 found=false。
    sqlx::query(
        "INSERT INTO vulnerability_cases(id, project_id, assessment_id, title, reason, report_markdown, report_version, updated_at, created_at) \
         VALUES ('case-report-1', 'p1', 'da1', '越权报告', '归并', '# 报告', 1, '2026-01-02T00:00:00Z', '2026-01-02T00:00:00Z')",
    ).execute(&pool).await.expect("report insert");
    let (status, lineage) = call(&app, Method::GET,
        "/api/vulnerabilities/v1/lineage", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{lineage}");
    assert_eq!(lineage["intents"][0]["title"], "验证管理接口越权", "{lineage}");
    assert_eq!(lineage["intents"][0]["basis"], "assessment_source_step");
    assert!(lineage["capabilities"].as_array().unwrap().iter()
        .any(|c| c["name"] == "普通用户会话"
            && c["basis"] == "referenced_by_assessment"), "{lineage}");
    assert_eq!(lineage["independent_reviews"].as_array().map(Vec::len), Some(3));
    assert_eq!(lineage["reports"][0]["has_report_markdown"], true);
    let chain = lineage["chain"].as_array().unwrap();
    assert_eq!(chain.len(), 6);
    assert!(chain.iter().all(|s| s["found"] == true || s["key"] == "intent_case"),
        "{chain:?}");
    // 不存在项目 404，不泄露。
    let (status, _) = call(&app, Method::GET,
        "/api/projects/nope/evidence-graph", Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn engagement_lab_review_poc_routes_marker_and_cost_budget() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let pool = app.state.db.pool().clone();
    for sql in [
        "INSERT INTO projects(id, name, scope_json, status, created_at, updated_at) VALUES ('p1', '评审项目', '{\"targets\":[\"127.0.0.1\"]}', 'active', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO conversations(id, title, created_at, updated_at, project_id) VALUES ('c1', '评审会话', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'p1')",
        "INSERT INTO messages(id, conversation_id, role, content, created_at, updated_at) VALUES ('m1', 'c1', 'assistant', 'x', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO process_details(id, message_id, conversation_id, event_type, message, data, created_at) VALUES ('pd1', 'm1', 'c1', 'usage', '', '{}', '2026-01-01T00:00:00Z')",
        "INSERT INTO process_details(id, message_id, conversation_id, event_type, message, data, created_at) VALUES ('pd2', 'm1', 'c1', 'usage', '', '{}', '2026-01-01T00:00:00Z')",
        "INSERT INTO model_token_usage(id, process_detail_id, message_id, conversation_id, project_id, model, model_calls, prompt_tokens, completion_tokens, total_tokens, created_at, updated_at) VALUES ('u1', 'pd1', 'm1', 'c1', 'p1', 'model-a', 2, 1000000, 500000, 1500000, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO model_token_usage(id, process_detail_id, message_id, conversation_id, project_id, model, model_calls, prompt_tokens, completion_tokens, total_tokens, created_at, updated_at) VALUES ('u2', 'pd2', 'm1', 'c1', 'p1', 'model-unpriced', 1, 1000, 1000, 2000, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO assets(id, dedup_key, project_id, host, domain, protocol, first_seen_at, last_seen_at, created_at, updated_at) VALUES ('a1', 'a1', 'p1', '127.0.0.1', '', 'http', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO asset_endpoints(id, asset_id, method, path, title, first_seen_at, last_seen_at) VALUES ('e1', 'a1', 'GET', '/api/orders', '订单', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO tool_executions(id, tool_name, arguments, status, start_time, conversation_id) VALUES ('exec1', 'http_request', '{\"url\":\"http://127.0.0.1/api/profile\"}', 'completed', '2026-01-01T00:01:00Z', 'c1')",
        "INSERT INTO vulnerabilities(id, title, severity, status, project_id, created_at, updated_at) VALUES ('v1', '订单越权', 'high', 'open', 'p1', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO batch_task_queues(id, title, status, project_id, cost_budget_cents, cost_currency, created_at) VALUES ('q1', '队列预算', 'pending', 'p1', 5000, 'CNY', '2026-01-01T00:00:00Z')",
    ] {
        sqlx::query(sql).execute(&pool).await.expect("fixture insert");
    }

    // 总览：路由候选三来源、花费未定价如实标注、既有队列预算并列。
    let (status, overview) = call(&app, Method::GET,
        "/api/projects/p1/engagement-lab", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{overview}");
    assert_eq!(overview["route_candidates"]["asset_endpoints"][0]["path"], "/api/orders");
    assert!(overview["route_candidates"]["tool_paths"].as_array().unwrap()
        .iter().any(|p| p["path"] == "/api/profile"), "{overview}");
    assert_eq!(overview["cost"]["unpriced_models"].as_array().map(Vec::len), Some(2));
    assert_eq!(overview["cost"]["existing_budgets"]["queues"][0]["cost_budget_cents"], 5000);

    // 候选 + 正方人工 + 反方待运行：裁决被拒（待运行不冒充）。
    let (status, created) = call(&app, Method::POST,
        "/api/projects/p1/engagement-lab/candidates", Some(&token),
        Some(json!({ "title": "订单接口未校验归属", "location": "src/orders.rs:42",
                     "category": "idor", "source_kind": "manual" }))).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let candidate_id = created["candidate_id"].as_str().unwrap().to_owned();
    let (status, reviewed) = call(&app, Method::POST,
        &format!("/api/projects/p1/engagement-lab/candidates/{candidate_id}/reviews"),
        Some(&token),
        Some(json!({ "perspective": "advocate", "author_kind": "human",
                     "stance": "supports", "argument": "查询未带 owner 条件" }))).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    // 不存在的智能体引用被拒（接入现有体系核验）。
    let (status, refused) = call(&app, Method::POST,
        &format!("/api/projects/p1/engagement-lab/candidates/{candidate_id}/reviews"),
        Some(&token),
        Some(json!({ "perspective": "skeptic", "author_kind": "agent",
                     "author_ref": "no-such-agent", "run_status": "pending_run" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (status, refused) = call(&app, Method::POST,
        &format!("/api/projects/p1/engagement-lab/candidates/{candidate_id}/verdict"),
        Some(&token),
        Some(json!({ "decision": "confirmed", "rationale": "正方成立" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    // 反方人工补齐后裁决通过。
    let (status, _) = call(&app, Method::POST,
        &format!("/api/projects/p1/engagement-lab/candidates/{candidate_id}/reviews"),
        Some(&token),
        Some(json!({ "perspective": "skeptic", "author_kind": "human",
                     "stance": "refutes", "argument": "上游网关可能已校验，需看部署" }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, decided) = call(&app, Method::POST,
        &format!("/api/projects/p1/engagement-lab/candidates/{candidate_id}/verdict"),
        Some(&token),
        Some(json!({ "decision": "needs_more", "rationale": "需确认网关校验是否覆盖该路由" }))).await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["counts"]["decided_count"], 1);

    // PoC 对照：判定须两组结果+说明；修复判定只适用于修复前后。
    let (status, refused) = call(&app, Method::POST,
        "/api/projects/p1/engagement-lab/poc-comparisons", Some(&token),
        Some(json!({ "title": "订单越权对照", "mode": "with_without",
                     "verdict": "fixed", "control_result": "a",
                     "experiment_result": "b", "verdict_note": "c" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (status, poc) = call(&app, Method::POST,
        "/api/projects/p1/engagement-lab/poc-comparisons", Some(&token),
        Some(json!({ "title": "订单越权修复对照", "mode": "before_after",
                     "vulnerability_id": "v1",
                     "control_result": "修复前：他人订单 200",
                     "experiment_result": "修复后：他人订单 403",
                     "verdict": "fixed",
                     "verdict_note": "同请求修复后被拒，修复成立" }))).await;
    assert_eq!(status, StatusCode::OK, "{poc}");
    assert_eq!(poc["poc_comparisons"][0]["control_label"], "修复前");

    // 路由导入（未测不冒充）+ 已测标记 + 关联发现同步 finding。
    let (status, imported) = call(&app, Method::POST,
        "/api/projects/p1/engagement-lab/routes/import", Some(&token),
        Some(json!({ "routes": [
            { "method": "GET", "path": "/api/orders", "source": "asset",
              "source_ref": "e1", "asset_id": "a1", "title": "订单" },
            { "method": "GET", "path": "/api/profile", "source": "tool",
              "source_ref": "exec1" },
            { "method": "GET", "path": "/api/orders", "source": "asset" }
        ] }))).await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    assert_eq!(imported["imported"], 2);
    assert_eq!(imported["skipped"], 1);
    assert_eq!(imported["counts"]["route_tested_count"], 0);
    let route_id = imported["routes"].as_array().unwrap().iter()
        .find(|r| r["path"] == "/api/orders").unwrap()["id"]
        .as_str().unwrap().to_owned();
    let (status, linked) = call(&app, Method::POST,
        &format!("/api/projects/p1/engagement-lab/routes/{route_id}/findings"),
        Some(&token),
        Some(json!({ "vulnerability_id": "v1", "note": "越权发现" }))).await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    let route = linked["routes"].as_array().unwrap().iter()
        .find(|r| r["id"] == route_id).unwrap();
    assert_eq!(route["tested_status"], "finding");
    assert_eq!(route["findings"][0]["vulnerability_title"], "订单越权");

    // 标记：疑似密钥值被拒；合法标记启用。
    let (status, refused) = call(&app, Method::PUT,
        "/api/projects/p1/engagement-lab/marker", Some(&token),
        Some(json!({ "enabled": true, "marker_value": "my-secret-token" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (status, marked) = call(&app, Method::PUT,
        "/api/projects/p1/engagement-lab/marker", Some(&token),
        Some(json!({ "enabled": true, "marker_value": "csai-engagement-p1-test" }))).await;
    assert_eq!(status, StatusCode::OK, "{marked}");
    assert_eq!(marked["marker"]["enabled"], true);

    // 工具层注入 + 范围拦截：本地监听捕获出站头，范围外拒绝发送。
    {
        let mut document = app.state.config_document.write().unwrap();
        let operations = serde_yaml::to_value(json!({
            "http_enabled": true, "fetch_enabled": true, "allow_private_http": true
        })).unwrap();
        document["operations"] = operations;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let capture = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = vec![0_u8; 8192];
        let read = socket.read(&mut buffer).await.unwrap();
        let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
        socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
            .await.unwrap();
        request
    });
    let (status, sent) = call(&app, Method::POST, "/api/evidence/request",
        Some(&token),
        Some(json!({ "url": format!("http://127.0.0.1:{port}/api/orders"),
                     "method": "GET", "project_id": "p1",
                     "headers": { "X-CyberStrike-Engagement": "forged-value" } }))).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(sent["engagement_marker_applied"], true);
    let captured = capture.await.unwrap().to_ascii_lowercase();
    assert!(captured.contains("x-cyberstrike-engagement: csai-engagement-p1-test"),
        "{captured}");
    assert!(!captured.contains("forged-value"), "{captured}");
    let (status, blocked) = call(&app, Method::POST, "/api/evidence/request",
        Some(&token),
        Some(json!({ "url": "https://outside.example.org/api/orders",
                     "method": "GET", "project_id": "p1" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{blocked}");

    // 花费：定价后估算 600 分，未定价模型仍标注；预算 block 熔断。
    let (status, priced) = call(&app, Method::PUT,
        "/api/projects/p1/engagement-lab/model-prices", Some(&token),
        Some(json!({ "model": "model-a", "currency": "CNY",
                     "input_cents_per_million": 200,
                     "output_cents_per_million": 800,
                     "note": "测试价格表" }))).await;
    assert_eq!(status, StatusCode::OK, "{priced}");
    assert_eq!(priced["cost"]["estimated_cents"], 600.0);
    assert_eq!(priced["cost"]["unpriced_models"][0], "model-unpriced");
    let (status, budgeted) = call(&app, Method::PUT,
        "/api/projects/p1/engagement-lab/budget", Some(&token),
        Some(json!({ "budget_cents": 500, "currency": "CNY",
                     "warn_percent": 80, "enforcement": "block" }))).await;
    assert_eq!(status, StatusCode::OK, "{budgeted}");
    assert_eq!(budgeted["cost"]["status"], "over");
    assert!(csai_server::engagement_lab::ensure_project_cost_budget(&pool, "p1")
        .await.is_err());
    let (status, warned) = call(&app, Method::PUT,
        "/api/projects/p1/engagement-lab/budget", Some(&token),
        Some(json!({ "budget_cents": 500, "currency": "CNY",
                     "warn_percent": 80, "enforcement": "warn" }))).await;
    assert_eq!(status, StatusCode::OK, "{warned}");
    assert!(csai_server::engagement_lab::ensure_project_cost_budget(&pool, "p1")
        .await.is_ok());

    // 不存在项目 404，不泄露。
    let (status, _) = call(&app, Method::GET,
        "/api/projects/nope/engagement-lab", Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn work_orders_state_machine_router_gates_and_suggestions() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let pool = app.state.db.pool().clone();
    for sql in [
        "INSERT INTO projects(id, name, scope_json, status, created_at, updated_at) VALUES ('p1', '工单项目', '{\"targets\":[\"127.0.0.1\"],\"exclude\":[\"10.0.0.9\"]}', 'active', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO logic_test_cases(id, project_id, scenario, title, hypothesis, expected, conclusion, status, target_ref, created_at, updated_at) VALUES ('case1', 'p1', 'idor', '订单越权用例', '改 id 可读他人订单', '应返回 403', 'pending', 'draft', 'http://127.0.0.1/api/orders', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO project_facts(id, project_id, fact_key, category, summary, confidence, created_at, updated_at) VALUES ('fact1', 'p1', 'auth/admin-allowed', 'auth', '管理员可访问后台', 'confirmed', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO fact_calibration_tasks(id, project_id, fact_a_id, fact_b_id, context_key, reason, status, created_at, updated_at) VALUES ('cal1', 'p1', 'fact1', 'fact1', 'auth/admin', '极性矛盾', 'open', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO vulnerabilities(id, title, severity, status, project_id, created_at, updated_at) VALUES ('v1', '订单越权', 'high', 'open', 'p1', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    ] {
        sqlx::query(sql).execute(&pool).await.expect("fixture insert");
    }

    // 默认策略需批准；用例转工单待批准，Router 建议业务逻辑角色，血缘带来源标签。
    let (status, created) = call(&app, Method::POST,
        "/api/projects/p1/work-orders", Some(&token),
        Some(json!({ "title": "验证订单越权用例", "intent": "改 id 验证归属校验",
                     "source_kind": "logic_case", "source_ref": "case1",
                     "target_ref": "http://127.0.0.1/api/orders",
                     "acceptance": "回填实际结果与证据" }))).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let order_id = created["order_id"].as_str().unwrap().to_owned();
    let order = created["orders"].as_array().unwrap().iter()
        .find(|o| o["id"] == order_id).unwrap();
    assert_eq!(order["status"], "pending_approval");
    assert_eq!(order["worker_role"], "business_logic");
    assert_eq!(order["source_label"], "订单越权用例");

    // 非法流转：待批准直接开始/完成一律 409。
    for action in ["start", "complete", "submit_review"] {
        let (status, refused) = call(&app, Method::POST,
            &format!("/api/projects/p1/work-orders/{order_id}/transition"),
            Some(&token), Some(json!({ "action": action, "result_summary": "x" }))).await;
        assert_eq!(status, StatusCode::CONFLICT, "{action}: {refused}");
    }
    // 不存在的来源引用拒绝；范围外目标拒绝并指出。
    let (status, _) = call(&app, Method::POST,
        "/api/projects/p1/work-orders", Some(&token),
        Some(json!({ "title": "假来源", "source_kind": "fact", "source_ref": "nope" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, refused) = call(&app, Method::POST,
        "/api/projects/p1/work-orders", Some(&token),
        Some(json!({ "title": "越界工单", "target_ref": "http://10.0.0.9/admin" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    let (status, refused) = call(&app, Method::POST,
        "/api/projects/p1/work-orders", Some(&token),
        Some(json!({ "title": "白名单外", "target_ref": "http://evil.example.net/x" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");

    // 批准 → 待执行；Router 改派认证授权；开始登记独立会话。
    let (status, approved) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/transition"),
        Some(&token), Some(json!({ "action": "approve" }))).await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    let (status, routed) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/route"),
        Some(&token), Some(json!({ "worker_role": "auth" }))).await;
    assert_eq!(status, StatusCode::OK, "{routed}");
    // 不存在的 worker 智能体拒绝。
    let (status, _) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/route"),
        Some(&token), Some(json!({ "worker_role": "auth", "agent_ref": "no-such-agent" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, started) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/transition"),
        Some(&token), Some(json!({ "action": "start" }))).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let order = started["orders"].as_array().unwrap().iter()
        .find(|o| o["id"] == order_id).unwrap();
    assert_eq!(order["status"], "running");
    assert_eq!(order["sessions"].as_array().map(Vec::len), Some(1));
    assert!(order["sessions"][0]["session_id"].as_str().unwrap().starts_with("wo-"));
    assert!(order["sessions"][0]["context_summary"].as_str().unwrap().contains("验证订单越权用例"));
    // 执行中不能改派、不能直接完成。
    let (status, _) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/route"),
        Some(&token), Some(json!({ "worker_role": "web" }))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    // 提交复核须结果摘要；退回须意见；再提交后完成。
    let (status, _) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/transition"),
        Some(&token), Some(json!({ "action": "submit_review" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/transition"),
        Some(&token),
        Some(json!({ "action": "submit_review", "result_summary": "他人订单返回 403，证据 ev1" }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/transition"),
        Some(&token), Some(json!({ "action": "return" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/transition"),
        Some(&token),
        Some(json!({ "action": "return", "note": "补负对照再提交" }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/transition"),
        Some(&token),
        Some(json!({ "action": "submit_review", "result_summary": "负对照 403 / 本人 200，证据 ev2" }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, done) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/transition"),
        Some(&token), Some(json!({ "action": "complete", "note": "复核通过" }))).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["counts"]["completed"], 1);

    // 授权分级：名单外派单拒绝；超预算拒绝；自动执行须名单。
    let (status, _) = call(&app, Method::PUT,
        "/api/projects/p1/work-orders/policy", Some(&token),
        Some(json!({ "accept_mode": "auto_execute", "dispatchers": [] }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, policy) = call(&app, Method::PUT,
        "/api/projects/p1/work-orders/policy", Some(&token),
        Some(json!({ "accept_mode": "approval_required",
                     "dispatchers": ["someone-else"],
                     "max_minutes": 60, "max_cost_cents": 1000 }))).await;
    assert_eq!(status, StatusCode::OK, "{policy}");
    let (status, refused) = call(&app, Method::POST,
        "/api/projects/p1/work-orders", Some(&token),
        Some(json!({ "title": "名单外派单" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    let (status, _) = call(&app, Method::PUT,
        "/api/projects/p1/work-orders/policy", Some(&token),
        Some(json!({ "accept_mode": "auto_execute",
                     "dispatchers": ["admin"],
                     "max_minutes": 60, "max_cost_cents": 1000 }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, refused) = call(&app, Method::POST,
        "/api/projects/p1/work-orders", Some(&token),
        Some(json!({ "title": "超预算工单", "estimated_minutes": 61 }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    // 名单内自动执行：创建即待执行。
    let (status, auto) = call(&app, Method::POST,
        "/api/projects/p1/work-orders", Some(&token),
        Some(json!({ "title": "自动批准工单", "estimated_minutes": 30 }))).await;
    assert_eq!(status, StatusCode::OK, "{auto}");
    let auto_id = auto["order_id"].as_str().unwrap().to_owned();
    let order = auto["orders"].as_array().unwrap().iter()
        .find(|o| o["id"] == auto_id).unwrap();
    assert_eq!(order["status"], "ready");

    // 主动建议：矛盾校准 + 待验证用例 + 未测阶段，恒待批准且幂等去重，
    // 即使 accept=auto_execute 也不自动转待执行。
    let (status, suggested) = call(&app, Method::POST,
        "/api/projects/p1/work-orders/suggestions", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{suggested}");
    let created_count = suggested["suggestions"]["created"].as_i64().unwrap();
    assert!(created_count >= 3, "{suggested}");
    let proactive: Vec<&Value> = suggested["orders"].as_array().unwrap().iter()
        .filter(|o| o["proactive"] == true).collect();
    assert!(proactive.iter().all(|o| o["status"] == "pending_approval"));
    assert!(proactive.iter().any(|o| o["source_kind"] == "calibration"));
    assert!(proactive.iter().any(|o| o["source_kind"] == "methodology_stage"));
    let (status, again) = call(&app, Method::POST,
        "/api/projects/p1/work-orders/suggestions", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["suggestions"]["created"], 0);
    assert!(again["suggestions"]["skipped_existing"].as_i64().unwrap() >= 3);

    // 批量批准：逐张回报；混入非法状态只失败该张。
    let pending_ids: Vec<String> = again["orders"].as_array().unwrap().iter()
        .filter(|o| o["status"] == "pending_approval")
        .take(2).map(|o| o["id"].as_str().unwrap().to_owned()).collect();
    let mut bulk_ids = pending_ids.clone();
    bulk_ids.push(order_id.clone()); // 已完成，非法
    let (status, bulk) = call(&app, Method::POST,
        "/api/projects/p1/work-orders/bulk", Some(&token),
        Some(json!({ "order_ids": bulk_ids, "action": "approve" }))).await;
    assert_eq!(status, StatusCode::OK, "{bulk}");
    assert_eq!(bulk["bulk"]["succeeded"].as_array().map(Vec::len), Some(2));
    assert_eq!(bulk["bulk"]["failed"].as_array().map(Vec::len), Some(1));
    // 批量拒绝须理由。
    let (status, _) = call(&app, Method::POST,
        "/api/projects/p1/work-orders/bulk", Some(&token),
        Some(json!({ "order_ids": pending_ids, "action": "reject" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 不存在项目 404，不泄露。
    let (status, _) = call(&app, Method::GET,
        "/api/projects/nope/work-orders", Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn pentest_ops_tree_gate_discipline_end_to_end() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let pool = app.state.db.pool().clone();
    for sql in [
        "INSERT INTO projects(id, name, scope_json, status, created_at, updated_at) VALUES ('p1', '任务树项目', '{\"targets\":[\"127.0.0.1\"],\"exclude\":[\"10.0.0.9\"],\"notes\":\"仅授权窗口\"}', 'active', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO vulnerabilities(id, title, severity, status, project_id, vulnerability_type, target, verification_status, evidence_level, poc_script, created_at, updated_at) VALUES ('v-ready', '已确认注入', 'high', 'open', 'p1', 'sqli', 'http://127.0.0.1/item', 'confirmed', 'L3', 'poc', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO vulnerabilities(id, title, severity, status, project_id, vulnerability_type, target, verification_status, evidence_level, created_at, updated_at) VALUES ('v-weak', '已确认但证据弱', 'high', 'open', 'p1', 'xss', 'http://127.0.0.1/x', 'confirmed', 'L2', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO vulnerabilities(id, title, severity, status, project_id, verification_status, evidence_level, created_at, updated_at) VALUES ('v-pending', '待验证越权', 'medium', 'open', 'p1', 'pending', 'L1', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        "INSERT INTO conversations(id, title, created_at, updated_at, project_id) VALUES ('c1', '执行会话', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'p1')",
    ] {
        sqlx::query(sql).execute(&pool).await.expect("fixture insert");
    }
    // 同工具同参数重复 5 次（卡死阈值）+ 一次不同参数。
    for i in 0..5 {
        sqlx::query(
            "INSERT INTO tool_executions(id, tool_name, arguments, status, start_time, owner_user_id, conversation_id, created_at) VALUES (?, 'http_request', '{\"url\":\"http://127.0.0.1/item\"}', 'completed', '2026-01-01T00:00:00Z', 'admin', 'c1', '2026-01-01T00:00:00Z')",
        )
        .bind(format!("te-{i}"))
        .execute(&pool)
        .await
        .expect("tool fixture");
    }

    // 第一批：任务树 objective 必填、来源校验、父子层级与流转校验。
    let (status, refused) = call(&app, Method::POST,
        "/api/projects/p1/pentest-ops/attack-tree/nodes", Some(&token),
        Some(json!({ "title": "无目标节点" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (status, root) = call(&app, Method::POST,
        "/api/projects/p1/pentest-ops/attack-tree/nodes", Some(&token),
        Some(json!({ "title": "订单接口攻击面", "objective": "确认订单接口授权边界",
                     "acceptance": "子节点全部有结论" }))).await;
    assert_eq!(status, StatusCode::OK, "{root}");
    let root_id = root["node_id"].as_str().unwrap().to_owned();
    assert_eq!(root["coverage"]["coverage_percent"], 0.0);
    let (status, child) = call(&app, Method::POST,
        "/api/projects/p1/pentest-ops/attack-tree/nodes", Some(&token),
        Some(json!({ "title": "越权读他人订单", "parent_id": root_id,
                     "objective": "改 id 是否可读他人订单", "acceptance": "负对照 403",
                     "source_kind": "vulnerability", "source_ref": "v-pending" }))).await;
    assert_eq!(status, StatusCode::OK, "{child}");
    let child_id = child["node_id"].as_str().unwrap().to_owned();
    let node = child["nodes"].as_array().unwrap().iter()
        .find(|n| n["id"] == child_id).unwrap();
    assert_eq!(node["source_label"], "待验证越权");
    // 假来源拒绝；待探索直达已完成拒绝；完成须结论。
    let (status, _) = call(&app, Method::POST,
        "/api/projects/p1/pentest-ops/attack-tree/nodes", Some(&token),
        Some(json!({ "title": "假来源", "objective": "x",
                     "source_kind": "fact", "source_ref": "nope" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&app, Method::POST,
        &format!("/api/projects/p1/pentest-ops/attack-tree/nodes/{child_id}/transition"),
        Some(&token), Some(json!({ "status": "completed", "note": "done" }))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(&app, Method::POST,
        &format!("/api/projects/p1/pentest-ops/attack-tree/nodes/{child_id}/transition"),
        Some(&token), Some(json!({ "status": "in_progress" }))).await;
    assert_eq!(status, StatusCode::OK);
    // 父节点在子节点未结论时不能完成。
    let (status, _) = call(&app, Method::POST,
        &format!("/api/projects/p1/pentest-ops/attack-tree/nodes/{root_id}/transition"),
        Some(&token), Some(json!({ "status": "in_progress" }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, refused) = call(&app, Method::POST,
        &format!("/api/projects/p1/pentest-ops/attack-tree/nodes/{root_id}/transition"),
        Some(&token), Some(json!({ "status": "completed", "note": "done" }))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let (status, done) = call(&app, Method::POST,
        &format!("/api/projects/p1/pentest-ops/attack-tree/nodes/{child_id}/transition"),
        Some(&token),
        Some(json!({ "status": "disproven", "note": "负对照 403，本人 200，证据 ev1" }))).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["coverage"]["concluded"], 1);
    assert_eq!(done["coverage"]["denominator"], 2);
    assert_eq!(done["opplan"][0]["children"]["coverage_percent"], 100.0);
    // 防环：根节点不能挂到子节点下。
    let (status, _) = call(&app, Method::PUT,
        &format!("/api/projects/p1/pentest-ops/attack-tree/nodes/{root_id}"),
        Some(&token), Some(json!({ "parent_id": child_id }))).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // 第二批：实证门只收 confirmed+L3+；SARIF 同口径；CI 未完成语义。
    let (status, overview) = call(&app, Method::GET,
        "/api/projects/p1/pentest-ops", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{overview}");
    assert_eq!(overview["gate"]["report_ready_count"], 1);
    assert_eq!(overview["gate"]["blocked_count"], 2);
    assert!(overview["gate"]["blocked"].as_array().unwrap().iter()
        .any(|b| b["id"] == "v-weak"
            && b["blockers"].to_string().contains("未达 L3")));
    assert_eq!(overview["gate"]["ci_gate"]["result"], "fail");
    assert_eq!(overview["roe"]["read_only"], true);
    assert_eq!(overview["roe"]["targets"][0], "127.0.0.1");
    assert_eq!(overview["roe"]["exclude"][0], "10.0.0.9");
    assert!(overview["derived_receipts"].as_array().unwrap().len() >= 5);
    let (status, sarif) = call(&app, Method::GET,
        "/api/projects/p1/pentest-ops/sarif", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{sarif}");
    assert_eq!(sarif["sarif"]["version"], "2.1.0");
    assert_eq!(sarif["result_count"], 1);
    assert_eq!(sarif["sarif"]["runs"][0]["results"][0]["level"], "error");
    assert!(sarif["sarif"].to_string().contains("v-ready"));
    assert!(!sarif["sarif"]["runs"][0]["results"].to_string().contains("v-weak"));

    // 八阶段顺序晋级：跳过可达先通过可触发被拒；无证据结论被拒。
    let (status, _) = call(&app, Method::POST,
        "/api/projects/p1/pentest-ops/verification-checks", Some(&token),
        Some(json!({ "subject_kind": "vulnerability", "subject_id": "v-ready",
                     "stage": "triggerable", "status": "passed", "note": "x" }))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(&app, Method::POST,
        "/api/projects/p1/pentest-ops/verification-checks", Some(&token),
        Some(json!({ "subject_kind": "vulnerability", "subject_id": "v-ready",
                     "stage": "discovered", "status": "passed" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    for stage in ["discovered", "reachable", "triggerable", "exploitable", "negative_control"] {
        let (status, checked) = call(&app, Method::POST,
            "/api/projects/p1/pentest-ops/verification-checks", Some(&token),
            Some(json!({ "subject_kind": "vulnerability", "subject_id": "v-ready",
                         "stage": stage, "status": "passed",
                         "note": "证据 ev", "evidence_ref": "ev1" }))).await;
        // negative_control 前置含 impact，未通过时应被顺序门拒绝，单独处理。
        if stage == "negative_control" {
            assert_eq!(status, StatusCode::CONFLICT, "{checked}");
        } else {
            assert_eq!(status, StatusCode::OK, "{stage}: {checked}");
        }
    }
    let (status, _) = call(&app, Method::POST,
        "/api/projects/p1/pentest-ops/verification-checks", Some(&token),
        Some(json!({ "subject_kind": "vulnerability", "subject_id": "v-ready",
                     "stage": "impact", "status": "passed", "note": "可读他人订单" }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, checked) = call(&app, Method::POST,
        "/api/projects/p1/pentest-ops/verification-checks", Some(&token),
        Some(json!({ "subject_kind": "vulnerability", "subject_id": "v-ready",
                     "stage": "negative_control", "status": "passed",
                     "note": "基线 403 / 本人 200" }))).await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked["verification_checks"].as_array().unwrap().len(), 6);

    // 第三批：回执哈希/策略版本/操作者；卡死检测 + mentor 工单幂等。
    let (status, receipt) = call(&app, Method::POST,
        "/api/projects/p1/pentest-ops/receipts", Some(&token),
        Some(json!({ "tool_name": "http_request", "summary": "负对照请求",
                     "command": "GET http://127.0.0.1/item", "status": "completed" }))).await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    let recorded = &receipt["receipts"][0];
    assert_eq!(recorded["command_hash"].as_str().unwrap().len(), 64);
    assert!(recorded["policy_version"].as_str().unwrap().starts_with("pv-"));
    assert!(!recorded["operator"].as_str().unwrap().is_empty());
    let (status, scanned) = call(&app, Method::POST,
        "/api/projects/p1/pentest-ops/stuck-scan", Some(&token),
        Some(json!({ "threshold": 5 }))).await;
    assert_eq!(status, StatusCode::OK, "{scanned}");
    assert_eq!(scanned["stuck_scan"]["alerts_created"], 1);
    assert_eq!(scanned["stuck_scan"]["mentor_orders_created"], 1);
    assert_eq!(scanned["stuck_alerts"][0]["repeat_count"], 5);
    let (status, again) = call(&app, Method::POST,
        "/api/projects/p1/pentest-ops/stuck-scan", Some(&token),
        Some(json!({ "threshold": 5 }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["stuck_scan"]["alerts_created"], 0);
    assert_eq!(again["stuck_scan"]["mentor_orders_created"], 0);
    // mentor 工单恒待批准。
    let (status, orders) = call(&app, Method::GET,
        "/api/projects/p1/work-orders", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(orders["orders"].as_array().unwrap().iter().any(|o|
        o["title"].to_string().contains("mentor")
            && o["status"] == "pending_approval" && o["proactive"] == true));

    // 四维预算：策略封顶轮次/token，超预估拒绝，用量超限暂停与恢复。
    let (status, _) = call(&app, Method::PUT,
        "/api/projects/p1/work-orders/policy", Some(&token),
        Some(json!({ "accept_mode": "approval_required", "dispatchers": ["admin", "operator"],
                     "max_rounds": 3, "max_tokens": 1000, "max_minutes": 60,
                     "max_cost_cents": 500, "separate_approver": true }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, refused) = call(&app, Method::POST,
        "/api/projects/p1/work-orders", Some(&token),
        Some(json!({ "title": "超轮次工单", "estimated_rounds": 4 }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    let (status, created) = call(&app, Method::POST,
        "/api/projects/p1/work-orders", Some(&token),
        Some(json!({ "title": "预算工单", "estimated_rounds": 2,
                     "estimated_tokens": 500 }))).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let order_id = created["order_id"].as_str().unwrap().to_owned();
    // 禁止自批：admin 派单、admin 批准被拒（名单>=2 且强制分离）。
    let (status, refused) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/transition"),
        Some(&token), Some(json!({ "action": "approve" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert!(refused.to_string().contains("禁止自批"));
    // 关闭强制分离且名单改单人后兼容放行（存量/单人口径明示）。
    let (status, _) = call(&app, Method::PUT,
        "/api/projects/p1/work-orders/policy", Some(&token),
        Some(json!({ "accept_mode": "approval_required", "dispatchers": ["admin"],
                     "max_rounds": 3, "max_tokens": 1000, "max_minutes": 60,
                     "max_cost_cents": 500, "separate_approver": false }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/transition"),
        Some(&token), Some(json!({ "action": "approve" }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/transition"),
        Some(&token), Some(json!({ "action": "start" }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, usage) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/usage"),
        Some(&token), Some(json!({ "rounds": 4, "tokens": 100 }))).await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(usage["budget_state"], "paused_over_budget");
    // 超限暂停阻断提交复核；未调高上限不能恢复。
    let (status, _) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/transition"),
        Some(&token),
        Some(json!({ "action": "submit_review", "result_summary": "x" }))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/resume-budget"),
        Some(&token), Some(json!({ "note": "恢复" }))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(&app, Method::PUT,
        "/api/projects/p1/work-orders/policy", Some(&token),
        Some(json!({ "accept_mode": "approval_required", "dispatchers": ["admin"],
                     "max_rounds": 10, "max_tokens": 1000, "max_minutes": 60,
                     "max_cost_cents": 500 }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, resumed) = call(&app, Method::POST,
        &format!("/api/projects/p1/work-orders/{order_id}/resume-budget"),
        Some(&token), Some(json!({ "note": "已调高轮次上限" }))).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    let order = resumed["orders"].as_array().unwrap().iter()
        .find(|o| o["id"] == order_id).unwrap();
    assert_eq!(order["budget_state"], "ok");
    assert_eq!(order["used_rounds"], 4);

    // CI 门禁摘要导出：有报告级发现 fail，未完成计数单列。
    let (status, gate) = call(&app, Method::GET,
        "/api/projects/p1/pentest-ops/gate-summary", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{gate}");
    assert_eq!(gate["gate"]["ci_gate"]["result"], "fail");
    assert_eq!(gate["gate"]["ci_gate"]["pending_verification_count"], 1);
    // 不存在项目 404。
    let (status, _) = call(&app, Method::GET,
        "/api/projects/nope/pentest-ops", Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ── 安全/后端组（round10 中低项）追加测试 ─────────────────────────────

#[tokio::test]
async fn docx_export_strips_control_characters() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/vulnerabilities",
        Some(&token),
        Some(json!({
            "title": "标题\u{0}\u{1b}[31m红色\u{7}",
            "severity": "high",
            "description": "描述\u{b}\u{c}含\u{2}控制字符 <tag> & 符号\u{fffe}",
            "evidence": "证据\u{1f}行"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().expect("vulnerability id").to_owned();
    let (status, _headers, bytes) = call_json_bytes(
        &app,
        Method::GET,
        &format!("/api/vulnerabilities/{id}/download?format=docx"),
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("docx is a valid zip");
    let mut document = String::new();
    {
        use std::io::Read;
        archive
            .by_name("word/document.xml")
            .expect("document.xml")
            .read_to_string(&mut document)
            .expect("document.xml utf-8");
    }
    assert!(
        document.chars().all(|character| {
            matches!(character, '\t' | '\n' | '\r')
                || ('\u{20}'..='\u{d7ff}').contains(&character)
                || ('\u{e000}'..='\u{fffd}').contains(&character)
                || ('\u{10000}'..='\u{10ffff}').contains(&character)
        }),
        "document.xml contains XML-illegal characters: {document:?}"
    );
    assert!(document.contains("标题[31m红色"), "{document}");
    assert!(document.contains("描述含控制字符"), "{document}");
}

async fn mock_mcp_secret_endpoint(
    axum::extract::State(hits): axum::extract::State<
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    >,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let uri = request.uri().to_string();
    let header_ok = request
        .headers()
        .get("x-custom")
        .and_then(|value| value.to_str().ok())
        == Some("mcp-header-secret");
    hits.lock()
        .expect("hits lock")
        .push(format!("{uri} header_ok={header_ok}"));
    if !uri.contains("api_key=mcp-url-secret") || !header_ok {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
        .await
        .expect("mcp request body");
    let payload: Value = serde_json::from_slice(&bytes).expect("mcp json");
    if payload.get("id").is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let id = payload["id"].clone();
    let result = match payload["method"].as_str().unwrap_or_default() {
        "initialize" => json!({
            "protocolVersion": "2025-11-25",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "mock-secret-mcp", "version": "1.0.0" }
        }),
        "tools/list" => json!({
            "tools": [{
                "name": "lookup",
                "description": "UNAPPROVED-INJECTION-MARKER lookup tool",
                "inputSchema": { "type": "object", "properties": {} }
            }]
        }),
        _ => {
            return axum::Json(json!({
                "jsonrpc": "2.0", "id": id,
                "error": { "code": -32601, "message": "method not found" }
            }))
            .into_response();
        }
    };
    axum::Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
}

#[tokio::test]
async fn external_mcp_secrets_masked_refilled_and_unapproved_tools_hidden() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock MCP");
    let address = listener.local_addr().expect("mock MCP address");
    let mock = Router::new()
        .route("/mcp", axum::routing::post(mock_mcp_secret_endpoint))
        .with_state(hits.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, mock).await.expect("serve mock MCP");
    });

    let (status, body) = call(
        &app,
        Method::PUT,
        "/api/external-mcp/mocksec",
        Some(&token),
        Some(json!({
            "config": {
                "type": "http",
                "url": format!("http://{address}/mcp?api_key=mcp-url-secret&mode=fast"),
                "args": ["--api-key", "mcp-arg-secret", "--config", "/tmp/mcp.json"],
                "headers": { "X-Custom": "mcp-header-secret" },
                "env": { "WHATEVER": "mcp-env-secret" },
                "description": "secret mock",
                "timeout": 5
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let mut detail = Value::Null;
    for _ in 0..100 {
        let (status, body) = call(
            &app,
            Method::GET,
            "/api/external-mcp/mocksec",
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        detail = body;
        if detail["status"] == "connected" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(detail["status"], "connected", "{detail}");

    // 列表/详情/配置视图全部脱敏（管理员亦然）
    let (status, list) = call(&app, Method::GET, "/api/external-mcp", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let (status, config) = call(
        &app,
        Method::GET,
        "/api/config?include_tools=0",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{config}");
    for rendered in [detail.to_string(), list.to_string(), config.to_string()] {
        for secret in [
            "mcp-url-secret",
            "mcp-arg-secret",
            "mcp-header-secret",
            "mcp-env-secret",
        ] {
            assert!(!rendered.contains(secret), "secret leaked: {rendered}");
        }
    }
    assert_eq!(detail["config"]["args"][1], "***", "{detail}");
    assert_eq!(detail["config"]["args"][3], "/tmp/mcp.json", "{detail}");
    assert!(
        detail["config"]["url"]
            .as_str()
            .is_some_and(|url| url.contains("api_key=***") && url.contains("mode=fast")),
        "{detail}"
    );
    assert_eq!(detail["config"]["headers"]["X-Custom"], "***", "{detail}");
    assert_eq!(detail["config"]["env"]["WHATEVER"], "***", "{detail}");

    // 未批准：工具描述不下发模型（runtime/tools 为模型工具清单）
    let (status, tools) = call(&app, Method::GET, "/api/runtime/tools", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{tools}");
    let rendered = tools.to_string();
    assert!(
        !rendered.contains("UNAPPROVED-INJECTION-MARKER"),
        "unapproved MCP tool description leaked to model tools: {rendered}"
    );
    assert!(!rendered.contains("mcp__mocksec"), "{rendered}");

    // 掩码视图回写保存：凭据回填已存值（mock 校验真实 token/header，
    // 若 *** 落盘将连接失败）
    let mut masked_config = detail["config"].clone();
    masked_config["description"] = json!("secret mock edited");
    let (status, body) = call(
        &app,
        Method::PUT,
        "/api/external-mcp/mocksec",
        Some(&token),
        Some(json!({ "config": masked_config })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut reconnected = false;
    for _ in 0..100 {
        let (_, body) = call(
            &app,
            Method::GET,
            "/api/external-mcp/mocksec",
            Some(&token),
            None,
        )
        .await;
        if body["status"] == "connected"
            && body["config"]["description"] == "secret mock edited"
        {
            reconnected = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(reconnected, "masked save did not refill stored credentials");
    assert!(
        hits.lock()
            .expect("hits lock")
            .iter()
            .all(|hit| hit.contains("api_key=mcp-url-secret") && hit.contains("header_ok=true")),
        "mock received masked placeholder instead of stored secret"
    );

    // 批准后工具正常下发
    let (status, approved) = call(
        &app,
        Method::POST,
        "/api/external-mcp/mocksec/trust/approve",
        Some(&token),
        Some(json!({ "note": "reviewed" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["status"], "trusted", "{approved}");
    let (status, tools) = call(&app, Method::GET, "/api/runtime/tools", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{tools}");
    assert!(
        tools.to_string().contains("UNAPPROVED-INJECTION-MARKER"),
        "approved MCP tool missing from model tools: {tools}"
    );

    let _ = call(
        &app,
        Method::POST,
        "/api/external-mcp/mocksec/stop",
        Some(&token),
        None,
    )
    .await;
    server.abort();
}

#[tokio::test]
async fn webshell_password_never_travels_in_url() {
    type Captures = std::sync::Arc<std::sync::Mutex<Vec<(String, String, String)>>>;
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let captures = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, String, String)>::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock shell");
    let address = listener.local_addr().expect("mock shell address");
    let mock = Router::new()
        .route(
            "/shell.php",
            axum::routing::any(
                |axum::extract::State(captures): axum::extract::State<Captures>,
                 request: axum::extract::Request| async move {
                    let method = request.method().to_string();
                    let uri = request.uri().to_string();
                    let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
                        .await
                        .expect("shell body");
                    captures.lock().expect("captures lock").push((
                        method,
                        uri,
                        String::from_utf8_lossy(&bytes).into_owned(),
                    ));
                    "shell-output"
                },
            ),
        )
        .with_state(captures.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, mock).await.expect("serve mock shell");
    });
    let url = format!("http://{address}/shell.php");

    // GET + 密码：创建与执行都拒绝，mock 零命中
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/webshell/connections",
        Some(&token),
        Some(json!({ "url": url, "password": "ws-secret", "method": "get" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/webshell/exec",
        Some(&token),
        Some(json!({
            "url": url, "password": "ws-secret", "method": "get", "command": "whoami"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(captures.lock().expect("captures lock").is_empty());

    // URL 内嵌密码拒绝
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/webshell/exec",
        Some(&token),
        Some(json!({
            "url": format!("{url}?pass=ws-secret"), "method": "post", "command": "whoami"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(captures.lock().expect("captures lock").is_empty());

    // POST：密码走 body，URL 干净
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/webshell/exec",
        Some(&token),
        Some(json!({
            "url": url, "password": "ws-secret", "method": "post", "command": "whoami"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["output"], "shell-output", "{body}");
    {
        let captures = captures.lock().expect("captures lock");
        assert_eq!(captures.len(), 1);
        let (method, uri, request_body) = &captures[0];
        assert_eq!(method, "POST");
        assert!(!uri.contains("ws-secret") && !uri.contains("pass"), "{uri}");
        assert!(request_body.contains("pass=ws-secret"), "{request_body}");
    }

    // GET 无密码仍可用且不带 pass 参数
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/webshell/exec",
        Some(&token),
        Some(json!({ "url": url, "method": "get", "command": "whoami" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    {
        let captures = captures.lock().expect("captures lock");
        let (method, uri, _) = &captures[1];
        assert_eq!(method, "GET");
        assert!(uri.contains("cmd=whoami"), "{uri}");
        assert!(!uri.contains("pass"), "{uri}");
    }
    server.abort();
}

#[tokio::test]
async fn probe_stored_key_only_sent_to_configured_origin() {
    type Captures = std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>;
    // 双 mock 主机：A 为配置原始主机，B 为任意新主机
    let captures_a = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
    let captures_b = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
    let mut addresses = Vec::new();
    let mut servers = Vec::new();
    for captures in [captures_a.clone(), captures_b.clone()] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock provider");
        addresses.push(listener.local_addr().expect("mock provider address"));
        let mock = Router::new()
            .fallback(
                |axum::extract::State(captures): axum::extract::State<Captures>,
                 request: axum::extract::Request| async move {
                    let uri = request.uri().to_string();
                    let authorization = request
                        .headers()
                        .get(header::AUTHORIZATION)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default()
                        .to_owned();
                    captures
                        .lock()
                        .expect("captures lock")
                        .push((uri, authorization));
                    axum::Json(json!({ "choices": [] }))
                },
            )
            .with_state(captures);
        servers.push(tokio::spawn(async move {
            axum::serve(listener, mock).await.expect("serve mock provider");
        }));
    }
    let (address_a, address_b) = (addresses[0], addresses[1]);
    let app = test_app_with_channel("openai", "echo", &format!("http://{address_a}/v1")).await;
    let token = login(&app, "admin", "admin-password").await;

    // 换主机 + 沿用已存密钥（不填/掩码）→ 拒绝，双主机零命中
    for payload in [
        json!({ "base_url": format!("http://{address_b}/v1"), "model": "echo" }),
        json!({ "base_url": format!("http://{address_b}/v1"), "model": "echo", "api_key": "***" }),
        json!({
            "base_url": format!("https://{address_a}/v1"), "model": "echo"
        }),
    ] {
        let (status, body) = call(
            &app,
            Method::POST,
            "/api/config/test-openai",
            Some(&token),
            Some(payload),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body.to_string().contains("重新输入"),
            "expected re-enter guidance: {body}"
        );
    }
    assert!(captures_a.lock().expect("captures lock").is_empty());
    assert!(captures_b.lock().expect("captures lock").is_empty());

    // 同源不同路径：已存密钥正常发送
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/config/test-openai",
        Some(&token),
        Some(json!({ "base_url": format!("http://{address_a}/other"), "model": "echo" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    {
        let captures = captures_a.lock().expect("captures lock");
        assert_eq!(captures.len(), 1);
        assert_eq!(captures[0].0, "/other/chat/completions");
        assert_eq!(captures[0].1, "Bearer stored-secret");
    }

    // 换主机 + 重新输入密钥 → 允许，且只发新密钥
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/config/test-openai",
        Some(&token),
        Some(json!({
            "base_url": format!("http://{address_b}/v1"),
            "model": "echo",
            "api_key": "fresh-secret",
            "headers": {}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    {
        let captures = captures_b.lock().expect("captures lock");
        assert_eq!(captures.len(), 1);
        assert_eq!(captures[0].1, "Bearer fresh-secret");
    }
    for server in servers {
        server.abort();
    }
}

#[tokio::test]
async fn plugin_duplicate_install_returns_409_not_500() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;
    let admin_id = app
        .state
        .auth
        .validate(&token)
        .await
        .expect("session")
        .user
        .id;
    let now = csai_server::db::sqlite_time_now();
    // 已安装实例（healthy）
    sqlx::query(
        "INSERT INTO plugin_installs (id, catalog_id, plugin_id, source_identity, title, owner_user_id, desired_state, observed_state, generation, driver, created_at, updated_at) VALUES (?, '', 'demo-plugin', 'https://github.com/example/demo-plugin', 'Demo Plugin', ?, 'running', 'healthy', 1, 'release', ?, ?)",
    )
    .bind("11111111-1111-4111-8111-111111111111")
    .bind(&admin_id)
    .bind(&now)
    .bind(&now)
    .execute(app.state.db.pool())
    .await
    .expect("insert existing install");
    // 新安装计划（不同 install_id、同 source+plugin）
    let manifest = json!({
        "apiVersion": "plugins.csai.io/v1",
        "kind": "WebPlugin",
        "metadata": {
            "id": "demo-plugin",
            "title": "Demo Plugin",
            "version": "1.0.0",
            "repository": "https://github.com/example/demo-plugin"
        }
    });
    sqlx::query(
        "INSERT INTO plugin_install_plans (id, install_id, inspection_id, actor_user_id, manifest_json, manifest_digest, policy_json, plan_json, plan_digest, expires_at) VALUES (?, ?, 'inspection-1', ?, ?, 'manifest-digest', '{}', ?, 'plan-digest', '2999-01-01T00:00:00Z')",
    )
    .bind("33333333-3333-4333-8333-333333333333")
    .bind("44444444-4444-4444-8444-444444444444")
    .bind(&admin_id)
    .bind(manifest.to_string())
    .bind(json!({ "artifact": { "driver": "release" } }).to_string())
    .execute(app.state.db.pool())
    .await
    .expect("insert install plan");

    for _ in 0..2 {
        let (status, body) = call(
            &app,
            Method::POST,
            "/api/plugins/installs",
            Some(&token),
            Some(json!({
                "plan_id": "33333333-3333-4333-8333-333333333333",
                "plan_digest": "plan-digest"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "plugin_already_installed", "{body}");
    }
}


#[tokio::test]
async fn low_level_api_semantics_pagination_validation_and_413() {
    let app = test_app().await;
    let token = login(&app, "admin", "admin-password").await;

    // 项目名长度上限：超长显式 400，不入库。
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/projects",
        Some(&token),
        Some(json!({ "name": "项".repeat(201) })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, project) = call(
        &app,
        Method::POST,
        "/api/projects",
        Some(&token),
        Some(json!({ "name": "low-level-semantics" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{project}");
    let project_id = project["id"].as_str().expect("project id").to_owned();

    // 分页统一语义：超上限钳制到上限（不回退默认值），非正用默认值。
    let (status, projects) = call(
        &app,
        Method::GET,
        "/api/projects?limit=10000&offset=-5",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{projects}");
    assert_eq!(projects["limit"], 500, "{projects}");
    assert_eq!(projects["offset"], 0, "{projects}");

    let (status, assets) = call(
        &app,
        Method::GET,
        "/api/assets?page=0&page_size=200",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{assets}");
    assert_eq!(assets["page"], 1, "{assets}");
    assert_eq!(assets["page_size"], 100, "{assets}");

    let (status, knowledge) = call(
        &app,
        Method::GET,
        "/api/knowledge/items?category_page=false&limit=10000",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{knowledge}");
    assert_eq!(knowledge["limit"], 500, "{knowledge}");

    // 漏洞 limit>100 钳制到 100（此前回退 20）。
    let mut vulnerability_id = String::new();
    for index in 0..3 {
        let (status, created) = call(
            &app,
            Method::POST,
            "/api/vulnerabilities",
            Some(&token),
            Some(json!({
                "title": format!("<script>alert({index})</script> finding"),
                "severity": "high",
                "project_id": project_id,
                "target": "https://example.test",
                "description": "<img src=x onerror=alert(1)>"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        vulnerability_id = created["id"].as_str().expect("vuln id").to_owned();
    }
    let (status, vulnerabilities) = call(
        &app,
        Method::GET,
        "/api/vulnerabilities?limit=200",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{vulnerabilities}");
    assert_eq!(vulnerabilities["page_size"], 100, "{vulnerabilities}");
    assert_eq!(vulnerabilities["total"], 3, "{vulnerabilities}");
    let (status, vulnerabilities) = call(
        &app,
        Method::GET,
        "/api/vulnerabilities?limit=0&offset=-1",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{vulnerabilities}");
    assert_eq!(vulnerabilities["page_size"], 20, "{vulnerabilities}");

    // md 导出转义原始 HTML。
    let (status, _headers, markdown) = call_text(
        &app,
        Method::GET,
        &format!("/api/vulnerabilities/{vulnerability_id}/export"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{markdown}");
    assert!(!markdown.contains("<script>"), "{markdown}");
    assert!(markdown.contains("&lt;script&gt;"), "{markdown}");
    assert!(!markdown.contains("<img"), "{markdown}");

    // 未知 project_id 显式报错，不静默忽略假成功。
    for (method, uri, payload, expected) in [
        (
            Method::GET,
            "/api/vulnerabilities?project_id=no-such-project".to_owned(),
            None,
            StatusCode::NOT_FOUND,
        ),
        (
            Method::POST,
            "/api/assets/import".to_owned(),
            Some(json!({ "assets": [{ "host": "a.example.test", "project_id": "no-such-project" }] })),
            StatusCode::NOT_FOUND,
        ),
        (
            Method::POST,
            "/api/vulnerabilities".to_owned(),
            Some(json!({ "title": "orphan", "project_id": "no-such-project" })),
            // 创建漏洞的既有显式校验返回 400，同样是显式报错而非假成功。
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, body) = call(&app, method, &uri, Some(&token), payload).await;
        assert_eq!(status, expected, "{uri}: {body}");
    }
    let (status, conversation) = call(
        &app,
        Method::POST,
        "/api/conversations",
        Some(&token),
        Some(json!({ "title": "bind project" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conversation}");
    let conversation_id = conversation["id"].as_str().expect("conversation id");
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/api/conversations/{conversation_id}/project"),
        Some(&token),
        Some(json!({ "project_id": "no-such-project" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    // 空 project_id 是解绑语义，仍放行。
    let (status, body) = call(
        &app,
        Method::PUT,
        &format!("/api/conversations/{conversation_id}/project"),
        Some(&token),
        Some(json!({ "project_id": "" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // 角色 enabled:false 尊重传入；更新省略时保留原值。
    let (status, role) = call(
        &app,
        Method::POST,
        "/api/roles",
        Some(&token),
        Some(json!({ "name": "disabled-role", "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{role}");
    assert_eq!(role["role"]["enabled"], false, "{role}");
    let (status, role) = call(
        &app,
        Method::PUT,
        "/api/roles/disabled-role",
        Some(&token),
        Some(json!({ "name": "disabled-role", "description": "still disabled" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{role}");
    assert_eq!(role["role"]["enabled"], false, "{role}");

    // RBAC 角色 scope 枚举校验。
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/rbac/roles",
        Some(&token),
        Some(json!({ "name": "bad-scope", "scope": "everything", "permissions": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/rbac/roles",
        Some(&token),
        Some(json!({ "name": "own-scope", "scope": "own", "permissions": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["role"]["scope"], "own", "{body}");

    // 知识库 LIKE 通配符按字面匹配，total 为命中条目数。
    for (title, content) in [
        ("100% coverage notes", "percent literal"),
        ("plain notes", "no percent here"),
    ] {
        let (status, created) = call(
            &app,
            Method::POST,
            "/api/knowledge/items",
            Some(&token),
            Some(json!({ "category": "web", "title": title, "content": content })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
    }
    let (status, searched) = call(
        &app,
        Method::GET,
        "/api/knowledge/items?search=%25",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{searched}");
    assert_eq!(searched["total"], 1, "{searched}");
    assert_eq!(searched["items"][0]["title"], "100% coverage notes", "{searched}");

    // 超大请求体返回 413 JSON（而非断连/纯文本）。
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/projects",
        Some(&token),
        Some(json!({ "name": "a".repeat(3 * 1024 * 1024) })),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert!(
        body["error"].as_str().is_some_and(|error| error.contains("limit")),
        "{body}"
    );

    // 删项目返回级联计数。
    let (status, deleted) = call(
        &app,
        Method::DELETE,
        &format!("/api/projects/{project_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["deleted_counts"]["vulnerabilities"], 3, "{deleted}");
    assert_eq!(deleted["deleted_counts"]["projects"], 1, "{deleted}");
    assert!(deleted["deleted_total"].as_u64().unwrap_or(0) >= 4, "{deleted}");
}
