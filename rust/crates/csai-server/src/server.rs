use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::body::Body;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_stream::wrappers::ReceiverStream;
use tokio::sync::watch;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::services::ServeDir;

use crate::auth::{AuthError, AuthService, Session, hash_password};
use crate::assets::{Asset, AssetBulkPatch, AssetFilter};
use crate::batch::{BatchQueueFilter, NewBatchQueue};
use crate::config::AppConfig;
use crate::db::{AgentRunRecord, Conversation, Database, DatabaseError};
use crate::hitl::{
    HitlConversationConfig, HitlFilter, normalize_default_mode, normalize_mode, normalize_reviewer,
};
use crate::operations::AuditFilter;
use crate::projects::{ProjectFactUpdate, ProjectUpdate};
use crate::runtime::{
    ChatRequest, ChatResponse, MissionRequest, RunCompletion, RuntimeService, RuntimeServiceError,
    StartChatOutcome,
};
use crate::rbac::permission_catalog;
use crate::vulnerabilities::{
    Vulnerability, VulnerabilityFilter, VulnerabilityUpdate,
};

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub config_path: Option<PathBuf>,
    pub config_document: Arc<RwLock<serde_yaml::Value>>,
    pub db: Database,
    pub auth: AuthService,
    pub runtime: RuntimeService,
    pub external_mcp: crate::external_mcp::ExternalMcpManager,
    pub tool_guard: crate::tool_guard::ToolGuardState,
    pub web_search: crate::web_search::WebSearchState,
    pub lifecycle: ServerLifecycle,
    pub metrics: crate::metrics::RuntimeMetrics,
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
    pub async fn new(config: AppConfig) -> Result<Self, ServerBuildError> {
        let db = Database::connect(&config.database.path).await?;
        let auth = AuthService::new(
            db.clone(),
            config.auth.session_duration_hours,
            config.version.clone(),
        );
        let config_path = config.source_path.clone();
        let config_document = load_config_document(&config, config_path.as_deref());
        let tool_guard_config = config_document
            .get("tool_guard")
            .cloned()
            .and_then(|value| serde_yaml::from_value(value).ok())
            .unwrap_or_else(crate::tool_guard::ToolGuardConfig::default_policy);
        let web_search_config = config_document
            .get("web_search")
            .cloned()
            .and_then(|value| serde_yaml::from_value(value).ok())
            .unwrap_or_default();
        let config_document = Arc::new(RwLock::new(config_document));
        let external_mcp = crate::external_mcp::ExternalMcpManager::default();
        let tool_guard = crate::tool_guard::ToolGuardState::new(tool_guard_config);
        let web_search = crate::web_search::WebSearchState::new(web_search_config);
        let runtime = RuntimeService::new(
            &config,
            db.clone(),
            config_document.clone(),
            tool_guard.clone(),
            web_search.clone(),
            external_mcp.clone(),
        )
        .await?;
        Ok(Self {
            config,
            config_path,
            config_document,
            db,
            auth,
            runtime,
            external_mcp,
            tool_guard,
            web_search,
            lifecycle: ServerLifecycle::new(),
            metrics: crate::metrics::RuntimeMetrics::new(),
        })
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
            Self::PreconditionRequired(message) => {
                (StatusCode::PRECONDITION_REQUIRED, message)
            }
            Self::ServiceUnavailable(message) => (StatusCode::SERVICE_UNAVAILABLE, message),
            Self::Internal(message) => (StatusCode::INTERNAL_SERVER_ERROR, message),
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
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

impl FromRequestParts<AppState> for Authenticated {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let token = bearer_token(parts).ok_or_else(|| ApiError::Unauthorized("session invalid".into()))?;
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
    let webshell =
        crate::webshell::router().route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::webshell::require_permission,
        ));
    let plugin =
        crate::plugin::router().route_layer(axum::middleware::from_fn_with_state(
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
        .route(
            "/api/config",
            get(get_config).put(update_config),
        )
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
        .route(
            "/api/config/backup",
            get(crate::backup::backup_status),
        )
        .route(
            "/api/config/backup/export",
            post(crate::backup::export_backup),
        )
        .route(
            "/api/config/backup/inspect",
            post(crate::backup::inspect_backup).layer(
                axum::extract::DefaultBodyLimit::max(50 * 1024 * 1024 * 1024),
            ),
        )
        .route("/api/evidence", get(crate::evidence::list_evidence))
        .route(
            "/api/evidence/review",
            get(crate::evidence::review_timeline),
        )
        .route(
            "/api/evidence/request",
            post(crate::evidence::send_request),
        )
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
            post(crate::evidence::bind_evidence),
        )
        .route(
            "/api/tool-guard",
            get(crate::tool_guard::get_tool_guard)
                .put(crate::tool_guard::update_tool_guard),
        )
        .route(
            "/api/tool-guard/test",
            post(crate::tool_guard::test_tool_guard),
        )
        .route(
            "/api/config/web-search",
            get(crate::web_search::get_web_search)
                .put(crate::web_search::update_web_search),
        )
        .route(
            "/api/config/web-search/test",
            post(crate::web_search::test_web_search),
        )
        .route("/api/fofa/search", post(crate::fofa::search))
        .route(
            "/api/fofa/parse",
            post(crate::fofa::parse_natural_language),
        )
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
        .route(
            "/api/asm/tasks/{id}/results",
            get(crate::asm::task_results),
        )
        .route(
            "/api/asm/tasks/{id}/results/detail",
            get(crate::asm::task_result_detail),
        )
        .route(
            "/api/asm/tasks/{id}/results/sync",
            post(crate::asm::sync_task),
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
        .route(
            "/api/projects",
            get(list_projects).post(create_project),
        )
        .route(
            "/api/projects/{id}",
            get(get_project)
                .put(update_project)
                .delete(delete_project),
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
        .route(
            "/api/vulnerabilities/stats",
            get(vulnerability_stats),
        )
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
        .route(
            "/api/knowledge/categories",
            get(knowledge_categories),
        )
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
        .route(
            "/api/knowledge/index-status",
            get(knowledge_index_status),
        )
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
            get(get_hitl_default_config).put(update_hitl_default_reviewer),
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
        .route(
            "/api/batch-tasks/{queue_id}/start",
            post(start_batch_queue),
        )
        .route(
            "/api/batch-tasks/{queue_id}/rerun",
            post(rerun_batch_queue),
        )
        .route(
            "/api/batch-tasks/{queue_id}/pause",
            post(pause_batch_queue),
        )
        .route(
            "/api/batch-tasks/{queue_id}/metadata",
            axum::routing::put(update_batch_queue_metadata),
        )
        .route(
            "/api/batch-tasks/{queue_id}/schedule",
            axum::routing::put(update_batch_queue_schedule),
        )
        .route(
            "/api/batch-tasks/{queue_id}/schedule-enabled",
            axum::routing::put(set_batch_queue_schedule_enabled),
        )
        .route(
            "/api/batch-tasks/{queue_id}/tasks",
            post(add_batch_task),
        )
        .route(
            "/api/batch-tasks/{queue_id}/tasks/{task_id}",
            axum::routing::put(update_batch_task).delete(delete_batch_task),
        )
        .route(
            "/api/batch-tasks/{queue_id}/tasks/{task_id}/run",
            post(run_single_batch_task),
        )
        .route("/api/agent", post(runtime_chat))
        .route("/api/eino-agent", post(runtime_chat))
        .route("/api/agent/runs", post(start_runtime_run))
        .route("/api/multi-agent/runs", post(start_runtime_run))
        .route("/api/eino-agent/runs", post(start_runtime_run))
        .route("/api/agent/runs/{run_id}", get(runtime_run_status))
        .route("/api/multi-agent/runs/{run_id}", get(runtime_run_status))
        .route("/api/eino-agent/runs/{run_id}", get(runtime_run_status))
        .route("/api/runtime/chat", post(runtime_chat))
        .route("/api/agent/stream", post(runtime_stream))
        .route("/api/eino-agent/stream", post(runtime_stream))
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
        .layer(cors)
        .with_state(state)
}

async fn api_docs_redirect() -> Response {
    (
        StatusCode::FOUND,
        [(axum::http::header::LOCATION, "/#/api-docs")],
    )
        .into_response()
}

async fn api_route_not_found() -> ApiError {
    ApiError::NotFound("API route not found".into())
}

async fn spa_index(State(state): State<AppState>, method: Method) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let index = PathBuf::from(&state.config.server.static_dir)
        .join("app")
        .join("index.html");
    match tokio::fs::read(index).await {
        Ok(body) => Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "text/html; charset=utf-8")
            .header(CACHE_CONTROL, "no-cache")
            .body(Body::from(body))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(_) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "frontend static assets are not installed"})),
        )
            .into_response(),
    }
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok", "backend": "rust" }))
}

async fn readiness(State(state): State<AppState>) -> Response {
    let database_ready = sqlx::query_scalar::<_, i64>("SELECT 1")
        .fetch_one(state.db.pool())
        .await
        .is_ok();
    if database_ready {
        (
            StatusCode::OK,
            Json(json!({
                "status": "ready",
                "backend": "rust",
                "database": "ok"
            })),
        )
            .into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "status": "not_ready",
                "backend": "rust",
                "database": "unavailable"
            })),
        )
            .into_response()
    }
}

async fn login(
    State(state): State<AppState>,
    Json(payload): Json<LoginRequest>,
) -> Result<Json<Value>, ApiError> {
    let session = state
        .auth
        .login(&payload.username, &payload.password)
        .await
        .map_err(login_error)?;
    Ok(Json(session_json(&state, &session, true)))
}

async fn logout(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Json<Value> {
    state.auth.logout(&authenticated.0.token).await;
    Json(json!({ "message": "已退出登录" }))
}

async fn validate(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Json<Value> {
    Json(session_json(&state, &authenticated.0, true))
}

async fn change_password(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<ChangePasswordRequest>,
) -> Result<Json<Value>, ApiError> {
    state
        .auth
        .change_password(
            &authenticated.0,
            &payload.old_password,
            &payload.new_password,
        )
        .await
        .map_err(|error| match error {
            AuthError::WeakPassword | AuthError::SamePassword | AuthError::WrongPassword => {
                ApiError::BadRequest(error.to_string())
            }
            _ => ApiError::Internal("failed to update password".into()),
        })?;
    Ok(Json(json!({ "message": "密码已更新，请使用新密码重新登录" })))
}

async fn rbac_me(authenticated: Authenticated) -> Json<Value> {
    let session = authenticated.0;
    Json(json!({
        "user": session.user,
        "roles": session.roles,
        "permissions": session.permissions,
        "permission_scopes": session.permission_scopes,
        "scope": session.scope,
    }))
}

async fn rbac_metadata(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:read")?;
    let roles = state.db.list_rbac_roles().await?;
    let role_permissions = roles
        .iter()
        .map(|role| (role.id.clone(), role.permissions.clone()))
        .collect::<std::collections::BTreeMap<_, _>>();
    Ok(Json(json!({
        "permissions": permission_catalog(),
        "roles": roles,
        "role_permissions": role_permissions,
        "scopes": ["all", "assigned", "own"],
    })))
}

async fn rbac_list_roles(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:read")?;
    Ok(Json(json!({
        "roles": state.db.list_rbac_roles().await?,
    })))
}

async fn rbac_create_role(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<RbacRoleRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    let role = state
        .db
        .create_rbac_role(
            &payload.name,
            &payload.description,
            &payload.scope,
            &payload.permissions,
        )
        .await?;
    Ok(Json(json!({ "role": role })))
}

async fn rbac_update_role(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<RbacRoleRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    if state.db.get_rbac_role(&id).await?.is_none() {
        return Err(ApiError::NotFound("role not found".into()));
    }
    let role = state
        .db
        .update_rbac_role(
            &id,
            &payload.name,
            &payload.description,
            &payload.scope,
            &payload.permissions,
        )
        .await?;
    revoke_role_sessions(&state, &id).await?;
    Ok(Json(json!({ "role": role })))
}

async fn rbac_delete_role(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    let role = state
        .db
        .get_rbac_role(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound("role not found".into()))?;
    if role.is_system {
        return Err(ApiError::BadRequest(
            "system role cannot be deleted".into(),
        ));
    }
    let assigned_users = users_for_role(&state, &id).await?;
    state.db.delete_rbac_role(&id).await?;
    for user_id in assigned_users {
        state.auth.revoke_user_sessions(&user_id).await;
    }
    Ok(Json(json!({ "success": true })))
}

async fn rbac_list_users(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:read")?;
    Ok(Json(json!({
        "users": state.db.list_rbac_users().await?,
    })))
}

async fn rbac_create_user(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<CreateRbacUserRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    let password_hash = hash_password(&payload.password).map_err(password_error)?;
    let enabled = payload.enabled.unwrap_or(true);
    let display_name = if payload.display_name.trim().is_empty() {
        payload.username.trim().to_ascii_lowercase()
    } else {
        payload.display_name
    };
    let user = state
        .db
        .create_rbac_user(
            &payload.username,
            &display_name,
            &password_hash,
            enabled,
            &payload.roles,
        )
        .await?;
    Ok(Json(json!({ "user": user })))
}

async fn rbac_update_user(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<UpdateRbacUserRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    let existing = state
        .db
        .get_rbac_user(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound("user not found".into()))?;
    if existing.is_builtin
        && payload
            .roles
            .as_ref()
            .is_some_and(|roles| !roles.iter().any(|role| role == "builtin-admin"))
    {
        return Err(ApiError::BadRequest(
            "built-in administrator must retain the builtin-admin role".into(),
        ));
    }
    let password_hash = match payload.password.as_deref().map(str::trim) {
        Some(password) if !password.is_empty() => {
            Some(hash_password(password).map_err(password_error)?)
        }
        _ => None,
    };
    let display_name = payload
        .display_name
        .unwrap_or_else(|| existing.display_name.clone());
    let user = state
        .db
        .update_rbac_user(
            &id,
            &display_name,
            payload.enabled,
            payload.roles.as_deref(),
        )
        .await?;
    if let Some(password_hash) = password_hash {
        state.db.update_password_hash(&id, &password_hash).await?;
    }
    state.auth.revoke_user_sessions(&id).await;
    Ok(Json(json!({ "user": user })))
}

async fn rbac_delete_user(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    if state.db.get_rbac_user(&id).await?.is_none() {
        return Err(ApiError::NotFound("user not found".into()));
    }
    state.db.delete_rbac_user(&id).await?;
    state.auth.revoke_user_sessions(&id).await;
    Ok(Json(json!({ "success": true })))
}

async fn rbac_list_assignments(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<RbacAssignmentQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:read")?;
    Ok(Json(json!({
        "assignments": state
            .db
            .list_rbac_assignments(query.user_id.as_deref().unwrap_or(""))
            .await?,
    })))
}

async fn rbac_assign_resource(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<AssignResourceRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    let mut resource_ids = payload.resource_ids;
    if let Some(resource_id) = payload.resource_id
        && !resource_id.trim().is_empty()
    {
        resource_ids.push(resource_id);
    }
    let requested = resource_ids.len();
    let (created, detected_types) = state
        .db
        .assign_rbac_resources(
            payload.user_id.trim(),
            payload.resource_type.trim(),
            &resource_ids,
            payload.auto_detect,
        )
        .await?;
    Ok(Json(json!({
        "success": true,
        "requested": requested,
        "created": created,
        "skipped": requested.saturating_sub(created as usize),
        "detected_types": if payload.auto_detect {
            json!(detected_types)
        } else {
            Value::Null
        },
    })))
}

async fn rbac_delete_assignment(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    state.db.delete_rbac_assignment(&id).await?;
    Ok(Json(json!({ "success": true })))
}

async fn rbac_list_resources(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<RbacResourcesQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:read")?;
    let limit = query.limit.unwrap_or(50).clamp(1, 50);
    let offset = query.offset.unwrap_or(0).max(0);
    let (mut resources, total) = state
        .db
        .list_rbac_resources(
            query.resource_type.as_deref().unwrap_or(""),
            query.q.as_deref().unwrap_or(""),
            limit,
            offset,
        )
        .await?;
    let has_more = resources.len() > limit as usize;
    resources.truncate(limit as usize);
    Ok(Json(json!({
        "resources": resources,
        "has_more": has_more,
        "limit": limit,
        "offset": offset,
        "total": total,
    })))
}

fn password_error(error: AuthError) -> ApiError {
    match error {
        AuthError::WeakPassword => ApiError::BadRequest(error.to_string()),
        _ => ApiError::Internal("failed to hash password".into()),
    }
}

async fn users_for_role(state: &AppState, role_id: &str) -> Result<Vec<String>, ApiError> {
    Ok(state
        .db
        .list_rbac_users()
        .await?
        .iter()
        .filter_map(|user| {
            if user.roles.iter().any(|role| role == role_id) {
                Some(user.id.clone())
            } else {
                None
            }
        })
        .collect())
}

async fn revoke_role_sessions(state: &AppState, role_id: &str) -> Result<(), ApiError> {
    for user_id in users_for_role(state, role_id).await? {
        state.auth.revoke_user_sessions(&user_id).await;
    }
    Ok(())
}

const SENSITIVE_CONFIG_KEYS: &[&str] = &[
    "api_key",
    "secret",
    "password",
    "token",
    "access_token",
    "refresh_token",
    "service_token",
    "webhook_secret",
];

const CONFIG_UPDATE_ALLOWLIST: &[&str] = &[
    "proxy",
    "agent_runtime",
    "ai",
    "openai",
    "vision",
    "fofa",
    "zoomeye",
    "quake",
    "shodan",
    "mcp",
    "agent",
    "hitl",
    "knowledge",
    "robots",
    "multi_agent",
    "c2",
    "storage",
];

fn load_config_document(
    config: &AppConfig,
    path: Option<&std::path::Path>,
) -> serde_yaml::Value {
    if let Some(path) = path
        && let Ok(content) = std::fs::read_to_string(path)
        && !content.trim().is_empty()
        && let Ok(document) = serde_yaml::from_str::<serde_yaml::Value>(&content)
    {
        return document;
    }
    serde_yaml::to_value(config).unwrap_or_else(|_| serde_yaml::Value::Mapping(Default::default()))
}

fn is_sensitive_config_key(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase();
    SENSITIVE_CONFIG_KEYS
        .iter()
        .any(|sensitive| normalized == *sensitive || normalized.ends_with(&format!("_{sensitive}")))
}

fn is_masked_secret(value: &str) -> bool {
    value == "***"
        || value == "********"
        || value == "••••"
        || value.starts_with("••••")
        || value == "[REDACTED]"
}

fn mask_config_value(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                if is_sensitive_config_key(key) {
                    if child.is_string() {
                        *child = json!("***");
                    }
                } else {
                    mask_config_value(child);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                mask_config_value(item);
            }
        }
        _ => {}
    }
}

