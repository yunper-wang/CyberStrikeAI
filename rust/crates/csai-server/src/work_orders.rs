//! 工单化挖洞编排（借鉴编排模式，自有实现）。
//!
//! 只借鉴“意图先工单化、Router 分派、worker 独立会话、授权分级、
//! 主动发现只建议不自动执行”的工作模式，不复制任何外部项目代码、
//! 文案与素材，不引入外部运行时依赖：
//! - 意图/逻辑用例/事实/漏洞/任务/深度测评/覆盖阶段/矛盾校准均可
//!   转工单，来源血缘落库可回溯；存量体系不改、只引用。
//! - 状态机 待批准 → 待执行 → 执行中 → 待复核 → 完成，待批准/待执行
//!   可拒绝；非法流转后端一律 409 拒绝，不静默跳步。
//! - Router 按来源与关键词建议 worker 角色，人工可改派；worker
//!   智能体引用须存在于现有 markdown 智能体体系。
//! - 开始执行登记独立 worker 会话（会话 ID + 仅含本工单的上下文
//!   摘要），不同工单会话互不串话；工单本身不自动攻击真实目标，
//!   实际测试仍走既有对话/任务/深度测评及其范围纪律。
//! - 授权分级：派任务授权名单 + accept 模式（仅记录/需批准/自动
//!   执行）。主动发现默认仅记录待批准，永不自动转待执行；名单外、
//!   超项目范围、超预算一律 fail-closed 拒绝并说明原因。

use axum::Json;
use axum::extract::{Path, State};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::db::sqlite_time_now;
use crate::project_context::{ScopeCheckMode, TargetScopeGuard};
use crate::server::{ApiError, AppState, Authenticated, ensure_permission as require};

pub const STATUSES: &[&str] = &[
    "pending_approval",
    "ready",
    "running",
    "pending_review",
    "completed",
    "rejected",
];
pub const SOURCE_KINDS: &[&str] = &[
    "manual",
    "intent",
    "logic_case",
    "fact",
    "vulnerability",
    "task_queue",
    "deep_assessment",
    "methodology_stage",
    "calibration",
    "proactive",
];
pub const ACCEPT_MODES: &[&str] = &["record_only", "approval_required", "auto_execute"];
pub const WORKER_ROLES: &[(&str, &str)] = &[
    ("recon", "侦察"),
    ("web", "Web 漏洞"),
    ("api", "接口安全"),
    ("business_logic", "业务逻辑"),
    ("auth", "认证授权"),
    ("reviewer", "独立复核"),
    ("general", "通用"),
];
pub const PRIORITIES: &[&str] = &["low", "normal", "high", "urgent"];

fn clean(value: &str, max: usize) -> String {
    value.trim().chars().take(max).collect()
}

fn actor(authenticated: &Authenticated) -> String {
    let name = authenticated.0.user.display_name.trim();
    if name.is_empty() {
        authenticated.0.user.username.clone()
    } else {
        name.to_owned()
    }
}

fn username(authenticated: &Authenticated) -> String {
    authenticated.0.user.username.clone()
}

async fn guard_project(
    state: &AppState,
    authenticated: &Authenticated,
    project_id: &str,
    write: bool,
) -> Result<(), ApiError> {
    require(
        &authenticated.0,
        if write { "project:write" } else { "project:read" },
    )?;
    if !state
        .db
        .user_can_access_project(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            project_id,
        )
        .await?
    {
        return Err(ApiError::NotFound("项目不存在或无权访问".into()));
    }
    Ok(())
}

/* ---------------- 纯函数（可单测） ---------------- */

/// 状态机：返回动作目标状态，非法流转返回 None（调用方 409）。
pub fn transition_target(status: &str, action: &str) -> Option<&'static str> {
    match (status, action) {
        ("pending_approval", "approve") => Some("ready"),
        ("pending_approval", "reject") => Some("rejected"),
        ("ready", "reject") => Some("rejected"),
        ("ready", "start") => Some("running"),
        ("running", "submit_review") => Some("pending_review"),
        ("pending_review", "complete") => Some("completed"),
        ("pending_review", "return") => Some("running"),
        _ => None,
    }
}

pub fn status_label(status: &str) -> &'static str {
    match status {
        "pending_approval" => "待批准",
        "ready" => "待执行",
        "running" => "执行中",
        "pending_review" => "待复核",
        "completed" => "完成",
        "rejected" => "拒绝",
        _ => "未知",
    }
}

/// Router 建议：按来源优先、标题/意图关键词其次，确定性规则不冒充模型判断。
pub fn suggest_worker_role(source_kind: &str, title: &str, intent: &str) -> &'static str {
    match source_kind {
        "logic_case" => return "business_logic",
        "calibration" => return "reviewer",
        "vulnerability" => return "reviewer",
        _ => {}
    }
    let text = format!("{title} {intent}").to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    if has(&["越权", "idor", "bola", "认证", "登录", "会话", "jwt", "oauth", "权限"]) {
        "auth"
    } else if has(&["业务逻辑", "竞态", "金额", "流程绕过", "状态篡改", "重复提交"]) {
        "business_logic"
    } else if has(&["api", "接口", "graphql", "swagger", "openapi"]) {
        "api"
    } else if has(&["子域", "端口", "侦察", "资产", "指纹", "目录扫描", "recon", "nmap"]) {
        "recon"
    } else if has(&["复核", "校准", "矛盾", "负对照", "review"]) {
        "reviewer"
    } else if has(&[
        "注入", "xss", "ssrf", "上传", "穿越", "命令执行", "sqli", "漏洞",
    ]) {
        "web"
    } else {
        "general"
    }
}

/// 创建时初始状态：主动发现恒待批准；自动执行仅对名单内派单人生效。
pub fn initial_status(accept_mode: &str, proactive: bool) -> &'static str {
    if proactive {
        return "pending_approval";
    }
    match accept_mode {
        "auto_execute" => "ready",
        _ => "pending_approval",
    }
}

/// 派单授权：名单为空 = 未配置（沿用项目写权限）；已配置则名单外拒绝。
pub fn dispatcher_allowed(dispatchers: &[String], user: &str) -> bool {
    dispatchers.is_empty()
        || dispatchers
            .iter()
            .any(|d| d.eq_ignore_ascii_case(user.trim()))
}

/// 预算闸门：工单预估超过策略上限（0 = 未设置）即拒绝并说明。
pub fn budget_violation(
    estimated_minutes: i64,
    estimated_cost_cents: i64,
    max_minutes: i64,
    max_cost_cents: i64,
) -> Option<String> {
    if estimated_minutes < 0 || estimated_cost_cents < 0 {
        return Some("预估时间/花费不能为负数".into());
    }
    if max_minutes > 0 && estimated_minutes > max_minutes {
        return Some(format!(
            "工单预估时间 {estimated_minutes} 分钟超过策略上限 {max_minutes} 分钟，已拒绝；请拆分工单或调高上限"
        ));
    }
    if max_cost_cents > 0 && estimated_cost_cents > max_cost_cents {
        return Some(format!(
            "工单预估花费 {estimated_cost_cents} 分超过策略上限 {max_cost_cents} 分，已拒绝；请拆分工单或调高上限"
        ));
    }
    None
}

