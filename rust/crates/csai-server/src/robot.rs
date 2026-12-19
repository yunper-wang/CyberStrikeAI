use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use base64::Engine;
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use chrono::{Duration as ChronoDuration, SecondsFormat, Utc};
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;

use crate::db::{DatabaseError, UserAuthRow, sqlite_time_now};
use crate::runtime::ChatRequest;
use crate::server::{ApiError, AppState, Authenticated};

const BINDING_CODE_TTL_SECONDS: i64 = 300;

#[derive(Clone)]
struct WechatLogin {
    qrcode: String,
    base_url: String,
    started_at: Instant,
    pending_verify: Option<String>,
}

fn wechat_logins() -> &'static Mutex<HashMap<String, WechatLogin>> {
    static LOGINS: OnceLock<Mutex<HashMap<String, WechatLogin>>> = OnceLock::new();
    LOGINS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/auth/robot-binding-code",
            post(create_binding_code),
        )
        .route(
            "/api/auth/robot-bindings",
            get(list_bindings),
        )
        .route(
            "/api/auth/robot-bindings/{id}",
            axum::routing::delete(delete_binding),
        )
        .route("/api/robot/test", post(test_robot))
        .route(
            "/api/robot/wechat/qrcode",
            post(wechat_qrcode),
        )
        .route(
            "/api/robot/wechat/qrcode/status",
            get(wechat_qrcode_status),
        )
        .route(
            "/api/robot/wechat/qrcode/verify",
            post(wechat_verify_code),
        )
        .route("/api/robot/wechat/status", get(wechat_status))
        .route("/api/robot/wecom", get(wecom_verify).post(wecom_message))
        .route("/api/robot/dingtalk", post(dingtalk_message))
        .route("/api/robot/lark", post(lark_message))
}

pub(crate) fn robot_config(state: &AppState, platform: &str) -> Value {
    state
        .config_document
        .read()
        .ok()
        .and_then(|document| document.get("robots").cloned())
        .and_then(|robots| robots.get(platform).cloned())
        .and_then(|value| serde_json::to_value(value).ok())
        .unwrap_or_else(|| json!({}))
}

fn robot_orchestration_from_document(
    document: &serde_yaml::Value,
) -> Result<Option<String>, String> {
    let multi_agent = document.get("multi_agent");
    if multi_agent
        .and_then(|value| value.get("enabled"))
        .and_then(serde_yaml::Value::as_bool)
        == Some(false)
    {
        return Ok(None);
    }
    let mode = multi_agent
        .and_then(|value| value.get("robot_default_agent_mode"))
        .and_then(serde_yaml::Value::as_str)
        .unwrap_or("single")
        .trim()
        .to_ascii_lowercase();
    match mode.as_str() {
        "" | "single" => Ok(None),
        "deep" | "plan_execute" | "supervisor" => Ok(Some(mode)),
        _ => Err(format!(
            "unsupported multi_agent.robot_default_agent_mode: {mode}"
        )),
    }
}

fn robot_orchestration_mode(state: &AppState) -> Result<Option<String>, String> {
    let document = state
        .config_document
        .read()
        .map_err(|_| "configuration lock poisoned".to_owned())?;
    robot_orchestration_from_document(&document)
}

pub(crate) fn config_text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

pub(crate) fn config_enabled(value: &Value) -> bool {
    value.get("enabled").and_then(Value::as_bool).unwrap_or(false)
}

fn require_permission(authenticated: &Authenticated, permission: &str) -> Result<(), ApiError> {
    if authenticated.0.has_permission(permission) {
        Ok(())
    } else {
        Err(ApiError::Forbidden(format!(
            "missing permission: {permission}"
        )))
    }
}

fn hash_code(code: &str) -> String {
    hex::encode(Sha256::digest(code.trim().to_ascii_uppercase().as_bytes()))
}

fn new_binding_code() -> String {
    let raw = Uuid::new_v4().simple().to_string();
    format!("{}-{}", &raw[..4], &raw[4..8]).to_ascii_uppercase()
}

async fn create_binding_code(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    require_permission(&authenticated, "auth:self")?;
    let code = new_binding_code();
    let expires_at = Utc::now() + ChronoDuration::seconds(BINDING_CODE_TTL_SECONDS);
    let alerts_only = query.get("purpose").is_some_and(|value| value == "alerts");
    sqlx::query(
        "INSERT INTO robot_binding_codes (code_hash, alerts_only, rbac_user_id, expires_at, created_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(hash_code(&code))
    .bind(alerts_only as i64)
    .bind(&authenticated.0.user.id)
    .bind(expires_at.to_rfc3339_opts(SecondsFormat::Millis, true))
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "code": code,
            "expires_at": expires_at.to_rfc3339_opts(SecondsFormat::Millis, true),
            "expires_in_seconds": BINDING_CODE_TTL_SECONDS,
        })),
    )
        .into_response())
}

