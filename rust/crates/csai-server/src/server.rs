use std::convert::Infallible;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use axum::body::Body;
use axum::extract::{ConnectInfo, FromRequestParts, Path, Query, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use tokio::sync::watch;
use tokio_stream::wrappers::ReceiverStream;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::services::ServeDir;

use crate::assets::{Asset, AssetBulkPatch, AssetFilter};
use crate::auth::{AuthError, AuthService, Session, hash_password};
use crate::batch::{BatchQueue, BatchQueueFilter, BatchTask, NewBatchQueue};
use crate::config::AppConfig;
use crate::cron::CronSchedule;
use crate::db::{AgentRunRecord, Conversation, Database, DatabaseError};
use crate::hitl::{
    HitlConversationConfig, HitlFilter, normalize_default_mode, normalize_mode, normalize_reviewer,
};
use crate::operations::AuditFilter;
use crate::projects::{ProjectFactUpdate, ProjectUpdate};
use crate::rbac::permission_catalog;
use crate::runtime::{
    ChatHitlRequest, ChatRequest, ChatResponse, MissionRequest, RunCompletion, RuntimeService,
    RuntimeServiceError, StartChatOutcome,
};
use crate::vulnerabilities::{Vulnerability, VulnerabilityFilter, VulnerabilityUpdate};

#[derive(Clone)]
pub struct AppState {
    pub shared: Arc<SharedState>,
    // Arc: axum clones the state for every route when layers/with_state are
    // applied and again per request (middleware + handler extractors).
    // RuntimeService owns the full tool-spec catalog (~0.7MB deep clone);
    // holding it by value made router() construction allocate ~1GB and
    // retain a copy per route. Cloning AppState must stay O(1).
    pub runtime: Arc<RuntimeService>,
}

#[derive(Clone)]
pub struct SharedState {
    pub config: AppConfig,
    pub config_path: Option<PathBuf>,
    pub config_document: Arc<RwLock<serde_yaml::Value>>,
    pub db: Database,
    pub auth: AuthService,
    pub external_mcp: crate::external_mcp::ExternalMcpManager,
    pub tool_guard: crate::tool_guard::ToolGuardState,
    pub web_search: crate::web_search::WebSearchState,
    pub noise_governor: crate::noise_governor::NoiseGovernor,
    pub lifecycle: ServerLifecycle,
    pub metrics: crate::metrics::RuntimeMetrics,
    pub deep_assessment_runtime: Arc<crate::deep_assessment_runtime::DeepAssessmentRuntime>,
    pub asm_runtime: Arc<crate::asm::AsmRuntime>,
    pub c2_runtime: Arc<crate::c2::C2Runtime>,
    pub plugin_runtime: Arc<crate::plugin::PluginRuntimeState>,
    pub robot_runtime: Arc<crate::robot::RobotRuntime>,
    pub system_update_runtime: Arc<crate::system_update_api::SystemUpdateRuntimeState>,
    pub runtime: Arc<OnceLock<Arc<RuntimeService>>>,
}

impl Deref for AppState {
    type Target = SharedState;

    fn deref(&self) -> &Self::Target {
        &self.shared
    }
}

#[derive(Clone)]
pub struct ServerLifecycle {
    restart_tx: watch::Sender<bool>,
    restart_requested: Arc<AtomicBool>,
}

impl ServerLifecycle {
    fn new() -> Self {
        let (restart_tx, _) = watch::channel(false);
        Self {
            restart_tx,
            restart_requested: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn subscribe_restart(&self) -> watch::Receiver<bool> {
        self.restart_tx.subscribe()
    }

    pub fn request_restart(&self) {
        self.restart_requested.store(true, Ordering::SeqCst);
        let _ = self.restart_tx.send(true);
    }

    pub fn restart_requested(&self) -> bool {
        self.restart_requested.load(Ordering::SeqCst)
    }
}

impl AppState {
    pub async fn new(mut config: AppConfig) -> Result<Self, ServerBuildError> {
        let db = Database::connect(&config.database.path).await?;
        let auth = AuthService::new(
            db.clone(),
            config.auth.session_duration_hours,
            config.version.clone(),
        );
        let config_path = config.source_path.clone();
        let mut config_document = load_config_document(&config, config_path.as_deref());
        migrate_legacy_runtime_paths(&mut config, &mut config_document);
        let tool_guard_config = match config_document.get("tool_guard").cloned() {
            None => crate::tool_guard::ToolGuardConfig::default_policy(),
            Some(value) => match serde_yaml::from_value(value) {
                Ok(config) => config,
                Err(error) => {
                    // BE-026: 配置解析失败显式告警并回落保护性默认策略，不静默
                    eprintln!(
                        "WARNING: tool_guard config parse failed ({error}); using default protective policy"
                    );
                    crate::tool_guard::ToolGuardConfig::default_policy()
                }
            },
        };
        let web_search_config = config_document
            .get("web_search")
            .cloned()
            .and_then(|value| serde_yaml::from_value(value).ok())
            .unwrap_or_default();
        let config_document = Arc::new(RwLock::new(config_document));
        let external_mcp = crate::external_mcp::ExternalMcpManager::new(
            crate::external_mcp::ExternalMcpResilienceConfig {
                max_concurrent_per_server: config.agent.external_mcp_max_concurrent_per_server,
                max_concurrent_total: config.agent.external_mcp_max_concurrent_total,
                circuit_failure_threshold: config.agent.external_mcp_circuit_failure_threshold,
                circuit_cooldown_seconds: config.agent.external_mcp_circuit_cooldown_seconds,
                ..Default::default()
            },
        );
        let tool_guard = crate::tool_guard::ToolGuardState::new(tool_guard_config);
        let web_search = crate::web_search::WebSearchState::new(web_search_config);
        let shared = Arc::new(SharedState {
            config,
            config_path,
            config_document,
            db,
            auth,
            external_mcp,
            tool_guard,
            web_search,
            noise_governor: crate::noise_governor::NoiseGovernor::new(),
            lifecycle: ServerLifecycle::new(),
            metrics: crate::metrics::RuntimeMetrics::new(),
            deep_assessment_runtime: Arc::new(
                crate::deep_assessment_runtime::DeepAssessmentRuntime::default(),
            ),
            asm_runtime: Arc::new(crate::asm::AsmRuntime::default()),
            c2_runtime: Arc::new(crate::c2::C2Runtime::default()),
            plugin_runtime: Arc::new(crate::plugin::PluginRuntimeState::default()),
            robot_runtime: Arc::new(crate::robot::RobotRuntime::default()),
            system_update_runtime: Arc::new(
                crate::system_update_api::SystemUpdateRuntimeState::default(),
            ),
            runtime: Arc::new(OnceLock::new()),
        });
        let runtime = Arc::new(
            RuntimeService::new(
                &shared.config,
                shared.db.clone(),
                shared.config_document.clone(),
                shared.tool_guard.clone(),
                shared.web_search.clone(),
                shared.external_mcp.clone(),
                shared.clone(),
            )
            .await?,
        );
        let _ = shared.runtime.set(runtime.clone());
        let state = Self { shared, runtime };
        crate::deep_assessment_runtime::resume_running_tasks(state.clone());
        Ok(state)
    }
}

fn migrate_legacy_runtime_paths(config: &mut AppConfig, document: &mut serde_yaml::Value) {
    let base = config
        .source_path
        .as_deref()
        .and_then(std::path::Path::parent)
        .filter(|path| !path.as_os_str().is_empty())
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let skills_raw = document
        .get("skills_dir")
        .and_then(serde_yaml::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("skills");
    let skills_path = PathBuf::from(skills_raw);
    let skills = if skills_path.is_absolute() {
        skills_path
    } else {
        base.join(skills_path)
    };
    migrate_legacy_directory(
        &skills.join(".pi/plantask"),
        &skills.join(".agent/plantask"),
    );
    normalize_legacy_plantask_config(document, &skills);

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let configured_session = config
        .agent_runtime
        .session_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    if let Some(raw) = configured_session {
        if let Some(rewritten) = rewrite_path_component(&raw, "pi-sessions", "agent-sessions") {
            let legacy = resolve_runtime_path(&cwd, &raw);
            let current = resolve_runtime_path(&cwd, &rewritten);
            migrate_legacy_directory(&legacy, &current);
            config.agent_runtime.session_dir = Some(rewritten.clone());
            set_agent_runtime_string(document, "session_dir", &rewritten);
        }
    } else {
        migrate_legacy_directory(
            &cwd.join("data/pi-sessions"),
            &cwd.join("data/agent-sessions"),
        );
    }

    let engine = config.agent_runtime.engine.trim();
    if engine.is_empty() || engine.eq_ignore_ascii_case("pi") {
        config.agent_runtime.engine = "rust".into();
        set_agent_runtime_string(document, "engine", "rust");
    }
}

fn normalize_legacy_plantask_config(document: &mut serde_yaml::Value, skills: &std::path::Path) {
    let Some(raw) = document
        .get("multi_agent")
        .and_then(|value| value.get("runtime"))
        .and_then(|value| value.get("plantask_rel_dir"))
        .and_then(serde_yaml::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
    else {
        return;
    };
    let Some(rewritten) = rewrite_path_component(&raw, ".pi", ".agent") else {
        return;
    };
    let legacy = resolve_runtime_path(skills, &raw);
    let current = resolve_runtime_path(skills, &rewritten);
    migrate_legacy_directory(&legacy, &current);
    if let Some(runtime) = document
        .get_mut("multi_agent")
        .and_then(serde_yaml::Value::as_mapping_mut)
        .and_then(|mapping| mapping.get_mut("runtime"))
        .and_then(serde_yaml::Value::as_mapping_mut)
        .and_then(|mapping| mapping.get_mut("plantask_rel_dir"))
    {
        *runtime = serde_yaml::Value::String(rewritten);
    }
}

fn set_agent_runtime_string(document: &mut serde_yaml::Value, key: &str, value: &str) {
    let Some(runtime) = document
        .get_mut("agent_runtime")
        .and_then(serde_yaml::Value::as_mapping_mut)
    else {
        return;
    };
    runtime.insert(
        serde_yaml::Value::String(key.into()),
        serde_yaml::Value::String(value.into()),
    );
}

fn resolve_runtime_path(base: &std::path::Path, raw: &str) -> PathBuf {
    let path = std::path::Path::new(raw);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

fn rewrite_path_component(raw: &str, legacy: &str, current: &str) -> Option<String> {
    let path = std::path::Path::new(raw);
    let mut changed = false;
    let mut rewritten = PathBuf::new();
    for component in path.components() {
        if component.as_os_str() == legacy {
            rewritten.push(current);
            changed = true;
        } else {
            rewritten.push(component.as_os_str());
        }
    }
    changed
        .then(|| rewritten.to_string_lossy().into_owned())
        .filter(|value| value != raw)
}

fn migrate_legacy_directory(legacy: &std::path::Path, current: &std::path::Path) {
    if legacy == current || !legacy.is_dir() {
        return;
    }
    if current.exists() {
        if current.is_dir() {
            merge_legacy_directory(legacy, current);
        }
        return;
    }
    if let Some(parent) = current.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(error) = std::fs::rename(legacy, current) {
        eprintln!(
            "legacy runtime path migration skipped ({} -> {}): {error}",
            legacy.display(),
            current.display()
        );
    }
}

fn merge_legacy_directory(legacy: &std::path::Path, current: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(legacy) else {
        return;
    };
    for entry in entries.flatten() {
        let source = entry.path();
        let target = current.join(entry.file_name());
        let Ok(metadata) = std::fs::symlink_metadata(&source) else {
            continue;
        };
        if !target.exists() {
            if let Err(error) = std::fs::rename(&source, &target) {
                eprintln!(
                    "legacy runtime path migration skipped ({} -> {}): {error}",
                    source.display(),
                    target.display()
                );
            }
        } else if metadata.is_dir() && target.is_dir() {
            merge_legacy_directory(&source, &target);
        }
    }
    if std::fs::read_dir(legacy)
        .ok()
        .and_then(|mut entries| entries.next())
        .is_none()
    {
        let _ = std::fs::remove_dir(legacy);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ServerBuildError {
    #[error(transparent)]
    Database(#[from] DatabaseError),
    #[error("failed to initialize agent workspace: {0}")]
    Workspace(#[from] std::io::Error),
}

#[derive(Debug)]
pub enum ApiError {
    Unauthorized(String),
    Forbidden(String),
    BadRequest(String),
    UnprocessableEntity(String),
    NotFound(String),
    Conflict(String),
    BadGateway(String),
    TooManyRequests(String),
    PayloadTooLarge(String),
    PreconditionRequired(String),
    ServiceUnavailable(String),
    Internal(String),
}

impl From<sqlx::Error> for ApiError {
    fn from(_: sqlx::Error) -> Self {
        Self::Internal("database operation failed".into())
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::Unauthorized(message)
            | Self::Forbidden(message)
            | Self::BadRequest(message)
            | Self::UnprocessableEntity(message)
            | Self::NotFound(message)
            | Self::Conflict(message)
            | Self::BadGateway(message)
            | Self::TooManyRequests(message)
            | Self::PayloadTooLarge(message)
            | Self::PreconditionRequired(message)
            | Self::ServiceUnavailable(message)
            | Self::Internal(message) => message,
        };
        formatter.write_str(message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::Unauthorized(message) => (StatusCode::UNAUTHORIZED, message),
            Self::Forbidden(message) => (StatusCode::FORBIDDEN, message),
            Self::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            Self::UnprocessableEntity(message) => (StatusCode::UNPROCESSABLE_ENTITY, message),
            Self::NotFound(message) => (StatusCode::NOT_FOUND, message),
            Self::Conflict(message) => (StatusCode::CONFLICT, message),
            Self::BadGateway(message) => (StatusCode::BAD_GATEWAY, message),
            Self::TooManyRequests(message) => (StatusCode::TOO_MANY_REQUESTS, message),
            Self::PayloadTooLarge(message) => (StatusCode::PAYLOAD_TOO_LARGE, message),
            Self::PreconditionRequired(message) => (StatusCode::PRECONDITION_REQUIRED, message),
            Self::ServiceUnavailable(message) => (StatusCode::SERVICE_UNAVAILABLE, message),
            Self::Internal(message) => (StatusCode::INTERNAL_SERVER_ERROR, message),
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}

/// 统一分页语义（项目/漏洞/资产/知识库等列表端点共用）：
/// - `limit`/`page_size` 缺失或 <= 0 时用模块默认值；超过模块上限时
///   钳制到上限（不回退默认值）；各模块的默认值/上限可不同，但规则一致。
/// - `offset` 缺失或为负时为 0；`page` 缺失或 < 1 时为 1。
/// - 非数字参数由 Query extractor 统一拒绝（400）。
pub(super) fn normalize_limit(value: Option<i64>, default: i64, max: i64) -> i64 {
    match value {
        Some(value) if value > 0 => value.min(max),
        _ => default,
    }
}

pub(super) fn normalize_offset(value: Option<i64>) -> i64 {
    value.unwrap_or(0).max(0)
}

pub(super) fn normalize_page(value: Option<i64>) -> i64 {
    value.unwrap_or(1).max(1)
}

pub(super) fn page_offset(page: i64, limit: i64) -> i64 {
    page.saturating_sub(1).max(0).saturating_mul(limit)
}

/// 与 axum `DefaultBodyLimit` 默认值一致的请求体上限。
const DEFAULT_BODY_LIMIT_BYTES: u64 = 2 * 1024 * 1024;

fn body_limit_for_path(path: &str) -> u64 {
    // 与各端点显式设置的 DefaultBodyLimit / 手动 to_bytes 上限保持一致，
    // 其余端点走 axum 默认 2 MiB。
    if path == "/api/config/backup/inspect" {
        50 * 1024 * 1024 * 1024
    } else if path == "/api/workflow-package-inspections" {
        10 * 1024 * 1024
    } else if path.starts_with("/api/plugins/gateway/")
        || path.starts_with("/api/plugins/proxy/")
    {
        64 * 1024 * 1024
    } else {
        DEFAULT_BODY_LIMIT_BYTES
    }
}

/// 超大请求体统一返回 413 JSON，而不是 extractor 的纯文本拒绝或连接
/// 被直接断开。关键点：拒绝前先排空（丢弃）请求体——若在客户端仍在
/// 发送时直接响应并关连接，客户端会收到 RST/Broken pipe，根本读不到
/// 413。排空有上限（64 MiB / 30s）， 超过上限仍直接拒绝防滥用。
const MAX_BODY_DRAIN_BYTES: u64 = 64 * 1024 * 1024;

async fn drain_body(body: Body, already_read: u64) {
    use futures_util::StreamExt;
    let mut stream = body.into_data_stream();
    let mut drained = already_read;
    while drained <= MAX_BODY_DRAIN_BYTES {
        match tokio::time::timeout(std::time::Duration::from_secs(30), stream.next()).await {
            Ok(Some(Ok(chunk))) => drained = drained.saturating_add(chunk.len() as u64),
            _ => break,
        }
    }
}

async fn reject_oversized_body(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let limit = body_limit_for_path(request.uri().path());
    let too_large = || {
        ApiError::PayloadTooLarge(format!("request body exceeds the {limit} byte limit"))
            .into_response()
    };
    if limit > DEFAULT_BODY_LIMIT_BYTES {
        // 显式大上限端点（备份检查/插件网关等）不缓冲 body，只按
        // Content-Length 预检并排空后拒绝；其余情况交给端点自身上限，
        // 下游 413 纯文本统一改写为 JSON。
        let declared = request
            .headers()
            .get(axum::http::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok());
        if declared.is_some_and(|length| length > limit) {
            drain_body(request.into_body(), 0).await;
            return too_large();
        }
        let response = next.run(request).await;
        if response.status() == StatusCode::PAYLOAD_TOO_LARGE
            && !response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.contains("application/json"))
        {
            return too_large();
        }
        return response;
    }
    // 默认上限端点：缓冲读取（与 Json/Multipart extractor 本来的行为
    // 一致），超限则排空剩余 body 后返回 413 JSON，chunked 同样生效。
    use futures_util::StreamExt;
    let (parts, body) = request.into_parts();
    let mut stream = body.into_data_stream();
    let mut buffered: Vec<u8> = Vec::new();
    let mut total: u64 = 0;
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            break;
        };
        total = total.saturating_add(chunk.len() as u64);
        if total > limit {
            // 排空剩余部分（有上限），确保客户端能读到 413 响应。
            let mut drained = total;
            while drained <= MAX_BODY_DRAIN_BYTES {
                match tokio::time::timeout(std::time::Duration::from_secs(30), stream.next())
                    .await
                {
                    Ok(Some(Ok(chunk))) => {
                        drained = drained.saturating_add(chunk.len() as u64)
                    }
                    _ => break,
                }
            }
            return too_large();
        }
        buffered.extend_from_slice(&chunk);
    }
    next.run(axum::extract::Request::from_parts(
        parts,
        Body::from(buffered),
    ))
    .await
}

impl From<DatabaseError> for ApiError {
    fn from(error: DatabaseError) -> Self {
        match error {
            DatabaseError::Invalid(message) => Self::BadRequest(message),
            DatabaseError::Sqlx(_) => Self::Internal("database operation failed".into()),
        }
    }
}

impl From<RuntimeServiceError> for ApiError {
    fn from(error: RuntimeServiceError) -> Self {
        match error {
            RuntimeServiceError::EmptyMessage => Self::BadRequest(error.to_string()),
            RuntimeServiceError::InvalidRequest(_) => Self::BadRequest(error.to_string()),
            RuntimeServiceError::UnknownChannel(_) => Self::BadRequest(error.to_string()),
            RuntimeServiceError::InvalidIdempotencyKey => Self::BadRequest(error.to_string()),
            RuntimeServiceError::IdempotencyConflict => Self::Conflict(error.to_string()),
            RuntimeServiceError::Database(DatabaseError::Invalid(message)) => {
                Self::BadRequest(message)
            }
            RuntimeServiceError::Database(_)
            | RuntimeServiceError::Join(_)
            | RuntimeServiceError::Runtime(_) => Self::Internal("runtime execution failed".into()),
            RuntimeServiceError::Timeout => Self::Conflict("runtime timed out".into()),
        }
    }
}

#[derive(Clone)]
pub struct Authenticated(pub(crate) Session);

pub fn ensure_permission(session: &Session, permission: &str) -> Result<(), ApiError> {
    if session.has_permission(permission) {
        Ok(())
    } else {
        Err(ApiError::Forbidden(format!(
            "missing permission: {permission}"
        )))
    }
}

pub fn require_permission(authenticated: &Authenticated, permission: &str) -> Result<(), ApiError> {
    ensure_permission(&authenticated.0, permission)
}

impl FromRequestParts<AppState> for Authenticated {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let token =
            bearer_token(parts).ok_or_else(|| ApiError::Unauthorized("session invalid".into()))?;
        let session = state
            .auth
            .validate(token)
            .await
            .ok_or_else(|| ApiError::Unauthorized("session expired".into()))?;
        Ok(Self(session))
    }
}

pub fn router(state: AppState) -> Router {
    let cors = cors_layer(&state.config);
    let metrics = state.metrics.clone();
    let static_dir = PathBuf::from(&state.config.server.static_dir);
    let c2 = crate::c2::router().route_layer(axum::middleware::from_fn_with_state(
        state.clone(),
        crate::c2::require_permission,
    ));
    let webshell = crate::webshell::router().route_layer(axum::middleware::from_fn_with_state(
        state.clone(),
        crate::webshell::require_permission,
    ));
    let plugin = crate::plugin::router().route_layer(axum::middleware::from_fn_with_state(
        state.clone(),
        crate::plugin::require_permission,
    ));
    Router::new()
        .route("/health", get(health))
        .route("/healthz", get(health))
        .route("/readyz", get(readiness))
        .route("/metrics", get(crate::metrics::prometheus))
        .route("/api/auth/login", post(login))
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/validate", get(validate))
        .route("/api/auth/change-password", post(change_password))
        .route("/api/rbac/me", get(rbac_me))
        .route("/api/rbac/metadata", get(rbac_metadata))
        .route(
            "/api/rbac/roles",
            get(rbac_list_roles).post(rbac_create_role),
        )
        .route(
            "/api/rbac/roles/{id}",
            axum::routing::put(rbac_update_role).delete(rbac_delete_role),
        )
        .route(
            "/api/rbac/users",
            get(rbac_list_users).post(rbac_create_user),
        )
        .route(
            "/api/rbac/users/{id}",
            axum::routing::put(rbac_update_user).delete(rbac_delete_user),
        )
        .route(
            "/api/rbac/resource-assignments",
            get(rbac_list_assignments).post(rbac_assign_resource),
        )
        .route(
            "/api/rbac/resource-assignments/{id}",
            axum::routing::delete(rbac_delete_assignment),
        )
        .route("/api/rbac/resources", get(rbac_list_resources))
        .route("/api/config", get(get_config).put(update_config))
        .route("/api/config/apply", post(apply_config))
        .route(
            "/api/config/operations",
            get(crate::evidence::get_operations).put(crate::evidence::update_operations),
        )
        .route(
            "/api/config/operations/sandbox",
            get(crate::evidence::sandbox_status),
        )
        .route(
            "/api/config/operations/health",
            get(crate::evidence::operations_health),
        )
        .route("/api/config/backup", get(crate::backup::backup_status))
        .route(
            "/api/config/backup/export",
            post(crate::backup::export_backup),
        )
        .route(
            "/api/config/backup/inspect",
            post(crate::backup::inspect_backup).layer(axum::extract::DefaultBodyLimit::max(
                50 * 1024 * 1024 * 1024,
            )),
        )
        .route("/api/evidence", get(crate::evidence::list_evidence))
        .route(
            "/api/evidence/review",
            get(crate::evidence::review_timeline),
        )
        .route("/api/evidence/request", post(crate::evidence::send_request))
        .route(
            "/api/evidence/import",
            post(crate::evidence::import_evidence),
        )
        .route(
            "/api/evidence/{id}",
            get(crate::evidence::get_evidence).delete(crate::evidence::delete_evidence),
        )
        .route(
            "/api/evidence/{id}/export",
            get(crate::evidence::export_evidence),
        )
        .route(
            "/api/evidence/{id}/bind",
            post(crate::evidence::bind_evidence).delete(crate::evidence::unbind_evidence),
        )
        .route(
            "/api/tool-guard",
            get(crate::tool_guard::get_tool_guard).put(crate::tool_guard::update_tool_guard),
        )
        .route(
            "/api/tool-guard/test",
            post(crate::tool_guard::test_tool_guard),
        )
        .route(
            "/api/config/web-search",
            get(crate::web_search::get_web_search).put(crate::web_search::update_web_search),
        )
        .route(
            "/api/config/web-search/test",
            post(crate::web_search::test_web_search),
        )
        .route("/api/fofa/search", post(crate::fofa::search))
        .route("/api/fofa/parse", post(crate::fofa::parse_natural_language))
        .route("/api/config/tools", get(config_tools))
        .route("/api/config/tools/{name}/schema", get(config_tool_schema))
        .route(
            "/api/roles",
            get(crate::roles::list_roles).post(crate::roles::create_role),
        )
        .route(
            "/api/roles/{name}",
            get(crate::roles::get_role)
                .put(crate::roles::update_role)
                .delete(crate::roles::delete_role),
        )
        .route(
            "/api/multi-agent/markdown-agents",
            get(crate::markdown_agents::list_markdown_agents)
                .post(crate::markdown_agents::create_markdown_agent),
        )
        .route(
            "/api/multi-agent/markdown-agents/{filename}",
            get(crate::markdown_agents::get_markdown_agent)
                .put(crate::markdown_agents::update_markdown_agent)
                .delete(crate::markdown_agents::delete_markdown_agent),
        )
        .route(
            "/api/skills",
            get(crate::skills::list_skills).post(crate::skills::create_skill),
        )
        .route(
            "/api/skills/stats",
            get(crate::skills::skill_stats).delete(crate::skills::clear_skill_stats),
        )
        .route(
            "/api/skills/{name}",
            get(crate::skills::get_skill)
                .put(crate::skills::update_skill)
                .delete(crate::skills::delete_skill),
        )
        .route(
            "/api/skills/{name}/files",
            get(crate::skills::list_skill_files),
        )
        .route(
            "/api/skills/{name}/file",
            get(crate::skills::get_skill_file).put(crate::skills::put_skill_file),
        )
        .route(
            "/api/skills/{name}/bound-roles",
            get(crate::skills::skill_bound_roles),
        )
        .route(
            "/api/skills/{name}/stats",
            axum::routing::delete(crate::skills::clear_skill_stats_by_name),
        )
        .route(
            "/api/chat-uploads",
            get(crate::chat_uploads::list_chat_uploads)
                .post(crate::chat_uploads::upload_chat_upload)
                .delete(crate::chat_uploads::delete_chat_upload),
        )
        .route(
            "/api/chat-uploads/export",
            get(crate::chat_uploads::export_chat_uploads),
        )
        .route(
            "/api/chat-uploads/download",
            get(crate::chat_uploads::download_chat_upload),
        )
        .route(
            "/api/chat-uploads/path",
            get(crate::chat_uploads::resolve_chat_upload_path),
        )
        .route(
            "/api/chat-uploads/content",
            get(crate::chat_uploads::get_chat_upload_content)
                .put(crate::chat_uploads::put_chat_upload_content),
        )
        .route(
            "/api/chat-uploads/mkdir",
            post(crate::chat_uploads::mkdir_chat_upload),
        )
        .route(
            "/api/chat-uploads/rename",
            axum::routing::put(crate::chat_uploads::rename_chat_upload),
        )
        .route(
            "/api/workflows",
            get(crate::workflows::list_workflows).post(crate::workflows::create_workflow),
        )
        .route(
            "/api/workflows/validate",
            post(crate::workflows::validate_workflow),
        )
        .route(
            "/api/workflows/dry-run",
            post(crate::workflows::dry_run_workflow),
        )
        .route(
            "/api/workflows/generate-draft",
            post(crate::workflows::generate_workflow_draft),
        )
        .route(
            "/api/workflows/runs/pending",
            get(crate::workflows::list_pending_workflow_runs),
        )
        .route(
            "/api/workflows/runs/{run_id}/replay",
            get(crate::workflows::replay_workflow_run),
        )
        .route(
            "/api/workflows/runs/{run_id}",
            get(crate::workflows::get_workflow_run),
        )
        .route(
            "/api/workflows/runs/{run_id}/resume",
            post(crate::workflows::resume_workflow_run),
        )
        .route(
            "/api/workflows/{id}/run",
            post(crate::workflows::run_workflow),
        )
        .route(
            "/api/workflows/{id}/package",
            get(crate::workflow_packages::export_package),
        )
        .route(
            "/api/workflow-package-inspections",
            post(crate::workflow_packages::inspect_package)
                .layer(axum::extract::DefaultBodyLimit::max(10 * 1024 * 1024)),
        )
        .route(
            "/api/workflow-package-inspections/{inspection_id}",
            get(crate::workflow_packages::get_inspection),
        )
        .route(
            "/api/workflow-package-imports",
            post(crate::workflow_packages::apply_import),
        )
        .route(
            "/api/workflow-package-imports/{import_id}",
            get(crate::workflow_packages::get_import),
        )
        .route(
            "/api/workflows/{id}",
            get(crate::workflows::get_workflow)
                .put(crate::workflows::update_workflow)
                .delete(crate::workflows::delete_workflow),
        )
        .route(
            "/api/external-mcp",
            get(crate::external_mcp::list_external_mcps),
        )
        .route(
            "/api/external-mcp/stats",
            get(crate::external_mcp::external_mcp_stats),
        )
        .route(
            "/api/external-mcp/{name}",
            get(crate::external_mcp::get_external_mcp)
                .put(crate::external_mcp::upsert_external_mcp)
                .delete(crate::external_mcp::delete_external_mcp),
        )
        .route(
            "/api/external-mcp/{name}/start",
            post(crate::external_mcp::start_external_mcp),
        )
        .route(
            "/api/external-mcp/{name}/stop",
            post(crate::external_mcp::stop_external_mcp),
        )
        .route(
            "/api/external-mcp/{name}/trust",
            get(crate::external_mcp::get_external_mcp_trust),
        )
        .route(
            "/api/external-mcp/{name}/trust/approve",
            post(crate::external_mcp::approve_external_mcp_trust),
        )
        .route(
            "/api/asm/resources",
            get(crate::asm::list_resources).post(crate::asm::create_resource),
        )
        .route(
            "/api/asm/resources/{id}",
            axum::routing::put(crate::asm::update_resource).delete(crate::asm::delete_resource),
        )
        .route(
            "/api/asm/resources/{id}/test",
            post(crate::asm::test_resource),
        )
        .route(
            "/api/asm/resources/{id}/task-profile",
            get(crate::asm::task_profile),
        )
        .route(
            "/api/asm/resources/{id}/task-options",
            get(crate::asm::task_options),
        )
        .route(
            "/api/asm/resources/{id}/templates",
            post(crate::asm::create_template),
        )
        .route(
            "/api/asm/resources/{id}/tasks",
            post(crate::asm::create_task),
        )
        .route(
            "/api/asm/agent-continuations",
            get(crate::asm::list_continuations),
        )
        .route("/api/asm/tasks", get(crate::asm::list_tasks))
        .route("/api/asm/tasks/{id}", get(crate::asm::get_task))
        .route("/api/asm/tasks/{id}/sync", post(crate::asm::sync_task))
        .route("/api/asm/tasks/{id}/stop", post(crate::asm::stop_task))
        .route("/api/asm/tasks/{id}/results", get(crate::asm::task_results))
        .route(
            "/api/asm/tasks/{id}/results/detail",
            get(crate::asm::task_result_detail),
        )
        .route(
            "/api/asm/tasks/{id}/results/sync",
            post(crate::asm::request_results_sync),
        )
        .route(
            "/api/asm/tasks/{id}/screenshots/sync",
            post(crate::asm::sync_screenshots),
        )
        .route(
            "/api/asm/tasks/{id}/import-assets",
            post(crate::asm::import_assets),
        )
        .route(
            "/api/asm/tasks/{id}/import-vulnerabilities",
            post(crate::asm::import_vulnerabilities),
        )
        .route(
            "/api/asm/screenshots/{id}/content",
            get(crate::asm::screenshot_content),
        )
        .route(
            "/api/deep-assessments/options",
            get(crate::deep_assessment::options),
        )
        .route(
            "/api/deep-assessments",
            get(crate::deep_assessment::list).post(crate::deep_assessment::create),
        )
        .route(
            "/api/deep-assessments/{id}/question",
            post(crate::deep_assessment::question),
        )
        .route(
            "/api/deep-assessments/{id}/graph",
            get(crate::deep_assessment::graph),
        )
        .route(
            "/api/deep-assessments/{id}/graph/node",
            get(crate::deep_assessment::graph_node),
        )
        .route(
            "/api/deep-assessments/{id}/assets",
            get(crate::deep_assessment::get_assets).post(crate::deep_assessment::assets),
        )
        .route(
            "/api/deep-assessments/{id}/surface-items",
            get(crate::deep_assessment::surface_items_get)
                .post(crate::deep_assessment::surface_items_post),
        )
        .route(
            "/api/deep-assessments/{id}/surface-items/{item_id}",
            axum::routing::put(crate::deep_assessment::surface_item_put),
        )
        .route(
            "/api/deep-assessments/{id}/credentials",
            get(crate::deep_assessment::credentials_get)
                .post(crate::deep_assessment::credentials_create),
        )
        .route(
            "/api/deep-assessments/{id}/credentials/{credential_id}",
            axum::routing::put(crate::deep_assessment::credentials_update)
                .delete(crate::deep_assessment::credentials_delete),
        )
        .route(
            "/api/deep-assessments/{id}/facts",
            get(crate::deep_assessment::facts),
        )
        .route(
            "/api/deep-assessments/{id}/acceptance",
            get(crate::deep_assessment::acceptance),
        )
        .route(
            "/api/deep-assessments/{id}/acceptance/auto-link",
            post(crate::deep_assessment::auto_link_acceptance),
        )
        .route(
            "/api/deep-assessments/{id}/acceptance/sources",
            get(crate::deep_assessment::acceptance_sources),
        )
        .route(
            "/api/deep-assessments/{id}/acceptance/{criterion}",
            axum::routing::put(crate::deep_assessment::save_acceptance),
        )
        .route(
            "/api/deep-assessments/{id}/coverage",
            get(crate::deep_assessment::coverage),
        )
        .route(
            "/api/deep-assessments/{id}/ledger",
            get(crate::deep_assessment::ledger),
        )
        .route(
            "/api/deep-assessments/{id}/evidence-path",
            get(crate::deep_assessment::evidence_path),
        )
        .route(
            "/api/deep-assessments/{id}/evidence-history",
            get(crate::deep_assessment::evidence_history),
        )
        .route(
            "/api/deep-assessments/{id}/endpoint-evidence",
            get(crate::deep_assessment::endpoint_evidence)
                .put(crate::deep_assessment::update_endpoint_evidence),
        )
        .route(
            "/api/deep-assessments/{id}/intents",
            get(crate::deep_assessment::intents),
        )
        .route(
            "/api/deep-assessments/{id}/vulnerabilities",
            get(crate::deep_assessment::findings),
        )
        .route(
            "/api/deep-assessments/{id}/vulnerability-cases",
            get(crate::deep_assessment::vulnerability_cases),
        )
        .route(
            "/api/deep-assessments/{id}/vulnerabilities/consolidate",
            post(crate::deep_assessment::consolidate_findings),
        )
        .route(
            "/api/deep-assessments/{id}/vulnerabilities/{vulnerability_id}",
            get(crate::deep_assessment::finding),
        )
        .route(
            "/api/deep-assessments/{id}/vulnerabilities/{vulnerability_id}/export",
            get(crate::deep_assessment::export_finding),
        )
        .route(
            "/api/deep-assessments/{id}/steps/{step_id}",
            get(crate::deep_assessment::step),
        )
        .route(
            "/api/deep-assessments/{id}/events",
            get(crate::deep_assessment::events),
        )
        .route(
            "/api/deep-assessments/{id}/receipts",
            get(crate::deep_assessment::receipts),
        )
        .route(
            "/api/deep-assessments/{id}/report",
            get(crate::deep_assessment::report),
        )
        .route(
            "/api/deep-assessments/{id}/control/{action}",
            post(crate::deep_assessment::control),
        )
        .route(
            "/api/deep-assessments/{id}",
            get(crate::deep_assessment::get).delete(crate::deep_assessment::delete),
        )
        .route(
            "/api/attack-chain/{conversation_id}",
            get(crate::attack_chain::get_attack_chain),
        )
        .route(
            "/api/attack-chain/{conversation_id}/regenerate",
            post(crate::attack_chain::regenerate_attack_chain),
        )
        .route(
            "/api/notifications/summary",
            get(crate::notifications::notification_summary),
        )
        .route(
            "/api/notifications/read",
            post(crate::notifications::mark_notifications_read),
        )
        .route("/api/openapi/spec", get(crate::openapi::openapi_spec))
        .route(
            "/api/conversations/{id}/results",
            get(crate::openapi::conversation_results),
        )
        .route(
            "/api/projects/dashboard-summary",
            get(project_dashboard_summary),
        )
        .route("/api/projects", get(list_projects).post(create_project))
        .route(
            "/api/projects/{id}",
            get(get_project).put(update_project).delete(delete_project),
        )
        .route("/api/projects/{id}/stats", get(project_stats))
        .route(
            "/api/projects/{id}/conversations",
            get(project_conversations),
        )
        .route(
            "/api/projects/{id}/facts",
            get(list_project_facts).post(create_project_fact),
        )
        .route(
            "/api/projects/{id}/facts/{fact_id}",
            axum::routing::put(update_project_fact).delete(delete_project_fact),
        )
        .route(
            "/api/projects/{id}/facts/deprecate",
            post(deprecate_project_fact),
        )
        .route(
            "/api/projects/{id}/facts/restore",
            post(restore_project_fact),
        )
        .route(
            "/api/projects/{id}/fact-edges",
            get(list_project_fact_edges).post(create_project_fact_edge),
        )
        .route(
            "/api/projects/{id}/fact-edges/{edge_id}",
            axum::routing::delete(delete_project_fact_edge),
        )
        .route(
            "/api/projects/{id}/business-logic",
            get(crate::business_logic::get_overview),
        )
        .route(
            "/api/projects/{id}/business-logic/flows",
            post(crate::business_logic::create_flow),
        )
        .route(
            "/api/projects/{id}/business-logic/flows/{flow_id}",
            axum::routing::put(crate::business_logic::update_flow)
                .delete(crate::business_logic::delete_flow),
        )
        .route(
            "/api/projects/{id}/business-logic/flows/{flow_id}/nodes",
            post(crate::business_logic::create_node),
        )
        .route(
            "/api/projects/{id}/business-logic/flows/{flow_id}/edges",
            post(crate::business_logic::create_edge),
        )
        .route(
            "/api/projects/{id}/business-logic/nodes/{node_id}",
            axum::routing::put(crate::business_logic::update_node)
                .delete(crate::business_logic::delete_node),
        )
        .route(
            "/api/projects/{id}/business-logic/edges/{edge_id}",
            axum::routing::delete(crate::business_logic::delete_edge),
        )
        .route(
            "/api/projects/{id}/business-logic/cases",
            post(crate::business_logic::create_case),
        )
        .route(
            "/api/projects/{id}/business-logic/cases/generate",
            post(crate::business_logic::generate_cases),
        )
        .route(
            "/api/projects/{id}/business-logic/cases/{case_id}",
            axum::routing::put(crate::business_logic::update_case)
                .delete(crate::business_logic::delete_case),
        )
        .route(
            "/api/projects/{id}/business-logic/cases/{case_id}/convert-task",
            post(crate::business_logic::convert_case_to_task),
        )
        .route(
            "/api/projects/{id}/business-logic/checklist",
            axum::routing::put(crate::business_logic::put_checklist_mark),
        )
        .route(
            "/api/projects/{id}/evidence-graph",
            get(crate::evidence_graph::get_overview),
        )
        .route(
            "/api/projects/{id}/evidence-graph/facts/{fact_id}/versions",
            get(crate::evidence_graph::list_fact_versions),
        )
        .route(
            "/api/projects/{id}/evidence-graph/facts/{fact_id}/revise",
            post(crate::evidence_graph::revise_fact),
        )
        .route(
            "/api/projects/{id}/evidence-graph/capabilities",
            post(crate::evidence_graph::create_capability),
        )
        .route(
            "/api/projects/{id}/evidence-graph/capabilities/{capability_id}",
            axum::routing::put(crate::evidence_graph::update_capability),
        )
        .route(
            "/api/projects/{id}/evidence-graph/capabilities/{capability_id}/references",
            post(crate::evidence_graph::create_capability_reference),
        )
        .route(
            "/api/projects/{id}/evidence-graph/capability-references/{reference_id}",
            axum::routing::delete(crate::evidence_graph::delete_capability_reference),
        )
        .route(
            "/api/projects/{id}/evidence-graph/calibrations/scan",
            post(crate::evidence_graph::scan_calibrations),
        )
        .route(
            "/api/projects/{id}/evidence-graph/calibrations",
            post(crate::evidence_graph::create_calibration),
        )
        .route(
            "/api/projects/{id}/evidence-graph/calibrations/{calibration_id}",
            axum::routing::put(crate::evidence_graph::update_calibration),
        )
        .route(
            "/api/projects/{id}/evidence-graph/reviews",
            post(crate::evidence_graph::create_review),
        )
        .route(
            "/api/projects/{id}/engagement-lab",
            get(crate::engagement_lab::get_overview),
        )
        .route(
            "/api/projects/{id}/engagement-lab/candidates",
            post(crate::engagement_lab::create_candidate),
        )
        .route(
            "/api/projects/{id}/engagement-lab/candidates/{candidate_id}",
            axum::routing::put(crate::engagement_lab::update_candidate)
                .delete(crate::engagement_lab::delete_candidate),
        )
        .route(
            "/api/projects/{id}/engagement-lab/candidates/{candidate_id}/reviews",
            post(crate::engagement_lab::create_review),
        )
        .route(
            "/api/projects/{id}/engagement-lab/candidates/{candidate_id}/verdict",
            post(crate::engagement_lab::create_verdict),
        )
        .route(
            "/api/projects/{id}/engagement-lab/poc-comparisons",
            post(crate::engagement_lab::create_poc),
        )
        .route(
            "/api/projects/{id}/engagement-lab/poc-comparisons/{poc_id}",
            axum::routing::put(crate::engagement_lab::update_poc)
                .delete(crate::engagement_lab::delete_poc),
        )
        .route(
            "/api/projects/{id}/engagement-lab/routes",
            post(crate::engagement_lab::create_route),
        )
        .route(
            "/api/projects/{id}/engagement-lab/routes/import",
            post(crate::engagement_lab::import_routes),
        )
        .route(
            "/api/projects/{id}/engagement-lab/routes/{route_id}",
            axum::routing::put(crate::engagement_lab::update_route)
                .delete(crate::engagement_lab::delete_route),
        )
        .route(
            "/api/projects/{id}/engagement-lab/routes/{route_id}/findings",
            post(crate::engagement_lab::create_route_finding),
        )
        .route(
            "/api/projects/{id}/engagement-lab/route-findings/{finding_id}",
            axum::routing::delete(crate::engagement_lab::delete_route_finding),
        )
        .route(
            "/api/projects/{id}/engagement-lab/marker",
            axum::routing::put(crate::engagement_lab::put_marker),
        )
        .route(
            "/api/projects/{id}/engagement-lab/budget",
            axum::routing::put(crate::engagement_lab::put_budget),
        )
        .route(
            "/api/projects/{id}/engagement-lab/model-prices",
            axum::routing::put(crate::engagement_lab::put_model_price),
        )
        .route(
            "/api/projects/{id}/engagement-lab/model-prices/delete",
            post(crate::engagement_lab::delete_model_price),
        )
        .route(
            "/api/projects/{id}/work-orders",
            get(crate::work_orders::get_overview).post(crate::work_orders::create_order),
        )
        .route(
            "/api/projects/{id}/work-orders/policy",
            axum::routing::put(crate::work_orders::put_policy),
        )
        .route(
            "/api/projects/{id}/work-orders/suggestions",
            post(crate::work_orders::generate_suggestions),
        )
        .route(
            "/api/projects/{id}/work-orders/bulk",
            post(crate::work_orders::bulk_transition),
        )
        .route(
            "/api/projects/{id}/work-orders/{order_id}/route",
            post(crate::work_orders::route_order),
        )
        .route(
            "/api/projects/{id}/work-orders/{order_id}/transition",
            post(crate::work_orders::transition_order),
        )
        .route(
            "/api/projects/{id}/work-orders/{order_id}/usage",
            post(crate::work_orders::record_usage),
        )
        .route(
            "/api/projects/{id}/work-orders/{order_id}/resume-budget",
            post(crate::work_orders::resume_budget),
        )
        .route(
            "/api/projects/{id}/pentest-ops",
            get(crate::pentest_ops::get_overview),
        )
        .route(
            "/api/projects/{id}/pentest-ops/attack-tree/nodes",
            post(crate::pentest_ops::create_node),
        )
        .route(
            "/api/projects/{id}/pentest-ops/attack-tree/nodes/{node_id}",
            axum::routing::put(crate::pentest_ops::update_node)
                .delete(crate::pentest_ops::delete_node),
        )
        .route(
            "/api/projects/{id}/pentest-ops/attack-tree/nodes/{node_id}/transition",
            post(crate::pentest_ops::transition_node),
        )
        .route(
            "/api/projects/{id}/pentest-ops/verification-checks",
            post(crate::pentest_ops::put_check),
        )
        .route(
            "/api/projects/{id}/pentest-ops/sarif",
            get(crate::pentest_ops::get_sarif),
        )
        .route(
            "/api/projects/{id}/pentest-ops/gate-summary",
            get(crate::pentest_ops::get_gate_summary),
        )
        .route(
            "/api/projects/{id}/pentest-ops/receipts",
            post(crate::pentest_ops::create_receipt),
        )
        .route(
            "/api/projects/{id}/pentest-ops/stuck-scan",
            post(crate::pentest_ops::scan_stuck),
        )
        .route("/api/assets", get(list_assets))
        .route("/api/assets/selection", get(asset_selection))
        .route("/api/assets/stats", get(asset_stats))
        .route("/api/assets/import", post(import_assets))
        .route("/api/assets/bulk", axum::routing::put(bulk_update_assets))
        .route(
            "/api/assets/project-binding",
            axum::routing::put(update_assets_project_binding),
        )
        .route("/api/assets/batch-delete", post(batch_delete_assets))
        .route(
            "/api/assets/{id}",
            axum::routing::put(update_asset).delete(delete_asset),
        )
        .route(
            "/api/vulnerabilities",
            get(list_vulnerabilities).post(create_vulnerability),
        )
        .route(
            "/api/vulnerabilities/batch",
            axum::routing::delete(batch_delete_vulnerabilities),
        )
        .route(
            "/api/vulnerabilities/filter-options",
            get(vulnerability_filter_options),
        )
        .route("/api/vulnerabilities/stats", get(vulnerability_stats))
        .route(
            "/api/vulnerabilities/{id}",
            get(get_vulnerability)
                .put(update_vulnerability)
                .delete(delete_vulnerability),
        )
        .route(
            "/api/vulnerabilities/{id}/archive",
            axum::routing::put(set_vulnerability_archived),
        )
        .route(
            "/api/vulnerabilities/{id}/verification",
            post(set_vulnerability_verification),
        )
        .route(
            "/api/vulnerabilities/{id}/lineage",
            get(crate::methodology::vulnerability_lineage),
        )
        .route(
            "/api/methodology/coverage",
            get(crate::methodology::get_coverage),
        )
        .route(
            "/api/methodology/coverage/marks",
            axum::routing::put(crate::methodology::put_coverage_mark),
        )
        .route(
            "/api/conversations",
            get(list_conversations).post(create_conversation),
        )
        .route(
            "/api/conversations/{id}",
            get(get_conversation)
                .put(update_conversation)
                .delete(delete_conversation),
        )
        .route(
            "/api/conversations/{id}/pinned",
            axum::routing::put(set_conversation_pinned),
        )
        .route(
            "/api/conversations/{id}/project",
            axum::routing::put(set_conversation_project),
        )
        .route(
            "/api/conversations/{id}/delete-turn",
            post(delete_conversation_turn),
        )
        .route(
            "/api/conversations/{id}/token-usage",
            get(conversation_token_usage),
        )
        .route("/api/usage/tokens", get(global_token_usage))
        .route(
            "/api/messages/{id}/process-details",
            get(message_process_details),
        )
        .route("/api/process-details/{id}", get(process_detail))
        .route("/api/monitor", get(monitor))
        .route("/api/monitor/stats", get(monitor_stats))
        .route(
            "/api/monitor/execution/{id}",
            get(monitor_execution).delete(delete_monitor_execution),
        )
        .route("/api/audit/meta", get(audit_meta))
        .route("/api/audit/summary", get(audit_summary))
        .route("/api/audit/logs", get(list_audit_logs))
        .route("/api/audit/logs/export", get(export_audit_logs))
        .route("/api/audit/logs/{id}", get(get_audit_log))
        .route("/api/knowledge/categories", get(knowledge_categories))
        .route(
            "/api/knowledge/items",
            get(knowledge_items).post(create_knowledge_item),
        )
        .route(
            "/api/knowledge/items/{id}",
            get(get_knowledge_item)
                .put(update_knowledge_item)
                .delete(delete_knowledge_item),
        )
        .route("/api/knowledge/index-status", get(knowledge_index_status))
        .route("/api/knowledge/index", post(start_knowledge_index))
        .route("/api/knowledge/scan", post(scan_knowledge_base))
        .route(
            "/api/knowledge/retrieval-logs",
            get(knowledge_retrieval_logs),
        )
        .route(
            "/api/knowledge/retrieval-logs/{id}",
            axum::routing::delete(delete_knowledge_retrieval_log),
        )
        .route("/api/knowledge/search", post(search_knowledge))
        .route("/api/knowledge/stats", get(knowledge_stats))
        .route("/api/memory/status", get(memory_status))
        .route("/api/memory/atoms", get(list_memory_atoms))
        .route(
            "/api/memory/atoms/{id}",
            axum::routing::delete(delete_memory_atom),
        )
        .route("/api/hitl/pending", get(list_hitl_pending))
        .route(
            "/api/hitl/logs",
            get(list_hitl_logs).delete(delete_hitl_logs),
        )
        .route("/api/hitl/logs/{id}", get(get_hitl_log))
        .route("/api/hitl/decision", post(decide_hitl_interrupt))
        .route("/api/hitl/dismiss", post(dismiss_hitl_interrupt))
        .route(
            "/api/hitl/config",
            axum::routing::put(upsert_hitl_conversation_config),
        )
        .route(
            "/api/hitl/config/{conversation_id}",
            get(get_hitl_conversation_config),
        )
        .route(
            "/api/hitl/config/{conversation_id}/human-approval",
            axum::routing::put(require_hitl_human_approval),
        )
        .route(
            "/api/hitl/tool-whitelist",
            get(get_hitl_tool_whitelist)
                .put(set_hitl_tool_whitelist)
                .post(merge_hitl_tool_whitelist),
        )
        .route(
            "/api/hitl/default-config",
            get(get_hitl_default_config).put(update_hitl_default_config),
        )
        .route(
            "/api/hitl/default-reviewer",
            axum::routing::put(update_hitl_default_reviewer),
        )
        .route(
            "/api/hitl/audit-strategy",
            get(get_hitl_audit_strategy).put(update_hitl_audit_strategy),
        )
        .route(
            "/api/batch-tasks",
            get(list_batch_queues).post(create_batch_queue),
        )
        .route(
            "/api/batch-tasks/{queue_id}",
            get(get_batch_queue).delete(delete_batch_queue),
        )
        .route("/api/batch-tasks/{queue_id}/start", post(start_batch_queue))
        .route("/api/batch-tasks/{queue_id}/rerun", post(rerun_batch_queue))
        .route("/api/batch-tasks/{queue_id}/pause", post(pause_batch_queue))
        .route(
            "/api/batch-tasks/{queue_id}/metadata",
            axum::routing::put(update_batch_queue_metadata),
        )
        .route(
            "/api/batch-tasks/{queue_id}/schedule",
            axum::routing::put(update_batch_queue_schedule),
        )
        .route(
            "/api/batch-tasks/{queue_id}/scope-discipline",
            axum::routing::put(update_batch_queue_discipline),
        )
        .route(
            "/api/batch-tasks/{queue_id}/complete",
            post(complete_batch_queue),
        )
        .route(
            "/api/batch-tasks/{queue_id}/schedule-enabled",
            axum::routing::put(set_batch_queue_schedule_enabled),
        )
        .route("/api/batch-tasks/{queue_id}/tasks", post(add_batch_task))
        .route(
            "/api/batch-tasks/{queue_id}/tasks/{task_id}",
            axum::routing::put(update_batch_task).delete(delete_batch_task),
        )
        .route(
            "/api/batch-tasks/{queue_id}/tasks/{task_id}/run",
            post(run_single_batch_task),
        )
        .route("/api/agent", post(runtime_chat))
        .route("/api/agent/runs", post(start_runtime_run))
        .route("/api/multi-agent/runs", post(start_runtime_run))
        .route("/api/agent/runs/{run_id}", get(runtime_run_status))
        .route("/api/multi-agent/runs/{run_id}", get(runtime_run_status))
        .route("/api/runtime/chat", post(runtime_chat))
        .route("/api/agent/stream", post(runtime_stream))
        .route("/api/multi-agent", post(runtime_chat))
        .route("/api/multi-agent/stream", post(runtime_stream))
        .route("/api/runtime/tools", get(runtime_tools))
        .route(
            "/api/runtime/missions",
            get(runtime_missions).post(runtime_mission_run),
        )
        .route(
            "/api/runtime/missions/{mission_id}",
            get(runtime_mission_status),
        )
        .route("/api/runtime/evidence", get(runtime_evidence_list))
        .route("/api/runtime/runs", post(start_runtime_run))
        .route("/api/runtime/runs/{run_id}/events", get(runtime_run_events))
        .route(
            "/api/runtime/runs/{run_id}/control",
            post(runtime_run_control),
        )
        .merge(c2)
        .merge(webshell)
        .merge(crate::robot::router())
        .merge(crate::compat::router())
        .merge(plugin)
        .nest_service("/static", ServeDir::new(static_dir))
        .route("/api-docs", get(api_docs_redirect))
        .route("/api/{*path}", any(api_route_not_found))
        .fallback(spa_index)
        .layer(axum::middleware::from_fn_with_state(
            metrics,
            crate::metrics::record_request,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::rbac_middleware::enforce,
        ))
        .layer(axum::middleware::from_fn(reject_oversized_body))
        .layer(cors)
        .with_state(state)
}

mod auth_rbac;
use auth_rbac::*;
pub(crate) mod config;
use config::*;
mod projects_assets;
use projects_assets::*;
mod vulnerabilities;
use vulnerabilities::*;
mod conversations_audit;
use conversations_audit::*;
mod knowledge_hitl;
use knowledge_hitl::*;
mod memory;
use memory::*;
pub(crate) mod batch;
use batch::*;
pub use batch::{run_batch_scheduler_tick, start_batch_scheduler};
mod runtime_routes;
use runtime_routes::*;
fn bearer_token(parts: &Parts) -> Option<&str> {
    let raw = parts.headers.get(AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, token) = raw.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") {
        Some(token.trim())
    } else {
        None
    }
}

fn session_json(state: &AppState, session: &Session, include_token: bool) -> Value {
    let mut value = json!({
        "expires_at": session.expires_at,
        "session_duration_hr": state.auth.session_duration_hours(),
        "app_version": state.auth.version(),
        "user": session.user,
        "roles": session.roles,
        "permissions": session.permissions,
        "permission_scopes": session.permission_scopes,
        "scope": session.scope,
    });
    if include_token {
        value["token"] = json!(session.token);
    }
    value
}

fn login_error(error: AuthError) -> ApiError {
    match error {
        AuthError::InvalidCredentials | AuthError::Disabled => {
            ApiError::Unauthorized("invalid username or password".into())
        }
        AuthError::RateLimited => {
            ApiError::TooManyRequests("登录失败次数过多，请稍后再试".into())
        }
        _ => ApiError::Internal("login failed".into()),
    }
}

fn cors_layer(config: &AppConfig) -> CorsLayer {
    let layer = CorsLayer::new()
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([AUTHORIZATION, CONTENT_TYPE]);
    let origins = config
        .server
        .cors_allowed_origins
        .iter()
        .filter_map(|origin| HeaderValue::from_str(origin.trim()).ok())
        .collect::<Vec<_>>();
    if origins.is_empty() {
        layer
    } else {
        layer.allow_origin(AllowOrigin::list(origins))
    }
}

#[derive(Debug, Deserialize)]
struct LoginRequest {
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangePasswordRequest {
    #[serde(default)]
    old_password: String,
    #[serde(default)]
    new_password: String,
}

#[derive(Debug, Deserialize, Default)]
struct ListConversationsQuery {
    limit: Option<i64>,
    offset: Option<i64>,
    search: Option<String>,
    project_id: Option<String>,
    project_unassigned: Option<bool>,
    sort_by: Option<String>,
    group_by_project: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateConversationRequest {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UpdateConversationRequest {
    #[serde(default)]
    title: String,
}

#[derive(Debug, Deserialize)]
struct SetPinnedRequest {
    #[serde(default)]
    pinned: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetProjectRequest {
    // 同时接受 projectId 与 project_id，避免蛇形写法被静默忽略后
    // 以空值假成功（解绑）。
    #[serde(default, alias = "project_id")]
    project_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunControlRequest {
    action: String,
    #[serde(default)]
    execution_id: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct RbacRoleRequest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    permissions: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct CreateRbacUserRequest {
    #[serde(default)]
    username: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    roles: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
struct UpdateRbacUserRequest {
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    roles: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Default)]
struct RbacAssignmentQuery {
    user_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AssignResourceRequest {
    #[serde(default)]
    user_id: String,
    #[serde(default)]
    resource_type: String,
    #[serde(default)]
    resource_id: Option<String>,
    #[serde(default)]
    resource_ids: Vec<String>,
    #[serde(default)]
    auto_detect: bool,
}

#[derive(Debug, Deserialize, Default)]
struct RbacResourcesQuery {
    #[serde(rename = "type")]
    resource_type: Option<String>,
    q: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
struct ProjectDashboardQuery {
    fact_limit: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
struct ListProjectsQuery {
    status: Option<String>,
    search: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
struct CreateProjectRequest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    scope_json: String,
    #[serde(default)]
    lessons_mode: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    pinned: bool,
}

#[derive(Debug, Deserialize, Default)]
struct UpdateProjectRequest {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    scope_json: Option<String>,
    #[serde(default)]
    lessons_mode: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    pinned: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
struct ProjectConversationsQuery {
    limit: Option<i64>,
    offset: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
struct ListProjectFactsQuery {
    fact_key: Option<String>,
    category: Option<String>,
    confidence: Option<String>,
    search: Option<String>,
    related_vulnerability_id: Option<String>,
    include_links: Option<String>,
    include_link_counts: Option<String>,
    sparse_only: Option<String>,
    #[serde(default)]
    exclude_deprecated: bool,
    limit: Option<i64>,
    offset: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
struct UpsertProjectFactRequest {
    #[serde(default)]
    fact_key: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    confidence: String,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    related_vulnerability_id: Option<String>,
    #[serde(default)]
    confirmation_note: Option<String>,
    #[serde(default)]
    asset_ids: Option<Vec<String>>,
    #[serde(default)]
    execution_ids: Option<Vec<String>>,
    #[serde(default)]
    links: Option<Vec<FactLinkRequest>>,
    #[serde(default)]
    links_text: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct UpdateProjectFactRequest {
    #[serde(default)]
    fact_key: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    clear_body: bool,
    #[serde(default)]
    confidence: Option<String>,
    #[serde(default)]
    pinned: Option<bool>,
    #[serde(default)]
    related_vulnerability_id: Option<String>,
    #[serde(default)]
    confirmation_note: Option<String>,
    #[serde(default)]
    asset_ids: Option<Vec<String>>,
    #[serde(default)]
    execution_ids: Option<Vec<String>>,
    #[serde(default)]
    links: Option<Vec<FactLinkRequest>>,
    #[serde(default)]
    links_text: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct FactLinkRequest {
    #[serde(default)]
    from: String,
    #[serde(default, rename = "type")]
    edge_type: String,
    #[serde(default)]
    confidence: String,
}

#[derive(Debug, Deserialize, Default)]
struct FactKeyRequest {
    #[serde(default)]
    fact_key: String,
}

#[derive(Debug, Deserialize, Default)]
struct RestoreFactRequest {
    #[serde(default)]
    fact_key: String,
    #[serde(default)]
    confidence: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct CreateFactEdgeRequest {
    #[serde(default)]
    source_fact_key: String,
    #[serde(default)]
    target_fact_key: String,
    #[serde(default)]
    edge_type: String,
    #[serde(default)]
    confidence: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct AssetQuery {
    page: Option<i64>,
    page_size: Option<i64>,
    q: Option<String>,
    status: Option<String>,
    protocol: Option<String>,
    project_id: Option<String>,
    project_unassigned: Option<bool>,
    source: Option<String>,
    tag: Option<String>,
    risk_level: Option<String>,
    host: Option<String>,
    ip: Option<String>,
    domain: Option<String>,
    port: Option<i64>,
    id: Option<String>,
    scan_state: Option<String>,
    scan_overdue_days: Option<i64>,
    country: Option<String>,
    province: Option<String>,
    city: Option<String>,
    responsible_person: Option<String>,
    department: Option<String>,
    business_system: Option<String>,
    environment: Option<String>,
    criticality: Option<String>,
    min_vulnerabilities: Option<i64>,
    max_vulnerabilities: Option<i64>,
    first_seen_after: Option<String>,
    first_seen_before: Option<String>,
    last_seen_after: Option<String>,
    last_seen_before: Option<String>,
    sync_project_scope: Option<String>,
    sort_by: Option<String>,
    sort_order: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct AssetStatsQuery {
    days: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct ImportAssetsRequest {
    #[serde(default)]
    assets: Vec<Asset>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    source_query: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AssetIdsRequest {
    #[serde(default)]
    asset_ids: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
struct BulkUpdateAssetsRequest {
    #[serde(default)]
    asset_ids: Vec<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    responsible_person: Option<String>,
    #[serde(default)]
    department: Option<String>,
    #[serde(default)]
    business_system: Option<String>,
    #[serde(default)]
    environment: Option<String>,
    #[serde(default)]
    criticality: Option<String>,
    #[serde(default)]
    add_tags: Vec<String>,
    #[serde(default)]
    remove_tags: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
struct UpdateAssetsProjectRequest {
    #[serde(default)]
    asset_ids: Vec<String>,
    #[serde(default)]
    project_id: String,
}

#[derive(Debug, Deserialize, Default)]
struct VulnerabilityQuery {
    id: Option<String>,
    q: Option<String>,
    search: Option<String>,
    host_q: Option<String>,
    task_q: Option<String>,
    project_id: Option<String>,
    conversation_id: Option<String>,
    severity: Option<String>,
    status: Option<String>,
    verification_status: Option<String>,
    evidence_level: Option<String>,
    case_id: Option<String>,
    conversation_tag: Option<String>,
    task_tag: Option<String>,
    task_id: Option<String>,
    assessment_id: Option<String>,
    assessment_step_id: Option<String>,
    archived: Option<String>,
    sort: Option<String>,
    group_by: Option<String>,
    pagination: Option<String>,
    selection: Option<String>,
    summary: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
    page: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
struct UpdateVulnerabilityRequest {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    conversation_tag: Option<String>,
    #[serde(default)]
    task_tag: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    severity: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default, rename = "type")]
    r#type: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    preconditions: Option<String>,
    #[serde(default)]
    reproduction_steps: Option<String>,
    #[serde(default)]
    evidence: Option<String>,
    #[serde(default)]
    impact: Option<String>,
    #[serde(default)]
    recommendation: Option<String>,
    #[serde(default)]
    retest_notes: Option<String>,
    #[serde(default)]
    evidence_level: Option<String>,
    #[serde(default)]
    poc_script: Option<String>,
    #[serde(default)]
    request_evidence: Option<String>,
    #[serde(default)]
    response_evidence: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct VerificationVulnerabilityRequest {
    #[serde(default)]
    verification_status: String,
    #[serde(default)]
    evidence_level: Option<String>,
    #[serde(default)]
    verification_note: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct ArchiveVulnerabilityRequest {
    #[serde(default)]
    archived: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteTurnRequest {
    #[serde(default)]
    message_id: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct TokenUsageQuery {
    #[serde(alias = "conversation_id")]
    conversation_id: Option<String>,
    #[serde(alias = "project_id")]
    project_id: Option<String>,
    days: Option<i64>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
struct ProcessDetailsQuery {
    limit: Option<i64>,
    offset: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct MonitorQuery {
    page: Option<i64>,
    #[serde(alias = "page_size")]
    page_size: Option<i64>,
    status: Option<String>,
    tool: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AuditQuery {
    actor: Option<String>,
    level: Option<String>,
    category: Option<String>,
    action: Option<String>,
    result: Option<String>,
    q: Option<String>,
    since: Option<String>,
    until: Option<String>,
    page: Option<i64>,
    #[serde(alias = "page_size")]
    page_size: Option<i64>,
    #[serde(alias = "resourceType")]
    resource_type: Option<String>,
    #[serde(alias = "resourceId")]
    resource_id: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct HitlQuery {
    conversation_id: Option<String>,
    tool_name: Option<String>,
    decision: Option<String>,
    decided_by: Option<String>,
    status: Option<String>,
    q: Option<String>,
    page: Option<i64>,
    page_size: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
struct DeleteHitlLogsRequest {
    #[serde(default)]
    ids: Vec<String>,
    #[serde(default)]
    all: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HitlDecisionRequest {
    #[serde(default)]
    interrupt_id: String,
    #[serde(default)]
    decision: String,
    #[serde(default)]
    comment: String,
    #[serde(default)]
    edited_arguments: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HitlDismissRequest {
    #[serde(default)]
    interrupt_id: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct HitlConfigRequest {
    #[serde(default)]
    conversation_id: String,
    enabled: Option<bool>,
    mode: Option<String>,
    reviewer: Option<String>,
    sensitive_tools: Option<Vec<String>>,
    timeout_seconds: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct SetHitlWhitelistRequest {
    #[serde(default)]
    tool_whitelist: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct MergeHitlWhitelistRequest {
    #[serde(default)]
    sensitive_tools: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct UpdateHitlDefaultConfigRequest {
    mode: Option<String>,
    reviewer: Option<String>,
    timeout_seconds: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct UpdateHitlReviewerRequest {
    reviewer: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct HitlAuditStrategyRequest {
    #[serde(default)]
    audit_agent_prompt: String,
    #[serde(default)]
    audit_agent_prompt_review_edit: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BatchQueueQuery {
    limit: Option<i64>,
    offset: Option<i64>,
    page: Option<i64>,
    page_size: Option<i64>,
    status: Option<String>,
    keyword: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BatchQueueRequest {
    #[serde(default)]
    title: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    agent_mode: String,
    #[serde(default)]
    hitl_policy: String,
    #[serde(default)]
    schedule_mode: String,
    #[serde(default)]
    cron_expr: String,
    #[serde(default)]
    project_id: String,
    #[serde(default)]
    collection_id: String,
    #[serde(default)]
    tasks: Vec<String>,
    concurrency: Option<i64>,
    #[serde(default)]
    execute_now: bool,
    // 目标与范围纪律（增强第二批）；缺省 = 未确认草稿，不得启动。
    #[serde(default)]
    authorized_targets: Vec<String>,
    #[serde(default)]
    authorizer: String,
    #[serde(default)]
    authorization_confirmed: bool,
    #[serde(default)]
    acceptance_items: Value,
    #[serde(default)]
    time_budget_minutes: i64,
    #[serde(default)]
    cost_budget_cents: i64,
    #[serde(default)]
    cost_currency: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct UpdateBatchDisciplineRequest {
    #[serde(default)]
    authorized_targets: Vec<String>,
    #[serde(default)]
    authorizer: String,
    #[serde(default)]
    authorization_confirmed: bool,
    #[serde(default)]
    acceptance_items: Value,
    #[serde(default)]
    time_budget_minutes: i64,
    #[serde(default)]
    cost_budget_cents: i64,
    #[serde(default)]
    cost_currency: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct UpdateBatchQueueRequest {
    hitl_policy: Option<String>,
    title: Option<String>,
    role: Option<String>,
    agent_mode: Option<String>,
    concurrency: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct UpdateBatchScheduleRequest {
    #[serde(default)]
    schedule_mode: String,
    #[serde(default)]
    cron_expr: String,
    schedule_enabled: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct SetBatchScheduleEnabledRequest {
    #[serde(default)]
    schedule_enabled: bool,
}

#[derive(Debug, Deserialize, Default)]
struct BatchTaskMessageRequest {
    #[serde(default)]
    message: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct KnowledgeItemsQuery {
    category: Option<String>,
    search: Option<String>,
    category_page: Option<bool>,
    include_content: Option<bool>,
    limit: Option<i64>,
    offset: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
struct KnowledgeItemRequest {
    #[serde(default)]
    category: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    content: String,
}

#[derive(Debug, Deserialize, Default)]
struct KnowledgeIndexQuery {
    mode: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct KnowledgeLogQuery {
    conversation_id: Option<String>,
    message_id: Option<String>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct KnowledgeSearchRequest {
    #[serde(default)]
    query: String,
    risk_type: Option<String>,
    conversation_id: Option<String>,
    message_id: Option<String>,
    limit: Option<i64>,
}

#[cfg(test)]
mod runtime_path_migration_tests {
    use std::fs;

    use super::*;

    #[test]
    fn legacy_runtime_paths_and_identifiers_are_migrated() {
        let temporary = tempfile::tempdir().unwrap();
        let legacy_sessions = temporary.path().join("data/pi-sessions");
        let current_sessions = temporary.path().join("data/agent-sessions");
        fs::create_dir_all(&legacy_sessions).unwrap();
        fs::write(legacy_sessions.join("session.json"), "legacy").unwrap();

        let skills = temporary.path().join("skills");
        let legacy_plantask = skills.join(".pi/plantask");
        let current_plantask = skills.join(".agent/plantask");
        fs::create_dir_all(&legacy_plantask).unwrap();
        fs::create_dir_all(&current_plantask).unwrap();
        fs::write(legacy_plantask.join("task-a.json"), "legacy").unwrap();
        fs::write(legacy_plantask.join("conflict.json"), "legacy").unwrap();
        fs::write(current_plantask.join("conflict.json"), "current").unwrap();

        let mut config = AppConfig {
            source_path: Some(temporary.path().join("config.yaml")),
            ..AppConfig::default()
        };
        config.agent_runtime.engine = "pi".into();
        config.agent_runtime.session_dir = Some(legacy_sessions.to_string_lossy().into_owned());

        let mut runtime = serde_yaml::Mapping::new();
        runtime.insert(
            serde_yaml::Value::String("engine".into()),
            serde_yaml::Value::String("pi".into()),
        );
        runtime.insert(
            serde_yaml::Value::String("session_dir".into()),
            serde_yaml::Value::String(legacy_sessions.to_string_lossy().into_owned()),
        );
        let mut multi_agent_runtime = serde_yaml::Mapping::new();
        multi_agent_runtime.insert(
            serde_yaml::Value::String("plantask_rel_dir".into()),
            serde_yaml::Value::String(".pi/plantask".into()),
        );
        let mut multi_agent = serde_yaml::Mapping::new();
        multi_agent.insert(
            serde_yaml::Value::String("runtime".into()),
            serde_yaml::Value::Mapping(multi_agent_runtime),
        );
        let mut document = serde_yaml::Mapping::new();
        document.insert(
            serde_yaml::Value::String("skills_dir".into()),
            serde_yaml::Value::String(skills.to_string_lossy().into_owned()),
        );
        document.insert(
            serde_yaml::Value::String("agent_runtime".into()),
            serde_yaml::Value::Mapping(runtime),
        );
        document.insert(
            serde_yaml::Value::String("multi_agent".into()),
            serde_yaml::Value::Mapping(multi_agent),
        );
        let mut document = serde_yaml::Value::Mapping(document);

        migrate_legacy_runtime_paths(&mut config, &mut document);

        assert_eq!(config.agent_runtime.engine, "rust");
        assert_eq!(
            config.agent_runtime.session_dir.as_deref(),
            Some(current_sessions.to_string_lossy().as_ref())
        );
        assert_eq!(
            document
                .get("agent_runtime")
                .and_then(|value| value.get("engine"))
                .and_then(serde_yaml::Value::as_str),
            Some("rust")
        );
        assert_eq!(
            document
                .get("agent_runtime")
                .and_then(|value| value.get("session_dir"))
                .and_then(serde_yaml::Value::as_str),
            Some(current_sessions.to_string_lossy().as_ref())
        );
        assert_eq!(
            document
                .get("multi_agent")
                .and_then(|value| value.get("runtime"))
                .and_then(|value| value.get("plantask_rel_dir"))
                .and_then(serde_yaml::Value::as_str),
            Some(".agent/plantask")
        );
        assert!(current_sessions.join("session.json").is_file());
        assert!(!legacy_sessions.exists());
        assert!(current_plantask.join("task-a.json").is_file());
        assert_eq!(
            fs::read_to_string(current_plantask.join("conflict.json")).unwrap(),
            "current"
        );
        assert_eq!(
            fs::read_to_string(legacy_plantask.join("conflict.json")).unwrap(),
            "legacy"
        );
    }

    #[tokio::test]
    async fn app_state_clones_share_runtime_service() {
        // Regression guard for the ~1GB router() blowup: axum clones the
        // state per route (layers/with_state) and per request, so cloning
        // AppState must share, not deep-copy, the runtime/tool catalog.
        let temporary = tempfile::tempdir().unwrap();
        let mut config = AppConfig::default();
        config.database.path = temporary
            .path()
            .join("conversations.db")
            .to_string_lossy()
            .into_owned();
        config.agent.workspace_root_dir = temporary
            .path()
            .join("workspace")
            .to_string_lossy()
            .into_owned();
        config.security.tools_dir = temporary
            .path()
            .join("tools")
            .to_string_lossy()
            .into_owned();
        let state = AppState::new(config).await.unwrap();
        let clones: Vec<AppState> = (0..64).map(|_| state.clone()).collect();
        for clone in &clones {
            assert!(Arc::ptr_eq(&clone.shared, &state.shared));
            assert!(Arc::ptr_eq(&clone.runtime, &state.runtime));
        }
        // Building the full router must not retain a state copy per route
        // beyond the shared Arcs.
        let _router = router(state);
    }

    #[test]
    fn path_component_rewrite_only_touches_exact_legacy_segments() {
        assert_eq!(
            rewrite_path_component("data/pi-sessions", "pi-sessions", "agent-sessions").as_deref(),
            Some("data/agent-sessions")
        );
        assert_eq!(
            rewrite_path_component(".pi/plantask", ".pi", ".agent").as_deref(),
            Some(".agent/plantask")
        );
        assert_eq!(
            rewrite_path_component("data/pi-sessions-backup", "pi-sessions", "agent-sessions"),
            None
        );
    }

    #[test]
    fn pagination_semantics_clamp_upper_bound_not_fallback() {
        // 超上限钳制到上限，不回退默认值（漏洞 limit=200 -> 100 而非 20）。
        assert_eq!(normalize_limit(Some(200), 20, 100), 100);
        assert_eq!(normalize_limit(Some(10_000), 50, 500), 500);
        // 缺失/非正用默认值；正常值原样。
        assert_eq!(normalize_limit(None, 20, 100), 20);
        assert_eq!(normalize_limit(Some(0), 20, 100), 20);
        assert_eq!(normalize_limit(Some(-5), 50, 500), 50);
        assert_eq!(normalize_limit(Some(30), 20, 100), 30);
        assert_eq!(normalize_offset(None), 0);
        assert_eq!(normalize_offset(Some(-1)), 0);
        assert_eq!(normalize_offset(Some(40)), 40);
        assert_eq!(normalize_page(None), 1);
        assert_eq!(normalize_page(Some(0)), 1);
        assert_eq!(normalize_page(Some(-3)), 1);
        assert_eq!(normalize_page(Some(3)), 3);
        assert_eq!(page_offset(3, 20), 40);
        assert_eq!(page_offset(i64::MAX, 100), i64::MAX);
    }

    #[test]
    fn body_limit_for_path_keeps_explicit_route_limits() {
        assert_eq!(body_limit_for_path("/api/projects"), 2 * 1024 * 1024);
        assert_eq!(
            body_limit_for_path("/api/config/backup/inspect"),
            50 * 1024 * 1024 * 1024
        );
        assert_eq!(
            body_limit_for_path("/api/workflow-package-inspections"),
            10 * 1024 * 1024
        );
        assert_eq!(
            body_limit_for_path("/api/plugins/gateway/abc"),
            64 * 1024 * 1024
        );
    }
}