fn yaml_to_masked_json(value: &serde_yaml::Value) -> serde_json::Value {
    let mut value = serde_json::to_value(value).unwrap_or(serde_json::Value::Null);
    mask_config_value(&mut value);
    value
}

fn merge_config_value(
    target: &mut serde_yaml::Value,
    incoming: serde_yaml::Value,
    key: Option<&str>,
) {
    if key.is_some_and(is_sensitive_config_key)
        && incoming
            .as_str()
            .is_some_and(is_masked_secret)
    {
        return;
    }
    match (target, incoming) {
        (serde_yaml::Value::Mapping(target), serde_yaml::Value::Mapping(incoming)) => {
            for (child_key, child_value) in incoming {
                let child_name = child_key.as_str();
                if let Some(existing) = target.get_mut(&child_key) {
                    merge_config_value(existing, child_value, child_name);
                } else if !child_name.is_some_and(is_sensitive_config_key)
                    || !child_value.as_str().is_some_and(is_masked_secret)
                {
                    target.insert(child_key, child_value);
                }
            }
        }
        (target, incoming) => *target = incoming,
    }
}

fn slug_ai_channel_id(raw: &str) -> String {
    let normalized = raw.trim().to_ascii_lowercase().replace('_', "-");
    let mut slug = String::with_capacity(normalized.len());
    let mut last_dash = false;
    for character in normalized.chars() {
        if character.is_ascii_lowercase() || character.is_ascii_digit() {
            slug.push(character);
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    slug.trim_matches('-').to_owned()
}

fn normalize_ai_channel_id(raw: &str) -> String {
    let slug = slug_ai_channel_id(raw);
    if slug.is_empty() {
        "default".into()
    } else {
        slug
    }
}

fn is_valid_ai_channel_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !id.contains("--")
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn ensure_ai_default_channel(
    ai: &mut serde_yaml::Mapping,
    openai: Option<&serde_yaml::Value>,
) {
    let default_id = normalize_ai_channel_id(
        ai.get("default_channel")
            .and_then(serde_yaml::Value::as_str)
            .unwrap_or_default(),
    );
    ai.insert(
        serde_yaml::Value::String("default_channel".into()),
        serde_yaml::Value::String(default_id.clone()),
    );
    if !ai.get("channels").is_some_and(serde_yaml::Value::is_mapping) {
        ai.insert(
            serde_yaml::Value::String("channels".into()),
            serde_yaml::Value::Mapping(Default::default()),
        );
    }
    let channels = ai
        .get_mut("channels")
        .and_then(serde_yaml::Value::as_mapping_mut)
        .expect("channels mapping inserted above");
    if channels.contains_key(default_id.as_str()) {
        return;
    }
    let mut channel = serde_yaml::Mapping::new();
    channel.insert(
        serde_yaml::Value::String("name".into()),
        serde_yaml::Value::String("Default".into()),
    );
    if let Some(openai) = openai.and_then(serde_yaml::Value::as_mapping) {
        for key in [
            "provider",
            "api_key",
            "base_url",
            "model",
            "context_window",
            "max_completion_tokens",
            "headers",
        ] {
            if let Some(value) = openai.get(key) {
                channel.insert(serde_yaml::Value::String(key.into()), value.clone());
            }
        }
    }
    channels.insert(
        serde_yaml::Value::String(default_id),
        serde_yaml::Value::Mapping(channel),
    );
}

fn yaml_channel_name(channel: &serde_yaml::Value) -> Option<&str> {
    channel
        .as_mapping()
        .and_then(|mapping| mapping.get("name"))
        .and_then(serde_yaml::Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

fn ai_channel_in_use(
    channel_id: &str,
    channels: &serde_yaml::Mapping,
    references: &[String],
) -> bool {
    let normalized_id = normalize_ai_channel_id(channel_id);
    let channel_name = channels
        .get(channel_id)
        .and_then(yaml_channel_name)
        .map(str::to_ascii_lowercase);
    references.iter().any(|reference| {
        let trimmed = reference.trim();
        if trimmed.is_empty() {
            return false;
        }
        if trimmed.eq_ignore_ascii_case(channel_id)
            || normalize_ai_channel_id(trimmed) == normalized_id
        {
            return true;
        }
        channel_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(trimmed))
    })
}

fn apply_ai_channel_fields(
    channel: &mut serde_yaml::Mapping,
    fields: &serde_json::Map<String, Value>,
    creating: bool,
) -> Result<(), ApiError> {
    let previous = ["model", "base_url", "provider"].map(|key| {
        channel
            .get(key)
            .and_then(serde_yaml::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned()
    });
    for key in [
        "name",
        "provider",
        "base_url",
        "api_key",
        "model",
        "context_profile",
    ] {
        let Some(raw) = fields.get(key) else {
            continue;
        };
        let Some(value) = raw.as_str() else {
            return Err(ApiError::BadRequest(format!("{key} 必须是字符串")));
        };
        let value = value.trim();
        if key == "api_key" && is_masked_secret(value) {
            if creating {
                return Err(ApiError::BadRequest("新建通道不能使用掩码密钥".into()));
            }
            continue;
        }
        if key == "context_profile"
            && !value.is_empty()
            && !["auto", "local_auto", "local", "economy", "custom"]
                .iter()
                .any(|profile| value.eq_ignore_ascii_case(profile))
        {
            return Err(ApiError::BadRequest(
                "context_profile 只支持 auto、economy、custom、local 或 local_auto".into(),
            ));
        }
        channel.insert(
            serde_yaml::Value::String(key.into()),
            serde_yaml::Value::String(value.to_owned()),
        );
    }

    if let Some(raw) = fields.get("image_input") {
        let Some(value) = raw.as_str() else {
            return Err(ApiError::BadRequest("image_input 必须是字符串".into()));
        };
        let normalized = match value.trim() {
            "" | "auto" => "",
            "enabled" | "disabled" => value.trim(),
            _ => {
                return Err(ApiError::BadRequest(
                    "图片输入模式仅支持 auto、enabled 或 disabled".into(),
                ));
            }
        };
        channel.insert(
            serde_yaml::Value::String("image_input".into()),
            serde_yaml::Value::String(normalized.into()),
        );
    } else {
        let changed = ["model", "base_url", "provider"]
            .iter()
            .zip(previous)
            .any(|(key, old)| {
                fields
                    .get(*key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .is_some_and(|new| new != old)
            });
        if changed {
            channel.remove("image_input");
        }
    }

    for key in [
        "context_window",
        "max_total_tokens",
        "max_completion_tokens",
    ] {
        let Some(raw) = fields.get(key) else {
            continue;
        };
        let Some(value) = raw
            .as_i64()
            .or_else(|| raw.as_u64().and_then(|value| i64::try_from(value).ok()))
        else {
            return Err(ApiError::BadRequest(format!("{key} 必须是非负整数")));
        };
        if value < 0 {
            return Err(ApiError::BadRequest(format!("{key} 不能为负数")));
        }
        channel.insert(
            serde_yaml::Value::String(key.into()),
            serde_yaml::Value::Number(serde_yaml::Number::from(value)),
        );
    }
    Ok(())
}

fn apply_ai_channel_update(
    document: &mut serde_yaml::Value,
    payload: &Value,
) -> Result<(), ApiError> {
    let object = payload
        .as_object()
        .ok_or_else(|| ApiError::BadRequest("ai_channel 必须是 JSON 对象".into()))?;
    let create = object
        .get("create")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let delete = object
        .get("delete")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let make_default = object
        .get("make_default")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let channel_id = object
        .get("channel_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let openai = document.get("openai").cloned();
    let failover_references = [
        document
            .get("multi_agent")
            .and_then(|value| value.get("runtime"))
            .and_then(|value| value.get("model_failover_channels")),
        document
            .get("multi_agent")
            .and_then(|value| value.get("model_failover_channels")),
    ]
    .into_iter()
    .flatten()
    .filter_map(serde_yaml::Value::as_sequence)
    .flatten()
    .filter_map(serde_yaml::Value::as_str)
    .map(str::to_owned)
    .collect::<Vec<_>>();
    let vision_channel_id = document
        .get("vision")
        .and_then(|value| value.get("channel_id"))
        .and_then(serde_yaml::Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();

    let root = document
        .as_mapping_mut()
        .ok_or_else(|| ApiError::Internal("configuration document is invalid".into()))?;
    let ai_value = root
        .entry(serde_yaml::Value::String("ai".into()))
        .or_insert_with(|| serde_yaml::Value::Mapping(Default::default()));
    if !ai_value.is_mapping() {
        *ai_value = serde_yaml::Value::Mapping(Default::default());
    }
    let ai = ai_value.as_mapping_mut().expect("ai mapping checked above");
    if !ai.get("channels").is_some_and(serde_yaml::Value::is_mapping) {
        ai.insert(
            serde_yaml::Value::String("channels".into()),
            serde_yaml::Value::Mapping(Default::default()),
        );
    }

    if delete {
        let has_edits = object
            .keys()
            .any(|key| {
                !matches!(
                    key.as_str(),
                    "channel_id" | "delete" | "create" | "make_default"
                )
            });
        if create || make_default || has_edits {
            return Err(ApiError::BadRequest(
                "删除通道不能与新建、编辑或设为默认同时提交".into(),
            ));
        }
        let channels = ai
            .get("channels")
            .and_then(serde_yaml::Value::as_mapping)
            .expect("channels mapping ensured above");
        if channel_id.is_empty() || !channels.contains_key(channel_id.as_str()) {
            return Err(ApiError::BadRequest(
                "通道已不存在，请刷新配置后重试".into(),
            ));
        }
        if channels.len() <= 1 {
            return Err(ApiError::BadRequest("至少需要保留一个模型通道".into()));
        }
        let default_id = ai
            .get("default_channel")
            .and_then(serde_yaml::Value::as_str)
            .unwrap_or_default();
        if normalize_ai_channel_id(&channel_id) == normalize_ai_channel_id(default_id) {
            return Err(ApiError::BadRequest(
                "请先将其他通道设为默认，再删除此通道".into(),
            ));
        }
        if ai_channel_in_use(&channel_id, channels, &failover_references) {
            return Err(ApiError::BadRequest(
                "此通道已用于模型故障切换，请先将它从 model_failover_channels 中移除".into(),
            ));
        }
        if !vision_channel_id.is_empty()
            && normalize_ai_channel_id(&vision_channel_id)
                == normalize_ai_channel_id(&channel_id)
        {
            return Err(ApiError::BadRequest(
                "此通道已用于视觉分析，请先在视觉分析中切换其他通道".into(),
            ));
        }
        let channels = ai
            .get_mut("channels")
            .and_then(serde_yaml::Value::as_mapping_mut)
            .expect("channels mapping ensured above");
        channels.remove(channel_id.as_str());
        return Ok(());
    }

    if create {
        if !is_valid_ai_channel_id(&channel_id) {
            return Err(ApiError::BadRequest(
                "通道 ID 仅支持小写字母、数字和分隔用的单个连字符".into(),
            ));
        }
        if !object
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|model| !model.trim().is_empty())
        {
            return Err(ApiError::BadRequest("请填写模型名称".into()));
        }
        ensure_ai_default_channel(ai, openai.as_ref());
        let channels = ai
            .get("channels")
            .and_then(serde_yaml::Value::as_mapping)
            .expect("channels mapping ensured above");
        if channels.keys().any(|key| {
            key.as_str()
                .is_some_and(|existing| normalize_ai_channel_id(existing) == channel_id)
        }) {
            return Err(ApiError::BadRequest(format!("通道 ID {channel_id} 已存在")));
        }
        let mut channel = serde_yaml::Mapping::new();
        apply_ai_channel_fields(&mut channel, object, true)?;
        let channels = ai
            .get_mut("channels")
            .and_then(serde_yaml::Value::as_mapping_mut)
            .expect("channels mapping ensured above");
        channels.insert(
            serde_yaml::Value::String(channel_id.clone()),
            serde_yaml::Value::Mapping(channel),
        );
        if make_default {
            ai.insert(
                serde_yaml::Value::String("default_channel".into()),
                serde_yaml::Value::String(channel_id),
            );
        }
        return Ok(());
    }

    let target_id = if channel_id.is_empty() {
        let channels = ai
            .get("channels")
            .and_then(serde_yaml::Value::as_mapping)
            .expect("channels mapping ensured above");
        if !channels.is_empty() {
            return Err(ApiError::BadRequest(
                "通道已不存在，请刷新配置后重试".into(),
            ));
        }
        ensure_ai_default_channel(ai, openai.as_ref());
        ai.get("default_channel")
            .and_then(serde_yaml::Value::as_str)
            .unwrap_or("default")
            .to_owned()
    } else {
        channel_id
    };
    let channels = ai
        .get("channels")
        .and_then(serde_yaml::Value::as_mapping)
        .expect("channels mapping ensured above");
    if !channels.contains_key(target_id.as_str()) {
        return Err(ApiError::BadRequest(
            "通道已不存在，请刷新配置后重试".into(),
        ));
    }
    let channel = ai
        .get_mut("channels")
        .and_then(serde_yaml::Value::as_mapping_mut)
        .and_then(|channels| channels.get_mut(target_id.as_str()))
        .and_then(serde_yaml::Value::as_mapping_mut)
        .ok_or_else(|| ApiError::BadRequest("通道配置格式无效，请刷新配置后重试".into()))?;
    apply_ai_channel_fields(channel, object, false)?;
    if make_default {
        ai.insert(
            serde_yaml::Value::String("default_channel".into()),
            serde_yaml::Value::String(target_id),
        );
    }
    Ok(())
}

pub(crate) fn persist_config_document(
    state: &AppState,
    document: &serde_yaml::Value,
) -> Result<(), ApiError> {
    let serialized = serde_yaml::to_string(document)
        .map_err(|error| ApiError::Internal(format!("failed to serialize configuration: {error}")))?;
    let Some(path) = state.config_path.as_deref() else {
        return Ok(());
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|error| {
            ApiError::Internal(format!("failed to create config directory: {error}"))
        })?;
    }
    if path.exists() {
        std::fs::copy(path, format!("{}.backup", path.display()))
            .map_err(|error| ApiError::Internal(format!("failed to back up configuration: {error}")))?;
    }
    let temporary = PathBuf::from(format!("{}.tmp", path.display()));
    std::fs::write(&temporary, serialized)
        .map_err(|error| ApiError::Internal(format!("failed to write configuration: {error}")))?;
    std::fs::rename(&temporary, path)
        .map_err(|error| ApiError::Internal(format!("failed to replace configuration: {error}")))
}

async fn get_config(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "config:read")?;
    let document = state
        .config_document
        .read()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    Ok(Json(yaml_to_masked_json(&document)))
}

async fn update_config(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "config:write")?;
    let object = payload
        .as_object()
        .ok_or_else(|| ApiError::BadRequest("configuration must be a JSON object".into()))?;
    let incoming = serde_yaml::to_value(&payload)
        .map_err(|error| ApiError::BadRequest(format!("invalid configuration: {error}")))?;
    let serde_yaml::Value::Mapping(incoming_map) = incoming else {
        return Err(ApiError::BadRequest(
            "configuration must be a JSON object".into(),
        ));
    };
    if object.contains_key("ai_channel")
        && (object.contains_key("ai") || object.contains_key("openai"))
    {
        return Err(ApiError::BadRequest(
            "ai_channel 不能与 ai 或 openai 同时更新".into(),
        ));
    }
    let mut document = state
        .config_document
        .write()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    let mut updated = document.clone();
    if !updated.is_mapping() {
        updated = serde_yaml::Value::Mapping(Default::default());
    }
    for (key, value) in incoming_map {
        let Some(name) = key.as_str() else {
            continue;
        };
        if name == "ai_channel" {
            let payload = serde_json::to_value(value).map_err(|error| {
                ApiError::BadRequest(format!("invalid ai_channel update: {error}"))
            })?;
            apply_ai_channel_update(&mut updated, &payload)?;
            continue;
        }
        if !CONFIG_UPDATE_ALLOWLIST.contains(&name) {
            continue;
        }
        let target = updated
            .as_mapping_mut()
            .ok_or_else(|| ApiError::Internal("configuration document is invalid".into()))?;
        if let Some(existing) = target.get_mut(&key) {
            merge_config_value(existing, value, Some(name));
        } else {
            target.insert(key, value);
        }
    }
    persist_config_document(&state, &updated)?;
    *document = updated;
    let response = yaml_to_masked_json(&document);
    drop(document);
    Ok(Json(json!({
        "success": true,
        "restart_required": true,
        "config": response,
        "updated_sections": object.keys().filter(|key| key.as_str() == "ai_channel" || CONFIG_UPDATE_ALLOWLIST.contains(&key.as_str())).collect::<Vec<_>>(),
    })))
}

async fn apply_config(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "config:write")?;
    let document = state
        .config_document
        .read()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    Ok(Json(json!({
        "success": true,
        "restart_required": true,
        "config": yaml_to_masked_json(&document),
    })))
}

async fn config_tools(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "config:read")?;
    let tools = state.runtime.tool_specs();
    Ok(Json(json!({
        "tools": tools,
        "total": tools.len(),
        "total_enabled": tools.len(),
    })))
}

async fn config_tool_schema(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "config:read")?;
    let tool = state
        .runtime
        .tool_specs()
        .iter()
        .find(|tool| tool.name == name)
        .ok_or_else(|| ApiError::NotFound("tool not found".into()))?;
    Ok(Json(json!({
        "name": tool.name,
        "description": tool.description,
        "input_schema": tool.parameters,
    })))
}