async fn list_bindings(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "auth:self")?;
    let rows = sqlx::query(
        "SELECT id, platform, external_user_id, alerts_only, enabled, created_at, updated_at FROM robot_user_bindings WHERE rbac_user_id = ? ORDER BY created_at DESC",
    )
    .bind(&authenticated.0.user.id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let bindings = rows
        .iter()
        .map(|row| {
            let external = row.get::<String, _>("external_user_id");
            let hint = hex::encode(&Sha256::digest(external.as_bytes())[..4]);
            json!({
                "id": row.get::<String, _>("id"),
                "platform": row.get::<String, _>("platform"),
                "external_user_hint": hint,
                "enabled": row.get::<i64, _>("enabled") != 0,
                "alerts_only": row.get::<i64, _>("alerts_only") != 0,
                "created_at": row.get::<String, _>("created_at"),
                "updated_at": row.get::<String, _>("updated_at"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "bindings": bindings })))
}

async fn delete_binding(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    require_permission(&authenticated, "auth:self")?;
    let deleted = sqlx::query(
        "DELETE FROM robot_user_bindings WHERE id = ? AND rbac_user_id = ?",
    )
    .bind(&id)
    .bind(&authenticated.0.user.id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .rows_affected();
    if deleted == 0 {
        return Err(ApiError::NotFound("binding not found".into()));
    }
    Ok(axum::http::StatusCode::NO_CONTENT.into_response())
}

async fn test_robot(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "robot:write")?;
    let platform = payload
        .get("platform")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("test");
    let user_id = payload
        .get("user_id")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("test_user");
    let text = payload
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let reply = robot_reply(&state, platform, user_id, text).await?;
    Ok(Json(json!({ "reply": reply })))
}

pub(crate) async fn robot_reply(
    state: &AppState,
    platform: &str,
    external_user_id: &str,
    text: &str,
) -> Result<String, ApiError> {
    let text = text.trim();
    if text.is_empty() {
        return Ok("消息不能为空。".into());
    }
    if text.len() > 256 * 1024 {
        return Ok("消息过长，请压缩到 256 KiB 以内。".into());
    }
    let policy = match robot_auth_policy(state, platform) {
        Ok(policy) => policy,
        Err(_) => return Ok("机器人鉴权配置无效，请联系管理员。".into()),
    };
    let binding_command = text
        .strip_prefix("绑定 ")
        .or_else(|| text.strip_prefix("bind "))
        .map(str::trim)
        .filter(|code| !code.is_empty());
    if let Some(code) = binding_command {
        if policy.mode == RobotAuthMode::ServiceAccount {
            return Ok("服务账号模式不接受绑定命令。".into());
        }
        let row = sqlx::query(
            "SELECT rbac_user_id, alerts_only, expires_at, used_at FROM robot_binding_codes WHERE code_hash = ?",
        )
        .bind(hash_code(code))
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        let Some(row) = row else {
            return Ok("绑定码无效、已使用或已过期。".into());
        };
        let expires = row.get::<String, _>("expires_at");
        let expires = chrono::DateTime::parse_from_rfc3339(&expires)
            .map(|value| value.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now() - ChronoDuration::seconds(1));
        if row.try_get::<Option<String>, _>("used_at").ok().flatten().is_some()
            || expires < Utc::now()
        {
            return Ok("绑定码已使用或已过期。".into());
        }
        let target_user_id = row.get::<String, _>("rbac_user_id");
        let target_user = state
            .db
            .find_user_for_auth_by_id(&target_user_id)
            .await?
            .filter(|user| user.enabled);
        if target_user.is_none() {
            return Ok("绑定目标用户不存在或已被禁用。".into());
        }
        let id = Uuid::new_v4().to_string();
        let now = sqlite_time_now();
        let mut transaction = state.db.pool().begin().await.map_err(DatabaseError::from)?;
        let consumed = sqlx::query(
            "UPDATE robot_binding_codes SET used_at = ? WHERE code_hash = ? AND used_at IS NULL",
        )
        .bind(&now)
        .bind(hash_code(code))
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?
        .rows_affected();
        if consumed == 0 {
            return Ok("绑定码已使用或已过期。".into());
        }
        sqlx::query(
            "INSERT INTO robot_user_bindings (id, alerts_only, platform, external_user_id, rbac_user_id, enabled, created_at, updated_at) VALUES (?, ?, ?, ?, ?, 1, ?, ?) ON CONFLICT(platform, external_user_id) DO UPDATE SET rbac_user_id = excluded.rbac_user_id, alerts_only = excluded.alerts_only, enabled = 1, updated_at = excluded.updated_at",
        )
        .bind(&id)
        .bind(row.get::<i64, _>("alerts_only"))
        .bind(platform)
        .bind(external_user_id)
        .bind(&target_user_id)
        .bind(&now)
        .bind(&now)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
        transaction.commit().await.map_err(DatabaseError::from)?;
        return Ok("绑定成功，现在可以直接发送任务。".into());
    }
    if matches!(text, "解绑" | "unbind") {
        if policy.mode == RobotAuthMode::ServiceAccount {
            return Ok("服务账号模式不接受解绑命令。".into());
        }
        let removed = sqlx::query(
            "DELETE FROM robot_user_bindings WHERE platform = ? AND external_user_id = ?",
        )
        .bind(platform)
        .bind(external_user_id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .rows_affected();
        return Ok(if removed > 0 {
            "已解除当前平台账号绑定。".into()
        } else {
            "当前平台账号尚未绑定。".into()
        });
    }
    if matches!(text, "帮助" | "help" | "?" | "？") {
        return Ok(robot_help());
    }
    let authorization =
        resolve_robot_authorization(state, platform, external_user_id, &policy).await?;
    if matches!(text, "身份" | "whoami") {
        return Ok(match &authorization {
            RobotAuthorization::Authorized {
                mode,
                user,
                alerts_only,
                binding_state,
            } => robot_identity_text(
                platform,
                external_user_id,
                *mode,
                Some(*binding_state),
                *alerts_only,
                Some(user),
            ),
            RobotAuthorization::Unbound { mode } => robot_identity_text(
                platform,
                external_user_id,
                *mode,
                None,
                false,
                None,
            ),
            RobotAuthorization::Rejected { mode, .. } => robot_identity_text(
                platform,
                external_user_id,
                *mode,
                None,
                false,
                None,
            ),
        });
    }
    let (user, alerts_only) = match &authorization {
        RobotAuthorization::Authorized {
            user,
            alerts_only,
            ..
        } => (user, *alerts_only),
        RobotAuthorization::Unbound { mode } => {
            return Ok(format!(
                "该账号尚未绑定。请登录 Web 端「设置 → 机器人绑定」生成绑定码，然后发送：绑定 <绑定码>（当前模式：{}）",
                mode.as_str()
            ));
        }
        RobotAuthorization::Rejected { mode, reason } => {
            return Ok(format!(
                "鉴权失败：当前发送者未获授权使用该机器人（模式：{}，原因：{}）。",
                mode.as_str(),
                reason
            ));
        }
    };

    if matches!(text, "版本" | "version") {
        return Ok(format!("CyberStrikeAI {}", state.auth.version()));
    }
    if alerts_only {
        return Ok("当前账号仅接收告警，不执行对话任务。".into());
    }
    let session_key = format!("{platform}:{external_user_id}");

    if matches!(text, "列表" | "对话列表" | "list") {
        if let Some(denied) = permission_denied(user, &["chat:read"]) {
            return Ok(denied);
        }
        let (conversations, total) = state
            .db
            .list_conversations(&user.id, &user.scope, 20, 0, "", "")
            .await?;
        if conversations.is_empty() {
            return Ok("暂无对话。".into());
        }
        let lines = conversations
            .iter()
            .map(|conversation| {
                format!(
                    "- {} | {}",
                    conversation.title.replace(['\r', '\n'], " "),
                    conversation.id
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(format!("对话列表（共 {total} 个，显示前 {} 个）：\n{lines}", conversations.len()));
    }
    if let Some(conversation_id) = text
        .strip_prefix("切换 ")
        .or_else(|| text.strip_prefix("继续 "))
        .or_else(|| text.strip_prefix("switch "))
        .or_else(|| text.strip_prefix("continue "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if let Some(denied) = permission_denied(user, &["chat:read"]) {
            return Ok(denied);
        }
        let Some(conversation) = state
            .db
            .get_conversation(conversation_id, false)
            .await?
        else {
            return Ok("对话不存在或无权访问。".into());
        };
        if !state
            .db
            .user_can_access(
                &user.id,
                &user.scope,
                "conversation",
                &conversation.id,
            )
            .await?
        {
            return Ok("对话不存在或无权访问。".into());
        }
        write_robot_session(
            state,
            &session_key,
            &conversation.id,
            &conversation.role_name,
            &conversation.agent_mode,
        )
        .await?;
        return Ok(format!(
            "已切换到对话：{}（{}）",
            conversation.title.replace(['\r', '\n'], " "),
            conversation.id
        ));
    }
    if matches!(text, "当前" | "current") {
        if let Some(denied) = permission_denied(user, &["chat:read"]) {
            return Ok(denied);
        }
        let session = current_robot_session(state, &session_key).await?;
        let Some(session) = session else {
            return Ok("当前没有活动对话。发送「新对话」开始。".into());
        };
        let Some(conversation) = state
            .db
            .get_conversation(&session.conversation_id, false)
            .await?
        else {
            return Ok("当前没有活动对话。发送「新对话」开始。".into());
        };
        return Ok(format!(
            "当前对话：{}（{}），角色：{}",
            conversation.title.replace(['\r', '\n'], " "),
            conversation.id,
            session.role_name
        ));
    }
    if matches!(text, "停止" | "stop") {
        if let Some(denied) = permission_denied(user, &["agent:execute", "chat:write"]) {
            return Ok(denied);
        }
        let Some(session) = current_robot_session(state, &session_key).await? else {
            return Ok("当前没有正在执行的对话。".into());
        };
        let cancelled = state
            .runtime
            .cancel_conversation_runs(&session.conversation_id);
        return Ok(if cancelled > 0 {
            format!("已中断 {cancelled} 个正在执行的任务。")
        } else {
            "当前没有正在执行的任务。".into()
        });
    }
    if matches!(text, "角色" | "角色列表" | "roles") {
        if let Some(denied) = permission_denied(user, &["roles:read"]) {
            return Ok(denied);
        }
        let names = available_robot_roles(state)?;
        return Ok(if names.is_empty() {
            "暂无可用角色。".into()
        } else {
            format!("可用角色：\n{}", names.join("\n"))
        });
    }
    if let Some(role_name) = text
        .strip_prefix("切换角色 ")
        .or_else(|| text.strip_prefix("角色 "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if let Some(denied) = permission_denied(user, &["roles:read"]) {
            return Ok(denied);
        }
        if !available_robot_roles(state)?.iter().any(|name| name == role_name) {
            return Ok(format!("角色不存在或未启用：{role_name}"));
        }
        let mut session = current_robot_session(state, &session_key).await?;
        if let Some(session) = session.as_mut() {
            state
                .db
                .update_conversation_role(&session.conversation_id, role_name)
                .await?;
            session.role_name = role_name.to_owned();
        } else {
            if let Some(denied) = permission_denied(user, &["agent:execute", "chat:read", "chat:write"]) {
                return Ok(denied);
            }
            let conversation = state
                .db
                .create_conversation(&user.id, "机器人对话", "")
                .await?;
            state
                .db
                .update_conversation_role(&conversation.id, role_name)
                .await?;
            session = Some(RobotSession {
                conversation_id: conversation.id,
                role_name: role_name.to_owned(),
                agent_mode: "rust_native".into(),
            });
        }
        let session = session.expect("session created above");
        write_robot_session(
            state,
            &session_key,
            &session.conversation_id,
            &session.role_name,
            &session.agent_mode,
        )
        .await?;
        return Ok(format!("当前角色已切换为：{role_name}"));
    }
    if let Some(conversation_id) = text
        .strip_prefix("删除 ")
        .or_else(|| text.strip_prefix("delete "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if let Some(denied) = permission_denied(user, &["chat:delete"]) {
            return Ok(denied);
        }
        let Some(conversation) = state
            .db
            .get_conversation(conversation_id, false)
            .await?
        else {
            return Ok("对话不存在或无权访问。".into());
        };
        if !state
            .db
            .user_can_access(
                &user.id,
                &user.scope,
                "conversation",
                &conversation.id,
            )
            .await?
        {
            return Ok("对话不存在或无权访问。".into());
        }
        state
            .db
            .delete_conversation(&conversation.id)
            .await?;
        return Ok(format!("已删除对话：{}", conversation.id));
    }
    if matches!(text, "新对话" | "new" | "清空" | "clear") {
        if let Some(denied) = permission_denied(user, &["agent:execute", "chat:read", "chat:write"]) {
            return Ok(denied);
        }
        let previous = current_robot_session(state, &session_key).await?;
        let role_name = previous
            .as_ref()
            .map(|session| session.role_name.clone())
            .unwrap_or_else(|| "默认".into());
        let conversation = state
            .db
            .create_conversation(&user.id, "机器人对话", "")
            .await?;
        if role_name != "默认" {
            state
                .db
                .update_conversation_role(&conversation.id, &role_name)
                .await?;
        }
        write_robot_session(
            state,
            &session_key,
            &conversation.id,
            &role_name,
            "rust_native",
        )
        .await?;
        return Ok(format!("已创建新对话：{}", conversation.id));
    }
    if let Some(denied) = permission_denied(user, &["agent:execute", "chat:read", "chat:write"]) {
        return Ok(denied);
    }
    let existing = current_robot_session(state, &session_key).await?;
    let conversation_id = match existing.as_ref() {
        Some(session) => {
            if !state
                .db
                .user_can_access(
                    &user.id,
                    &user.scope,
                    "conversation",
                    &session.conversation_id,
                )
                .await?
            {
                sqlx::query("DELETE FROM robot_user_sessions WHERE session_key = ?")
                    .bind(&session_key)
                    .execute(state.db.pool())
                    .await?;
                None
            } else {
                Some(session.conversation_id.clone())
            }
        }
        None => None,
    };
    let role_name = existing
        .as_ref()
        .map(|session| session.role_name.as_str())
        .filter(|role| !role.is_empty() && *role != "默认");
    let orchestration = match robot_orchestration_mode(state) {
        Ok(mode) => mode,
        Err(_) => return Ok("机器人多代理配置无效，请联系管理员。".into()),
    };
    let response = state
        .runtime
        .chat(
            &user.id,
            ChatRequest {
                conversation_id,
                message: text.to_owned(),
                role: role_name.map(str::to_owned),
                orchestration,
                ..Default::default()
            },
        )
        .await
        .map_err(ApiError::from)?;
    write_robot_session(
        state,
        &session_key,
        &response.conversation_id,
        role_name.unwrap_or("默认"),
        "rust_native",
    )
    .await?;
    Ok(response.assistant_message.content)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RobotAuthMode {
    UserBinding,
    ServiceAccount,
}

impl RobotAuthMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::UserBinding => "user_binding",
            Self::ServiceAccount => "service_account",
        }
    }
}

#[derive(Debug, Clone)]
struct RobotAuthPolicy {
    mode: RobotAuthMode,
    service_user_id: String,
    allowed_external_users: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RobotBindingState {
    Bound,
    Allowlisted,
}

#[derive(Debug)]
enum RobotAuthorization {
    Authorized {
        mode: RobotAuthMode,
        user: UserAuthRow,
        alerts_only: bool,
        binding_state: RobotBindingState,
    },
    Unbound {
        mode: RobotAuthMode,
    },
    Rejected {
        mode: RobotAuthMode,
        reason: &'static str,
    },
}

#[derive(Debug, Clone)]
struct RobotSession {
    conversation_id: String,
    role_name: String,
    agent_mode: String,
}

fn robot_auth_policy(state: &AppState, platform: &str) -> Result<RobotAuthPolicy, String> {
    let config = robot_config(state, platform);
    let auth = config.get("auth").cloned().unwrap_or_else(|| json!({}));
    let mode = match auth
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("user_binding")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "user_binding" => RobotAuthMode::UserBinding,
        "service_account" => RobotAuthMode::ServiceAccount,
        _ => return Err("unsupported robot auth mode".into()),
    };
    let service_user_id = auth
        .get("service_user_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let allowed_external_users = auth
        .get("allowed_external_users")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if mode == RobotAuthMode::ServiceAccount
        && (service_user_id.is_empty()
            || allowed_external_users.is_empty()
            || allowed_external_users
                .iter()
                .any(|value| value.contains('*')))
    {
        return Err("service-account policy is incomplete or contains a wildcard".into());
    }
    Ok(RobotAuthPolicy {
        mode,
        service_user_id,
        allowed_external_users,
    })
}

async fn resolve_robot_authorization(
    state: &AppState,
    platform: &str,
    external_user_id: &str,
    policy: &RobotAuthPolicy,
) -> Result<RobotAuthorization, ApiError> {
    match policy.mode {
        RobotAuthMode::ServiceAccount => {
            if !policy
                .allowed_external_users
                .iter()
                .any(|allowed| allowed == external_user_id)
            {
                return Ok(RobotAuthorization::Rejected {
                    mode: policy.mode,
                    reason: "发送者不在服务账号白名单中",
                });
            }
            let user = state
                .db
                .find_user_for_auth_by_id(&policy.service_user_id)
                .await?;
            match user.filter(|user| user.enabled) {
                Some(user) => Ok(RobotAuthorization::Authorized {
                    mode: policy.mode,
                    user,
                    alerts_only: false,
                    binding_state: RobotBindingState::Allowlisted,
                }),
                None => Ok(RobotAuthorization::Rejected {
                    mode: policy.mode,
                    reason: "服务账号不存在或已被禁用",
                }),
            }
        }
        RobotAuthMode::UserBinding => {
            let binding = sqlx::query(
                "SELECT rbac_user_id, alerts_only FROM robot_user_bindings WHERE platform = ? AND external_user_id = ? AND enabled = 1",
            )
            .bind(platform)
            .bind(external_user_id)
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            let Some(binding) = binding else {
                return Ok(RobotAuthorization::Unbound { mode: policy.mode });
            };
            let user = state
                .db
                .find_user_for_auth_by_id(&binding.get::<String, _>("rbac_user_id"))
                .await?;
            match user.filter(|user| user.enabled) {
                Some(user) => Ok(RobotAuthorization::Authorized {
                    mode: policy.mode,
                    user,
                    alerts_only: binding.get::<i64, _>("alerts_only") != 0,
                    binding_state: RobotBindingState::Bound,
                }),
                None => Ok(RobotAuthorization::Rejected {
                    mode: policy.mode,
                    reason: "绑定用户不存在或已被禁用",
                }),
            }
        }
    }
}

fn permission_denied(user: &UserAuthRow, permissions: &[&str]) -> Option<String> {
    let missing = permissions
        .iter()
        .filter(|permission| {
            !user
                .permissions
                .iter()
                .any(|granted| granted == **permission)
        })
        .copied()
        .collect::<Vec<_>>();
    if missing.is_empty() {
        None
    } else {
        Some(format!(
            "鉴权失败：RBAC 权限不足，缺少 {}。",
            missing.join("、")
        ))
    }
}

fn robot_identity_text(
    platform: &str,
    external_user_id: &str,
    mode: RobotAuthMode,
    binding_state: Option<RobotBindingState>,
    alerts_only: bool,
    user: Option<&UserAuthRow>,
) -> String {
    let mut lines = vec![
        format!("平台：{platform}"),
        format!("发送者 ID：{external_user_id}"),
        format!("鉴权模式：{}", mode.as_str()),
        format!(
            "绑定状态：{}",
            match binding_state {
                Some(RobotBindingState::Bound) => "已绑定",
                Some(RobotBindingState::Allowlisted) => "服务账号白名单已授权",
                None => match mode {
                    RobotAuthMode::UserBinding => "未绑定",
                    RobotAuthMode::ServiceAccount => "未获白名单授权",
                },
            }
        ),
        format!("告警专用：{}", if alerts_only { "是" } else { "否" }),
    ];
    if let Some(user) = user {
        let display_name = if user.display_name.trim().is_empty() {
            &user.username
        } else {
            &user.display_name
        };
        lines.extend([
            "鉴权状态：已授权".into(),
            format!("实际身份：{display_name}（{}）", user.username),
            format!("RBAC User ID：{}", user.id),
            format!("平台角色：{}", display_or_none(&user.roles)),
            format!("资源范围：{}", user.scope),
            format!("有效权限：{}", user.permissions.len()),
        ]);
    } else {
        lines.push("鉴权状态：未授权".into());
    }
    lines.join("\n")
}

fn display_or_none(values: &[String]) -> String {
    if values.is_empty() {
        "无".into()
    } else {
        values.join("、")
    }
}

fn robot_help() -> String {
    [
        "可用命令：",
        "绑定 <绑定码> / bind <code>：绑定当前平台账号",
        "解绑 / unbind：解除当前绑定",
        "身份 / whoami：查看当前发送者与有效 RBAC 身份",
        "帮助 / help：查看本帮助",
        "列表 / 对话列表 / list：列出可访问对话",
        "切换 <对话ID> / 继续 <对话ID>：切换当前对话",
        "新对话 / 清空：创建新对话",
        "当前 / current：查看当前对话",
        "停止 / stop：中断当前对话的任务",
        "角色 / 角色列表 / roles：列出可用角色",
        "角色 <角色名> / 切换角色 <角色名>：切换当前角色",
        "删除 <对话ID> / delete <对话ID>：删除可访问对话",
        "版本 / version：查看服务版本",
        "其他文本：直接发送给 AI 执行安全分析任务",
    ]
    .join("\n")
}

fn available_robot_roles(state: &AppState) -> Result<Vec<String>, ApiError> {
    let document = state
        .config_document
        .read()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    Ok(crate::roles::load_roles(state, &document)
        .into_iter()
        .filter(|(_, role)| {
            role.get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true)
        })
        .map(|(name, _)| name)
        .collect())
}

async fn current_robot_session(
    state: &AppState,
    session_key: &str,
) -> Result<Option<RobotSession>, ApiError> {
    let row = sqlx::query(
        "SELECT conversation_id, role_name, agent_mode FROM robot_user_sessions WHERE session_key = ?",
    )
    .bind(session_key)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(row.map(|row| RobotSession {
        conversation_id: row.get("conversation_id"),
        role_name: row.get("role_name"),
        agent_mode: row.get("agent_mode"),
    }))
}

async fn write_robot_session(
    state: &AppState,
    session_key: &str,
    conversation_id: &str,
    role_name: &str,
    agent_mode: &str,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO robot_user_sessions (session_key, conversation_id, role_name, agent_mode, updated_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT(session_key) DO UPDATE SET conversation_id = excluded.conversation_id, role_name = excluded.role_name, agent_mode = excluded.agent_mode, updated_at = excluded.updated_at",
    )
    .bind(session_key)
    .bind(conversation_id)
    .bind(role_name)
    .bind(agent_mode)
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(())
}

async fn wechat_qrcode(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "robot:write")?;
    let config = robot_config(&state, "wechat");
    let base_url = config_text(&config, "base_url");
    let base_url = if base_url.is_empty() {
        "https://ilinkai.weixin.qq.com".into()
    } else {
        base_url.trim_end_matches('/').to_owned()
    };
    let bot_type = payload
        .get("bot_type")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let configured = config_text(&config, "bot_type");
            if configured.is_empty() { "3".into() } else { configured }
        });
    let token = config_text(&config, "bot_token");
    let local_tokens = if token.is_empty() {
        json!([])
    } else {
        json!([token])
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let response = client
        .post(format!(
            "{base_url}/ilink/bot/get_bot_qrcode?bot_type={}",
            url_encode(&bot_type)
        ))
        .json(&json!({"local_token_list": local_tokens}))
        .send()
        .await
        .map_err(|error| ApiError::BadGateway(format!("failed to request qrcode: {error}")))?;
    if !response.status().is_success() {
        return Err(ApiError::BadGateway(format!(
            "wechat qrcode service returned {}",
            response.status().as_u16()
        )));
    }
    let value = response
        .json::<Value>()
        .await
        .map_err(|error| ApiError::BadGateway(error.to_string()))?;
    let qrcode = value
        .get("qrcode")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let image = value
        .get("qrcode_img_content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if qrcode.is_empty() || image.is_empty() {
        return Err(ApiError::BadGateway(
            "wechat service did not return a valid qrcode".into(),
        ));
    }
    let session_key = Uuid::new_v4().to_string();
    let mut logins = wechat_logins()
        .lock()
        .map_err(|_| ApiError::Internal("wechat login state lock poisoned".into()))?;
    logins.retain(|_, session| session.started_at.elapsed() <= Duration::from_secs(300));
    logins.insert(
        session_key.clone(),
        WechatLogin {
            qrcode: qrcode.clone(),
            base_url,
            started_at: Instant::now(),
            pending_verify: None,
        },
    );
    Ok(Json(json!({
        "session_key": session_key,
        "qrcode": qrcode,
        "qrcode_open_url": image,
        "message": "请使用微信扫描二维码并确认绑定",
    })))
}

fn url_encode(value: &str) -> String {
    reqwest::Url::parse(&format!("https://example.invalid/?value={value}"))
        .ok()
        .and_then(|url| {
            url.query_pairs()
                .find(|(key, _)| key == "value")
                .map(|(_, value)| value.into_owned())
        })
        .unwrap_or_default()
}

async fn wechat_qrcode_status(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "robot:read")?;
    let session_key = query.get("session_key").cloned().unwrap_or_default();
    if session_key.is_empty() {
        return Err(ApiError::BadRequest("session_key is required".into()));
    }
    let (qrcode, base_url, verify_code) = {
        let mut logins = wechat_logins()
            .lock()
            .map_err(|_| ApiError::Internal("wechat login state lock poisoned".into()))?;
        let session = logins
            .get_mut(&session_key)
            .ok_or_else(|| ApiError::NotFound("login session not found".into()))?;
        if session.started_at.elapsed() > Duration::from_secs(300) {
            logins.remove(&session_key);
            return Err(ApiError::Conflict("qrcode expired".into()));
        }
        let verify = query
            .get("verify_code")
            .cloned()
            .or_else(|| session.pending_verify.clone());
        (session.qrcode.clone(), session.base_url.clone(), verify)
    };
    let mut url = reqwest::Url::parse(&format!("{base_url}/ilink/bot/get_qrcode_status"))
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    url.query_pairs_mut().append_pair("qrcode", &qrcode);
    if let Some(code) = verify_code {
        url.query_pairs_mut().append_pair("verify_code", &code);
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(40))
        .build()
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let value = client
        .get(url)
        .send()
        .await
        .map_err(|error| ApiError::BadGateway(error.to_string()))?
        .json::<Value>()
        .await
        .map_err(|error| ApiError::BadGateway(error.to_string()))?;
    let status = value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("wait");
    if status != "confirmed" {
        return Ok(Json(json!({"status": status})));
    }
    let bot_token = value
        .get("bot_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let bot_id = value
        .get("ilink_bot_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if bot_token.is_empty() || bot_id.is_empty() {
        return Err(ApiError::BadGateway(
            "binding confirmed but bot credentials are missing".into(),
        ));
    }
    let user_id = value
        .get("ilink_user_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let saved_base = value
        .get("baseurl")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or(base_url);
    {
        let mut document = state
            .config_document
            .write()
            .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
        let root = document
            .as_mapping_mut()
            .ok_or_else(|| ApiError::Internal("configuration root must be a mapping".into()))?;
        let robots = root
            .entry(serde_yaml::Value::String("robots".into()))
            .or_insert_with(|| serde_yaml::Value::Mapping(Default::default()));
        let robots_map = robots
            .as_mapping_mut()
            .ok_or_else(|| ApiError::Internal("robots configuration must be a mapping".into()))?;
        let wechat = robots_map
            .entry(serde_yaml::Value::String("wechat".into()))
            .or_insert_with(|| serde_yaml::Value::Mapping(Default::default()));
        let wechat_map = wechat
            .as_mapping_mut()
            .ok_or_else(|| ApiError::Internal("wechat configuration must be a mapping".into()))?;
        for (key, value) in [
            ("enabled", serde_yaml::Value::Bool(true)),
            ("bot_token", serde_yaml::Value::String(bot_token.clone())),
            ("ilink_bot_id", serde_yaml::Value::String(bot_id.clone())),
            ("ilink_user_id", serde_yaml::Value::String(user_id.clone())),
            ("base_url", serde_yaml::Value::String(saved_base.clone())),
        ] {
            wechat_map.insert(serde_yaml::Value::String(key.into()), value);
        }
        crate::server::persist_config_document(&state, &document)?;
    }
    if let Ok(mut logins) = wechat_logins().lock() {
        logins.remove(&session_key);
    }
    Ok(Json(json!({
        "status": "confirmed",
        "message": "绑定成功，微信机器人已启用",
        "ilink_bot_id": bot_id,
        "ilink_user_id": user_id,
    })))
}

async fn wechat_verify_code(
    _state: State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "robot:write")?;
    let session_key = payload
        .get("session_key")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let code = payload
        .get("verify_code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if session_key.is_empty() || code.is_empty() {
        return Err(ApiError::BadRequest(
            "session_key and verify_code are required".into(),
        ));
    }
    let mut logins = wechat_logins()
        .lock()
        .map_err(|_| ApiError::Internal("wechat login state lock poisoned".into()))?;
    let session = logins
        .get_mut(session_key)
        .ok_or_else(|| ApiError::NotFound("login session not found".into()))?;
    session.pending_verify = Some(code.to_owned());
    Ok(Json(json!({"message": "已提交配对码，请继续等待绑定"})))
}

async fn wechat_status(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "robot:read")?;
    let config = robot_config(&state, "wechat");
    let token = config_text(&config, "bot_token");
    let bot_id = config_text(&config, "ilink_bot_id");
    Ok(Json(json!({
        "enabled": config_enabled(&config),
        "bound": !token.is_empty() && !bot_id.is_empty(),
        "ilink_bot_id": bot_id,
        "ilink_user_id": config_text(&config, "ilink_user_id"),
        "base_url": config_text(&config, "base_url"),
    })))
}

fn wecom_signature(token: &str, timestamp: &str, nonce: &str, payload: &str) -> String {
    let mut values = [token, timestamp, nonce, payload];
    values.sort_unstable();
    hex::encode(Sha1::digest(values.concat().as_bytes()))
}

fn wecom_accept_fresh_request(timestamp: &str, nonce: &str, signature: &str) -> bool {
    static REPLAY: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    let Ok(timestamp_value) = timestamp.parse::<i64>() else {
        return false;
    };
    let now = Utc::now().timestamp();
    if (now - timestamp_value).abs() > 300 {
        return false;
    }
    let key = format!("{timestamp}:{nonce}:{signature}");
    let Ok(mut replay) = REPLAY.get_or_init(|| Mutex::new(HashMap::new())).lock() else {
        return false;
    };
    replay.retain(|_, seen_at: &mut Instant| seen_at.elapsed() < Duration::from_secs(600));
    if replay.contains_key(&key) {
        return false;
    }
    replay.insert(key, Instant::now());
    true
}

fn wecom_key(encoded: &str) -> Result<Vec<u8>, ApiError> {
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(format!("{}=", encoded.trim()))
        .map_err(|_| ApiError::BadRequest("invalid wecom encoding_aes_key".into()))?;
    if decoded.len() != 32 {
        return Err(ApiError::BadRequest(
            "wecom encoding_aes_key must decode to 32 bytes".into(),
        ));
    }
    Ok(decoded)
}

fn wecom_decrypt(encoded_key: &str, encrypted: &str) -> Result<Vec<u8>, ApiError> {
    let key = wecom_key(encoded_key)?;
    let mut buffer = base64::engine::general_purpose::STANDARD
        .decode(encrypted.trim())
        .map_err(|_| ApiError::BadRequest("invalid wecom encrypted payload".into()))?;
    if buffer.is_empty() || buffer.len() % 16 != 0 {
        return Err(ApiError::BadRequest(
            "invalid wecom encrypted payload length".into(),
        ));
    }
    let plaintext = cbc::Decryptor::<aes::Aes256>::new_from_slices(&key, &key[..16])
        .map_err(|_| ApiError::Internal("failed to initialize wecom decryptor".into()))?
        .decrypt_padded_mut::<Pkcs7>(&mut buffer)
        .map_err(|_| ApiError::BadRequest("invalid wecom encryption padding".into()))?;
    if plaintext.len() < 20 {
        return Err(ApiError::BadRequest(
            "invalid wecom decrypted payload".into(),
        ));
    }
    let length = u32::from_be_bytes(
        plaintext[16..20]
            .try_into()
            .map_err(|_| ApiError::BadRequest("invalid wecom message length".into()))?,
    ) as usize;
    if length > plaintext.len().saturating_sub(20) {
        return Err(ApiError::BadRequest(
            "wecom message length exceeds payload".into(),
        ));
    }
    Ok(plaintext[20..20 + length].to_vec())
}

fn wecom_encrypt(
    encoded_key: &str,
    message: &[u8],
    corp_id: &str,
) -> Result<String, ApiError> {
    let key = wecom_key(encoded_key)?;
    if message.len() > u32::MAX as usize {
        return Err(ApiError::BadRequest("wecom message is too large".into()));
    }
    let mut payload = Vec::with_capacity(20 + message.len() + corp_id.len() + 16);
    payload.extend_from_slice(&Uuid::new_v4().into_bytes());
    payload.extend_from_slice(&(message.len() as u32).to_be_bytes());
    payload.extend_from_slice(message);
    payload.extend_from_slice(corp_id.as_bytes());
    let message_length = payload.len();
    payload.resize(message_length + 16, 0);
    let encrypted = cbc::Encryptor::<aes::Aes256>::new_from_slices(&key, &key[..16])
        .map_err(|_| ApiError::Internal("failed to initialize wecom encryptor".into()))?
        .encrypt_padded_mut::<Pkcs7>(&mut payload, message_length)
        .map_err(|_| ApiError::Internal("failed to encrypt wecom response".into()))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(encrypted))
}

fn wecom_cdata(value: &str) -> String {
    value.replace("]]>", "]]]]><![CDATA[>")
}

async fn wecom_verify(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let config = robot_config(&state, "wecom");
    if !config_enabled(&config) {
        return Ok(axum::http::StatusCode::NOT_FOUND.into_response());
    }
    let token = config_text(&config, "token");
    if token.is_empty() {
        return Err(ApiError::Forbidden("wecom token is not configured".into()));
    }
    let signature = query.get("msg_signature").or_else(|| query.get("signature")).cloned().unwrap_or_default();
    let timestamp = query.get("timestamp").cloned().unwrap_or_default();
    let nonce = query.get("nonce").cloned().unwrap_or_default();
    let echo = query.get("echostr").cloned().unwrap_or_default();
    if echo.is_empty() || signature != wecom_signature(&token, &timestamp, &nonce, &echo) {
        return Err(ApiError::Forbidden("invalid wecom signature".into()));
    }
    let encoding_key = config_text(&config, "encoding_aes_key");
    let response = if encoding_key.is_empty() {
        echo
    } else {
        String::from_utf8(wecom_decrypt(&encoding_key, &echo)?)
            .map_err(|_| ApiError::BadRequest("wecom echostr is not utf-8".into()))?
    };
    Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], response).into_response())
}