/// 四维预算（轮次/token/花费/时长）封顶：任一维度预估/用量超上限即拒绝。
/// 0 = 该维度未设置上限。借鉴统一运行限额模式，自有实现。
#[allow(clippy::too_many_arguments)]
pub fn budget_violation_4d(
    rounds: i64,
    tokens: i64,
    minutes: i64,
    cost_cents: i64,
    max_rounds: i64,
    max_tokens: i64,
    max_minutes: i64,
    max_cost_cents: i64,
) -> Option<String> {
    if rounds < 0 || tokens < 0 || minutes < 0 || cost_cents < 0 {
        return Some("轮次/token/时间/花费不能为负数".into());
    }
    for (label, value, max) in [
        ("轮次", rounds, max_rounds),
        ("token", tokens, max_tokens),
        ("时间（分钟）", minutes, max_minutes),
        ("花费（分）", cost_cents, max_cost_cents),
    ] {
        if max > 0 && value > max {
            return Some(format!(
                "工单{label} {value} 超过策略上限 {max}，已拒绝/暂停；请拆分工单、换路或调高上限后恢复"
            ));
        }
    }
    None
}

/// 禁止自批：批准人不得是派单人。存量兼容：旧工单无派单人用户名
/// （created_by_username 为空）不追溯拦截；名单不足 2 人且未显式开启
/// separate_approver 时单人项目不拦截（否则单人无法推进），但界面与
/// 策略说明明示该兼容口径，不冒充已分离。名单 >=2 人或显式开启即强制。
pub fn self_approval_blocked(
    separate_approver: bool,
    dispatcher_count: usize,
    creator_username: &str,
    approver_username: &str,
) -> bool {
    if creator_username.trim().is_empty() {
        return false;
    }
    if !separate_approver && dispatcher_count < 2 {
        return false;
    }
    creator_username.eq_ignore_ascii_case(approver_username.trim())
}

/// worker 会话上下文摘要：只含本工单字段，保证会话隔离不串话。
pub fn session_context_summary(
    title: &str,
    intent: &str,
    target_ref: &str,
    acceptance: &str,
    source_label: &str,
) -> String {
    let mut parts = vec![format!("工单：{}", clean(title, 200))];
    if !intent.trim().is_empty() {
        parts.push(format!("意图：{}", clean(intent, 1000)));
    }
    if !target_ref.trim().is_empty() {
        parts.push(format!("目标引用：{}", clean(target_ref, 500)));
    }
    if !acceptance.trim().is_empty() {
        parts.push(format!("验收：{}", clean(acceptance, 1000)));
    }
    if !source_label.trim().is_empty() {
        parts.push(format!("来源：{}", clean(source_label, 300)));
    }
    parts.push("范围纪律：仅在项目授权范围内测试，超范围停止并回报。".into());
    parts.join("\n")
}

/* ---------------- 策略 ---------------- */

#[derive(Debug, Clone)]
struct Policy {
    accept_mode: String,
    dispatchers: Vec<String>,
    max_minutes: i64,
    max_cost_cents: i64,
    max_rounds: i64,
    max_tokens: i64,
    separate_approver: bool,
    updated_by: String,
    updated_at: String,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            accept_mode: "approval_required".into(),
            dispatchers: Vec::new(),
            max_minutes: 0,
            max_cost_cents: 0,
            max_rounds: 0,
            max_tokens: 0,
            separate_approver: false,
            updated_by: String::new(),
            updated_at: String::new(),
        }
    }
}

async fn load_policy(state: &AppState, project_id: &str) -> Result<Policy, ApiError> {
    let row = sqlx::query(
        "SELECT accept_mode, dispatchers_json, max_minutes, max_cost_cents, \
         COALESCE(max_rounds,0) AS max_rounds, COALESCE(max_tokens,0) AS max_tokens, \
         COALESCE(separate_approver,0) AS separate_approver, \
         updated_by, updated_at FROM work_order_policies WHERE project_id = ?",
    )
    .bind(project_id)
    .fetch_optional(state.db.pool())
    .await?;
    Ok(match row {
        Some(r) => Policy {
            accept_mode: r.get("accept_mode"),
            dispatchers: serde_json::from_str(&r.get::<String, _>("dispatchers_json"))
                .unwrap_or_default(),
            max_minutes: r.get("max_minutes"),
            max_cost_cents: r.get("max_cost_cents"),
            max_rounds: r.get("max_rounds"),
            max_tokens: r.get("max_tokens"),
            separate_approver: r.get::<i64, _>("separate_approver") != 0,
            updated_by: r.get("updated_by"),
            updated_at: r.get("updated_at"),
        },
        None => Policy::default(),
    })
}

fn policy_json(policy: &Policy) -> Value {
    json!({
        "accept_mode": policy.accept_mode,
        "dispatchers": policy.dispatchers,
        "max_minutes": policy.max_minutes,
        "max_cost_cents": policy.max_cost_cents,
        "max_rounds": policy.max_rounds,
        "max_tokens": policy.max_tokens,
        "separate_approver": policy.separate_approver,
        "self_approval_note": "禁止自批：名单>=2人或开启强制分离时，批准人不得是派单人；单人/存量无派单人记录工单兼容放行并在此明示，不冒充已分离。",
        "updated_by": policy.updated_by,
        "updated_at": policy.updated_at,
        "note": "主动发现恒为仅记录待批准，不受 accept 模式影响；自动执行=名单内派单自动批准转待执行，不自动攻击真实目标，开始执行仍须登记 worker 会话。",
    })
}

fn ensure_dispatcher(policy: &Policy, authenticated: &Authenticated) -> Result<(), ApiError> {
    if dispatcher_allowed(&policy.dispatchers, &username(authenticated)) {
        Ok(())
    } else {
        Err(ApiError::Forbidden(format!(
            "当前用户「{}」不在派任务授权名单内，已拒绝（fail-closed）；请联系项目管理员调整名单",
            username(authenticated)
        )))
    }
}

/// 范围闸门：复用项目 scope_json 守卫（targets 白名单 + exclude）。
async fn ensure_in_scope(
    state: &AppState,
    project_id: &str,
    texts: &[&str],
) -> Result<(), ApiError> {
    let scope_json: String = sqlx::query_scalar(
        "SELECT COALESCE(scope_json,'') FROM projects WHERE id = ?",
    )
    .bind(project_id)
    .fetch_optional(state.db.pool())
    .await?
    .unwrap_or_default();
    let guard = TargetScopeGuard::from_scope_json(&scope_json);
    for text in texts {
        if let Some(violation) = guard.check_text(text, ScopeCheckMode::Full) {
            return Err(ApiError::Forbidden(format!(
                "工单目标「{}」超出项目授权范围（{}），已拒绝（fail-closed）；请修正目标或先更新项目范围",
                violation.matched, violation.kind
            )));
        }
    }
    Ok(())
}

fn ensure_budget_4d(
    policy: &Policy,
    rounds: i64,
    tokens: i64,
    minutes: i64,
    cost_cents: i64,
) -> Result<(), ApiError> {
    match budget_violation_4d(
        rounds,
        tokens,
        minutes,
        cost_cents,
        policy.max_rounds,
        policy.max_tokens,
        policy.max_minutes,
        policy.max_cost_cents,
    ) {
        Some(reason) => Err(ApiError::Forbidden(reason)),
        None => Ok(()),
    }
}

/* ---------------- 工单读写 ---------------- */