async fn project_dashboard_summary(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<ProjectDashboardQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:read")?;
    let fact_limit = query.fact_limit.unwrap_or(5).clamp(1, 50);
    let summary = state
        .db
        .project_dashboard_summary(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            fact_limit,
        )
        .await?;
    let mut value = json!(summary);
    let summaries = state
        .db
        .list_project_summaries(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            50,
        )
        .await?;
    value["projects"] = json!(summaries);
    Ok(Json(value))
}

async fn list_projects(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<ListProjectsQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:read")?;
    let limit = query.limit.unwrap_or(50).clamp(1, 500);
    let offset = query.offset.unwrap_or(0).max(0);
    let status = query.status.unwrap_or_default();
    let search = query.search.unwrap_or_default();
    let (projects, total) = state
        .db
        .list_projects_for_access(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            status.trim(),
            search.trim(),
            limit,
            offset,
        )
        .await?;
    Ok(Json(json!({
        "projects": projects,
        "total": total,
        "limit": limit,
        "offset": offset,
    })))
}

async fn create_project(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<CreateProjectRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:write")?;
    let project = state
        .db
        .create_project(
            &authenticated.0.user.id,
            &payload.name,
            &payload.description,
            &payload.scope_json,
            &payload.lessons_mode,
            &payload.status,
            payload.pinned,
        )
        .await?;
    Ok(Json(json!(project)))
}

async fn get_project(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:read")?;
    ensure_project_access(&state, &authenticated.0, &id).await?;
    let project = state
        .db
        .get_project(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound("项目不存在".into()))?;
    Ok(Json(json!(project)))
}

async fn update_project(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<UpdateProjectRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:write")?;
    ensure_project_access(&state, &authenticated.0, &id).await?;
    if payload
        .name
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        return Err(ApiError::BadRequest("项目名称不能为空".into()));
    }
    let project = state
        .db
        .update_project(
            &id,
            ProjectUpdate {
                name: payload.name,
                description: payload.description,
                scope_json: payload.scope_json,
                lessons_mode: payload.lessons_mode,
                status: payload.status,
                pinned: payload.pinned,
            },
        )
        .await?
        .ok_or_else(|| ApiError::NotFound("项目不存在".into()))?;
    Ok(Json(json!(project)))
}

async fn delete_project(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:delete")?;
    ensure_project_access(&state, &authenticated.0, &id).await?;
    if !state.db.delete_project_records(&id).await? {
        return Err(ApiError::NotFound("项目不存在".into()));
    }
    Ok(Json(json!({ "success": true })))
}

async fn project_stats(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:read")?;
    ensure_project_access(&state, &authenticated.0, &id).await?;
    if state.db.get_project(&id).await?.is_none() {
        return Err(ApiError::NotFound("项目不存在".into()));
    }
    Ok(Json(json!(state.db.project_stats(&id).await?)))
}

async fn project_conversations(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<ProjectConversationsQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:read")?;
    ensure_project_access(&state, &authenticated.0, &id).await?;
    if state.db.get_project(&id).await?.is_none() {
        return Err(ApiError::NotFound("项目不存在".into()));
    }
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let offset = query.offset.unwrap_or(0).max(0);
    let (conversations, total) = state.db.project_conversations(&id, limit, offset).await?;
    Ok(Json(json!({
        "conversations": conversations,
        "total": total,
        "limit": limit,
        "offset": offset,
    })))
}

async fn list_project_facts(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<ListProjectFactsQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:read")?;
    ensure_project_access(&state, &authenticated.0, &id).await?;
    if state.db.get_project(&id).await?.is_none() {
        return Err(ApiError::NotFound("项目不存在".into()));
    }
    if let Some(key) = query.fact_key.filter(|value| !value.trim().is_empty()) {
        let fact = state
            .db
            .get_project_fact_by_key(&id, key.trim())
            .await?
            .ok_or_else(|| ApiError::NotFound("事实不存在".into()))?;
        return Ok(Json(json!(fact)));
    }
    let limit = query.limit.unwrap_or(100).clamp(1, 1000);
    let offset = query.offset.unwrap_or(0).max(0);
    let facts = state
        .db
        .list_project_facts(
            &id,
            query.category.as_deref().unwrap_or(""),
            query.confidence.as_deref().unwrap_or(""),
            query.search.as_deref().unwrap_or(""),
            query.exclude_deprecated,
            limit,
            offset,
        )
        .await?;
    Ok(Json(json!(facts)))
}

async fn create_project_fact(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<UpsertProjectFactRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:write")?;
    ensure_project_access(&state, &authenticated.0, &id).await?;
    if state.db.get_project(&id).await?.is_none() {
        return Err(ApiError::NotFound("项目不存在".into()));
    }
    if payload.fact_key.starts_with("note/context-") {
        return Err(ApiError::BadRequest(
            "note/context-* 为系统续接记录，不能通过项目事实接口写入".into(),
        ));
    }
    let category = if payload.category.trim().is_empty() {
        "note"
    } else {
        payload.category.trim()
    };
    let confidence = if payload.confidence.trim().is_empty() {
        "tentative"
    } else {
        payload.confidence.trim()
    };
    let fact = state
        .db
        .save_project_fact(
            &id,
            &payload.fact_key,
            category,
            &payload.summary,
            &payload.body,
            confidence,
            payload.pinned,
            payload.related_vulnerability_id.as_deref().unwrap_or(""),
            payload.confirmation_note.as_deref().unwrap_or(""),
            payload.asset_ids.as_deref(),
            payload.execution_ids.as_deref(),
        )
        .await?;
    Ok(Json(json!(fact)))
}

async fn update_project_fact(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, fact_id)): Path<(String, String)>,
    Json(payload): Json<UpdateProjectFactRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:write")?;
    ensure_project_access(&state, &authenticated.0, &project_id).await?;
    let existing = state
        .db
        .get_project_fact_by_id(&fact_id)
        .await?
        .filter(|fact| fact.project_id == project_id)
        .ok_or_else(|| ApiError::NotFound("事实不存在".into()))?;
    if existing.fact_key.starts_with("note/context-")
        || payload
            .fact_key
            .as_deref()
            .is_some_and(|key| key.starts_with("note/context-"))
    {
        return Err(ApiError::BadRequest(
            "note/context-* 为系统续接记录，不能通过项目事实接口改写".into(),
        ));
    }
    let fact = state
        .db
        .update_project_fact(
            &fact_id,
            ProjectFactUpdate {
                fact_key: payload.fact_key,
                category: payload.category,
                summary: payload.summary,
                body: payload.body,
                clear_body: payload.clear_body,
                confidence: payload.confidence,
                pinned: payload.pinned,
                related_vulnerability_id: payload.related_vulnerability_id,
                confirmation_note: payload.confirmation_note,
                asset_ids: payload.asset_ids,
                execution_ids: payload.execution_ids,
            },
        )
        .await?
        .ok_or_else(|| ApiError::NotFound("事实不存在".into()))?;
    Ok(Json(json!(fact)))
}

async fn delete_project_fact(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, fact_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:write")?;
    ensure_project_access(&state, &authenticated.0, &project_id).await?;
    let fact = state
        .db
        .get_project_fact_by_id(&fact_id)
        .await?
        .filter(|fact| fact.project_id == project_id)
        .ok_or_else(|| ApiError::NotFound("事实不存在".into()))?;
    if fact.fact_key.starts_with("note/context-") {
        return Err(ApiError::BadRequest(
            "note/context-* 不能通过项目事实接口删除".into(),
        ));
    }
    state.db.delete_project_fact(&fact_id).await?;
    Ok(Json(json!({ "success": true })))
}

async fn deprecate_project_fact(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<FactKeyRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:write")?;
    ensure_project_access(&state, &authenticated.0, &id).await?;
    if !state
        .db
        .deprecate_project_fact(&id, payload.fact_key.trim())
        .await?
    {
        return Err(ApiError::NotFound("事实不存在".into()));
    }
    Ok(Json(json!({ "success": true })))
}

async fn restore_project_fact(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<RestoreFactRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:write")?;
    ensure_project_access(&state, &authenticated.0, &id).await?;
    if !state
        .db
        .restore_project_fact(
            &id,
            payload.fact_key.trim(),
            payload.confidence.as_deref().unwrap_or("tentative"),
        )
        .await?
    {
        return Err(ApiError::NotFound("事实不存在".into()));
    }
    Ok(Json(json!({ "success": true })))
}

async fn list_project_fact_edges(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:read")?;
    ensure_project_access(&state, &authenticated.0, &id).await?;
    Ok(Json(json!(state.db.list_project_fact_edges(&id).await?)))
}

async fn create_project_fact_edge(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<CreateFactEdgeRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:write")?;
    ensure_project_access(&state, &authenticated.0, &id).await?;
    let edge = state
        .db
        .create_project_fact_edge(
            &id,
            &payload.source_fact_key,
            &payload.target_fact_key,
            &payload.edge_type,
            payload.confidence.as_deref().unwrap_or("tentative"),
        )
        .await?;
    Ok(Json(json!(edge)))
}

async fn delete_project_fact_edge(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, edge_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "project:write")?;
    ensure_project_access(&state, &authenticated.0, &project_id).await?;
    let edges = state.db.list_project_fact_edges(&project_id).await?;
    if !edges.iter().any(|edge| edge.id == edge_id) {
        return Err(ApiError::NotFound("边不存在".into()));
    }
    state.db.delete_project_fact_edge(&edge_id).await?;
    Ok(Json(json!({ "success": true })))
}

fn asset_filter_from_query(query: &AssetQuery) -> AssetFilter {
    AssetFilter {
        q: query.q.clone().unwrap_or_default().trim().to_owned(),
        status: query.status.clone().unwrap_or_default().trim().to_ascii_lowercase(),
        protocol: query
            .protocol
            .clone()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase(),
        project_id: query.project_id.clone().unwrap_or_default().trim().to_owned(),
        project_unassigned: query.project_unassigned.unwrap_or(false),
        source: query.source.clone().unwrap_or_default().trim().to_owned(),
        tag: query.tag.clone().unwrap_or_default().trim().to_owned(),
        risk_level: query
            .risk_level
            .clone()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase(),
        host: query.host.clone().unwrap_or_default().trim().to_owned(),
        ip: query.ip.clone().unwrap_or_default().trim().to_owned(),
        domain: query.domain.clone().unwrap_or_default().trim().to_owned(),
        port: query.port,
        sort_by: query.sort_by.clone().unwrap_or_default().trim().to_ascii_lowercase(),
        sort_order: query
            .sort_order
            .clone()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase(),
    }
}

async fn list_assets(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<AssetQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "asset:read")?;
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query.page_size.unwrap_or(20).clamp(1, 100);
    let filter = asset_filter_from_query(&query);
    if !filter.project_id.is_empty() {
        ensure_project_access(&state, &authenticated.0, &filter.project_id).await?;
    }
    let (assets, total) = state
        .db
        .list_assets(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            page_size,
            (page - 1) * page_size,
            &filter,
        )
        .await?;
    let total_pages = ((total + page_size - 1) / page_size).max(1);
    Ok(Json(json!({
        "assets": assets,
        "total": total,
        "page": page,
        "page_size": page_size,
        "total_pages": total_pages,
    })))
}

async fn asset_selection(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<AssetQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "asset:read")?;
    let filter = asset_filter_from_query(&query);
    let (assets, total) = state
        .db
        .list_assets(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            10_000,
            0,
            &filter,
        )
        .await?;
    Ok(Json(json!({ "assets": assets, "total": total })))
}