async fn wecom_message(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let config = robot_config(&state, "wecom");
    if !config_enabled(&config) {
        return Ok(axum::http::StatusCode::NOT_FOUND.into_response());
    }
    let token = config_text(&config, "token");
    if token.is_empty() {
        return Err(ApiError::Forbidden("wecom token is not configured".into()));
    }
    let signature = query
        .get("msg_signature")
        .cloned()
        .unwrap_or_default();
    let timestamp = query.get("timestamp").cloned().unwrap_or_default();
    let nonce = query.get("nonce").cloned().unwrap_or_default();
    let body = String::from_utf8_lossy(&body).into_owned();
    let encrypted = xml_tag(&body, "Encrypt").unwrap_or_default();
    if signature.is_empty()
        || signature != wecom_signature(&token, &timestamp, &nonce, &encrypted)
        || !wecom_accept_fresh_request(&timestamp, &nonce, &signature)
    {
        return Err(ApiError::Forbidden("invalid wecom signature".into()));
    }
    let encoding_key = config_text(&config, "encoding_aes_key");
    if !encoding_key.is_empty() && encrypted.is_empty() {
        return Err(ApiError::Forbidden(
            "plaintext wecom callback is not allowed when encryption is enabled".into(),
        ));
    }
    let message = if encrypted.is_empty() {
        body
    } else if !encoding_key.is_empty() {
        String::from_utf8(wecom_decrypt(&encoding_key, &encrypted)?)
            .map_err(|_| ApiError::BadRequest("wecom message is not utf-8".into()))?
    } else {
        return Err(ApiError::BadRequest(
            "encrypted wecom callback requires encoding_aes_key".into(),
        ));
    };
    let from_user = xml_tag(&message, "FromUserName").unwrap_or_default();
    let to_user = xml_tag(&message, "ToUserName").unwrap_or_default();
    let content = xml_tag(&message, "Content").unwrap_or_default();
    let reply = robot_reply(&state, "wecom", &from_user, &content).await?;
    let response = if encoding_key.is_empty() {
        format!(
            "<xml><ToUserName><![CDATA[{from_user}]]></ToUserName><FromUserName><![CDATA[{to_user}]]></FromUserName><CreateTime>{}</CreateTime><MsgType><![CDATA[text]]></MsgType><Content><![CDATA[{}]]></Content></xml>",
            Utc::now().timestamp(),
            wecom_cdata(&reply)
        )
    } else {
        let corp_id = config_text(&config, "corp_id");
        let plain_response = format!(
            "<xml><ToUserName><![CDATA[{from_user}]]></ToUserName><FromUserName><![CDATA[{to_user}]]></FromUserName><CreateTime>{}</CreateTime><MsgType><![CDATA[text]]></MsgType><Content><![CDATA[{}]]></Content></xml>",
            Utc::now().timestamp(),
            wecom_cdata(&reply)
        );
        let encrypted_response = wecom_encrypt(&encoding_key, plain_response.as_bytes(), &corp_id)?;
        let response_signature =
            wecom_signature(&token, &timestamp, &nonce, &encrypted_response);
        format!(
            "<xml><Encrypt><![CDATA[{encrypted_response}]]></Encrypt><MsgSignature><![CDATA[{response_signature}]]></MsgSignature><TimeStamp><![CDATA[{timestamp}]]></TimeStamp><Nonce><![CDATA[{nonce}]]></Nonce></xml>"
        )
    };
    Ok(([(header::CONTENT_TYPE, "text/xml; charset=utf-8")], response).into_response())
}