fn order_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "project_id": row.get::<String, _>("project_id"),
        "title": row.get::<String, _>("title"),
        "intent": row.get::<String, _>("intent"),
        "source_kind": row.get::<String, _>("source_kind"),
        "source_ref": row.get::<String, _>("source_ref"),
        "source_label": row.get::<String, _>("source_label"),
        "status": row.get::<String, _>("status"),
        "priority": row.get::<String, _>("priority"),
        "worker_role": row.get::<String, _>("worker_role"),
        "agent_ref": row.get::<String, _>("agent_ref"),
        "target_ref": row.get::<String, _>("target_ref"),
        "acceptance": row.get::<String, _>("acceptance"),
        "estimated_minutes": row.get::<i64, _>("estimated_minutes"),
        "estimated_cost_cents": row.get::<i64, _>("estimated_cost_cents"),
        "estimated_rounds": row.try_get::<i64, _>("estimated_rounds").unwrap_or(0),
        "estimated_tokens": row.try_get::<i64, _>("estimated_tokens").unwrap_or(0),
        "used_rounds": row.try_get::<i64, _>("used_rounds").unwrap_or(0),
        "used_tokens": row.try_get::<i64, _>("used_tokens").unwrap_or(0),
        "used_minutes": row.try_get::<i64, _>("used_minutes").unwrap_or(0),
        "used_cost_cents": row.try_get::<i64, _>("used_cost_cents").unwrap_or(0),
        "budget_state": row.try_get::<String, _>("budget_state").unwrap_or_else(|_| "ok".into()),
        "budget_pause_reason": row.try_get::<String, _>("budget_pause_reason").unwrap_or_default(),
        "created_by_username": row.try_get::<String, _>("created_by_username").unwrap_or_default(),
        "proactive": row.get::<i64, _>("proactive") != 0,
        "dedupe_key": row.get::<String, _>("dedupe_key"),
        "result_summary": row.get::<String, _>("result_summary"),
        "created_by": row.get::<String, _>("created_by"),
        "created_at": row.get::<String, _>("created_at"),
        "updated_at": row.get::<String, _>("updated_at"),
    })
}

async fn fetch_order(
    state: &AppState,
    project_id: &str,
    order_id: &str,
) -> Result<sqlx::sqlite::SqliteRow, ApiError> {
    sqlx::query("SELECT * FROM work_orders WHERE id = ? AND project_id = ?")
        .bind(order_id)
        .bind(project_id)
        .fetch_optional(state.db.pool())
        .await?
        .ok_or_else(|| ApiError::NotFound("工单不存在".into()))
}