async fn import_assets(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<ImportAssetsRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "asset:write")?;
    for asset in &payload.assets {
        if !asset.project_id.trim().is_empty() {
            ensure_project_access(&state, &authenticated.0, asset.project_id.trim()).await?;
        }
    }
    let result = state
        .db
        .upsert_assets(
            &authenticated.0.user.id,
            payload.assets,
            payload.source.as_deref().unwrap_or(""),
            payload.source_query.as_deref().unwrap_or(""),
        )
        .await?;
    Ok(Json(json!(result)))
}

async fn update_asset(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Asset>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "asset:write")?;
    if !payload.project_id.trim().is_empty() {
        ensure_project_access(&state, &authenticated.0, payload.project_id.trim()).await?;
    }
    let asset = state
        .db
        .update_asset(
            &id,
            payload,
            &authenticated.0.user.id,
            &authenticated.0.scope,
        )
        .await?
        .ok_or_else(|| ApiError::NotFound("资产不存在或无权访问".into()))?;
    Ok(Json(json!(asset)))
}

async fn delete_asset(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "asset:delete")?;
    if state
        .db
        .delete_assets(
            std::slice::from_ref(&id),
            &authenticated.0.user.id,
            &authenticated.0.scope,
        )
        .await?
        == 0
    {
        return Err(ApiError::NotFound("资产不存在或无权删除".into()));
    }
    Ok(Json(json!({ "success": true })))
}

async fn batch_delete_assets(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<AssetIdsRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "asset:delete")?;
    validate_bulk_ids(&payload.asset_ids)?;
    let deleted = state
        .db
        .delete_assets(
            &payload.asset_ids,
            &authenticated.0.user.id,
            &authenticated.0.scope,
        )
        .await?;
    Ok(Json(json!({ "deleted": deleted })))
}

async fn bulk_update_assets(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<BulkUpdateAssetsRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "asset:write")?;
    validate_bulk_ids(&payload.asset_ids)?;
    let updated = state
        .db
        .bulk_update_assets(
            &payload.asset_ids,
            &AssetBulkPatch {
                status: payload.status,
                responsible_person: payload.responsible_person,
                department: payload.department,
                business_system: payload.business_system,
                environment: payload.environment,
                criticality: payload.criticality,
                add_tags: payload.add_tags,
                remove_tags: payload.remove_tags,
            },
            &authenticated.0.user.id,
            &authenticated.0.scope,
        )
        .await?;
    Ok(Json(json!({ "updated": updated })))
}

async fn update_assets_project_binding(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<UpdateAssetsProjectRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "asset:write")?;
    validate_bulk_ids(&payload.asset_ids)?;
    let project_id = payload.project_id.trim();
    if !project_id.is_empty() {
        if state.db.get_project(project_id).await?.is_none() {
            return Err(ApiError::BadRequest("项目不存在".into()));
        }
        ensure_project_access(&state, &authenticated.0, project_id).await?;
    }
    let updated = state
        .db
        .set_assets_project(
            &payload.asset_ids,
            project_id,
            &authenticated.0.user.id,
            &authenticated.0.scope,
        )
        .await?;
    Ok(Json(json!({ "updated": updated, "project_id": project_id })))
}

async fn asset_stats(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<AssetStatsQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "asset:read")?;
    let days = query.days.unwrap_or(30);
    if !matches!(days, 7 | 30 | 90) {
        return Err(ApiError::BadRequest(
            "days 仅支持 7、30 或 90".into(),
        ));
    }
    Ok(Json(
        state
            .db
            .asset_stats(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                days,
            )
            .await?,
    ))
}

fn validate_bulk_ids(ids: &[String]) -> Result<(), ApiError> {
    if ids.is_empty() || ids.len() > 10_000 {
        return Err(ApiError::BadRequest(
            "asset_ids 数量必须在 1-10000 之间".into(),
        ));
    }
    Ok(())
}

fn vulnerability_filter_from_query(query: &VulnerabilityQuery) -> VulnerabilityFilter {
    let archived = match query.archived.as_deref().map(str::trim) {
        Some("all") => None,
        Some("true") => Some(true),
        _ => Some(false),
    };
    VulnerabilityFilter {
        q: query
            .q
            .clone()
            .or_else(|| query.search.clone())
            .unwrap_or_default()
            .trim()
            .to_owned(),
        project_id: query.project_id.clone().unwrap_or_default().trim().to_owned(),
        conversation_id: query
            .conversation_id
            .clone()
            .unwrap_or_default()
            .trim()
            .to_owned(),
        severity: query
            .severity
            .clone()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase(),
        status: query
            .status
            .clone()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase(),
        case_id: query.case_id.clone().unwrap_or_default().trim().to_owned(),
        conversation_tag: query
            .conversation_tag
            .clone()
            .unwrap_or_default()
            .trim()
            .to_owned(),
        task_tag: query
            .task_tag
            .clone()
            .unwrap_or_default()
            .trim()
            .to_owned(),
        archived,
        sort: query
            .sort
            .clone()
            .unwrap_or_else(|| "latest".into())
            .trim()
            .to_ascii_lowercase(),
    }
}

async fn list_vulnerabilities(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<VulnerabilityQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:read")?;
    let filter = vulnerability_filter_from_query(&query);
    if !filter.project_id.is_empty() {
        ensure_project_access(&state, &authenticated.0, &filter.project_id).await?;
    }
    if !filter.conversation_id.is_empty() {
        ensure_conversation_access(&state, &authenticated.0, &filter.conversation_id).await?;
    }
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let page = query.page.unwrap_or(1).max(1);
    let offset = if query.page.is_some() {
        (page - 1) * limit
    } else {
        query.offset.unwrap_or(0).max(0)
    };
    let actual_page = if query.page.is_some() {
        page
    } else {
        offset / limit + 1
    };
    let (vulnerabilities, total) = state
        .db
        .list_vulnerabilities(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            limit,
            offset,
            &filter,
        )
        .await?;
    let total_pages = ((total + limit - 1) / limit).max(1);
    Ok(Json(json!({
        "vulnerabilities": vulnerabilities,
        "total": total,
        "page": actual_page,
        "page_size": limit,
        "total_pages": total_pages,
        "selection": "",
    })))
}

async fn create_vulnerability(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Vulnerability>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:write")?;
    if !payload.project_id.trim().is_empty() {
        if state.db.get_project(payload.project_id.trim()).await?.is_none() {
            return Err(ApiError::BadRequest("项目不存在".into()));
        }
        ensure_project_access(&state, &authenticated.0, payload.project_id.trim()).await?;
    }
    if !payload.conversation_id.trim().is_empty() {
        if state
            .db
            .get_conversation(payload.conversation_id.trim(), false)
            .await?
            .is_none()
        {
            return Err(ApiError::BadRequest("会话不存在".into()));
        }
        ensure_conversation_access(
            &state,
            &authenticated.0,
            payload.conversation_id.trim(),
        )
        .await?;
    }
    let vulnerability = state
        .db
        .create_vulnerability(&authenticated.0.user.id, payload)
        .await?;
    Ok(Json(json!(vulnerability)))
}

async fn get_vulnerability(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:read")?;
    if !state
        .db
        .user_can_access_vulnerability(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            &id,
        )
        .await?
    {
        return Err(ApiError::NotFound("漏洞不存在".into()));
    }
    let vulnerability = state
        .db
        .get_vulnerability(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound("漏洞不存在".into()))?;
    Ok(Json(json!(vulnerability)))
}

async fn update_vulnerability(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<UpdateVulnerabilityRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:write")?;
    if !state
        .db
        .user_can_access_vulnerability(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            &id,
        )
        .await?
    {
        return Err(ApiError::NotFound("漏洞不存在".into()));
    }
    if let Some(project_id) = payload.project_id.as_deref()
        && !project_id.trim().is_empty()
    {
        ensure_project_access(&state, &authenticated.0, project_id.trim()).await?;
    }
    let vulnerability = state
        .db
        .update_vulnerability(
            &id,
            VulnerabilityUpdate {
                project_id: payload.project_id,
                conversation_tag: payload.conversation_tag,
                task_tag: payload.task_tag,
                title: payload.title,
                description: payload.description,
                severity: payload.severity,
                status: payload.status,
                r#type: payload.r#type,
                target: payload.target,
                preconditions: payload.preconditions,
                reproduction_steps: payload.reproduction_steps,
                evidence: payload.evidence,
                impact: payload.impact,
                recommendation: payload.recommendation,
                retest_notes: payload.retest_notes,
            },
        )
        .await?
        .ok_or_else(|| ApiError::NotFound("漏洞不存在".into()))?;
    Ok(Json(json!(vulnerability)))
}

async fn delete_vulnerability(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:delete")?;
    if !state
        .db
        .user_can_access_vulnerability(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            &id,
        )
        .await?
    {
        return Err(ApiError::NotFound("漏洞不存在".into()));
    }
    state.db.delete_vulnerability(&id).await?;
    Ok(Json(json!({ "success": true })))
}

async fn set_vulnerability_archived(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<ArchiveVulnerabilityRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:write")?;
    if !state
        .db
        .user_can_access_vulnerability(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            &id,
        )
        .await?
    {
        return Err(ApiError::NotFound("漏洞不存在".into()));
    }
    state
        .db
        .set_vulnerability_archived(&id, payload.archived)
        .await?;
    Ok(Json(json!({ "success": true })))
}

async fn vulnerability_stats(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<VulnerabilityQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:read")?;
    let filter = vulnerability_filter_from_query(&query);
    Ok(Json(
        state
            .db
            .vulnerability_stats(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                &filter,
            )
            .await?,
    ))
}

async fn vulnerability_filter_options(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<VulnerabilityQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:read")?;
    let archived = match query.archived.as_deref() {
        Some("all") => None,
        Some("true") => Some(true),
        _ => Some(false),
    };
    Ok(Json(
        state
            .db
            .vulnerability_filter_options(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                archived,
            )
            .await?,
    ))
}

async fn batch_delete_vulnerabilities(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<VulnerabilityQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:delete")?;
    let filter = vulnerability_filter_from_query(&query);
    let (items, _) = state
        .db
        .list_vulnerabilities(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            10_000,
            0,
            &filter,
        )
        .await?;
    let mut deleted = 0_i64;
    for item in items {
        if state.db.delete_vulnerability(&item.id).await? {
            deleted += 1;
        }
    }
    Ok(Json(json!({
        "message": if deleted == 0 {
            "当前筛选条件下没有可删除的漏洞"
        } else {
            "批量删除成功"
        },
        "deleted": deleted,
    })))
}

async fn list_conversations(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<ListConversationsQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let limit = query.limit.unwrap_or(50).clamp(1, 1000);
    let offset = query.offset.unwrap_or(0).max(0);
    let search = query.search.unwrap_or_default();
    let project = query.project_id.unwrap_or_default();
    let (mut conversations, total) = state
        .db
        .list_conversations(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            limit,
            offset,
            search.trim(),
            project.trim(),
        )
        .await?;
    if conversations.is_empty() {
        conversations = Vec::new();
    }
    Ok(Json(json!({
        "conversations": conversations,
        "total": total,
        "limit": limit,
        "offset": offset,
    })))
}

async fn create_conversation(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<CreateConversationRequest>,
) -> Result<Json<Conversation>, ApiError> {
    require(&authenticated.0, "chat:write")?;
    let project_id = payload.project_id.unwrap_or_default();
    ensure_project_access(&state, &authenticated.0, project_id.trim()).await?;
    let conversation = state
        .db
        .create_conversation(
            &authenticated.0.user.id,
            payload.title.as_deref().unwrap_or(""),
            project_id.trim(),
        )
        .await?;
    Ok(Json(conversation))
}

async fn get_conversation(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Conversation>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let conversation = state
        .db
        .get_conversation(&id, true)
        .await?
        .ok_or_else(|| ApiError::NotFound("conversation not found".into()))?;
    ensure_conversation_access(&state, &authenticated.0, &id).await?;
    Ok(Json(conversation))
}

async fn update_conversation(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<UpdateConversationRequest>,
) -> Result<Json<Conversation>, ApiError> {
    require(&authenticated.0, "chat:write")?;
    ensure_conversation_access(&state, &authenticated.0, &id).await?;
    let title = payload.title.trim();
    if title.is_empty() {
        return Err(ApiError::BadRequest("title must not be empty".into()));
    }
    if !state.db.update_title(&id, title).await? {
        return Err(ApiError::NotFound("conversation not found".into()));
    }
    state
        .db
        .get_conversation(&id, true)
        .await?
        .map(Json)
        .ok_or_else(|| ApiError::NotFound("conversation not found".into()))
}

async fn delete_conversation(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:delete")?;
    ensure_conversation_access(&state, &authenticated.0, &id).await?;
    if !state.db.delete_conversation(&id).await? {
        return Err(ApiError::NotFound("conversation not found".into()));
    }
    Ok(Json(json!({ "message": "删除成功" })))
}

async fn delete_conversation_turn(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<DeleteTurnRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:delete")?;
    ensure_conversation_access(&state, &authenticated.0, &id).await?;
    if payload.message_id.trim().is_empty() {
        return Err(ApiError::BadRequest("messageId required".into()));
    }
    let deleted = state
        .db
        .delete_conversation_turn(&id, payload.message_id.trim())
        .await?;
    Ok(Json(json!({
        "deletedMessageIds": deleted,
        "message": "ok",
    })))
}

async fn global_token_usage(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<TokenUsageQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let (days, limit) = token_usage_window(&query);
    Ok(Json(
        state
            .db
            .token_usage_stats(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                query.conversation_id.as_deref().unwrap_or("").trim(),
                query.project_id.as_deref().unwrap_or("").trim(),
                days,
                limit,
            )
            .await?,
    ))
}

async fn conversation_token_usage(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<TokenUsageQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    ensure_conversation_access(&state, &authenticated.0, &id).await?;
    let (days, limit) = token_usage_window(&query);
    Ok(Json(
        state
            .db
            .token_usage_stats(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                &id,
                query.project_id.as_deref().unwrap_or("").trim(),
                days,
                limit,
            )
            .await?,
    ))
}

fn token_usage_window(query: &TokenUsageQuery) -> (i64, i64) {
    (
        query.days.unwrap_or(7).clamp(1, 365),
        query.limit.unwrap_or(10).clamp(1, 500),
    )
}

async fn message_process_details(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(message_id): Path<String>,
    Query(query): Query<ProcessDetailsQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let conversation_id = sqlx::query_scalar::<_, String>(
        "SELECT conversation_id FROM messages WHERE id = ?",
    )
    .bind(&message_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("message not found".into()))?;
    ensure_conversation_access(&state, &authenticated.0, &conversation_id).await?;
    let limit = query.limit.unwrap_or(50).clamp(1, 500);
    let offset = query.offset.unwrap_or(0).max(0);
    let (details, total) = state
        .db
        .message_process_details(&message_id, limit, offset)
        .await?;
    Ok(Json(json!({
        "processDetails": details,
        "total": total,
        "offset": offset,
        "limit": limit,
        "hasMore": offset + limit < total,
    })))
}

async fn process_detail(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let detail = state
        .db
        .get_process_detail(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound("过程详情不存在".into()))?;
    ensure_conversation_access(&state, &authenticated.0, &detail.conversation_id).await?;
    Ok(Json(json!({ "processDetail": detail })))
}

async fn monitor(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<MonitorQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "monitor:read")?;
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query.page_size.unwrap_or(20).clamp(1, 100);
    let (executions, total) = state
        .db
        .list_tool_executions(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            query.status.as_deref().unwrap_or("").trim(),
            query.tool.as_deref().unwrap_or("").trim(),
            page_size,
            (page - 1) * page_size,
        )
        .await?;
    let (summary, top_tools) = state
        .db
        .tool_stats(&authenticated.0.user.id, &authenticated.0.scope)
        .await?;
    Ok(Json(json!({
        "executions": executions,
        "summary": summary,
        "topTools": top_tools,
        "timestamp": Utc::now().to_rfc3339(),
        "total": total,
        "page": page,
        "pageSize": page_size,
        "totalPages": ((total + page_size - 1) / page_size).max(1),
        "retentionDays": 30,
    })))
}