fn xml_tag(input: &str, tag: &str) -> Option<String> {
    let start = format!("<{tag}>");
    let end = format!("</{tag}>");
    let value = input.split_once(&start)?.1.split_once(&end)?.0;
    Some(
        value
            .trim()
            .trim_start_matches("<![CDATA[")
            .trim_end_matches("]]>")
            .to_owned(),
    )
}

async fn dingtalk_message(
    State(state): State<AppState>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let config = robot_config(&state, "dingtalk");
    if !config_enabled(&config) {
        return Ok(Json(json!({})));
    }
    let _ = &state;
    Ok(Json(json!({"message": "ok", "received": payload.get("msgtype").is_some()})))
}

async fn lark_message(
    State(state): State<AppState>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let config = robot_config(&state, "lark");
    if !config_enabled(&config) {
        return Ok(Json(json!({})));
    }
    if let Some(challenge) = payload.get("challenge").and_then(Value::as_str) {
        let expected = config_text(&config, "verify_token");
        let received = payload
            .get("token")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !expected.is_empty() && expected != received {
            return Err(ApiError::Forbidden("invalid lark verification token".into()));
        }
        return Ok(Json(json!({"challenge": challenge})));
    }
    Ok(Json(json!({})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wecom_encrypts_and_decrypts_round_trip() {
        let encoded_key = base64::engine::general_purpose::STANDARD
            .encode([7_u8; 32]);
        let encoded_key = encoded_key.trim_end_matches('=');
        let ciphertext =
            wecom_encrypt(encoded_key, b"<xml>hello</xml>", "corp-id").expect("encrypt");
        assert_ne!(ciphertext, "<xml>hello</xml>");
        assert_eq!(
            wecom_decrypt(encoded_key, &ciphertext).expect("decrypt"),
            b"<xml>hello</xml>"
        );
    }

    #[test]
    fn wecom_signature_includes_payload_and_rejects_replay() {
        let timestamp = Utc::now().timestamp().to_string();
        let nonce = Uuid::new_v4().simple().to_string();
        let signature = wecom_signature("token", &timestamp, &nonce, "encrypted");
        assert_ne!(
            signature,
            wecom_signature("token", &timestamp, &nonce, "different")
        );
        assert!(wecom_accept_fresh_request(&timestamp, &nonce, &signature));
        assert!(!wecom_accept_fresh_request(&timestamp, &nonce, &signature));
    }

    #[test]
    fn robot_default_mode_honors_multi_agent_configuration() {
        let deep: serde_yaml::Value = serde_yaml::from_str(
            "multi_agent:\n  enabled: true\n  robot_default_agent_mode: plan_execute\n",
        )
        .unwrap();
        assert_eq!(
            robot_orchestration_from_document(&deep).unwrap().as_deref(),
            Some("plan_execute")
        );

        let disabled: serde_yaml::Value = serde_yaml::from_str(
            "multi_agent:\n  enabled: false\n  robot_default_agent_mode: supervisor\n",
        )
        .unwrap();
        assert!(robot_orchestration_from_document(&disabled).unwrap().is_none());

        let invalid: serde_yaml::Value =
            serde_yaml::from_str("multi_agent:\n  robot_default_agent_mode: invalid\n").unwrap();
        assert!(robot_orchestration_from_document(&invalid).is_err());
    }
}