#[allow(clippy::too_many_arguments)]
async fn record_event(
    state: &AppState,
    project_id: &str,
    order_id: &str,
    action: &str,
    from_status: &str,
    to_status: &str,
    note: &str,
    authenticated: &Authenticated,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO work_order_events(id, order_id, project_id, action, \
         from_status, to_status, note, actor, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(order_id)
    .bind(project_id)
    .bind(action)
    .bind(from_status)
    .bind(to_status)
    .bind(clean(note, 2000))
    .bind(actor(authenticated))
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await?;
    Ok(())
}

/// 来源血缘校验：引用必须真实存在且属本项目，不接受自由文本冒充来源。
async fn validate_source(
    state: &AppState,
    project_id: &str,
    source_kind: &str,
    source_ref: &str,
) -> Result<String, ApiError> {
    if source_ref.is_empty() {
        return Ok(String::new());
    }
    let label: Option<String> = match source_kind {
        "logic_case" => sqlx::query_scalar(
            "SELECT title FROM logic_test_cases WHERE id = ? AND project_id = ?",
        )
        .bind(source_ref)
        .bind(project_id)
        .fetch_optional(state.db.pool())
        .await?,
        "fact" => sqlx::query_scalar(
            "SELECT summary FROM project_facts WHERE id = ? AND project_id = ?",
        )
        .bind(source_ref)
        .bind(project_id)
        .fetch_optional(state.db.pool())
        .await?,
        "vulnerability" => sqlx::query_scalar(
            "SELECT title FROM vulnerabilities WHERE id = ? AND project_id = ?",
        )
        .bind(source_ref)
        .bind(project_id)
        .fetch_optional(state.db.pool())
        .await?,
        "task_queue" => sqlx::query_scalar(
            "SELECT COALESCE(title,'') FROM batch_task_queues WHERE id = ? AND project_id = ?",
        )
        .bind(source_ref)
        .bind(project_id)
        .fetch_optional(state.db.pool())
        .await?,
        "deep_assessment" => sqlx::query_scalar(
            "SELECT name FROM deep_assessments WHERE id = ? AND project_id = ?",
        )
        .bind(source_ref)
        .bind(project_id)
        .fetch_optional(state.db.pool())
        .await?,
        "calibration" => sqlx::query_scalar(
            "SELECT context_key FROM fact_calibration_tasks WHERE id = ? AND project_id = ?",
        )
        .bind(source_ref)
        .bind(project_id)
        .fetch_optional(state.db.pool())
        .await?,
        "methodology_stage" => crate::methodology::STAGES
            .iter()
            .find(|s| s.key == source_ref)
            .map(|s| s.name.to_owned()),
        // manual/intent/proactive 的 source_ref 为自由引用文本，不冒充实体校验
        _ => return Ok(String::new()),
    };
    match label {
        Some(label) => Ok(label),
        None => Err(ApiError::BadRequest(format!(
            "来源引用「{source_ref}」不存在于本项目（{source_kind}），已拒绝；请从现有用例/事实/漏洞/任务中选择"
        ))),
    }
}

async fn validate_agent_ref(
    state: &AppState,
    authenticated: &Authenticated,
    agent_ref: &str,
) -> Result<(), ApiError> {
    if agent_ref.is_empty() {
        return Ok(());
    }
    let Json(payload) = crate::markdown_agents::list_markdown_agents(
        State(state.clone()),
        Authenticated(authenticated.0.clone()),
    )
    .await?;
    let exists = payload["agents"]
        .as_array()
        .map(|agents| {
            agents.iter().any(|agent| {
                agent["id"].as_str() == Some(agent_ref)
                    || agent["name"].as_str() == Some(agent_ref)
                    || agent["filename"].as_str() == Some(agent_ref)
            })
        })
        .unwrap_or(false);
    if exists {
        Ok(())
    } else {
        Err(ApiError::BadRequest(format!(
            "worker 智能体「{agent_ref}」不存在于现有智能体体系，请从列表选择"
        )))
    }
}

async fn overview_payload(state: &AppState, project_id: &str) -> Result<Value, ApiError> {
    let policy = load_policy(state, project_id).await?;
    let orders = sqlx::query(
        "SELECT * FROM work_orders WHERE project_id = ? \
         ORDER BY created_at DESC LIMIT 300",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let sessions = sqlx::query(
        "SELECT * FROM work_order_sessions WHERE project_id = ? \
         ORDER BY started_at ASC LIMIT 500",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let events = sqlx::query(
        "SELECT * FROM work_order_events WHERE project_id = ? \
         ORDER BY created_at ASC LIMIT 1000",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;

    let orders_json: Vec<Value> = orders
        .iter()
        .map(|row| {
            let mut value = order_json(row);
            let id: String = row.get("id");
            value["sessions"] = json!(sessions
                .iter()
                .filter(|s| s.get::<String, _>("order_id") == id)
                .map(|s| json!({
                    "id": s.get::<String, _>("id"),
                    "session_id": s.get::<String, _>("session_id"),
                    "worker_role": s.get::<String, _>("worker_role"),
                    "agent_ref": s.get::<String, _>("agent_ref"),
                    "context_summary": s.get::<String, _>("context_summary"),
                    "started_by": s.get::<String, _>("started_by"),
                    "started_at": s.get::<String, _>("started_at"),
                    "ended_at": s.get::<String, _>("ended_at"),
                }))
                .collect::<Vec<_>>());
            value["events"] = json!(events
                .iter()
                .filter(|e| e.get::<String, _>("order_id") == id)
                .map(|e| json!({
                    "id": e.get::<String, _>("id"),
                    "action": e.get::<String, _>("action"),
                    "from_status": e.get::<String, _>("from_status"),
                    "to_status": e.get::<String, _>("to_status"),
                    "note": e.get::<String, _>("note"),
                    "actor": e.get::<String, _>("actor"),
                    "created_at": e.get::<String, _>("created_at"),
                }))
                .collect::<Vec<_>>());
            value
        })
        .collect();

    // 来源候选：现有体系真实记录，供转工单选择（不造假候选）。
    let logic_cases = sqlx::query(
        "SELECT id, title, scenario, conclusion, target_ref FROM logic_test_cases \
         WHERE project_id = ? AND conclusion = 'pending' ORDER BY created_at DESC LIMIT 50",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    let facts = sqlx::query(
        "SELECT id, fact_key, summary, confidence FROM project_facts \
         WHERE project_id = ? ORDER BY updated_at DESC LIMIT 50",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    let vulnerabilities = sqlx::query(
        "SELECT id, title, severity, COALESCE(verification_status,'pending') AS verification_status \
         FROM vulnerabilities WHERE project_id = ? ORDER BY created_at DESC LIMIT 50",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    let queues = sqlx::query(
        "SELECT id, COALESCE(title,'') AS title, status FROM batch_task_queues \
         WHERE project_id = ? ORDER BY created_at DESC LIMIT 50",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    let assessments = sqlx::query(
        "SELECT id, name, status FROM deep_assessments \
         WHERE project_id = ? ORDER BY updated_at DESC LIMIT 50",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();

    let mut counts = serde_json::Map::new();
    for status in STATUSES {
        counts.insert(
            (*status).to_owned(),
            json!(orders
                .iter()
                .filter(|r| r.get::<String, _>("status") == *status)
                .count()),
        );
    }

    Ok(json!({
        "project_id": project_id,
        "policy": policy_json(&policy),
        "orders": orders_json,
        "counts": counts,
        "worker_roles": WORKER_ROLES.iter().map(|(k, v)| json!({"value": k, "label": v})).collect::<Vec<_>>(),
        "source_candidates": {
            "logic_cases": logic_cases.iter().map(|r| json!({
                "id": r.get::<String, _>("id"), "title": r.get::<String, _>("title"),
                "scenario": r.get::<String, _>("scenario"),
                "conclusion": r.get::<String, _>("conclusion"),
                "target_ref": r.get::<String, _>("target_ref"),
            })).collect::<Vec<_>>(),
            "facts": facts.iter().map(|r| json!({
                "id": r.get::<String, _>("id"), "fact_key": r.get::<String, _>("fact_key"),
                "summary": r.get::<String, _>("summary"),
                "confidence": r.get::<String, _>("confidence"),
            })).collect::<Vec<_>>(),
            "vulnerabilities": vulnerabilities.iter().map(|r| json!({
                "id": r.get::<String, _>("id"), "title": r.get::<String, _>("title"),
                "severity": r.get::<String, _>("severity"),
                "verification_status": r.get::<String, _>("verification_status"),
            })).collect::<Vec<_>>(),
            "task_queues": queues.iter().map(|r| json!({
                "id": r.get::<String, _>("id"), "title": r.get::<String, _>("title"),
                "status": r.get::<String, _>("status"),
            })).collect::<Vec<_>>(),
            "deep_assessments": assessments.iter().map(|r| json!({
                "id": r.get::<String, _>("id"), "name": r.get::<String, _>("name"),
                "status": r.get::<String, _>("status"),
            })).collect::<Vec<_>>(),
        },
        "note": "工单只做编排与血缘记录，不自动攻击真实目标；主动建议恒待批准，批准后转待执行，开始执行登记独立 worker 会话。",
    }))
}

async fn overview_with(
    state: &AppState,
    project_id: &str,
    extra: Value,
) -> Result<Json<Value>, ApiError> {
    let mut payload = overview_payload(state, project_id).await?;
    if let (Some(obj), Some(extra_obj)) = (payload.as_object_mut(), extra.as_object()) {
        for (key, value) in extra_obj {
            obj.insert(key.clone(), value.clone());
        }
    }
    Ok(Json(payload))
}

pub async fn get_overview(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, false).await?;
    overview_with(&state, &project_id, json!({})).await
}

/* ---------------- 策略更新 ---------------- */

#[derive(Debug, Deserialize, Default)]
pub struct PolicyInput {
    #[serde(default)]
    accept_mode: String,
    #[serde(default)]
    dispatchers: Vec<String>,
    #[serde(default)]
    max_minutes: i64,
    #[serde(default)]
    max_cost_cents: i64,
    #[serde(default)]
    max_rounds: i64,
    #[serde(default)]
    max_tokens: i64,
    #[serde(default)]
    separate_approver: bool,
}

pub async fn put_policy(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(input): Json<PolicyInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let mode = if input.accept_mode.trim().is_empty() {
        "approval_required"
    } else {
        input.accept_mode.trim()
    };
    if !ACCEPT_MODES.contains(&mode) {
        return Err(ApiError::BadRequest(
            "accept 模式不合法（仅记录/需批准/自动执行）".into(),
        ));
    }
    let mut dispatchers: Vec<String> = Vec::new();
    for entry in &input.dispatchers {
        let entry = clean(entry, 100);
        if !entry.is_empty() && !dispatchers.iter().any(|d| d.eq_ignore_ascii_case(&entry)) {
            dispatchers.push(entry);
        }
    }
    if dispatchers.len() > 100 {
        return Err(ApiError::BadRequest("派任务授权名单超过 100 人".into()));
    }
    if mode == "auto_execute" && dispatchers.is_empty() {
        return Err(ApiError::BadRequest(
            "自动执行模式必须先配置派任务授权名单（名单外不自动批准，fail-closed）".into(),
        ));
    }
    if input.max_minutes < 0 || input.max_cost_cents < 0
        || input.max_rounds < 0 || input.max_tokens < 0
    {
        return Err(ApiError::BadRequest("预算上限不能为负数（0 表示未设置）".into()));
    }
    if input.separate_approver && dispatchers.len() < 2 {
        return Err(ApiError::BadRequest(
            "开启禁止自批强制分离须先配置至少 2 名派单授权人（批准人≠派单人，否则无人可批）".into(),
        ));
    }
    sqlx::query(
        "INSERT INTO work_order_policies(project_id, accept_mode, dispatchers_json, \
         max_minutes, max_cost_cents, max_rounds, max_tokens, separate_approver, \
         updated_by, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(project_id) DO UPDATE SET accept_mode = excluded.accept_mode, \
         dispatchers_json = excluded.dispatchers_json, max_minutes = excluded.max_minutes, \
         max_cost_cents = excluded.max_cost_cents, max_rounds = excluded.max_rounds, \
         max_tokens = excluded.max_tokens, separate_approver = excluded.separate_approver, \
         updated_by = excluded.updated_by, updated_at = excluded.updated_at",
    )
    .bind(&project_id)
    .bind(mode)
    .bind(serde_json::to_string(&dispatchers).unwrap_or_else(|_| "[]".into()))
    .bind(input.max_minutes)
    .bind(input.max_cost_cents)
    .bind(input.max_rounds)
    .bind(input.max_tokens)
    .bind(i64::from(input.separate_approver))
    .bind(actor(&authenticated))
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await?;
    overview_with(&state, &project_id, json!({})).await
}

/* ---------------- 创建工单 ---------------- */

#[derive(Debug, Deserialize, Default)]
pub struct OrderInput {
    #[serde(default)]
    title: String,
    #[serde(default)]
    intent: String,
    #[serde(default)]
    source_kind: String,
    #[serde(default)]
    source_ref: String,
    #[serde(default)]
    priority: String,
    #[serde(default)]
    worker_role: String,
    #[serde(default)]
    agent_ref: String,
    #[serde(default)]
    target_ref: String,
    #[serde(default)]
    acceptance: String,
    #[serde(default)]
    estimated_minutes: i64,
    #[serde(default)]
    estimated_cost_cents: i64,
    #[serde(default)]
    estimated_rounds: i64,
    #[serde(default)]
    estimated_tokens: i64,
}

#[allow(clippy::too_many_arguments)]
async fn insert_order(
    state: &AppState,
    authenticated: &Authenticated,
    project_id: &str,
    title: &str,
    intent: &str,
    source_kind: &str,
    source_ref: &str,
    source_label: &str,
    status: &str,
    priority: &str,
    worker_role: &str,
    agent_ref: &str,
    target_ref: &str,
    acceptance: &str,
    estimated_minutes: i64,
    estimated_cost_cents: i64,
    estimated_rounds: i64,
    estimated_tokens: i64,
    proactive: bool,
    dedupe_key: &str,
) -> Result<String, ApiError> {
    let id = Uuid::new_v4().to_string();
    let now = sqlite_time_now();
    sqlx::query(
        "INSERT INTO work_orders(id, project_id, title, intent, source_kind, source_ref, \
         source_label, status, priority, worker_role, agent_ref, target_ref, acceptance, \
         estimated_minutes, estimated_cost_cents, estimated_rounds, estimated_tokens, \
         proactive, dedupe_key, result_summary, created_by, created_by_username, \
         created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, '', ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(project_id)
    .bind(clean(title, 200))
    .bind(clean(intent, 4000))
    .bind(source_kind)
    .bind(clean(source_ref, 200))
    .bind(clean(source_label, 300))
    .bind(status)
    .bind(priority)
    .bind(worker_role)
    .bind(clean(agent_ref, 200))
    .bind(clean(target_ref, 500))
    .bind(clean(acceptance, 2000))
    .bind(estimated_minutes)
    .bind(estimated_cost_cents)
    .bind(estimated_rounds)
    .bind(estimated_tokens)
    .bind(i64::from(proactive))
    .bind(dedupe_key)
    .bind(actor(authenticated))
    .bind(username(authenticated))
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await?;
    record_event(
        state,
        project_id,
        &id,
        if proactive { "proactive_suggest" } else { "create" },
        "",
        status,
        if proactive {
            "主动发现建议，仅记录待批准，不自动执行"
        } else if status == "ready" {
            "自动执行模式：名单内派单自动批准转待执行"
        } else {
            ""
        },
        authenticated,
    )
    .await?;
    Ok(id)
}

pub async fn create_order(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(input): Json<OrderInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let policy = load_policy(&state, &project_id).await?;
    ensure_dispatcher(&policy, &authenticated)?;
    if input.title.trim().is_empty() {
        return Err(ApiError::BadRequest("请填写工单标题".into()));
    }
    let source_kind = if input.source_kind.trim().is_empty() {
        "manual"
    } else {
        input.source_kind.trim()
    };
    if !SOURCE_KINDS.contains(&source_kind) || source_kind == "proactive" {
        return Err(ApiError::BadRequest("工单来源不合法".into()));
    }
    let priority = if input.priority.trim().is_empty() {
        "normal"
    } else {
        input.priority.trim()
    };
    if !PRIORITIES.contains(&priority) {
        return Err(ApiError::BadRequest("优先级不合法".into()));
    }
    let worker_role = if input.worker_role.trim().is_empty() {
        suggest_worker_role(source_kind, &input.title, &input.intent).to_owned()
    } else {
        input.worker_role.trim().to_owned()
    };
    if !WORKER_ROLES.iter().any(|(k, _)| *k == worker_role) {
        return Err(ApiError::BadRequest("worker 角色不合法".into()));
    }
    let source_ref = clean(&input.source_ref, 200);
    let source_label = validate_source(&state, &project_id, source_kind, &source_ref).await?;
    validate_agent_ref(&state, &authenticated, clean(&input.agent_ref, 200).as_str()).await?;
    ensure_in_scope(
        &state,
        &project_id,
        &[&input.title, &input.intent, &input.target_ref],
    )
    .await?;
    ensure_budget_4d(
        &policy,
        input.estimated_rounds,
        input.estimated_tokens,
        input.estimated_minutes,
        input.estimated_cost_cents,
    )?;
    let status = initial_status(&policy.accept_mode, false);
    if status == "ready" {
        crate::engagement_lab::ensure_project_cost_budget(state.db.pool(), &project_id).await?;
    }
    let id = insert_order(
        &state,
        &authenticated,
        &project_id,
        &input.title,
        &input.intent,
        source_kind,
        &source_ref,
        &source_label,
        status,
        priority,
        &worker_role,
        &input.agent_ref,
        &input.target_ref,
        &input.acceptance,
        input.estimated_minutes,
        input.estimated_cost_cents,
        input.estimated_rounds,
        input.estimated_tokens,
        false,
        "",
    )
    .await?;
    overview_with(&state, &project_id, json!({ "order_id": id })).await
}

/* ---------------- Router 分派 ---------------- */

#[derive(Debug, Deserialize, Default)]
pub struct RouteInput {
    #[serde(default)]
    worker_role: String,
    #[serde(default)]
    agent_ref: String,
}

pub async fn route_order(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, order_id)): Path<(String, String)>,
    Json(input): Json<RouteInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let policy = load_policy(&state, &project_id).await?;
    ensure_dispatcher(&policy, &authenticated)?;
    let row = fetch_order(&state, &project_id, &order_id).await?;
    let status: String = row.get("status");
    if !matches!(status.as_str(), "pending_approval" | "ready") {
        return Err(ApiError::Conflict(format!(
            "工单当前为「{}」，只能在待批准/待执行时分派 worker",
            status_label(&status)
        )));
    }
    let worker_role = if input.worker_role.trim().is_empty() {
        suggest_worker_role(
            &row.get::<String, _>("source_kind"),
            &row.get::<String, _>("title"),
            &row.get::<String, _>("intent"),
        )
        .to_owned()
    } else {
        input.worker_role.trim().to_owned()
    };
    if !WORKER_ROLES.iter().any(|(k, _)| *k == worker_role) {
        return Err(ApiError::BadRequest("worker 角色不合法".into()));
    }
    let agent_ref = clean(&input.agent_ref, 200);
    validate_agent_ref(&state, &authenticated, &agent_ref).await?;
    sqlx::query(
        "UPDATE work_orders SET worker_role = ?, agent_ref = ?, updated_at = ? \
         WHERE id = ? AND project_id = ?",
    )
    .bind(&worker_role)
    .bind(&agent_ref)
    .bind(sqlite_time_now())
    .bind(&order_id)
    .bind(&project_id)
    .execute(state.db.pool())
    .await?;
    record_event(
        &state,
        &project_id,
        &order_id,
        "route",
        &status,
        &status,
        &format!(
            "Router 分派 worker 角色 {worker_role}{}",
            if agent_ref.is_empty() {
                String::new()
            } else {
                format!(" / 智能体 {agent_ref}")
            }
        ),
        &authenticated,
    )
    .await?;
    overview_with(&state, &project_id, json!({ "order_id": order_id })).await
}

/* ---------------- 状态流转 ---------------- */

#[derive(Debug, Deserialize, Default)]
pub struct TransitionInput {
    #[serde(default)]
    action: String,
    #[serde(default)]
    note: String,
    #[serde(default)]
    result_summary: String,
}

async fn apply_transition(
    state: &AppState,
    authenticated: &Authenticated,
    project_id: &str,
    order_id: &str,
    action: &str,
    note: &str,
    result_summary: &str,
) -> Result<String, ApiError> {
    let policy = load_policy(state, project_id).await?;
    // submit_review 是 worker 回报，不受派单名单限制；其余流转属派单/评审。
    if action != "submit_review" {
        ensure_dispatcher(&policy, authenticated)?;
    }
    let row = fetch_order(state, project_id, order_id).await?;
    let status: String = row.get("status");
    if action == "approve"
        && self_approval_blocked(
            policy.separate_approver,
            policy.dispatchers.len(),
            &row.try_get::<String, _>("created_by_username").unwrap_or_default(),
            &username(authenticated),
        )
    {
        return Err(ApiError::Forbidden(
            "禁止自批：批准人不得是派单人（separate_approver/名单>=2 已强制分离）；请由另一名授权人批准".into(),
        ));
    }
    if matches!(action, "start" | "submit_review")
        && row.try_get::<String, _>("budget_state").unwrap_or_default() == "paused_over_budget"
    {
        return Err(ApiError::Conflict(format!(
            "工单已因四维预算超限暂停：{}；调高上限或拆分换路后先恢复预算再继续",
            row.try_get::<String, _>("budget_pause_reason").unwrap_or_default()
        )));
    }
    let Some(target) = transition_target(&status, action) else {
        return Err(ApiError::Conflict(format!(
            "非法流转：工单当前为「{}」，不能执行「{action}」；合法路径 待批准→待执行→执行中→待复核→完成（待批准/待执行可拒绝）",
            status_label(&status)
        )));
    };
    match action {
        "reject" if note.trim().is_empty() => {
            return Err(ApiError::BadRequest("拒绝工单必须填写理由".into()));
        }
        "return" if note.trim().is_empty() => {
            return Err(ApiError::BadRequest("退回执行必须填写复核意见".into()));
        }
        "submit_review" if result_summary.trim().is_empty() && note.trim().is_empty() => {
            return Err(ApiError::BadRequest(
                "提交复核必须填写结果摘要（无结果不下结论）".into(),
            ));
        }
        _ => {}
    }
    if matches!(action, "approve" | "start") {
        ensure_in_scope(
            state,
            project_id,
            &[
                &row.get::<String, _>("title"),
                &row.get::<String, _>("intent"),
                &row.get::<String, _>("target_ref"),
            ],
        )
        .await?;
        ensure_budget_4d(
            &policy,
            row.try_get::<i64, _>("estimated_rounds").unwrap_or(0),
            row.try_get::<i64, _>("estimated_tokens").unwrap_or(0),
            row.get::<i64, _>("estimated_minutes"),
            row.get::<i64, _>("estimated_cost_cents"),
        )?;
        crate::engagement_lab::ensure_project_cost_budget(state.db.pool(), project_id).await?;
    }
    let now = sqlite_time_now();
    if action == "start" {
        let worker_role: String = row.get("worker_role");
        if worker_role.trim().is_empty() {
            return Err(ApiError::Conflict(
                "工单尚未分派 worker 角色，请先经 Router 分派再开始执行".into(),
            ));
        }
        // 独立会话：新会话 ID + 仅本工单上下文摘要，不带其他工单内容。
        let session_id = format!("wo-{}", Uuid::new_v4());
        let summary = session_context_summary(
            &row.get::<String, _>("title"),
            &row.get::<String, _>("intent"),
            &row.get::<String, _>("target_ref"),
            &row.get::<String, _>("acceptance"),
            &row.get::<String, _>("source_label"),
        );
        sqlx::query(
            "INSERT INTO work_order_sessions(id, order_id, project_id, session_id, \
             worker_role, agent_ref, context_summary, started_by, started_at, ended_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, '')",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(order_id)
        .bind(project_id)
        .bind(&session_id)
        .bind(&worker_role)
        .bind(row.get::<String, _>("agent_ref"))
        .bind(&summary)
        .bind(actor(authenticated))
        .bind(&now)
        .execute(state.db.pool())
        .await?;
    }
    if action == "submit_review" {
        sqlx::query(
            "UPDATE work_order_sessions SET ended_at = ? \
             WHERE order_id = ? AND project_id = ? AND ended_at = ''",
        )
        .bind(&now)
        .bind(order_id)
        .bind(project_id)
        .execute(state.db.pool())
        .await?;
    }
    let result = if result_summary.trim().is_empty() {
        row.get::<String, _>("result_summary")
    } else {
        clean(result_summary, 4000)
    };
    sqlx::query(
        "UPDATE work_orders SET status = ?, result_summary = ?, updated_at = ? \
         WHERE id = ? AND project_id = ? AND status = ?",
    )
    .bind(target)
    .bind(&result)
    .bind(&now)
    .bind(order_id)
    .bind(project_id)
    .bind(&status)
    .execute(state.db.pool())
    .await?;
    record_event(
        state,
        project_id,
        order_id,
        action,
        &status,
        target,
        note,
        authenticated,
    )
    .await?;
    Ok(target.to_owned())
}

pub async fn transition_order(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, order_id)): Path<(String, String)>,
    Json(input): Json<TransitionInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let action = input.action.trim();
    if !matches!(
        action,
        "approve" | "reject" | "start" | "submit_review" | "complete" | "return"
    ) {
        return Err(ApiError::BadRequest("流转动作不合法".into()));
    }
    apply_transition(
        &state,
        &authenticated,
        &project_id,
        &order_id,
        action,
        &input.note,
        &input.result_summary,
    )
    .await?;
    overview_with(&state, &project_id, json!({ "order_id": order_id })).await
}

/* ---------------- 批量批准/拒绝 ---------------- */

#[derive(Debug, Deserialize, Default)]
pub struct BulkInput {
    #[serde(default)]
    order_ids: Vec<String>,
    #[serde(default)]
    action: String,
    #[serde(default)]
    note: String,
}

pub async fn bulk_transition(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(input): Json<BulkInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let action = input.action.trim();
    if !matches!(action, "approve" | "reject") {
        return Err(ApiError::BadRequest("批量操作只支持批准/拒绝".into()));
    }
    if input.order_ids.is_empty() || input.order_ids.len() > 100 {
        return Err(ApiError::BadRequest("请选择 1–100 张工单".into()));
    }
    if action == "reject" && input.note.trim().is_empty() {
        return Err(ApiError::BadRequest("批量拒绝必须填写理由".into()));
    }
    // 逐张走同一状态机与闸门；失败逐张回报，不假装整批成功。
    let mut succeeded: Vec<String> = Vec::new();
    let mut failed: Vec<Value> = Vec::new();
    for order_id in &input.order_ids {
        match apply_transition(
            &state,
            &authenticated,
            &project_id,
            order_id,
            action,
            &input.note,
            "",
        )
        .await
        {
            Ok(_) => succeeded.push(order_id.clone()),
            Err(err) => failed.push(json!({
                "order_id": order_id,
                "error": err.to_string(),
            })),
        }
    }
    overview_with(
        &state,
        &project_id,
        json!({ "bulk": { "succeeded": succeeded, "failed": failed } }),
    )
    .await
}

/* ---------------- 主动推进建议 ---------------- */

/// 基于证据图矛盾校准、方法论未测阶段、待验证逻辑用例生成建议工单。
/// 仅建议待批准（proactive=1），同 dedupe_key 未终结工单不重复生成。
pub async fn generate_suggestions(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let policy = load_policy(&state, &project_id).await?;
    ensure_dispatcher(&policy, &authenticated)?;

    struct Suggestion {
        title: String,
        intent: String,
        source_kind: &'static str,
        source_ref: String,
        source_label: String,
        dedupe_key: String,
        priority: &'static str,
    }
    let mut suggestions: Vec<Suggestion> = Vec::new();

    // 1) 矛盾校准待办（证据图）
    let calibrations = sqlx::query(
        "SELECT id, context_key, reason FROM fact_calibration_tasks \
         WHERE project_id = ? AND status = 'open' ORDER BY created_at ASC LIMIT 20",
    )
    .bind(&project_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    for row in &calibrations {
        let id: String = row.get("id");
        suggestions.push(Suggestion {
            title: format!("校准矛盾事实：{}", row.get::<String, _>("context_key")),
            intent: format!(
                "证据图存在未关闭的矛盾校准待办。{}请以基线与负对照复核后给出校准结论，不自动改事实。",
                row.get::<String, _>("reason")
            ),
            source_kind: "calibration",
            source_ref: id.clone(),
            source_label: row.get("context_key"),
            dedupe_key: format!("calibration:{id}"),
            priority: "high",
        });
    }

    // 2) 待验证逻辑用例（业务逻辑）
    let cases = sqlx::query(
        "SELECT id, title, hypothesis, expected, target_ref FROM logic_test_cases \
         WHERE project_id = ? AND conclusion = 'pending' ORDER BY created_at ASC LIMIT 20",
    )
    .bind(&project_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    for row in &cases {
        let id: String = row.get("id");
        suggestions.push(Suggestion {
            title: format!("验证逻辑用例：{}", row.get::<String, _>("title")),
            intent: format!(
                "假设：{}；预期安全行为：{}。在授权范围内验证并回填实际结果与结论。",
                row.get::<String, _>("hypothesis"),
                row.get::<String, _>("expected")
            ),
            source_kind: "logic_case",
            source_ref: id.clone(),
            source_label: row.get("title"),
            dedupe_key: format!("logic_case:{id}"),
            priority: "normal",
        });
    }

    // 3) 方法论未测阶段（22 阶段覆盖：无命中记录且未标记不适用）
    let marks = sqlx::query(
        "SELECT stage_key FROM methodology_stage_marks WHERE scope_key = ?",
    )
    .bind(format!("project:{project_id}"))
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    let marked: Vec<String> = marks.iter().map(|r| r.get("stage_key")).collect();
    // 已有漏洞/工具记录命中的阶段不算未测（与 methodology 同口径的轻量版：
    // 查本项目漏洞标题/类型与工具名关键词命中）。
    let vuln_texts = sqlx::query(
        "SELECT COALESCE(vulnerability_type,'') || ' ' || title AS text \
         FROM vulnerabilities WHERE project_id = ? LIMIT 500",
    )
    .bind(&project_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    let tool_texts = sqlx::query(
        "SELECT t.tool_name AS text FROM tool_executions t \
         JOIN conversations c ON c.id = t.conversation_id \
         WHERE c.project_id = ? LIMIT 500",
    )
    .bind(&project_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    let mut stage_suggestions = 0;
    for stage in crate::methodology::STAGES {
        if stage_suggestions >= 10 {
            break;
        }
        if marked.iter().any(|k| k == stage.key) {
            continue;
        }
        let hit = vuln_texts
            .iter()
            .chain(tool_texts.iter())
            .any(|r| crate::methodology::matches_stage(stage, &r.get::<String, _>("text")));
        if hit {
            continue;
        }
        stage_suggestions += 1;
        suggestions.push(Suggestion {
            title: format!("补测方法论阶段：{}", stage.name),
            intent: format!(
                "覆盖清单显示「{}」尚无工具执行/漏洞/证据记录（{}）。请在授权范围内补测，或在覆盖清单标记不适用并说明。",
                stage.name, stage.description
            ),
            source_kind: "methodology_stage",
            source_ref: stage.key.to_owned(),
            source_label: stage.name.to_owned(),
            dedupe_key: format!("stage:{}", stage.key),
            priority: "normal",
        });
    }

    let mut created = 0_i64;
    let mut skipped = 0_i64;
    for suggestion in suggestions {
        let existing: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM work_orders WHERE project_id = ? AND dedupe_key = ? \
             AND status NOT IN ('completed','rejected')",
        )
        .bind(&project_id)
        .bind(&suggestion.dedupe_key)
        .fetch_one(state.db.pool())
        .await?;
        if existing > 0 {
            skipped += 1;
            continue;
        }
        let role = suggest_worker_role(
            suggestion.source_kind,
            &suggestion.title,
            &suggestion.intent,
        );
        insert_order(
            &state,
            &authenticated,
            &project_id,
            &suggestion.title,
            &suggestion.intent,
            suggestion.source_kind,
            &suggestion.source_ref,
            &suggestion.source_label,
            "pending_approval",
            suggestion.priority,
            role,
            "",
            "",
            "回填实际结果/证据引用后提交复核；无证据不下结论",
            0,
            0,
            0,
            0,
            true,
            &suggestion.dedupe_key,
        )
        .await?;
        created += 1;
    }
    overview_with(
        &state,
        &project_id,
        json!({ "suggestions": { "created": created, "skipped_existing": skipped } }),
    )
    .await
}


/* ---------------- 四维预算用量与超限暂停/恢复 ---------------- */

#[derive(Debug, Deserialize, Default)]
pub struct UsageInput {
    #[serde(default)]
    rounds: i64,
    #[serde(default)]
    tokens: i64,
    #[serde(default)]
    minutes: i64,
    #[serde(default)]
    cost_cents: i64,
    #[serde(default)]
    note: String,
}

/// 登记工单实际用量（增量）。任一维度累计超策略上限即置
/// paused_over_budget 并说明，start/submit_review 被阻断直至恢复。
/// 本端点只记账不执行工具、不攻击目标。
pub async fn record_usage(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, order_id)): Path<(String, String)>,
    Json(input): Json<UsageInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    if input.rounds < 0 || input.tokens < 0 || input.minutes < 0 || input.cost_cents < 0 {
        return Err(ApiError::BadRequest("用量增量不能为负数".into()));
    }
    if input.rounds == 0 && input.tokens == 0 && input.minutes == 0 && input.cost_cents == 0 {
        return Err(ApiError::BadRequest("请至少登记一个维度的用量增量".into()));
    }
    let policy = load_policy(&state, &project_id).await?;
    let row = fetch_order(&state, &project_id, &order_id).await?;
    let status: String = row.get("status");
    if matches!(status.as_str(), "completed" | "rejected") {
        return Err(ApiError::Conflict(format!(
            "工单已{}，不能再登记用量",
            status_label(&status)
        )));
    }
    let used_rounds = row.try_get::<i64, _>("used_rounds").unwrap_or(0) + input.rounds;
    let used_tokens = row.try_get::<i64, _>("used_tokens").unwrap_or(0) + input.tokens;
    let used_minutes = row.try_get::<i64, _>("used_minutes").unwrap_or(0) + input.minutes;
    let used_cost = row.try_get::<i64, _>("used_cost_cents").unwrap_or(0) + input.cost_cents;
    let violation = budget_violation_4d(
        used_rounds,
        used_tokens,
        used_minutes,
        used_cost,
        policy.max_rounds,
        policy.max_tokens,
        policy.max_minutes,
        policy.max_cost_cents,
    );
    let (budget_state, reason) = match &violation {
        Some(reason) => ("paused_over_budget", reason.clone()),
        None => ("ok", String::new()),
    };
    sqlx::query(
        "UPDATE work_orders SET used_rounds = ?, used_tokens = ?, used_minutes = ?, \
         used_cost_cents = ?, budget_state = ?, budget_pause_reason = ?, updated_at = ? \
         WHERE id = ? AND project_id = ?",
    )
    .bind(used_rounds)
    .bind(used_tokens)
    .bind(used_minutes)
    .bind(used_cost)
    .bind(budget_state)
    .bind(&reason)
    .bind(sqlite_time_now())
    .bind(&order_id)
    .bind(&project_id)
    .execute(state.db.pool())
    .await?;
    record_event(
        &state,
        &project_id,
        &order_id,
        if violation.is_some() { "budget_paused" } else { "usage" },
        &status,
        &status,
        &format!(
            "用量累计 轮次{used_rounds}/token{used_tokens}/分钟{used_minutes}/花费{used_cost}分{}{}",
            if reason.is_empty() { String::new() } else { format!("；超限暂停：{reason}") },
            if input.note.trim().is_empty() {
                String::new()
            } else {
                format!("；{}", clean(&input.note, 500))
            }
        ),
        &authenticated,
    )
    .await?;
    overview_with(
        &state,
        &project_id,
        json!({ "order_id": order_id, "budget_state": budget_state,
                "budget_pause_reason": reason }),
    )
    .await
}

/// 恢复超限暂停：仅当当前累计用量已回到上限内（通常先调高策略上限）
/// 才可恢复；仍超限 409 说明，不静默放行。
pub async fn resume_budget(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, order_id)): Path<(String, String)>,
    Json(input): Json<TransitionInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let policy = load_policy(&state, &project_id).await?;
    ensure_dispatcher(&policy, &authenticated)?;
    let row = fetch_order(&state, &project_id, &order_id).await?;
    if row.try_get::<String, _>("budget_state").unwrap_or_default() != "paused_over_budget" {
        return Err(ApiError::Conflict("工单未处于预算超限暂停状态，无需恢复".into()));
    }
    if let Some(reason) = budget_violation_4d(
        row.try_get::<i64, _>("used_rounds").unwrap_or(0),
        row.try_get::<i64, _>("used_tokens").unwrap_or(0),
        row.try_get::<i64, _>("used_minutes").unwrap_or(0),
        row.try_get::<i64, _>("used_cost_cents").unwrap_or(0),
        policy.max_rounds,
        policy.max_tokens,
        policy.max_minutes,
        policy.max_cost_cents,
    ) {
        return Err(ApiError::Conflict(format!(
            "仍超限不能恢复：{reason}；请先在授权分级调高上限或拆分工单"
        )));
    }
    let status: String = row.get("status");
    sqlx::query(
        "UPDATE work_orders SET budget_state = 'ok', budget_pause_reason = '', \
         updated_at = ? WHERE id = ? AND project_id = ?",
    )
    .bind(sqlite_time_now())
    .bind(&order_id)
    .bind(&project_id)
    .execute(state.db.pool())
    .await?;
    record_event(
        &state,
        &project_id,
        &order_id,
        "budget_resumed",
        &status,
        &status,
        if input.note.trim().is_empty() {
            "预算已回到上限内，恢复推进"
        } else {
            &input.note
        },
        &authenticated,
    )
    .await?;
    overview_with(&state, &project_id, json!({ "order_id": order_id })).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_machine_rejects_illegal_jumps() {
        assert_eq!(transition_target("pending_approval", "approve"), Some("ready"));
        assert_eq!(transition_target("ready", "start"), Some("running"));
        assert_eq!(transition_target("running", "submit_review"), Some("pending_review"));
        assert_eq!(transition_target("pending_review", "complete"), Some("completed"));
        assert_eq!(transition_target("pending_review", "return"), Some("running"));
        assert_eq!(transition_target("pending_approval", "reject"), Some("rejected"));
        // 非法：跳步、终态再流转、执行中直接完成
        assert_eq!(transition_target("pending_approval", "start"), None);
        assert_eq!(transition_target("pending_approval", "complete"), None);
        assert_eq!(transition_target("running", "complete"), None);
        assert_eq!(transition_target("completed", "approve"), None);
        assert_eq!(transition_target("rejected", "start"), None);
        assert_eq!(transition_target("ready", "complete"), None);
    }

    #[test]
    fn router_and_accept_mode_rules() {
        assert_eq!(suggest_worker_role("logic_case", "x", ""), "business_logic");
        assert_eq!(suggest_worker_role("calibration", "x", ""), "reviewer");
        assert_eq!(suggest_worker_role("manual", "订单越权验证", ""), "auth");
        assert_eq!(suggest_worker_role("manual", "子域枚举", ""), "recon");
        assert_eq!(suggest_worker_role("manual", "随便看看", ""), "general");
        // 主动发现恒待批准，自动执行也不例外
        assert_eq!(initial_status("auto_execute", true), "pending_approval");
        assert_eq!(initial_status("auto_execute", false), "ready");
        assert_eq!(initial_status("record_only", false), "pending_approval");
        assert_eq!(initial_status("approval_required", false), "pending_approval");
    }

    #[test]
    fn dispatcher_and_budget_gates_fail_closed() {
        assert!(dispatcher_allowed(&[], "anyone"));
        assert!(dispatcher_allowed(&["Alice".into()], "alice"));
        assert!(!dispatcher_allowed(&["alice".into()], "bob"));
        assert!(budget_violation(60, 100, 120, 200).is_none());
        assert!(budget_violation(121, 0, 120, 0).unwrap().contains("超过策略上限"));
        assert!(budget_violation(0, 201, 0, 200).unwrap().contains("已拒绝"));
        assert!(budget_violation(-1, 0, 0, 0).is_some());
        assert!(budget_violation(9999, 9999, 0, 0).is_none());
    }

    #[test]
    fn session_summary_contains_only_own_ticket() {
        let summary = session_context_summary("越权验证", "改 id 读他人订单", "/api/orders", "回填证据", "用例 A");
        assert!(summary.contains("越权验证"));
        assert!(summary.contains("授权范围"));
        assert!(!summary.contains("其他工单"));
    }

    #[test]
    fn four_dim_budget_and_self_approval_rules() {
        assert!(budget_violation_4d(5, 100, 10, 50, 5, 100, 10, 50).is_none());
        assert!(budget_violation_4d(6, 0, 0, 0, 5, 0, 0, 0).unwrap().contains("轮次"));
        assert!(budget_violation_4d(0, 101, 0, 0, 0, 100, 0, 0).unwrap().contains("token"));
        assert!(budget_violation_4d(0, 0, 0, -1, 0, 0, 0, 0).is_some());
        // 存量无派单人 / 单人未开启：兼容放行；名单>=2 或强制开启：自批拦截
        assert!(!self_approval_blocked(true, 2, "", "admin"));
        assert!(!self_approval_blocked(false, 1, "admin", "admin"));
        assert!(self_approval_blocked(false, 2, "admin", "Admin"));
        assert!(self_approval_blocked(true, 2, "admin", "admin"));
        assert!(!self_approval_blocked(true, 2, "admin", "operator"));
    }
}