async fn monitor_stats(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "monitor:read")?;
    let (summary, top_tools) = state
        .db
        .tool_stats(&authenticated.0.user.id, &authenticated.0.scope)
        .await?;
    Ok(Json(json!({ "summary": summary, "topTools": top_tools })))
}

async fn monitor_execution(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "monitor:read")?;
    let (executions, _) = state
        .db
        .list_tool_executions(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            "",
            "",
            100_000,
            0,
        )
        .await?;
    let execution = executions
        .into_iter()
        .find(|item| item.id == id)
        .ok_or_else(|| ApiError::NotFound("execution not found".into()))?;
    Ok(Json(json!({ "execution": execution })))
}

async fn delete_monitor_execution(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "monitor:delete")?;
    let allowed = state
        .db
        .list_tool_executions(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            "",
            "",
            100_000,
            0,
        )
        .await?
        .0
        .iter()
        .any(|item| item.id == id);
    if !allowed {
        return Err(ApiError::NotFound("execution not found".into()));
    }
    sqlx::query("DELETE FROM tool_executions WHERE id = ?")
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "success": true })))
}

fn audit_filter_from_query(
    query: &AuditQuery,
    session: &Session,
) -> AuditFilter {
    AuditFilter {
        actor: if session.scope == "all" {
            query.actor.clone().unwrap_or_default().trim().to_owned()
        } else {
            session.user.username.clone()
        },
        level: query.level.clone().unwrap_or_default(),
        category: query.category.clone().unwrap_or_default(),
        action: query.action.clone().unwrap_or_default(),
        result: query.result.clone().unwrap_or_default(),
        q: query.q.clone().unwrap_or_default(),
        since: query.since.clone().unwrap_or_default(),
        until: query.until.clone().unwrap_or_default(),
    }
}

async fn audit_meta(authenticated: Authenticated) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "audit:read")?;
    Ok(Json(json!({
        "enabled": true,
        "retention_days": 0,
        "default_page_size": 20,
        "max_page_size": 100,
        "max_export": 5000,
    })))
}

async fn audit_summary(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<AuditQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "audit:read")?;
    let filter = audit_filter_from_query(&query, &authenticated.0);
    Ok(Json(state.db.audit_summary(&filter).await?))
}

async fn list_audit_logs(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<AuditQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "audit:read")?;
    let filter = audit_filter_from_query(&query, &authenticated.0);
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query.page_size.unwrap_or(20).clamp(1, 100);
    let (logs, total) = state
        .db
        .list_audit_logs(&filter, page_size, (page - 1) * page_size)
        .await?;
    Ok(Json(json!({
        "logs": logs,
        "total": total,
        "page": page,
        "page_size": page_size,
    })))
}

async fn export_audit_logs(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<AuditQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "audit:read")?;
    let filter = audit_filter_from_query(&query, &authenticated.0);
    let (logs, _) = state.db.list_audit_logs(&filter, 5000, 0).await?;
    Ok(Json(json!({
        "exported_at": Utc::now().to_rfc3339(),
        "logs": logs,
    })))
}

async fn get_audit_log(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "audit:read")?;
    let log = state
        .db
        .get_audit_log(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound("审计记录不存在".into()))?;
    if authenticated.0.scope != "all" && log.actor != authenticated.0.user.username {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    Ok(Json(json!({ "log": log })))
}

fn knowledge_base_path(state: &AppState) -> Result<PathBuf, ApiError> {
    let document = state
        .config_document
        .read()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    Ok(crate::knowledge::knowledge_base_path(&document))
}

async fn knowledge_categories(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    let categories =
        sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT category FROM knowledge_base_items ORDER BY category",
        )
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "categories": categories, "enabled": true })))
}

async fn knowledge_items(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<KnowledgeItemsQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    let limit = query.limit.unwrap_or(50).clamp(1, 500);
    let offset = query.offset.unwrap_or(0).max(0);
    if let Some(search) = query.search.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
        let items = crate::knowledge::search_knowledge_keyword(
            &state.db,
            search,
            query.category.as_deref().unwrap_or("").trim(),
        )
        .await?;
        let mut grouped: std::collections::BTreeMap<String, Vec<_>> =
            std::collections::BTreeMap::new();
        for item in items {
            grouped
                .entry(if item.category.is_empty() {
                    "未分类".into()
                } else {
                    item.category.clone()
                })
                .or_default()
                .push(item);
        }
        let categories = grouped
            .into_iter()
            .map(|(category, items)| {
                json!({
                    "category": category,
                    "itemCount": items.len(),
                    "items": items,
                })
            })
            .collect::<Vec<_>>();
        return Ok(Json(json!({
            "categories": categories,
            "total": categories.len(),
            "search": search,
            "is_search": true,
            "enabled": true,
        })));
    }
    let category = query.category.as_deref().unwrap_or("").trim();
    let category_page = query.category_page.unwrap_or(true);
    if category_page {
        let (categories, total) = if category.is_empty() {
            crate::knowledge::list_knowledge_categories(&state.db, limit, offset).await?
        } else {
            let items =
                crate::knowledge::list_knowledge_items(&state.db, category, 0, 0, false).await?;
            (
                vec![json!({
                    "category": category,
                    "itemCount": items.len(),
                    "items": items,
                })],
                1,
            )
        };
        return Ok(Json(json!({
            "categories": categories,
            "total": total,
            "limit": limit,
            "offset": offset,
            "enabled": true,
        })));
    }
    let include_content = query.include_content.unwrap_or(false);
    let items = crate::knowledge::list_knowledge_items(
        &state.db,
        category,
        limit,
        offset,
        include_content,
    )
    .await?;
    let total: i64 = if category.is_empty() {
        sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_base_items")
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
    } else {
        sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_base_items WHERE category = ?")
            .bind(category)
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
    };
    Ok(Json(json!({
        "items": items,
        "total": total,
        "limit": limit,
        "offset": offset,
        "enabled": true,
    })))
}

async fn get_knowledge_item(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    let item = crate::knowledge::get_knowledge_item(&state.db, &id)
        .await?
        .ok_or_else(|| ApiError::NotFound("knowledge item not found".into()))?;
    Ok(Json(json!(item)))
}

async fn create_knowledge_item(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<KnowledgeItemRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:write")?;
    let base_path = knowledge_base_path(&state)?;
    let item = crate::knowledge::create_knowledge_item(
        &state.db,
        &base_path,
        &payload.category,
        &payload.title,
        &payload.content,
    )
    .await?;
    crate::knowledge::index_knowledge_item(&state.db, &item.id).await?;
    Ok(Json(json!(item)))
}

async fn update_knowledge_item(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<KnowledgeItemRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:write")?;
    let base_path = knowledge_base_path(&state)?;
    let item = crate::knowledge::update_knowledge_item(
        &state.db,
        &base_path,
        &id,
        &payload.category,
        &payload.title,
        &payload.content,
    )
    .await?;
    crate::knowledge::index_knowledge_item(&state.db, &item.id).await?;
    Ok(Json(json!(item)))
}

async fn delete_knowledge_item(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:delete")?;
    let base_path = knowledge_base_path(&state)?;
    if !crate::knowledge::delete_knowledge_item(&state.db, &base_path, &id).await? {
        return Err(ApiError::NotFound("knowledge item not found".into()));
    }
    Ok(Json(json!({ "message": "删除成功" })))
}

async fn knowledge_index_status(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    let mut status = crate::knowledge::knowledge_index_status(&state.db).await?;
    status["enabled"] = json!(true);
    Ok(Json(status))
}

async fn start_knowledge_index(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<KnowledgeIndexQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:write")?;
    let mode = query.mode.unwrap_or_else(|| "missing".into());
    let indexed = match mode.as_str() {
        "missing" => crate::knowledge::index_missing_knowledge(&state.db).await?,
        "full" => crate::knowledge::rebuild_knowledge_index(&state.db).await?,
        _ => {
            return Err(ApiError::BadRequest(
                "mode must be missing or full".into(),
            ));
        }
    };
    Ok(Json(json!({
        "message": "知识库索引构建完成",
        "mode": mode,
        "indexed_items": indexed,
    })))
}

async fn scan_knowledge_base(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:write")?;
    let base_path = knowledge_base_path(&state)?;
    let scanned = crate::knowledge::scan_knowledge_files(&state.db, &base_path).await?;
    let indexed = crate::knowledge::index_missing_knowledge(&state.db).await?;
    Ok(Json(json!({
        "message": format!("扫描完成，更新 {scanned} 个知识项并补齐 {indexed} 个索引"),
        "items_to_index": scanned,
        "indexed_items": indexed,
    })))
}

async fn knowledge_retrieval_logs(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<KnowledgeLogQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    let logs = crate::knowledge::list_retrieval_logs(
        &state.db,
        query.conversation_id.as_deref().unwrap_or(""),
        query.message_id.as_deref().unwrap_or(""),
        query.limit.unwrap_or(50),
    )
    .await?;
    Ok(Json(json!({ "logs": logs, "enabled": true })))
}

async fn delete_knowledge_retrieval_log(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:delete")?;
    crate::knowledge::delete_retrieval_log(&state.db, &id).await?;
    Ok(Json(json!({ "message": "删除成功" })))
}

async fn search_knowledge(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<KnowledgeSearchRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    if payload.query.trim().is_empty() {
        return Err(ApiError::BadRequest("query is required".into()));
    }
    let mut results = crate::knowledge::search_knowledge_semantic(
        &state.db,
        payload.query.trim(),
        payload.risk_type.as_deref().unwrap_or("").trim(),
        payload.limit.unwrap_or(10),
    )
    .await?;
    if results.is_empty() {
        results = crate::knowledge::search_knowledge_keyword(
            &state.db,
            payload.query.trim(),
            payload.risk_type.as_deref().unwrap_or("").trim(),
        )
        .await?
        .into_iter()
        .map(|item| json!({ "item": item, "similarity": 0.0, "score": 0.0 }))
        .collect();
    }
    let item_ids = results
        .iter()
        .filter_map(|result| {
            result
                .get("itemId")
                .or_else(|| result.get("item").and_then(|item| item.get("id")))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect::<Vec<_>>();
    crate::knowledge::record_retrieval_log(
        &state.db,
        payload.conversation_id.as_deref().unwrap_or(""),
        payload.message_id.as_deref().unwrap_or(""),
        payload.query.trim(),
        payload.risk_type.as_deref().unwrap_or(""),
        &item_ids,
    )
    .await?;
    Ok(Json(json!({
        "results": results,
        "query": payload.query,
        "enabled": true,
    })))
}

async fn knowledge_stats(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    let mut stats = crate::knowledge::knowledge_stats(&state.db).await?;
    stats["enabled"] = json!(true);
    Ok(Json(stats))
}

fn hitl_filter_from_query(query: &HitlQuery) -> HitlFilter {
    HitlFilter {
        conversation_id: query.conversation_id.clone().unwrap_or_default(),
        tool_name: query.tool_name.clone().unwrap_or_default(),
        decision: query.decision.clone().unwrap_or_default(),
        decided_by: query.decided_by.clone().unwrap_or_default(),
        status: query.status.clone().unwrap_or_default(),
        search: query.q.clone().unwrap_or_default(),
    }
}

async fn list_hitl_pending(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HitlQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:read")?;
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query.page_size.unwrap_or(20).clamp(1, 200);
    let (items, total) = state
        .db
        .list_hitl_interrupts(
            false,
            &hitl_filter_from_query(&query),
            &authenticated.0.user.id,
            &authenticated.0.scope,
            page_size,
            (page - 1) * page_size,
        )
        .await?;
    Ok(Json(json!({
        "items": items,
        "page": page,
        "pageSize": page_size,
        "total": total,
    })))
}

async fn list_hitl_logs(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HitlQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:read")?;
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query.page_size.unwrap_or(20).clamp(1, 200);
    let (items, total) = state
        .db
        .list_hitl_interrupts(
            true,
            &hitl_filter_from_query(&query),
            &authenticated.0.user.id,
            &authenticated.0.scope,
            page_size,
            (page - 1) * page_size,
        )
        .await?;
    Ok(Json(json!({
        "items": items,
        "page": page,
        "pageSize": page_size,
        "total": total,
        "retentionDays": hitl_defaults(&state)["retentionDays"],
    })))
}

async fn get_hitl_log(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:read")?;
    let item = state
        .db
        .get_hitl_interrupt(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound("hitl interrupt not found".into()))?;
    ensure_conversation_access(&state, &authenticated.0, &item.conversation_id).await?;
    Ok(Json(json!(item)))
}

async fn delete_hitl_logs(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HitlQuery>,
    Json(payload): Json<DeleteHitlLogsRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let ids = if payload.all {
        state
            .db
            .hitl_log_ids(
                &hitl_filter_from_query(&query),
                &authenticated.0.user.id,
                &authenticated.0.scope,
            )
            .await?
    } else {
        if payload.ids.is_empty() {
            return Err(ApiError::BadRequest(
                "audit log id list must not be empty".into(),
            ));
        }
        let mut allowed = Vec::new();
        for id in payload.ids {
            let Some(item) = state.db.get_hitl_interrupt(id.trim()).await? else {
                continue;
            };
            if ensure_conversation_access(&state, &authenticated.0, &item.conversation_id)
                .await
                .is_ok()
            {
                allowed.push(item.id);
            }
        }
        allowed
    };
    let deleted = state.db.delete_hitl_interrupts(&ids).await?;
    Ok(Json(json!({ "message": "删除成功", "deleted": deleted })))
}

async fn decide_hitl_interrupt(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<HitlDecisionRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let interrupt_id = payload.interrupt_id.trim();
    if interrupt_id.is_empty() {
        return Err(ApiError::BadRequest("interruptId is required".into()));
    }
    let item = state
        .db
        .get_hitl_interrupt(interrupt_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("hitl interrupt not found".into()))?;
    ensure_conversation_access(&state, &authenticated.0, &item.conversation_id).await?;
    if !state
        .db
        .resolve_hitl_interrupt(
            interrupt_id,
            &payload.decision,
            payload.comment.trim(),
            payload.edited_arguments.as_ref(),
        )
        .await?
    {
        return Err(ApiError::Conflict(
            "interrupt not found or already resolved".into(),
        ));
    }
    let approved = matches!(
        payload.decision.trim().to_ascii_lowercase().as_str(),
        "approve" | "approved" | "allow"
    );
    state.runtime.resolve_approval(
        interrupt_id,
        approved,
        (!payload.comment.trim().is_empty()).then_some(payload.comment.trim()),
    );
    Ok(Json(json!({ "ok": true })))
}

async fn dismiss_hitl_interrupt(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<HitlDismissRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let interrupt_id = payload.interrupt_id.trim();
    let item = state
        .db
        .get_hitl_interrupt(interrupt_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("hitl interrupt not found".into()))?;
    ensure_conversation_access(&state, &authenticated.0, &item.conversation_id).await?;
    if !state.db.dismiss_hitl_interrupt(interrupt_id).await? {
        return Err(ApiError::NotFound(
            "interrupt not found or already resolved".into(),
        ));
    }
    state
        .runtime
        .resolve_approval(interrupt_id, false, Some("dismissed by user"));
    Ok(Json(json!({ "ok": true })))
}

fn hitl_defaults(state: &AppState) -> Value {
    let section = state
        .config_document
        .read()
        .ok()
        .and_then(|document| serde_json::to_value(&*document).ok())
        .and_then(|document| document.get("hitl").cloned())
        .unwrap_or_else(|| json!({}));
    let default_mode = normalize_default_mode(
        section
            .get("default_mode")
            .and_then(Value::as_str)
            .unwrap_or("off"),
    );
    let default_reviewer = normalize_reviewer(
        section
            .get("default_reviewer")
            .and_then(Value::as_str)
            .unwrap_or("human"),
    );
    let timeout = section
        .get("default_timeout_seconds")
        .and_then(Value::as_i64)
        .map(|value| value.max(0))
        .unwrap_or(300);
    let retention = section
        .get("retention_days")
        .and_then(Value::as_i64)
        .map(|value| value.max(0))
        .unwrap_or(90);
    let whitelist = section
        .get("tool_whitelist")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    json!({
        "defaultMode": default_mode,
        "defaultReviewer": default_reviewer,
        "defaultTimeoutSeconds": timeout,
        "hitlGlobalToolWhitelist": whitelist,
        "toolWhitelist": whitelist,
        "retentionDays": retention,
    })
}

fn update_hitl_document<F>(state: &AppState, update: F) -> Result<(), ApiError>
where
    F: FnOnce(&mut serde_yaml::Mapping),
{
    let mut document = state
        .config_document
        .write()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    if !document.is_mapping() {
        *document = serde_yaml::Value::Mapping(Default::default());
    }
    let root = document
        .as_mapping_mut()
        .ok_or_else(|| ApiError::Internal("configuration document is invalid".into()))?;
    let key = serde_yaml::Value::String("hitl".into());
    if !root.contains_key(&key) {
        root.insert(key.clone(), serde_yaml::Value::Mapping(Default::default()));
    }
    let section = root
        .get_mut(&key)
        .ok_or_else(|| ApiError::Internal("configuration section is invalid".into()))?;
    if !section.is_mapping() {
        *section = serde_yaml::Value::Mapping(Default::default());
    }
    update(
        section
            .as_mapping_mut()
            .ok_or_else(|| ApiError::Internal("configuration section is invalid".into()))?,
    );
    persist_config_document(state, &document)
}

fn set_yaml_string(section: &mut serde_yaml::Mapping, key: &str, value: &str) {
    section.insert(
        serde_yaml::Value::String(key.into()),
        serde_yaml::Value::String(value.into()),
    );
}

fn set_yaml_number(section: &mut serde_yaml::Mapping, key: &str, value: i64) {
    section.insert(
        serde_yaml::Value::String(key.into()),
        serde_yaml::Value::Number(value.into()),
    );
}

fn set_yaml_strings(section: &mut serde_yaml::Mapping, key: &str, values: &[String]) {
    section.insert(
        serde_yaml::Value::String(key.into()),
        serde_yaml::Value::Sequence(
            values
                .iter()
                .map(|value| serde_yaml::Value::String(value.clone()))
                .collect(),
        ),
    );
}

fn hitl_conversation_response(state: &AppState, conversation_id: &str, config: HitlConversationConfig) -> Value {
    let defaults = hitl_defaults(state);
    json!({
        "conversationId": conversation_id,
        "hitl": config,
        "defaultMode": defaults["defaultMode"],
        "defaultReviewer": defaults["defaultReviewer"],
        "defaultTimeoutSeconds": defaults["defaultTimeoutSeconds"],
        "hitlGlobalToolWhitelist": defaults["hitlGlobalToolWhitelist"],
        "conversationHumanApproval": true,
    })
}

async fn get_hitl_conversation_config(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(conversation_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    ensure_conversation_access(&state, &authenticated.0, &conversation_id).await?;
    let config = state
        .db
        .get_hitl_conversation_config(&conversation_id)
        .await?
        .unwrap_or_else(|| HitlConversationConfig {
            reviewer: "human".into(),
            ..Default::default()
        });
    Ok(Json(hitl_conversation_response(
        &state,
        &conversation_id,
        config,
    )))
}

async fn upsert_hitl_conversation_config(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<HitlConfigRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let conversation_id = payload.conversation_id.trim();
    if conversation_id.is_empty() {
        return Err(ApiError::BadRequest("conversationId is required".into()));
    }
    ensure_conversation_access(&state, &authenticated.0, conversation_id).await?;
    let mut mode = normalize_mode(payload.mode.as_deref().unwrap_or("approval"));
    if payload.enabled == Some(false) {
        mode = "off".into();
    }
    let config = HitlConversationConfig {
        enabled: payload.enabled.unwrap_or(true) && mode != "off",
        mode,
        sensitive_tools: payload.sensitive_tools.unwrap_or_default(),
        timeout_seconds: payload.timeout_seconds.unwrap_or(0).max(0),
        reviewer: normalize_reviewer(payload.reviewer.as_deref().unwrap_or("human")),
    };
    state
        .db
        .upsert_hitl_conversation_config(conversation_id, &config)
        .await?;
    if !config.sensitive_tools.is_empty() {
        let mut merged = hitl_defaults(&state)["toolWhitelist"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        merged.extend(config.sensitive_tools.iter().cloned());
        merged.sort();
        merged.dedup();
        update_hitl_document(&state, |section| {
            set_yaml_strings(section, "tool_whitelist", &merged);
        })?;
    }
    Ok(Json(json!({ "ok": true })))
}

async fn require_hitl_human_approval(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(conversation_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    ensure_conversation_access(&state, &authenticated.0, &conversation_id).await?;
    let mut config = state
        .db
        .get_hitl_conversation_config(&conversation_id)
        .await?
        .unwrap_or_else(|| HitlConversationConfig {
            timeout_seconds: hitl_defaults(&state)["defaultTimeoutSeconds"]
                .as_i64()
                .unwrap_or(300),
            ..Default::default()
        });
    config.enabled = true;
    config.mode = "approval".into();
    config.reviewer = "human".into();
    if config.timeout_seconds < 0 {
        config.timeout_seconds = 0;
    }
    state
        .db
        .upsert_hitl_conversation_config(&conversation_id, &config)
        .await?;
    Ok(Json(json!({ "hitl": config })))
}

async fn get_hitl_tool_whitelist(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:read")?;
    let defaults = hitl_defaults(&state);
    Ok(Json(json!({
        "toolWhitelist": defaults["toolWhitelist"],
        "defaultReviewer": defaults["defaultReviewer"],
    })))
}

async fn set_hitl_tool_whitelist(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<SetHitlWhitelistRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let mut tools = payload.tool_whitelist;
    tools.sort();
    tools.dedup();
    update_hitl_document(&state, |section| {
        set_yaml_strings(section, "tool_whitelist", &tools);
    })?;
    let defaults = hitl_defaults(&state);
    Ok(Json(json!({
        "ok": true,
        "toolWhitelist": defaults["toolWhitelist"],
        "hitlGlobalToolWhitelist": defaults["toolWhitelist"],
        "hitlGlobalWhitelistMerged": false,
    })))
}

async fn merge_hitl_tool_whitelist(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<MergeHitlWhitelistRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let mut tools = hitl_defaults(&state)["toolWhitelist"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    tools.extend(payload.sensitive_tools);
    tools.sort();
    tools.dedup();
    let merged = !tools.is_empty();
    if merged {
        update_hitl_document(&state, |section| {
            set_yaml_strings(section, "tool_whitelist", &tools);
        })?;
    }
    let defaults = hitl_defaults(&state);
    Ok(Json(json!({
        "ok": true,
        "hitlGlobalToolWhitelist": defaults["toolWhitelist"],
        "hitlGlobalWhitelistMerged": merged,
    })))
}

async fn get_hitl_default_config(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:read")?;
    let defaults = hitl_defaults(&state);
    Ok(Json(json!({
        "defaultMode": defaults["defaultMode"],
        "defaultReviewer": defaults["defaultReviewer"],
        "defaultTimeoutSeconds": defaults["defaultTimeoutSeconds"],
        "hitlGlobalToolWhitelist": defaults["hitlGlobalToolWhitelist"],
        "auditBackend": "openai",
        "auditModel": "",
        "conversationHumanApproval": true,
    })))
}

async fn update_hitl_default_config(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<UpdateHitlDefaultConfigRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let mode = normalize_default_mode(payload.mode.as_deref().unwrap_or("off"));
    let reviewer = normalize_reviewer(payload.reviewer.as_deref().unwrap_or("human"));
    let timeout = payload.timeout_seconds.unwrap_or(300).max(0);
    update_hitl_document(&state, |section| {
        set_yaml_string(section, "default_mode", &mode);
        set_yaml_string(section, "default_reviewer", &reviewer);
        set_yaml_number(section, "default_timeout_seconds", timeout);
    })?;
    let mut response = get_hitl_default_config(State(state), authenticated).await?.0;
    response["ok"] = json!(true);
    Ok(Json(response))
}

async fn update_hitl_default_reviewer(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<UpdateHitlReviewerRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let reviewer = normalize_reviewer(payload.reviewer.as_deref().unwrap_or("human"));
    update_hitl_document(&state, |section| {
        set_yaml_string(section, "default_reviewer", &reviewer);
    })?;
    let mut response = get_hitl_default_config(State(state), authenticated).await?.0;
    response["ok"] = json!(true);
    Ok(Json(response))
}

const DEFAULT_HITL_AUDIT_PROMPT: &str =
    "审核即将执行的安全测试工具调用。仅在目标、范围和动作符合授权且风险可控时批准；拒绝破坏性或越界操作。";
const DEFAULT_HITL_REVIEW_EDIT_PROMPT: &str =
    "审核即将执行的安全测试工具调用。必要时只做最小必要参数修改，消除越界或破坏性风险后批准。";

fn hitl_strategy(state: &AppState) -> Value {
    let section = state
        .config_document
        .read()
        .ok()
        .and_then(|document| serde_json::to_value(&*document).ok())
        .and_then(|document| document.get("hitl").cloned())
        .unwrap_or_else(|| json!({}));
    let approval_custom = section
        .get("audit_agent_prompt")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty());
    let edit_custom = section
        .get("audit_agent_prompt_review_edit")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty());
    let approval = section
        .get("audit_agent_prompt")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(DEFAULT_HITL_AUDIT_PROMPT);
    let edit = section
        .get("audit_agent_prompt_review_edit")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(DEFAULT_HITL_REVIEW_EDIT_PROMPT);
    json!({
        "auditAgentPrompt": approval,
        "auditAgentPromptCustom": approval_custom,
        "auditAgentPromptReviewEdit": edit,
        "auditAgentPromptReviewEditCustom": edit_custom,
        "defaultAuditAgentPrompt": DEFAULT_HITL_AUDIT_PROMPT,
        "defaultAuditAgentPromptReviewEdit": DEFAULT_HITL_REVIEW_EDIT_PROMPT,
    })
}

async fn get_hitl_audit_strategy(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:read")?;
    Ok(Json(hitl_strategy(&state)))
}

async fn update_hitl_audit_strategy(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<HitlAuditStrategyRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let approval = payload.audit_agent_prompt.trim().to_owned();
    let edit = payload.audit_agent_prompt_review_edit.trim().to_owned();
    update_hitl_document(&state, |section| {
        set_yaml_string(section, "audit_agent_prompt", &approval);
        set_yaml_string(section, "audit_agent_prompt_review_edit", &edit);
    })?;
    let mut response = hitl_strategy(&state);
    response["ok"] = json!(true);
    Ok(Json(response))
}

fn validate_cron_expression(expression: &str) -> Result<(), ApiError> {
    let fields = expression.split_whitespace().collect::<Vec<_>>();
    if fields.len() != 5 && fields.len() != 6 {
        return Err(ApiError::BadRequest(
            "cron expression must contain five or six fields".into(),
        ));
    }
    if fields
        .iter()
        .any(|field| field.is_empty() || !field.chars().all(|ch| ch.is_ascii_alphanumeric() || "*/,-?".contains(ch)))
    {
        return Err(ApiError::BadRequest("invalid cron expression".into()));
    }
    Ok(())
}

fn initial_next_run_at() -> String {
    (Utc::now() + chrono::Duration::minutes(1))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

async fn batch_queue_owner(state: &AppState, queue_id: &str) -> Result<String, ApiError> {
    sqlx::query_scalar::<_, Option<String>>(
        "SELECT owner_user_id FROM batch_task_queues WHERE id = ?",
    )
    .bind(queue_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .flatten()
    .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))
}

async fn ensure_batch_access(
    state: &AppState,
    session: &Session,
    queue_id: &str,
) -> Result<(), ApiError> {
    if state.db.get_batch_queue(queue_id).await?.is_none() {
        return Err(ApiError::NotFound("batch queue not found".into()));
    }
    if state
        .db
        .batch_queue_access(queue_id, &session.user.id, &session.scope)
        .await?
    {
        Ok(())
    } else {
        Err(ApiError::Forbidden("batch queue access denied".into()))
    }
}

fn spawn_batch_queue_worker(state: AppState, queue_id: String, owner_user_id: String) {
    tokio::spawn(async move {
        loop {
            let Ok(Some(queue)) = state.db.get_batch_queue(&queue_id).await else {
                return;
            };
            if queue.status != "running" {
                return;
            }
            let Ok(tasks) = state
                .db
                .pending_batch_tasks(&queue_id, queue.concurrency)
                .await
            else {
                let _ = state
                    .db
                    .finish_batch_queue(&queue_id, "failed", "failed to load pending tasks")
                    .await;
                return;
            };
            if tasks.is_empty() {
                let _ = state
                    .db
                    .finish_batch_queue(&queue_id, "completed", "")
                    .await;
                return;
            }
            let mut jobs = tokio::task::JoinSet::new();
            for task in tasks {
                if !state
                    .db
                    .mark_batch_task_running(&task.id)
                    .await
                    .unwrap_or(false)
                {
                    continue;
                }
                let runtime = state.runtime.clone();
                let database = state.db.clone();
                let owner = owner_user_id.clone();
                jobs.spawn(async move {
                    let started = runtime
                        .start_chat(
                            &owner,
                            ChatRequest {
                                conversation_id: None,
                                message: task.message.clone(),
                                model: None,
                                ..Default::default()
                            },
                        )
                        .await;
                    let (status, conversation_id, result, error) = match started {
                        Ok(started) => {
                            let conversation_id = started.conversation_id.clone();
                            match started.entry.wait_completion().await {
                                RunCompletion::Completed(response) => (
                                    "completed",
                                    conversation_id,
                                    response.assistant_message.content,
                                    String::new(),
                                ),
                                RunCompletion::Failed(error) => {
                                    ("failed", conversation_id, String::new(), error)
                                }
                                RunCompletion::TimedOut => (
                                    "failed",
                                    conversation_id,
                                    String::new(),
                                    "runtime timed out".into(),
                                ),
                            }
                        }
                        Err(error) => (
                            "failed",
                            String::new(),
                            String::new(),
                            error.to_string(),
                        ),
                    };
                    let _ = database
                        .complete_batch_task(
                            &task.id,
                            status,
                            &conversation_id,
                            &result,
                            &error,
                        )
                        .await;
                });
            }
            while jobs.join_next().await.is_some() {}
        }
    });
}

async fn create_batch_queue(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<BatchQueueRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    let tasks = payload
        .tasks
        .into_iter()
        .filter(|message| !message.trim().is_empty())
        .collect::<Vec<_>>();
    if tasks.is_empty() {
        return Err(ApiError::BadRequest("task list must not be empty".into()));
    }
    if payload.title.chars().count() > 200 || payload.role.chars().count() > 100 {
        return Err(ApiError::BadRequest(
            "queue title or role is too long".into(),
        ));
    }
    ensure_project_access(
        &state,
        &authenticated.0,
        payload.project_id.trim(),
    )
    .await?;
    let schedule_mode = if payload.schedule_mode.eq_ignore_ascii_case("cron") {
        "cron".to_owned()
    } else {
        "manual".to_owned()
    };
    let cron_expr = payload.cron_expr.trim().to_owned();
    let next_run_at = if schedule_mode == "cron" {
        if cron_expr.is_empty() {
            return Err(ApiError::BadRequest(
                "cron expression is required for cron schedules".into(),
            ));
        }
        validate_cron_expression(&cron_expr)?;
        Some(initial_next_run_at())
    } else {
        None
    };
    let queue = state
        .db
        .create_batch_queue(&NewBatchQueue {
            title: payload.title.trim().to_owned(),
            role: payload.role.trim().to_owned(),
            hitl_policy: payload.hitl_policy.trim().to_owned(),
            agent_mode: if payload.agent_mode.trim().is_empty() {
                "single".into()
            } else {
                payload.agent_mode.trim().to_owned()
            },
            schedule_mode,
            cron_expr,
            next_run_at,
            project_id: payload.project_id.trim().to_owned(),
            collection_id: payload.collection_id.trim().to_owned(),
            concurrency: payload.concurrency.unwrap_or(1).clamp(1, 8),
            owner_user_id: authenticated.0.user.id.clone(),
            tasks,
        })
        .await?;
    let mut started = false;
    if payload.execute_now {
        started = state.db.begin_batch_queue(&queue.id).await?;
        if started {
            spawn_batch_queue_worker(
                state.clone(),
                queue.id.clone(),
                authenticated.0.user.id,
            );
        }
    }
    let queue = state
        .db
        .get_batch_queue(&queue.id)
        .await?
        .unwrap_or(queue);
    Ok(Json(json!({
        "queueId": queue.id,
        "queue": queue,
        "started": started,
    })))
}

async fn list_batch_queues(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<BatchQueueQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:read")?;
    let mut limit = query.limit.unwrap_or(10).clamp(1, 100);
    let mut offset = query.offset.unwrap_or(0).clamp(0, 100_000);
    if let Some(page) = query.page.filter(|page| *page > 0) {
        offset = (page - 1).saturating_mul(limit);
    }
    if let Some(requested) = query.page_size {
        limit = requested.clamp(1, 100);
    }
    let filter = BatchQueueFilter {
        status: query.status.unwrap_or_else(|| "all".into()),
        keyword: query.keyword.unwrap_or_default(),
    };
    let (queues, total) = state
        .db
        .list_batch_queues(
            &filter,
            &authenticated.0.user.id,
            &authenticated.0.scope,
            limit,
            offset,
        )
        .await?;
    Ok(Json(json!({
        "queues": queues,
        "total": total,
        "page": offset / limit + 1,
        "page_size": limit,
        "total_pages": ((total + limit - 1) / limit).max(1),
    })))
}

async fn get_batch_queue(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:read")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    Ok(Json(json!({ "queue": queue })))
}

async fn start_batch_queue(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    let owner = batch_queue_owner(&state, &queue_id).await?;
    if !state.db.begin_batch_queue(&queue_id).await? {
        return Err(ApiError::Conflict("batch queue is already running".into()));
    }
    spawn_batch_queue_worker(state.clone(), queue_id.clone(), owner);
    Ok(Json(json!({
        "message": "批量任务已开始执行",
        "queueId": queue_id,
    })))
}

async fn rerun_batch_queue(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    if !state.db.reset_batch_queue(&queue_id).await? {
        return Err(ApiError::Conflict(
            "only completed or cancelled queues can be rerun".into(),
        ));
    }
    let owner = batch_queue_owner(&state, &queue_id).await?;
    state.db.begin_batch_queue(&queue_id).await?;
    spawn_batch_queue_worker(state.clone(), queue_id.clone(), owner);
    Ok(Json(json!({
        "message": "批量任务已重新开始执行",
        "queueId": queue_id,
    })))
}

async fn pause_batch_queue(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    if !state.db.pause_batch_queue(&queue_id).await? {
        return Err(ApiError::Conflict(
            "batch queue cannot be paused in its current state".into(),
        ));
    }
    Ok(Json(json!({ "message": "批量任务已暂停" })))
}

async fn update_batch_queue_metadata(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
    Json(payload): Json<UpdateBatchQueueRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    let title = payload.title.unwrap_or(queue.title);
    let role = payload.role.unwrap_or(queue.role);
    let agent_mode = payload.agent_mode.unwrap_or(queue.agent_mode);
    let concurrency = payload
        .concurrency
        .unwrap_or(queue.concurrency)
        .clamp(1, 8);
    state
        .db
        .update_batch_queue_metadata(
            &queue_id,
            title.trim(),
            role.trim(),
            agent_mode.trim(),
            concurrency,
            payload.hitl_policy.as_deref(),
        )
        .await?;
    let updated = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    Ok(Json(json!({ "queue": updated })))
}

async fn update_batch_queue_schedule(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
    Json(payload): Json<UpdateBatchScheduleRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    if queue.status == "running" {
        return Err(ApiError::Conflict(
            "cannot update schedule while queue is running".into(),
        ));
    }
    let schedule_mode = if payload.schedule_mode.eq_ignore_ascii_case("cron") {
        "cron"
    } else {
        "manual"
    };
    let cron_expr = payload.cron_expr.trim();
    let next_run_at = if schedule_mode == "cron" {
        if cron_expr.is_empty() {
            return Err(ApiError::BadRequest(
                "cron expression is required for cron schedules".into(),
            ));
        }
        validate_cron_expression(cron_expr)?;
        Some(initial_next_run_at())
    } else {
        None
    };
    let enabled = payload
        .schedule_enabled
        .or_else(|| (schedule_mode == "cron" && queue.schedule_mode != "cron").then_some(true));
    state
        .db
        .update_batch_queue_schedule(
            &queue_id,
            schedule_mode,
            cron_expr,
            next_run_at.as_deref(),
            enabled,
        )
        .await?;
    let updated = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    Ok(Json(json!({ "queue": updated })))
}

async fn set_batch_queue_schedule_enabled(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
    Json(payload): Json<SetBatchScheduleEnabledRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    state
        .db
        .set_batch_queue_schedule_enabled(&queue_id, payload.schedule_enabled)
        .await?;
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    Ok(Json(json!({ "queue": queue })))
}

async fn delete_batch_queue(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:delete")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    if !state.db.delete_batch_queue(&queue_id).await? {
        return Err(ApiError::NotFound("batch queue not found".into()));
    }
    Ok(Json(json!({ "message": "批量任务队列已删除" })))
}

async fn add_batch_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(queue_id): Path<String>,
    Json(payload): Json<BatchTaskMessageRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    let task = state
        .db
        .add_batch_task(&queue_id, payload.message.trim())
        .await?;
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    Ok(Json(json!({
        "message": "任务已添加",
        "task": task,
        "queue": queue,
    })))
}

async fn update_batch_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((queue_id, task_id)): Path<(String, String)>,
    Json(payload): Json<BatchTaskMessageRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    if !state
        .db
        .update_batch_task_message(&queue_id, &task_id, payload.message.trim())
        .await?
    {
        return Err(ApiError::NotFound(
            "batch task not found or currently running".into(),
        ));
    }
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    Ok(Json(json!({ "message": "任务已更新", "queue": queue })))
}

async fn delete_batch_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((queue_id, task_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:delete")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    if !state.db.delete_batch_task(&queue_id, &task_id).await? {
        return Err(ApiError::NotFound(
            "batch task not found or currently running".into(),
        ));
    }
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    Ok(Json(json!({ "message": "任务已删除", "queue": queue })))
}

async fn run_single_batch_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((queue_id, task_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "tasks:write")?;
    ensure_batch_access(&state, &authenticated.0, &queue_id).await?;
    let queue = state
        .db
        .get_batch_queue(&queue_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("batch queue not found".into()))?;
    if queue.status == "running" {
        return Err(ApiError::Conflict(
            "cannot run a single task while the queue is running".into(),
        ));
    }
    if !state.db.reset_batch_task(&queue_id, &task_id).await? {
        return Err(ApiError::NotFound("batch task not found".into()));
    }
    let task = queue
        .tasks
        .into_iter()
        .find(|task| task.id == task_id)
        .ok_or_else(|| ApiError::NotFound("batch task not found".into()))?;
    let owner = batch_queue_owner(&state, &queue_id).await?;
    let state_for_worker = state.clone();
    tokio::spawn(async move {
        if state_for_worker
            .db
            .mark_batch_task_running(&task.id)
            .await
            .unwrap_or(false)
        {
            let started = state_for_worker
                .runtime
                .start_chat(
                    &owner,
                    ChatRequest {
                        conversation_id: None,
                        message: task.message.clone(),
                        model: None,
                        ..Default::default()
                    },
                )
                .await;
            let (status, conversation_id, result, error) = match started {
                Ok(started) => {
                    let conversation_id = started.conversation_id.clone();
                    match started.entry.wait_completion().await {
                        RunCompletion::Completed(response) => (
                            "completed",
                            conversation_id,
                            response.assistant_message.content,
                            String::new(),
                        ),
                        RunCompletion::Failed(error) => {
                            ("failed", conversation_id, String::new(), error)
                        }
                        RunCompletion::TimedOut => (
                            "failed",
                            conversation_id,
                            String::new(),
                            "runtime timed out".into(),
                        ),
                    }
                }
                Err(error) => ("failed", String::new(), String::new(), error.to_string()),
            };
            let _ = state_for_worker
                .db
                .complete_batch_task(&task.id, status, &conversation_id, &result, &error)
                .await;
            let _ = state_for_worker
                .db
                .pause_batch_queue(&queue_id)
                .await;
        }
    });
    Ok(Json(json!({
        "message": "已开始单条执行",
        "autoStarted": true,
    })))
}

async fn runtime_run_status(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(run_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let Some(entry) = state.runtime.run(&run_id) else {
        let record = state
            .db
            .get_agent_run(&run_id)
            .await?
            .ok_or_else(|| ApiError::NotFound("run not found".into()))?;
        ensure_conversation_access(&state, &authenticated.0, &record.conversation_id).await?;
        let events = state.db.list_agent_run_events(&run_id).await?;
        return Ok(Json(persisted_run_response(&record, events)));
    };
    ensure_conversation_access(&state, &authenticated.0, entry.conversation_id()).await?;
    let events = entry.history();
    let mut response = json!({
        "runId": run_id,
        "conversationId": entry.conversation_id(),
        "status": "running",
        "events": events,
    });
    if let Some(completion) = entry.completion() {
        match completion {
            RunCompletion::Completed(completed) => {
                response["status"] = json!("completed");
                response["response"] = json!(&*completed);
            }
            RunCompletion::Failed(error) => {
                response["status"] = json!("failed");
                response["error"] = json!(error);
            }
            RunCompletion::TimedOut => {
                response["status"] = json!("timeout");
            }
        }
    }
    Ok(Json(response))
}

fn persisted_run_response(record: &AgentRunRecord, events: Vec<Value>) -> Value {
    let mut response = json!({
        "runId": record.run_id,
        "conversationId": record.conversation_id,
        "status": record.status,
        "events": events,
    });
    match record.status.as_str() {
        "completed" | "cancelled" => {
            if let Some(completed) = record.result.get("response") {
                response["response"] = completed.clone();
            }
        }
        "failed" | "timeout" | "interrupted" => {
            let error = record
                .result
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("run did not complete");
            response["error"] = json!(error);
        }
        _ => {}
    }
    response
}

fn persisted_terminal_event(record: &AgentRunRecord) -> Value {
    match record.status.as_str() {
        "completed" | "cancelled" => json!({
            "type": "completed",
            "run_id": record.run_id,
            "response": record.result.get("response").cloned().unwrap_or(Value::Null),
        }),
        "timeout" => json!({
            "type": "timed_out",
            "run_id": record.run_id,
        }),
        "failed" | "interrupted" => json!({
            "type": "failed",
            "run_id": record.run_id,
            "error": record
                .result
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("run did not complete"),
        }),
        _ => json!({
            "type": "failed",
            "run_id": record.run_id,
            "error": "run is not active in this server",
        }),
    }
}

async fn set_conversation_pinned(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<SetPinnedRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:write")?;
    ensure_conversation_access(&state, &authenticated.0, &id).await?;
    if !state.db.set_pinned(&id, payload.pinned).await? {
        return Err(ApiError::NotFound("conversation not found".into()));
    }
    Ok(Json(json!({ "message": "更新成功" })))
}

async fn set_conversation_project(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<SetProjectRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:write")?;
    ensure_conversation_access(&state, &authenticated.0, &id).await?;
    let project_id = payload.project_id.trim();
    ensure_project_access(&state, &authenticated.0, project_id).await?;
    if !state.db.set_project(&id, project_id).await? {
        return Err(ApiError::NotFound("conversation not found".into()));
    }
    Ok(Json(json!({ "success": true, "projectId": project_id })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeEvidenceQuery {
    mission_id: Option<String>,
    run_id: Option<String>,
    conversation_id: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct RuntimeMissionQuery {
    limit: Option<usize>,
}

async fn runtime_missions(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<RuntimeMissionQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "agent:execute")?;
    let missions = state
        .runtime
        .list_missions(&authenticated.0.user.id, query.limit.unwrap_or(100))
        .await?;
    Ok(Json(json!({
        "count": missions.len(),
        "missions": missions,
    })))
}

async fn runtime_mission_run(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<MissionRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "agent:execute")?;
    let result = state
        .runtime
        .run_mission(&authenticated.0.user.id, payload)
        .await?;
    Ok(Json(json!({ "mission": result })))
}

async fn runtime_mission_status(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(mission_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "agent:execute")?;
    let checkpoint = state
        .runtime
        .mission_status(&authenticated.0.user.id, &mission_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("mission not found".into()))?;
    Ok(Json(json!({ "mission": checkpoint })))
}

async fn runtime_evidence_list(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<RuntimeEvidenceQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let mission_id = query
        .mission_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let run_id = query
        .run_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let conversation_id = query
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if mission_id.is_some() && (run_id.is_some() || conversation_id.is_some()) {
        return Err(ApiError::BadRequest(
            "missionId cannot be combined with runId or conversationId".into(),
        ));
    }
    if let Some(mission_id) = mission_id {
        let evidence = state
            .runtime
            .evidence_for_mission(
                &authenticated.0.user.id,
                mission_id,
                query.limit.unwrap_or(100),
            )
            .await?
            .ok_or_else(|| ApiError::NotFound("mission not found".into()))?;
        return Ok(Json(json!({
            "missionId": mission_id,
            "count": evidence.len(),
            "evidence": evidence,
        })));
    }
    if run_id.is_none() && conversation_id.is_none() {
        return Err(ApiError::BadRequest(
            "missionId, runId, or conversationId is required".into(),
        ));
    }
    let access_conversation_id = if let Some(conversation_id) = conversation_id {
        conversation_id.to_owned()
    } else if let Some(run_id) = run_id {
        let record = state
            .db
            .get_agent_run(run_id)
            .await?
            .ok_or_else(|| ApiError::NotFound("run not found".into()))?;
        record.conversation_id
    } else {
        unreachable!("validated above");
    };
    ensure_conversation_access(&state, &authenticated.0, &access_conversation_id).await?;
    let evidence = state
        .runtime
        .evidence(run_id, conversation_id, query.limit.unwrap_or(100))
        .await?;
    Ok(Json(json!({
        "runId": run_id,
        "conversationId": conversation_id.unwrap_or(&access_conversation_id),
        "count": evidence.len(),
        "evidence": evidence,
    })))
}

async fn prepare_runtime_chat_request(
    state: &AppState,
    authenticated: &Authenticated,
    payload: &mut ChatRequest,
) -> Result<(), ApiError> {
    if payload.hitl.is_some() || payload.require_human_approval.is_some() {
        require(&authenticated.0, "hitl:write")?;
    }
    for attachment in &mut payload.attachments {
        attachment.server_path = crate::chat_uploads::authorize_chat_attachment(
            state,
            authenticated,
            &attachment.server_path,
        )
        .await?;
    }
    Ok(())
}

async fn runtime_chat(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(mut payload): Json<ChatRequest>,
) -> Result<Json<ChatResponse>, ApiError> {
    require(&authenticated.0, "agent:execute")?;
    require(&authenticated.0, "chat:write")?;
    if let Some(conversation_id) = payload.conversation_id.as_deref()
        && !conversation_id.is_empty()
    {
        ensure_conversation_access(&state, &authenticated.0, conversation_id).await?;
    }
    prepare_runtime_chat_request(&state, &authenticated, &mut payload).await?;
    let response = state
        .runtime
        .chat(&authenticated.0.user.id, payload)
        .await?;
    Ok(Json(response))
}

fn sse_frame(value: &Value) -> Vec<u8> {
    let payload = serde_json::to_string(value).unwrap_or_else(|_| {
        r#"{"type":"error","message":"failed to encode stream event"}"#.into()
    });
    format!("data: {payload}\n\n").into_bytes()
}

fn run_event_to_stream_event(event: &agent_core::RunEvent, accumulated: &mut String) -> Value {
    match event {
        agent_core::RunEvent::TextDelta { text, .. } => {
            accumulated.push_str(text);
            json!({
                "type": "response_delta",
                "message": text,
                "data": {"accumulated": accumulated},
            })
        }
        agent_core::RunEvent::ThinkingDelta { text, .. } => json!({
            "type": "thinking_stream_delta",
            "message": text,
            "data": {"text": text},
        }),
        agent_core::RunEvent::ToolCallRequested { call } => json!({
            "type": "tool_call",
            "message": format!("calling {}", call.name),
            "data": {
                "toolName": call.name,
                "arguments": call.arguments,
                "toolCallId": call.id,
            },
        }),
        agent_core::RunEvent::ToolApprovalRequested { execution_id, call } => json!({
            "type": "hitl_interrupt",
            "message": format!("approval required for {}", call.name),
            "data": {
                "executionId": execution_id,
                "toolName": call.name,
                "arguments": call.arguments,
                "toolCallId": call.id,
            },
        }),
        agent_core::RunEvent::ToolApprovalResolved {
            execution_id,
            approved,
            reason,
        } => json!({
            "type": if *approved { "hitl_resumed" } else { "hitl_rejected" },
            "message": reason.clone().unwrap_or_default(),
            "data": {"executionId": execution_id, "approved": approved},
        }),
        agent_core::RunEvent::ToolExecutionStarted {
            call_id,
            execution_id,
            name,
        } => json!({
            "type": "progress",
            "message": format!("executing {name}"),
            "data": {
                "toolName": name,
                "toolCallId": call_id,
                "executionId": execution_id,
            },
        }),
        agent_core::RunEvent::ToolExecutionReused { call_id, result } => json!({
            "type": "tool_result",
            "message": result.content,
            "data": {
                "toolCallId": call_id,
                "isError": result.is_error,
                "reused": true,
            },
        }),
        agent_core::RunEvent::ToolExecutionFinished { call_id, result } => json!({
            "type": "tool_result",
            "message": result.content,
            "data": {
                "toolCallId": call_id,
                "isError": result.is_error,
                "reused": false,
            },
        }),
        agent_core::RunEvent::ModelRetry {
            attempt,
            max_attempts,
            delay_ms,
            error,
        } => json!({
            "type": "progress",
            "message": format!("model retry {attempt}/{max_attempts}"),
            "data": {
                "attempt": attempt,
                "maxAttempts": max_attempts,
                "delayMs": delay_ms,
                "error": error,
            },
        }),
        agent_core::RunEvent::ModelFailover {
            from_model,
            to_model,
            reason,
            ..
        } => json!({
            "type": "progress",
            "message": format!("switching model from {from_model} to {to_model}"),
            "data": {
                "fromModel": from_model,
                "toModel": to_model,
                "reason": reason,
            },
        }),
        agent_core::RunEvent::ContextCompacted {
            original_messages,
            compacted_messages,
            ..
        } => json!({
            "type": "progress",
            "message": "context compacted",
            "data": {
                "originalMessages": original_messages,
                "compactedMessages": compacted_messages,
            },
        }),
        agent_core::RunEvent::StepBudgetWarning { remaining_turns } => json!({
            "type": "progress",
            "message": if *remaining_turns == 0 {
                "step budget exhausted; requesting final answer".to_owned()
            } else {
                format!("{remaining_turns} tool iteration(s) remaining")
            },
            "data": {"remainingTurns": remaining_turns},
        }),
        agent_core::RunEvent::EvidenceRecorded {
            evidence_id,
            execution_id,
            tool_name,
            is_error,
        } => json!({
            "type": "progress",
            "message": format!("evidence recorded for {tool_name}"),
            "data": {
                "evidenceId": evidence_id,
                "executionId": execution_id,
                "toolName": tool_name,
                "isError": is_error,
            },
        }),
        agent_core::RunEvent::Usage { usage } => json!({
            "type": "usage",
            "message": "",
            "data": usage,
        }),
        agent_core::RunEvent::RunFailed { error } => json!({
            "type": "progress",
            "message": error,
            "data": {"error": error},
        }),
        _ => json!({
            "type": "progress",
            "message": "",
            "data": event,
        }),
    }
}

async fn runtime_stream(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(mut payload): Json<ChatRequest>,
) -> Result<Response, ApiError> {
    require(&authenticated.0, "agent:execute")?;
    require(&authenticated.0, "chat:write")?;
    if let Some(conversation_id) = payload.conversation_id.as_deref()
        && !conversation_id.is_empty()
    {
        ensure_conversation_access(&state, &authenticated.0, conversation_id).await?;
    }
    prepare_runtime_chat_request(&state, &authenticated, &mut payload).await?;
    let started = state
        .runtime
        .start_chat(&authenticated.0.user.id, payload)
        .await?;
    let run_id = started.run_id.clone();
    let conversation_id = started.conversation_id.clone();
    let entry = started.entry;
    let mut revision_receiver = entry.revision_receiver();
    let (sender, receiver) =
        tokio::sync::mpsc::channel::<Result<Vec<u8>, Infallible>>(128);
    tokio::spawn(async move {
        let _ = sender
            .send(Ok(sse_frame(&json!({
                "type": "conversation",
                "message": "",
                "data": {
                    "conversationId": conversation_id,
                    "runId": run_id,
                },
            }))))
            .await;
        let mut sent = 0usize;
        let mut accumulated = String::new();
        loop {
            revision_receiver.borrow_and_update();
            let history = entry.history();
            for event in history.iter().skip(sent) {
                let stream_event = run_event_to_stream_event(event, &mut accumulated);
                if sender.send(Ok(sse_frame(&stream_event))).await.is_err() {
                    return;
                }
            }
            sent = history.len();
            if let Some(completion) = entry.completion() {
                match completion {
                    RunCompletion::Completed(response) => {
                        let response_event = json!({
                            "type": "response",
                            "message": response.assistant_message.content,
                            "data": {
                                "conversationId": response.conversation_id,
                                "runId": response.run_id,
                                "messageId": response.assistant_message.id,
                                "finalized": true,
                                "stopReason": response.stop_reason,
                                "usage": response.usage,
                                "response": response,
                            },
                        });
                        let _ = sender.send(Ok(sse_frame(&response_event))).await;
                        let done = json!({
                            "type": "done",
                            "message": "",
                            "data": {
                                "conversationId": response.conversation_id,
                                "runId": response.run_id,
                                "status": "completed",
                            },
                        });
                        let _ = sender.send(Ok(sse_frame(&done))).await;
                    }
                    RunCompletion::Failed(error) => {
                        let error_event = json!({
                            "type": "error",
                            "message": error,
                            "data": {
                                "conversationId": conversation_id,
                                "runId": run_id,
                            },
                        });
                        let _ = sender.send(Ok(sse_frame(&error_event))).await;
                        let done = json!({
                            "type": "done",
                            "message": "",
                            "data": {
                                "conversationId": conversation_id,
                                "runId": run_id,
                                "status": "failed",
                            },
                        });
                        let _ = sender.send(Ok(sse_frame(&done))).await;
                    }
                    RunCompletion::TimedOut => {
                        let error_event = json!({
                            "type": "error",
                            "message": "runtime timed out",
                            "data": {
                                "conversationId": conversation_id,
                                "runId": run_id,
                            },
                        });
                        let _ = sender.send(Ok(sse_frame(&error_event))).await;
                        let done = json!({
                            "type": "done",
                            "message": "",
                            "data": {
                                "conversationId": conversation_id,
                                "runId": run_id,
                                "status": "failed",
                            },
                        });
                        let _ = sender.send(Ok(sse_frame(&done))).await;
                    }
                }
                return;
            }
            if sender.is_closed() || revision_receiver.changed().await.is_err() {
                return;
            }
        }
    });
    let stream = ReceiverStream::new(receiver);
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header("cache-control", "no-cache")
        .header("connection", "keep-alive")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(stream))
        .map_err(|error| ApiError::Internal(error.to_string()))
}

async fn runtime_tools(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    Ok(Json(json!({ "tools": state.runtime.tool_specs() })))
}

async fn start_runtime_run(
    State(state): State<AppState>,
    authenticated: Authenticated,
    headers: HeaderMap,
    Json(mut payload): Json<ChatRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require(&authenticated.0, "agent:execute")?;
    require(&authenticated.0, "chat:write")?;
    if let Some(conversation_id) = payload.conversation_id.as_deref()
        && !conversation_id.is_empty()
    {
        ensure_conversation_access(&state, &authenticated.0, conversation_id).await?;
    }
    prepare_runtime_chat_request(&state, &authenticated, &mut payload).await?;
    let idempotency_key = headers
        .get("idempotency-key")
        .map(|value| {
            value
                .to_str()
                .map(str::to_owned)
                .map_err(|_| ApiError::BadRequest("Idempotency-Key must be valid UTF-8".into()))
        })
        .transpose()?;
    match state
        .runtime
        .start_chat_idempotent(
            &authenticated.0.user.id,
            payload,
            idempotency_key.as_deref(),
        )
        .await?
    {
        StartChatOutcome::Started(started) => Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "runId": started.run_id,
                "conversationId": started.conversation_id,
                "userMessage": started.user_message,
                "status": "running",
                "statusUrl": format!("/api/agent/runs/{}", started.run_id),
            })),
        )),
        StartChatOutcome::Existing(record) => Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "runId": record.run_id,
                "conversationId": record.conversation_id,
                "assistantMessageId": record.assistant_message_id,
                "status": record.status,
                "statusUrl": format!("/api/agent/runs/{}", record.run_id),
            })),
        )),
    }
}

async fn runtime_run_events(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(run_id): Path<String>,
) -> Result<Response, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let Some(entry) = state.runtime.run(&run_id) else {
        let record = state
            .db
            .get_agent_run(&run_id)
            .await?
            .ok_or_else(|| ApiError::NotFound("run not found".into()))?;
        ensure_conversation_access(&state, &authenticated.0, &record.conversation_id).await?;
        let events = state.db.list_agent_run_events(&run_id).await?;
        let (sender, receiver) =
            tokio::sync::mpsc::channel::<Result<Vec<u8>, Infallible>>(128);
        tokio::spawn(async move {
            for event in events {
                let line = json!({
                    "type": "event",
                    "run_id": run_id,
                    "event": event,
                });
                if sender
                    .send(Ok(format!("{line}\n").into_bytes()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            let terminal = persisted_terminal_event(&record);
            let _ = sender
                .send(Ok(format!("{terminal}\n").into_bytes()))
                .await;
        });
        let stream = ReceiverStream::new(receiver);
        return Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/x-ndjson")
            .header("cache-control", "no-cache")
            .body(Body::from_stream(stream))
            .map_err(|error| ApiError::Internal(error.to_string()));
    };
    ensure_conversation_access(&state, &authenticated.0, entry.conversation_id()).await?;
    let mut revision_receiver = entry.revision_receiver();
    let (sender, receiver) =
        tokio::sync::mpsc::channel::<Result<Vec<u8>, Infallible>>(128);
    tokio::spawn(async move {
        let mut sent = 0usize;
        loop {
            revision_receiver.borrow_and_update();
            let history = entry.history();
            for event in history.iter().skip(sent) {
                let Ok(line) = serde_json::to_string(&json!({
                    "type": "event",
                    "run_id": run_id,
                    "event": event,
                })) else {
                    continue;
                };
                if sender
                    .send(Ok(format!("{line}\n").into_bytes()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            sent = history.len();
            if let Some(completion) = entry.completion() {
                let terminal = match completion {
                    RunCompletion::Completed(response) => json!({
                        "type": "completed",
                        "run_id": run_id,
                        "response": response,
                    }),
                    RunCompletion::Failed(error) => json!({
                        "type": "failed",
                        "run_id": run_id,
                        "error": error,
                    }),
                    RunCompletion::TimedOut => json!({
                        "type": "timed_out",
                        "run_id": run_id,
                    }),
                };
                let _ = sender
                    .send(Ok(format!("{terminal}\n").into_bytes()))
                    .await;
                return;
            }
            if sender.is_closed() || revision_receiver.changed().await.is_err() {
                return;
            }
        }
    });
    let stream = ReceiverStream::new(receiver);
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "application/x-ndjson")
        .header("cache-control", "no-cache")
        .body(Body::from_stream(stream))
        .map_err(|error| ApiError::Internal(error.to_string()))
}

async fn runtime_run_control(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(run_id): Path<String>,
    Json(payload): Json<RunControlRequest>,
) -> Result<StatusCode, ApiError> {
    require(&authenticated.0, "agent:execute")?;
    let Some(entry) = state.runtime.run(&run_id) else {
        if let Some(record) = state.db.get_agent_run(&run_id).await? {
            ensure_conversation_access(&state, &authenticated.0, &record.conversation_id).await?;
            return Err(ApiError::Conflict("run is no longer active".into()));
        }
        return Err(ApiError::NotFound("run not found".into()));
    };
    ensure_conversation_access(&state, &authenticated.0, entry.conversation_id()).await?;
    let accepted = match payload.action.as_str() {
        "cancel" => entry.cancel(),
        "steer" => {
            let text = payload.text.unwrap_or_default();
            if text.trim().is_empty() {
                return Err(ApiError::BadRequest("steer requires text".into()));
            }
            entry.steer(text)
        }
        "approve" => {
            let execution_id = valid_execution_id(payload.execution_id)?;
            entry.approve(execution_id)
        }
        "deny" => {
            let execution_id = valid_execution_id(payload.execution_id)?;
            entry.deny(
                execution_id,
                payload
                    .reason
                    .filter(|reason| !reason.trim().is_empty())
                    .unwrap_or_else(|| "denied".into()),
            )
        }
        action => {
            return Err(ApiError::BadRequest(format!(
                "unsupported control action: {action}"
            )));
        }
    };
    if accepted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::Conflict("run is no longer accepting control".into()))
    }
}

fn valid_execution_id(execution_id: Option<String>) -> Result<String, ApiError> {
    execution_id
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ApiError::BadRequest("executionId is required".into()))
}

async fn ensure_conversation_access(
    state: &AppState,
    session: &Session,
    id: &str,
) -> Result<(), ApiError> {
    if state.db.get_conversation(id, false).await?.is_none() {
        return Err(ApiError::NotFound("conversation not found".into()));
    }
    if !state
        .db
        .user_can_access(
            &session.user.id,
            &session.scope,
            "conversation",
            id,
        )
        .await?
    {
        return Err(ApiError::Forbidden("conversation access denied".into()));
    }
    Ok(())
}

async fn ensure_project_access(
    state: &AppState,
    session: &Session,
    project_id: &str,
) -> Result<(), ApiError> {
    if project_id.is_empty() {
        return Ok(());
    }
    if state.db.get_project(project_id).await?.is_none() {
        return Ok(());
    }
    if state
        .db
        .user_can_access_project(&session.user.id, &session.scope, project_id)
        .await?
    {
        Ok(())
    } else {
        Err(ApiError::Forbidden("project access denied".into()))
    }
}

fn require(session: &Session, permission: &str) -> Result<(), ApiError> {
    if session.has_permission(permission) {
        Ok(())
    } else {
        Err(ApiError::Forbidden(format!(
            "missing permission: {permission}"
        )))
    }
}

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
    #[allow(dead_code)]
    sort_by: Option<String>,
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
    #[serde(default)]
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
    q: Option<String>,
    search: Option<String>,
    project_id: Option<String>,
    conversation_id: Option<String>,
    severity: Option<String>,
    status: Option<String>,
    case_id: Option<String>,
    conversation_tag: Option<String>,
    task_tag: Option<String>,
    archived: Option<String>,
    sort: Option<String>,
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
    conversation_id: Option<String>,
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
    page_size: Option<i64>,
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
