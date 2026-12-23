//! 源码评审 / PoC 对照 / 路由图谱 / 流量标记 / 花费预算
//! （增强第二轮第三批）。
//!
//! 借鉴“候选发现要正反方评审、修复要对照运行、路由要标记覆盖、
//! 出站流量要可识别、花费用真实用量估算”的工作模式（自有实现，
//! 不复制任何外部项目代码/文案）：
//! - 源码扫描候选：advocate（支持成立）/ skeptic（质疑误报）双视角
//!   记录后才能裁决；作者可为人工/智能体/技能，未真实运行模型的
//!   记录如实标注「待运行」，待运行记录不能支撑裁决，不假装已跑。
//! - PoC 对照运行：对照组与实验组（修复前后 / 有无漏洞）分别记录
//!   结果与证据引用，下判定必须两组结果与判定说明齐全。
//! - 应用路由图谱：页面/API 路由来自资产端点、工具执行记录与人工
//!   补充，带已测标记并可关联发现（漏洞）；候选未导入不计覆盖。
//! - 流量标记头：项目级 engagement 标记，工具层出站请求注入
//!   （见 evidence.rs），复用 scope_guard 范围拦截；标记值只允许
//!   无密钥的标识字符，拒绝疑似凭据内容。
//! - 花费预估与预算：以 model_token_usage 真实用量 × 可配置价格表
//!   估算；无价格的模型如实标注「未定价」不估算冒充；项目预算与
//!   既有任务队列/深度测评 cost_budget_cents 并列呈现，超预算按
//!   配置提醒或阻断新启动（ensure_project_cost_budget）。

use axum::Json;
use axum::extract::{Path, State};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::db::sqlite_time_now;
use crate::server::{ApiError, AppState, Authenticated, ensure_permission as require};

pub const PERSPECTIVES: &[&str] = &["advocate", "skeptic"];
pub const AUTHOR_KINDS: &[&str] = &["human", "agent", "skill"];
pub const RUN_STATUSES: &[&str] = &["manual", "pending_run", "completed", "failed"];
pub const VERDICT_DECISIONS: &[&str] = &["confirmed", "rejected", "needs_more"];
pub const POC_MODES: &[&str] = &["before_after", "with_without"];
pub const POC_VERDICTS: &[&str] = &[
    "pending",
    "reproduced",
    "fixed",
    "not_reproduced",
    "inconclusive",
];
pub const ROUTE_KINDS: &[&str] = &["page", "api"];
pub const ROUTE_SOURCES: &[&str] = &["asset", "tool", "manual"];
pub const ROUTE_TESTED: &[&str] = &["untested", "tested", "finding", "not_applicable"];
pub const DEFAULT_MARKER_HEADER: &str = "X-CyberStrike-Engagement";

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

/// 标记值校验：只允许无密钥标识字符，拒绝疑似凭据（密钥词/过长熵串）。
pub fn validate_marker_value(value: &str) -> Result<String, String> {
    let value = value.trim();
    if !(4..=64).contains(&value.len()) {
        return Err("标记值长度需在 4–64 字符之间".into());
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err("标记值只允许字母、数字与 - _ .，不得包含密钥或特殊字符".into());
    }
    let lower = value.to_ascii_lowercase();
    for word in [
        "password", "passwd", "secret", "token", "apikey", "api-key", "bearer",
        "credential", "private", "session",
    ] {
        if lower.contains(word) {
            return Err("标记值疑似包含凭据词汇，已拒绝；标记只应是可公开的项目标识".into());
        }
    }
    Ok(value.to_owned())
}

/// 标记头名校验：HTTP token 字符，禁止覆盖敏感头。
pub fn validate_marker_header(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Ok(DEFAULT_MARKER_HEADER.to_owned());
    }
    if name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || !name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
    {
        return Err("标记头名只允许字母、数字与连字符，且以字母开头".into());
    }
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "authorization" | "cookie" | "host" | "content-length" | "x-api-key"
    ) {
        return Err("标记头名不得覆盖 Authorization/Cookie/Host 等敏感头".into());
    }
    Ok(name.to_owned())
}

/// 生成默认标记值：项目短标识 + 随机后缀，不含任何密钥材料。
pub fn generate_marker_value(project_id: &str) -> String {
    let short: String = project_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let suffix = Uuid::new_v4().simple().to_string();
    format!("csai-engagement-{}-{}", short.to_ascii_lowercase(), &suffix[..8])
}

/// 评审记录是否可支撑裁决：人工记录或已真实运行完成；待运行/失败不可。
pub fn review_supports_verdict(author_kind: &str, run_status: &str) -> bool {
    match author_kind {
        "human" => run_status == "manual" || run_status == "completed",
        "agent" | "skill" => run_status == "completed",
        _ => false,
    }
}

/// 裁决前置校验：双视角各至少一条可支撑记录。
pub fn verdict_gate(reviews: &[(String, String, String)]) -> Result<(), String> {
    // (perspective, author_kind, run_status)
    for perspective in PERSPECTIVES {
        let label = if *perspective == "advocate" {
            "正方（advocate）"
        } else {
            "反方（skeptic）"
        };
        let rows: Vec<_> = reviews
            .iter()
            .filter(|(p, _, _)| p == perspective)
            .collect();
        if rows.is_empty() {
            return Err(format!("裁决前必须有{label}评审记录"));
        }
        if !rows
            .iter()
            .any(|(_, kind, status)| review_supports_verdict(kind, status))
        {
            return Err(format!(
                "{label}只有待运行/失败记录，未真实运行不能支撑裁决；请补人工评审或真实运行后再裁决"
            ));
        }
    }
    Ok(())
}

/// PoC 对照判定校验：非待判定必须两组结果 + 判定说明齐全。
pub fn validate_poc_verdict(
    mode: &str,
    verdict: &str,
    control_result: &str,
    experiment_result: &str,
    verdict_note: &str,
) -> Result<(), String> {
    if !POC_MODES.contains(&mode) {
        return Err("对照模式不合法".into());
    }
    if !POC_VERDICTS.contains(&verdict) {
        return Err("对照判定不合法".into());
    }
    if verdict == "fixed" && mode != "before_after" {
        return Err("「已修复」判定只适用于修复前后对照".into());
    }
    if verdict != "pending" {
        if control_result.trim().is_empty() || experiment_result.trim().is_empty() {
            return Err("下判定前对照组与实验组结果都必须记录".into());
        }
        if verdict_note.trim().is_empty() {
            return Err("下判定必须填写判定说明（两组差异如何支撑结论）".into());
        }
    }
    Ok(())
}

/// 路由路径归一：必须以 / 开头，去查询串与尾斜杠（根路径保留）。
pub fn normalize_route_path(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    let path = raw.split(['?', '#']).next().unwrap_or_default().trim();
    if !path.starts_with('/') || path.len() > 512 {
        return Err("路由路径必须以 / 开头且不超过 512 字符".into());
    }
    if path.chars().any(char::is_whitespace) {
        return Err("路由路径不得包含空白".into());
    }
    let trimmed = path.trim_end_matches('/');
    Ok(if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    })
}

/// 路由种类推断：/api 前缀为 API，其余页面（人工可改）。
pub fn infer_route_kind(path: &str) -> &'static str {
    if path == "/api" || path.starts_with("/api/") {
        "api"
    } else {
        "page"
    }
}

/// 花费估算（分）：真实 token × 价格（分/百万 token）。无价格返回 None。
pub fn estimate_cost_cents(
    prompt_tokens: i64,
    completion_tokens: i64,
    price: Option<(i64, i64)>,
) -> Option<f64> {
    let (input_cents_per_million, output_cents_per_million) = price?;
    if prompt_tokens < 0 || completion_tokens < 0 {
        return None;
    }
    Some(
        (prompt_tokens as f64 * input_cents_per_million as f64
            + completion_tokens as f64 * output_cents_per_million as f64)
            / 1_000_000.0,
    )
}

/// 预算状态：no_budget / ok / warn（达提醒阈值）/ over / unpriced。
pub fn budget_status(
    estimated_cents: f64,
    budget_cents: i64,
    warn_percent: i64,
    has_unpriced_usage: bool,
) -> &'static str {
    if budget_cents <= 0 {
        return if has_unpriced_usage {
            "unpriced"
        } else {
            "no_budget"
        };
    }
    if estimated_cents >= budget_cents as f64 {
        return "over";
    }
    let warn_at = budget_cents as f64 * warn_percent.clamp(1, 100) as f64 / 100.0;
    if estimated_cents >= warn_at {
        return "warn";
    }
    if has_unpriced_usage {
        return "unpriced";
    }
    "ok"
}

/* ---------------- 总览 ---------------- */

fn candidate_json(r: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": r.get::<String, _>("id"),
        "project_id": r.get::<String, _>("project_id"),
        "title": r.get::<String, _>("title"),
        "location": r.get::<String, _>("location"),
        "category": r.get::<String, _>("category"),
        "severity_hint": r.get::<String, _>("severity_hint"),
        "description": r.get::<String, _>("description"),
        "source_kind": r.get::<String, _>("source_kind"),
        "source_ref": r.get::<String, _>("source_ref"),
        "status": r.get::<String, _>("status"),
        "created_by": r.get::<String, _>("created_by"),
        "created_at": r.get::<String, _>("created_at"),
        "updated_at": r.get::<String, _>("updated_at"),
    })
}

async fn cost_payload(state: &AppState, project_id: &str) -> Result<Value, ApiError> {
    let usage = sqlx::query(
        "SELECT COALESCE(NULLIF(model,''),'unknown') AS model, \
         COALESCE(SUM(prompt_tokens),0) AS prompt_tokens, \
         COALESCE(SUM(completion_tokens),0) AS completion_tokens, \
         COALESCE(SUM(total_tokens),0) AS total_tokens, \
         COALESCE(SUM(model_calls),0) AS model_calls \
         FROM model_token_usage WHERE COALESCE(project_id,'') = ? \
         GROUP BY model ORDER BY SUM(total_tokens) DESC LIMIT 100",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let prices = sqlx::query(
        "SELECT model, currency, input_cents_per_million, output_cents_per_million, \
         note, updated_by, updated_at FROM model_prices ORDER BY model LIMIT 200",
    )
    .fetch_all(state.db.pool())
    .await?;
    let price_map: std::collections::HashMap<String, (i64, i64, String)> = prices
        .iter()
        .map(|r| {
            (
                r.get::<String, _>("model"),
                (
                    r.get::<i64, _>("input_cents_per_million"),
                    r.get::<i64, _>("output_cents_per_million"),
                    r.get::<String, _>("currency"),
                ),
            )
        })
        .collect();

    let mut estimated_total = 0.0_f64;
    let mut unpriced_models: Vec<String> = Vec::new();
    let mut unpriced_tokens = 0_i64;
    let by_model: Vec<Value> = usage
        .iter()
        .map(|r| {
            let model: String = r.get("model");
            let prompt: i64 = r.get("prompt_tokens");
            let completion: i64 = r.get("completion_tokens");
            let price = price_map.get(&model);
            let estimate = estimate_cost_cents(
                prompt,
                completion,
                price.map(|(input, output, _)| (*input, *output)),
            );
            match estimate {
                Some(cents) => estimated_total += cents,
                None => {
                    if prompt + completion > 0 {
                        unpriced_models.push(model.clone());
                        unpriced_tokens += prompt + completion;
                    }
                }
            }
            json!({
                "model": model,
                "prompt_tokens": prompt,
                "completion_tokens": completion,
                "total_tokens": r.get::<i64, _>("total_tokens"),
                "model_calls": r.get::<i64, _>("model_calls"),
                "priced": estimate.is_some(),
                "estimated_cents": estimate,
                "currency": price.map(|(_, _, c)| c.clone()).unwrap_or_default(),
            })
        })
        .collect();

    let budget_row = sqlx::query(
        "SELECT budget_cents, currency, warn_percent, enforcement, updated_by, updated_at \
         FROM project_cost_budgets WHERE project_id = ?",
    )
    .bind(project_id)
    .fetch_optional(state.db.pool())
    .await?;
    let (budget_cents, currency, warn_percent, enforcement) = match &budget_row {
        Some(r) => (
            r.get::<i64, _>("budget_cents"),
            r.get::<String, _>("currency"),
            r.get::<i64, _>("warn_percent"),
            r.get::<String, _>("enforcement"),
        ),
        None => (0, "CNY".to_owned(), 80, "warn".to_owned()),
    };
    let has_unpriced = !unpriced_models.is_empty();
    let status = budget_status(estimated_total, budget_cents, warn_percent, has_unpriced);

    // 既有预算打通：任务队列与深度测评的 cost_budget_cents 并列呈现。
    let queues = sqlx::query(
        "SELECT id, COALESCE(title,'') AS title, status, \
         COALESCE(cost_budget_cents,0) AS cost_budget_cents, \
         COALESCE(cost_currency,'') AS cost_currency \
         FROM batch_task_queues WHERE project_id = ? AND COALESCE(cost_budget_cents,0) > 0 \
         ORDER BY created_at DESC LIMIT 50",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    let assessments = sqlx::query(
        "SELECT id, name, status, payload FROM deep_assessments \
         WHERE project_id = ? ORDER BY updated_at DESC LIMIT 50",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    let assessment_budgets: Vec<Value> = assessments
        .iter()
        .filter_map(|r| {
            let payload: Value =
                serde_json::from_str(&r.get::<String, _>("payload")).unwrap_or_else(|_| json!({}));
            let cents = payload["cost_budget_cents"].as_i64().unwrap_or(0);
            if cents <= 0 {
                return None;
            }
            Some(json!({
                "id": r.get::<String, _>("id"),
                "name": r.get::<String, _>("name"),
                "status": r.get::<String, _>("status"),
                "cost_budget_cents": cents,
                "cost_currency": payload["cost_currency"].as_str().unwrap_or(""),
            }))
        })
        .collect();

    Ok(json!({
        "by_model": by_model,
        "prices": prices.iter().map(|r| json!({
            "model": r.get::<String, _>("model"),
            "currency": r.get::<String, _>("currency"),
            "input_cents_per_million": r.get::<i64, _>("input_cents_per_million"),
            "output_cents_per_million": r.get::<i64, _>("output_cents_per_million"),
            "note": r.get::<String, _>("note"),
            "updated_by": r.get::<String, _>("updated_by"),
            "updated_at": r.get::<String, _>("updated_at"),
        })).collect::<Vec<_>>(),
        "estimated_cents": (estimated_total * 100.0).round() / 100.0,
        "unpriced_models": unpriced_models,
        "unpriced_tokens": unpriced_tokens,
        "budget": {
            "budget_cents": budget_cents,
            "currency": currency,
            "warn_percent": warn_percent,
            "enforcement": enforcement,
            "updated_by": budget_row.as_ref().map(|r| r.get::<String, _>("updated_by")).unwrap_or_default(),
            "updated_at": budget_row.as_ref().map(|r| r.get::<String, _>("updated_at")).unwrap_or_default(),
        },
        "status": status,
        "existing_budgets": {
            "queues": queues.iter().map(|r| json!({
                "id": r.get::<String, _>("id"),
                "title": r.get::<String, _>("title"),
                "status": r.get::<String, _>("status"),
                "cost_budget_cents": r.get::<i64, _>("cost_budget_cents"),
                "cost_currency": r.get::<String, _>("cost_currency"),
            })).collect::<Vec<_>>(),
            "assessments": assessment_budgets,
        },
        "note": "花费为真实 token 用量 × 配置价格表的估算，不是账单；无价格的模型标注未定价、不计入估算，估算因此是下限。",
    }))
}

/// 超预算熔断：enforcement=block 且已定价估算达预算时阻断新启动。
/// 未定价用量不冒充超限（无法核验金额），只在总览提醒。
pub async fn ensure_project_cost_budget(
    pool: &sqlx::SqlitePool,
    project_id: &str,
) -> Result<(), ApiError> {
    if project_id.trim().is_empty() {
        return Ok(());
    }
    let budget = sqlx::query(
        "SELECT budget_cents, currency, enforcement FROM project_cost_budgets \
         WHERE project_id = ?",
    )
    .bind(project_id)
    .fetch_optional(pool)
    .await?;
    let Some(budget) = budget else {
        return Ok(());
    };
    let budget_cents: i64 = budget.get("budget_cents");
    let enforcement: String = budget.get("enforcement");
    if budget_cents <= 0 || enforcement != "block" {
        return Ok(());
    }
    let usage = sqlx::query(
        "SELECT COALESCE(NULLIF(u.model,''),'unknown') AS model, \
         COALESCE(SUM(u.prompt_tokens),0) AS prompt_tokens, \
         COALESCE(SUM(u.completion_tokens),0) AS completion_tokens, \
         p.input_cents_per_million AS input_price, \
         p.output_cents_per_million AS output_price \
         FROM model_token_usage u LEFT JOIN model_prices p ON p.model = u.model \
         WHERE COALESCE(u.project_id,'') = ? GROUP BY u.model",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;
    let mut estimated = 0.0_f64;
    for row in &usage {
        let price = match (
            row.try_get::<Option<i64>, _>("input_price").ok().flatten(),
            row.try_get::<Option<i64>, _>("output_price").ok().flatten(),
        ) {
            (Some(input), Some(output)) => Some((input, output)),
            _ => None,
        };
        if let Some(cents) = estimate_cost_cents(
            row.get("prompt_tokens"),
            row.get("completion_tokens"),
            price,
        ) {
            estimated += cents;
        }
    }
    if estimated >= budget_cents as f64 {
        return Err(ApiError::Conflict(format!(
            "项目花费预算已超限（估算 {:.2} 分 / 上限 {} 分 {}，按真实用量×价格表估算），已阻断新启动；请提高预算或改为仅提醒",
            estimated,
            budget_cents,
            budget.get::<String, _>("currency")
        )));
    }
    Ok(())
}

async fn route_candidates(state: &AppState, project_id: &str) -> Result<Value, ApiError> {
    let endpoints = sqlx::query(
        "SELECT e.id AS id, e.method AS method, e.path AS path, e.title AS title, \
         a.id AS asset_id, a.host AS host, a.domain AS domain \
         FROM asset_endpoints e JOIN assets a ON a.id = e.asset_id \
         WHERE a.project_id = ? ORDER BY e.last_seen_at DESC LIMIT 100",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let tools = sqlx::query(
        "SELECT t.id AS id, t.tool_name AS tool_name, \
         substr(t.arguments,1,4000) AS arguments, t.start_time AS start_time \
         FROM tool_executions t JOIN conversations c ON c.id = t.conversation_id \
         WHERE c.project_id = ? AND t.status IN ('completed','success') \
         ORDER BY t.start_time DESC LIMIT 100",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let mut tool_paths: Vec<Value> = Vec::new();
    for tool in &tools {
        for path in crate::business_logic::extract_paths(&tool.get::<String, _>("arguments")) {
            if tool_paths.len() < 60
                && !tool_paths
                    .iter()
                    .any(|v| v["path"].as_str() == Some(path.as_str()))
            {
                tool_paths.push(json!({
                    "path": path,
                    "execution_id": tool.get::<String, _>("id"),
                    "tool_name": tool.get::<String, _>("tool_name"),
                    "start_time": tool.get::<String, _>("start_time"),
                }));
            }
        }
    }
    Ok(json!({
        "asset_endpoints": endpoints.iter().map(|r| json!({
            "id": r.get::<String, _>("id"),
            "method": r.get::<String, _>("method"),
            "path": r.get::<String, _>("path"),
            "title": r.get::<String, _>("title"),
            "asset_id": r.get::<String, _>("asset_id"),
            "host": r.get::<String, _>("host"),
            "domain": r.get::<String, _>("domain"),
        })).collect::<Vec<_>>(),
        "tool_paths": tool_paths,
        "note": "候选来自资产端点与工具执行记录的启发式提取，导入确认后才计入路由覆盖；未导入不算已测。",
    }))
}

async fn overview_payload(state: &AppState, project_id: &str) -> Result<Value, ApiError> {
    let candidates = sqlx::query(
        "SELECT * FROM source_candidates WHERE project_id = ? \
         ORDER BY created_at DESC LIMIT 200",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let reviews = sqlx::query(
        "SELECT * FROM source_reviews WHERE project_id = ? ORDER BY created_at ASC LIMIT 500",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let verdicts = sqlx::query(
        "SELECT * FROM source_verdicts WHERE project_id = ? ORDER BY created_at DESC LIMIT 200",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let candidates_json: Vec<Value> = candidates
        .iter()
        .map(|r| {
            let mut value = candidate_json(r);
            let id: String = r.get("id");
            value["reviews"] = json!(reviews
                .iter()
                .filter(|rev| rev.get::<String, _>("candidate_id") == id)
                .map(|rev| json!({
                    "id": rev.get::<String, _>("id"),
                    "perspective": rev.get::<String, _>("perspective"),
                    "author_kind": rev.get::<String, _>("author_kind"),
                    "author_ref": rev.get::<String, _>("author_ref"),
                    "stance": rev.get::<String, _>("stance"),
                    "argument": rev.get::<String, _>("argument"),
                    "evidence_ref": rev.get::<String, _>("evidence_ref"),
                    "run_status": rev.get::<String, _>("run_status"),
                    "model_name": rev.get::<String, _>("model_name"),
                    "supports_verdict": review_supports_verdict(
                        &rev.get::<String, _>("author_kind"),
                        &rev.get::<String, _>("run_status")),
                    "created_by": rev.get::<String, _>("created_by"),
                    "created_at": rev.get::<String, _>("created_at"),
                }))
                .collect::<Vec<_>>());
            value["verdict"] = verdicts
                .iter()
                .find(|v| v.get::<String, _>("candidate_id") == id)
                .map(|v| {
                    json!({
                        "id": v.get::<String, _>("id"),
                        "decision": v.get::<String, _>("decision"),
                        "rationale": v.get::<String, _>("rationale"),
                        "decided_by": v.get::<String, _>("decided_by"),
                        "created_at": v.get::<String, _>("created_at"),
                    })
                })
                .unwrap_or(Value::Null);
            value
        })
        .collect();

    let poc = sqlx::query(
        "SELECT * FROM poc_comparisons WHERE project_id = ? \
         ORDER BY created_at DESC LIMIT 200",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let routes = sqlx::query(
        "SELECT * FROM app_routes WHERE project_id = ? \
         ORDER BY kind, path, method LIMIT 500",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let findings = sqlx::query(
        "SELECT f.id AS id, f.route_id AS route_id, f.vulnerability_id AS vulnerability_id, \
         f.note AS note, f.created_by AS created_by, f.created_at AS created_at, \
         COALESCE(v.title,'') AS vulnerability_title, COALESCE(v.severity,'') AS severity \
         FROM route_findings f LEFT JOIN vulnerabilities v ON v.id = f.vulnerability_id \
         WHERE f.project_id = ? ORDER BY f.created_at DESC LIMIT 500",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let routes_json: Vec<Value> = routes
        .iter()
        .map(|r| {
            let id: String = r.get("id");
            json!({
                "id": id,
                "method": r.get::<String, _>("method"),
                "path": r.get::<String, _>("path"),
                "kind": r.get::<String, _>("kind"),
                "title": r.get::<String, _>("title"),
                "source": r.get::<String, _>("source"),
                "source_ref": r.get::<String, _>("source_ref"),
                "asset_id": r.get::<String, _>("asset_id"),
                "tested_status": r.get::<String, _>("tested_status"),
                "tested_note": r.get::<String, _>("tested_note"),
                "tested_by": r.get::<String, _>("tested_by"),
                "tested_at": r.get::<String, _>("tested_at"),
                "findings": findings.iter()
                    .filter(|f| f.get::<String, _>("route_id") == id)
                    .map(|f| json!({
                        "id": f.get::<String, _>("id"),
                        "vulnerability_id": f.get::<String, _>("vulnerability_id"),
                        "vulnerability_title": f.get::<String, _>("vulnerability_title"),
                        "severity": f.get::<String, _>("severity"),
                        "note": f.get::<String, _>("note"),
                        "created_by": f.get::<String, _>("created_by"),
                        "created_at": f.get::<String, _>("created_at"),
                    }))
                    .collect::<Vec<_>>(),
                "created_at": r.get::<String, _>("created_at"),
                "updated_at": r.get::<String, _>("updated_at"),
            })
        })
        .collect();

    let marker_row = sqlx::query(
        "SELECT enabled, header_name, marker_value, note, updated_by, updated_at \
         FROM engagement_markers WHERE project_id = ?",
    )
    .bind(project_id)
    .fetch_optional(state.db.pool())
    .await?;
    let vulnerabilities = sqlx::query(
        "SELECT id, title, severity, status FROM vulnerabilities \
         WHERE project_id = ? AND manually_archived = 0 \
         ORDER BY updated_at DESC LIMIT 100",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();

    let tested = routes
        .iter()
        .filter(|r| {
            matches!(
                r.get::<String, _>("tested_status").as_str(),
                "tested" | "finding"
            )
        })
        .count();
    let not_applicable = routes
        .iter()
        .filter(|r| r.get::<String, _>("tested_status") == "not_applicable")
        .count();
    let decided = candidates
        .iter()
        .filter(|r| r.get::<String, _>("status") == "decided")
        .count();

    Ok(json!({
        "project_id": project_id,
        "candidates": candidates_json,
        "poc_comparisons": poc.iter().map(|r| json!({
            "id": r.get::<String, _>("id"),
            "vulnerability_id": r.get::<String, _>("vulnerability_id"),
            "title": r.get::<String, _>("title"),
            "mode": r.get::<String, _>("mode"),
            "control_label": r.get::<String, _>("control_label"),
            "experiment_label": r.get::<String, _>("experiment_label"),
            "control_result": r.get::<String, _>("control_result"),
            "experiment_result": r.get::<String, _>("experiment_result"),
            "control_evidence_ref": r.get::<String, _>("control_evidence_ref"),
            "experiment_evidence_ref": r.get::<String, _>("experiment_evidence_ref"),
            "verdict": r.get::<String, _>("verdict"),
            "verdict_note": r.get::<String, _>("verdict_note"),
            "created_by": r.get::<String, _>("created_by"),
            "created_at": r.get::<String, _>("created_at"),
            "updated_at": r.get::<String, _>("updated_at"),
        })).collect::<Vec<_>>(),
        "routes": routes_json,
        "route_candidates": route_candidates(state, project_id).await?,
        "marker": {
            "enabled": marker_row.as_ref().map(|r| r.get::<i64, _>("enabled") != 0).unwrap_or(false),
            "header_name": marker_row.as_ref().map(|r| r.get::<String, _>("header_name"))
                .unwrap_or_else(|| DEFAULT_MARKER_HEADER.to_owned()),
            "marker_value": marker_row.as_ref().map(|r| r.get::<String, _>("marker_value")).unwrap_or_default(),
            "note": marker_row.as_ref().map(|r| r.get::<String, _>("note")).unwrap_or_default(),
            "updated_by": marker_row.as_ref().map(|r| r.get::<String, _>("updated_by")).unwrap_or_default(),
            "updated_at": marker_row.as_ref().map(|r| r.get::<String, _>("updated_at")).unwrap_or_default(),
        },
        "cost": cost_payload(state, project_id).await?,
        "vulnerabilities": vulnerabilities.iter().map(|r| json!({
            "id": r.get::<String, _>("id"),
            "title": r.get::<String, _>("title"),
            "severity": r.get::<String, _>("severity"),
            "status": r.get::<String, _>("status"),
        })).collect::<Vec<_>>(),
        "counts": {
            "candidate_count": candidates.len(),
            "decided_count": decided,
            "review_count": reviews.len(),
            "pending_run_count": reviews.iter()
                .filter(|r| r.get::<String, _>("run_status") == "pending_run").count(),
            "poc_count": poc.len(),
            "route_count": routes.len(),
            "route_tested_count": tested,
            "route_not_applicable_count": not_applicable,
            "route_finding_count": findings.len(),
        },
        "note": "候选裁决须正反方双视角且记录已真实运行或人工完成，待运行不冒充已评审；路由候选导入后才计覆盖；标记值不含密钥，出站注入仍受授权范围拦截；花费为真实用量×价格表估算，未定价模型不计入。",
    }))
}

pub async fn get_overview(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, false).await?;
    Ok(Json(overview_payload(&state, &project_id).await?))
}

async fn overview_with(
    state: &AppState,
    project_id: &str,
    extra: Value,
) -> Result<Json<Value>, ApiError> {
    let mut payload = overview_payload(state, project_id).await?;
    if let (Some(object), Some(extra_object)) = (payload.as_object_mut(), extra.as_object()) {
        for (key, value) in extra_object {
            object.insert(key.clone(), value.clone());
        }
    }
    Ok(Json(payload))
}

/* ---------------- 源码候选与正反方评审 ---------------- */

#[derive(Debug, Deserialize, Default)]
pub struct CandidateInput {
    #[serde(default)]
    title: String,
    #[serde(default)]
    location: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    severity_hint: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    source_kind: String,
    #[serde(default)]
    source_ref: String,
}

fn validate_candidate(input: &CandidateInput) -> Result<(), ApiError> {
    if clean(&input.title, 200).is_empty() {
        return Err(ApiError::BadRequest("候选标题不能为空".into()));
    }
    if clean(&input.location, 500).is_empty() {
        return Err(ApiError::BadRequest(
            "候选位置不能为空（文件:行或模块路径）".into(),
        ));
    }
    let kind = if input.source_kind.trim().is_empty() {
        "manual"
    } else {
        input.source_kind.trim()
    };
    if !["manual", "agent", "skill", "tool"].contains(&kind) {
        return Err(ApiError::BadRequest("候选来源不合法".into()));
    }
    if kind != "manual" && clean(&input.source_ref, 200).is_empty() {
        return Err(ApiError::BadRequest(
            "智能体/技能/工具来源候选必须填写来源引用（名称或 id）".into(),
        ));
    }
    Ok(())
}

pub async fn create_candidate(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(input): Json<CandidateInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    validate_candidate(&input)?;
    let id = Uuid::new_v4().to_string();
    let now = sqlite_time_now();
    sqlx::query(
        "INSERT INTO source_candidates(id, project_id, title, location, category, \
         severity_hint, description, source_kind, source_ref, status, created_by, \
         created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', ?, ?, ?)",
    )
    .bind(&id)
    .bind(&project_id)
    .bind(clean(&input.title, 200))
    .bind(clean(&input.location, 500))
    .bind(clean(&input.category, 100))
    .bind(clean(&input.severity_hint, 50))
    .bind(clean(&input.description, 4000))
    .bind(if input.source_kind.trim().is_empty() {
        "manual"
    } else {
        input.source_kind.trim()
    })
    .bind(clean(&input.source_ref, 200))
    .bind(actor(&authenticated))
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await?;
    overview_with(&state, &project_id, json!({ "candidate_id": id })).await
}

pub async fn update_candidate(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, candidate_id)): Path<(String, String)>,
    Json(input): Json<CandidateInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    validate_candidate(&input)?;
    let result = sqlx::query(
        "UPDATE source_candidates SET title = ?, location = ?, category = ?, \
         severity_hint = ?, description = ?, source_kind = ?, source_ref = ?, \
         updated_at = ? WHERE id = ? AND project_id = ?",
    )
    .bind(clean(&input.title, 200))
    .bind(clean(&input.location, 500))
    .bind(clean(&input.category, 100))
    .bind(clean(&input.severity_hint, 50))
    .bind(clean(&input.description, 4000))
    .bind(if input.source_kind.trim().is_empty() {
        "manual"
    } else {
        input.source_kind.trim()
    })
    .bind(clean(&input.source_ref, 200))
    .bind(sqlite_time_now())
    .bind(&candidate_id)
    .bind(&project_id)
    .execute(state.db.pool())
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("候选不存在".into()));
    }
    overview_with(&state, &project_id, json!({})).await
}

pub async fn delete_candidate(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, candidate_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    for sql in [
        "DELETE FROM source_reviews WHERE candidate_id = ? AND project_id = ?",
        "DELETE FROM source_verdicts WHERE candidate_id = ? AND project_id = ?",
        "DELETE FROM source_candidates WHERE id = ? AND project_id = ?",
    ] {
        sqlx::query(sql)
            .bind(&candidate_id)
            .bind(&project_id)
            .execute(state.db.pool())
            .await?;
    }
    overview_with(&state, &project_id, json!({})).await
}

#[derive(Debug, Deserialize, Default)]
pub struct ReviewInput {
    #[serde(default)]
    perspective: String,
    #[serde(default)]
    author_kind: String,
    #[serde(default)]
    author_ref: String,
    #[serde(default)]
    stance: String,
    #[serde(default)]
    argument: String,
    #[serde(default)]
    evidence_ref: String,
    #[serde(default)]
    run_status: String,
    #[serde(default)]
    model_name: String,
}

/// 智能体/技能引用核验：接入现有体系，引用必须真实存在。
async fn validate_author_ref(
    state: &AppState,
    authenticated: &Authenticated,
    author_kind: &str,
    author_ref: &str,
) -> Result<(), ApiError> {
    match author_kind {
        "agent" => {
            let Json(payload) =
                crate::markdown_agents::list_markdown_agents(
                    State(state.clone()),
                    Authenticated(authenticated.0.clone()),
                )
                .await?;
            let exists = payload["agents"]
                .as_array()
                .map(|agents| {
                    agents.iter().any(|agent| {
                        agent["id"].as_str() == Some(author_ref)
                            || agent["name"].as_str() == Some(author_ref)
                            || agent["filename"].as_str() == Some(author_ref)
                    })
                })
                .unwrap_or(false);
            if !exists {
                return Err(ApiError::BadRequest(format!(
                    "智能体「{author_ref}」不存在于现有智能体体系，请从列表选择"
                )));
            }
        }
        "skill" => {
            let Json(payload) = crate::skills::list_skills(
                State(state.clone()),
                Authenticated(authenticated.0.clone()),
                axum::extract::Query(crate::skills::SkillsQuery::default()),
            )
            .await?;
            // 默认分页 20 可能截断；再按 search 精确查一次。
            let mut exists = payload["skills"]
                .as_array()
                .map(|skills| {
                    skills.iter().any(|skill| {
                        skill["id"].as_str() == Some(author_ref)
                            || skill["name"].as_str() == Some(author_ref)
                    })
                })
                .unwrap_or(false);
            if !exists {
                let query: crate::skills::SkillsQuery =
                    serde_json::from_value(json!({ "search": author_ref, "limit": 100 }))
                        .unwrap_or_default();
                let Json(found) = crate::skills::list_skills(
                    State(state.clone()),
                    Authenticated(authenticated.0.clone()),
                    axum::extract::Query(query),
                )
                .await?;
                exists = found["skills"]
                    .as_array()
                    .map(|skills| {
                        skills.iter().any(|skill| {
                            skill["id"].as_str() == Some(author_ref)
                                || skill["name"].as_str() == Some(author_ref)
                        })
                    })
                    .unwrap_or(false);
            }
            if !exists {
                return Err(ApiError::BadRequest(format!(
                    "技能「{author_ref}」不存在于现有技能体系，请从列表选择"
                )));
            }
        }
        _ => {}
    }
    Ok(())
}

pub async fn create_review(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, candidate_id)): Path<(String, String)>,
    Json(input): Json<ReviewInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM source_candidates WHERE id = ? AND project_id = ?",
    )
    .bind(&candidate_id)
    .bind(&project_id)
    .fetch_one(state.db.pool())
    .await?;
    if exists == 0 {
        return Err(ApiError::NotFound("候选不存在".into()));
    }
    let perspective = input.perspective.trim();
    if !PERSPECTIVES.contains(&perspective) {
        return Err(ApiError::BadRequest(
            "评审视角必须是 advocate（正方）或 skeptic（反方）".into(),
        ));
    }
    let author_kind = if input.author_kind.trim().is_empty() {
        "human"
    } else {
        input.author_kind.trim()
    };
    if !AUTHOR_KINDS.contains(&author_kind) {
        return Err(ApiError::BadRequest("评审作者类型不合法".into()));
    }
    let author_ref = clean(&input.author_ref, 200);
    if author_kind != "human" && author_ref.is_empty() {
        return Err(ApiError::BadRequest(
            "智能体/技能评审必须选择现有智能体/技能".into(),
        ));
    }
    validate_author_ref(&state, &authenticated, author_kind, &author_ref).await?;
    let run_status = if input.run_status.trim().is_empty() {
        if author_kind == "human" {
            "manual"
        } else {
            "pending_run"
        }
    } else {
        input.run_status.trim()
    };
    if !RUN_STATUSES.contains(&run_status) {
        return Err(ApiError::BadRequest("运行状态不合法".into()));
    }
    // 诚实口径：人工不能冒充模型已运行；智能体/技能已运行必须有模型与论据。
    if author_kind == "human" && run_status == "pending_run" {
        return Err(ApiError::BadRequest(
            "人工评审请用「人工记录」，待运行只适用于智能体/技能".into(),
        ));
    }
    if author_kind != "human" && run_status == "manual" {
        return Err(ApiError::BadRequest(
            "智能体/技能评审不能标人工记录；未真实运行请标待运行".into(),
        ));
    }
    if run_status == "completed" && author_kind != "human" {
        if clean(&input.model_name, 200).is_empty() {
            return Err(ApiError::BadRequest(
                "标「已运行」必须填写实际运行模型，未跑模型请标待运行".into(),
            ));
        }
        if clean(&input.argument, 8000).is_empty() {
            return Err(ApiError::BadRequest(
                "标「已运行」必须填写评审论据".into(),
            ));
        }
    }
    if run_status == "manual" && clean(&input.argument, 8000).is_empty() {
        return Err(ApiError::BadRequest("人工评审必须填写论据".into()));
    }
    let stance = if input.stance.trim().is_empty() {
        if perspective == "advocate" {
            "supports"
        } else {
            "refutes"
        }
    } else {
        input.stance.trim()
    };
    if !["supports", "refutes", "uncertain"].contains(&stance) {
        return Err(ApiError::BadRequest("评审立场不合法".into()));
    }
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO source_reviews(id, candidate_id, project_id, perspective, \
         author_kind, author_ref, stance, argument, evidence_ref, run_status, \
         model_name, created_by, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&candidate_id)
    .bind(&project_id)
    .bind(perspective)
    .bind(author_kind)
    .bind(&author_ref)
    .bind(stance)
    .bind(clean(&input.argument, 8000))
    .bind(clean(&input.evidence_ref, 1000))
    .bind(run_status)
    .bind(clean(&input.model_name, 200))
    .bind(actor(&authenticated))
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await?;
    sqlx::query(
        "UPDATE source_candidates SET status = CASE WHEN status = 'decided' \
         THEN status ELSE 'reviewing' END, updated_at = ? WHERE id = ?",
    )
    .bind(sqlite_time_now())
    .bind(&candidate_id)
    .execute(state.db.pool())
    .await?;
    overview_with(&state, &project_id, json!({ "review_id": id })).await
}

#[derive(Debug, Deserialize, Default)]
pub struct VerdictInput {
    #[serde(default)]
    decision: String,
    #[serde(default)]
    rationale: String,
}

pub async fn create_verdict(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, candidate_id)): Path<(String, String)>,
    Json(input): Json<VerdictInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM source_candidates WHERE id = ? AND project_id = ?",
    )
    .bind(&candidate_id)
    .bind(&project_id)
    .fetch_one(state.db.pool())
    .await?;
    if exists == 0 {
        return Err(ApiError::NotFound("候选不存在".into()));
    }
    let decision = input.decision.trim();
    if !VERDICT_DECISIONS.contains(&decision) {
        return Err(ApiError::BadRequest("裁决结论不合法".into()));
    }
    if clean(&input.rationale, 4000).is_empty() {
        return Err(ApiError::BadRequest("裁决必须填写理由".into()));
    }
    let reviews = sqlx::query(
        "SELECT perspective, author_kind, run_status FROM source_reviews \
         WHERE candidate_id = ? AND project_id = ?",
    )
    .bind(&candidate_id)
    .bind(&project_id)
    .fetch_all(state.db.pool())
    .await?;
    let tuples: Vec<(String, String, String)> = reviews
        .iter()
        .map(|r| {
            (
                r.get::<String, _>("perspective"),
                r.get::<String, _>("author_kind"),
                r.get::<String, _>("run_status"),
            )
        })
        .collect();
    verdict_gate(&tuples).map_err(ApiError::BadRequest)?;
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO source_verdicts(id, candidate_id, project_id, decision, rationale, \
         decided_by, created_at) VALUES (?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(candidate_id) DO UPDATE SET decision = excluded.decision, \
         rationale = excluded.rationale, decided_by = excluded.decided_by, \
         created_at = excluded.created_at",
    )
    .bind(&id)
    .bind(&candidate_id)
    .bind(&project_id)
    .bind(decision)
    .bind(clean(&input.rationale, 4000))
    .bind(actor(&authenticated))
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await?;
    sqlx::query(
        "UPDATE source_candidates SET status = 'decided', updated_at = ? WHERE id = ?",
    )
    .bind(sqlite_time_now())
    .bind(&candidate_id)
    .execute(state.db.pool())
    .await?;
    overview_with(&state, &project_id, json!({ "verdict_id": id })).await
}

/* ---------------- PoC 对照运行 ---------------- */

#[derive(Debug, Deserialize, Default)]
pub struct PocInput {
    #[serde(default)]
    vulnerability_id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    control_label: String,
    #[serde(default)]
    experiment_label: String,
    #[serde(default)]
    control_result: String,
    #[serde(default)]
    experiment_result: String,
    #[serde(default)]
    control_evidence_ref: String,
    #[serde(default)]
    experiment_evidence_ref: String,
    #[serde(default)]
    verdict: String,
    #[serde(default)]
    verdict_note: String,
}

async fn validate_poc(
    state: &AppState,
    project_id: &str,
    input: &PocInput,
) -> Result<(String, String), ApiError> {
    if clean(&input.title, 200).is_empty() {
        return Err(ApiError::BadRequest("对照标题不能为空".into()));
    }
    let mode = if input.mode.trim().is_empty() {
        "before_after"
    } else {
        input.mode.trim()
    };
    let verdict = if input.verdict.trim().is_empty() {
        "pending"
    } else {
        input.verdict.trim()
    };
    validate_poc_verdict(
        mode,
        verdict,
        &input.control_result,
        &input.experiment_result,
        &input.verdict_note,
    )
    .map_err(ApiError::BadRequest)?;
    let vulnerability_id = clean(&input.vulnerability_id, 100);
    if !vulnerability_id.is_empty() {
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM vulnerabilities WHERE id = ? AND project_id = ?",
        )
        .bind(&vulnerability_id)
        .bind(project_id)
        .fetch_one(state.db.pool())
        .await?;
        if exists == 0 {
            return Err(ApiError::BadRequest(
                "关联漏洞不存在或不属于本项目".into(),
            ));
        }
    }
    Ok((mode.to_owned(), verdict.to_owned()))
}

fn poc_labels(input: &PocInput, mode: &str) -> (String, String) {
    let control = clean(&input.control_label, 100);
    let experiment = clean(&input.experiment_label, 100);
    if mode == "with_without" {
        (
            if control.is_empty() {
                "无漏洞对照".into()
            } else {
                control
            },
            if experiment.is_empty() {
                "有漏洞实验".into()
            } else {
                experiment
            },
        )
    } else {
        (
            if control.is_empty() {
                "修复前".into()
            } else {
                control
            },
            if experiment.is_empty() {
                "修复后".into()
            } else {
                experiment
            },
        )
    }
}

pub async fn create_poc(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(input): Json<PocInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let (mode, verdict) = validate_poc(&state, &project_id, &input).await?;
    let (control_label, experiment_label) = poc_labels(&input, &mode);
    let id = Uuid::new_v4().to_string();
    let now = sqlite_time_now();
    sqlx::query(
        "INSERT INTO poc_comparisons(id, project_id, vulnerability_id, title, mode, \
         control_label, experiment_label, control_result, experiment_result, \
         control_evidence_ref, experiment_evidence_ref, verdict, verdict_note, \
         created_by, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&project_id)
    .bind(clean(&input.vulnerability_id, 100))
    .bind(clean(&input.title, 200))
    .bind(&mode)
    .bind(control_label)
    .bind(experiment_label)
    .bind(clean(&input.control_result, 8000))
    .bind(clean(&input.experiment_result, 8000))
    .bind(clean(&input.control_evidence_ref, 1000))
    .bind(clean(&input.experiment_evidence_ref, 1000))
    .bind(&verdict)
    .bind(clean(&input.verdict_note, 4000))
    .bind(actor(&authenticated))
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await?;
    overview_with(&state, &project_id, json!({ "poc_id": id })).await
}

pub async fn update_poc(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, poc_id)): Path<(String, String)>,
    Json(input): Json<PocInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let (mode, verdict) = validate_poc(&state, &project_id, &input).await?;
    let (control_label, experiment_label) = poc_labels(&input, &mode);
    let result = sqlx::query(
        "UPDATE poc_comparisons SET vulnerability_id = ?, title = ?, mode = ?, \
         control_label = ?, experiment_label = ?, control_result = ?, \
         experiment_result = ?, control_evidence_ref = ?, \
         experiment_evidence_ref = ?, verdict = ?, verdict_note = ?, updated_at = ? \
         WHERE id = ? AND project_id = ?",
    )
    .bind(clean(&input.vulnerability_id, 100))
    .bind(clean(&input.title, 200))
    .bind(&mode)
    .bind(control_label)
    .bind(experiment_label)
    .bind(clean(&input.control_result, 8000))
    .bind(clean(&input.experiment_result, 8000))
    .bind(clean(&input.control_evidence_ref, 1000))
    .bind(clean(&input.experiment_evidence_ref, 1000))
    .bind(&verdict)
    .bind(clean(&input.verdict_note, 4000))
    .bind(sqlite_time_now())
    .bind(&poc_id)
    .bind(&project_id)
    .execute(state.db.pool())
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("对照记录不存在".into()));
    }
    overview_with(&state, &project_id, json!({})).await
}

pub async fn delete_poc(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, poc_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    sqlx::query("DELETE FROM poc_comparisons WHERE id = ? AND project_id = ?")
        .bind(&poc_id)
        .bind(&project_id)
        .execute(state.db.pool())
        .await?;
    overview_with(&state, &project_id, json!({})).await
}

/* ---------------- 应用路由图谱 ---------------- */

#[derive(Debug, Deserialize, Default)]
pub struct RouteInput {
    #[serde(default)]
    method: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    source_ref: String,
    #[serde(default)]
    asset_id: String,
    #[serde(default)]
    tested_status: String,
    #[serde(default)]
    tested_note: String,
}

fn validate_route(input: &RouteInput) -> Result<(String, String, String, String), ApiError> {
    let path = normalize_route_path(&input.path).map_err(ApiError::BadRequest)?;
    let method = if input.method.trim().is_empty() {
        "GET".to_owned()
    } else {
        input.method.trim().to_ascii_uppercase()
    };
    if method.len() > 16 || !method.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(ApiError::BadRequest("路由方法不合法".into()));
    }
    let kind = if input.kind.trim().is_empty() {
        infer_route_kind(&path).to_owned()
    } else {
        input.kind.trim().to_owned()
    };
    if !ROUTE_KINDS.contains(&kind.as_str()) {
        return Err(ApiError::BadRequest("路由种类必须是 page 或 api".into()));
    }
    let tested = if input.tested_status.trim().is_empty() {
        "untested".to_owned()
    } else {
        input.tested_status.trim().to_owned()
    };
    if !ROUTE_TESTED.contains(&tested.as_str()) {
        return Err(ApiError::BadRequest("已测标记不合法".into()));
    }
    if tested == "not_applicable" && clean(&input.tested_note, 1000).is_empty() {
        return Err(ApiError::BadRequest(
            "标不适用必须填写说明（为何不测）".into(),
        ));
    }
    if tested == "finding" && clean(&input.tested_note, 1000).is_empty() {
        return Err(ApiError::BadRequest(
            "标发现问题必须填写说明或关联发现".into(),
        ));
    }
    Ok((method, path, kind, tested))
}

pub async fn create_route(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(input): Json<RouteInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let (method, path, kind, tested) = validate_route(&input)?;
    let source = if input.source.trim().is_empty() {
        "manual"
    } else {
        input.source.trim()
    };
    if !ROUTE_SOURCES.contains(&source) {
        return Err(ApiError::BadRequest("路由来源不合法".into()));
    }
    let asset_id = clean(&input.asset_id, 100);
    if !asset_id.is_empty() {
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM assets WHERE id = ? AND project_id = ?",
        )
        .bind(&asset_id)
        .bind(&project_id)
        .fetch_one(state.db.pool())
        .await?;
        if exists == 0 {
            return Err(ApiError::BadRequest("关联资产不存在或不属于本项目".into()));
        }
    }
    let id = Uuid::new_v4().to_string();
    let now = sqlite_time_now();
    let marked = tested != "untested";
    let result = sqlx::query(
        "INSERT INTO app_routes(id, project_id, method, path, kind, title, source, \
         source_ref, asset_id, tested_status, tested_note, tested_by, tested_at, \
         created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&project_id)
    .bind(&method)
    .bind(&path)
    .bind(&kind)
    .bind(clean(&input.title, 200))
    .bind(source)
    .bind(clean(&input.source_ref, 500))
    .bind(&asset_id)
    .bind(&tested)
    .bind(clean(&input.tested_note, 1000))
    .bind(if marked {
        actor(&authenticated)
    } else {
        String::new()
    })
    .bind(if marked { now.clone() } else { String::new() })
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await;
    match result {
        Ok(_) => overview_with(&state, &project_id, json!({ "route_id": id })).await,
        Err(error) if error.to_string().contains("UNIQUE") => Err(ApiError::Conflict(
            format!("路由 {method} {path} 已在图谱中"),
        )),
        Err(error) => Err(error.into()),
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct RouteImportInput {
    #[serde(default)]
    routes: Vec<RouteInput>,
}

pub async fn import_routes(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(input): Json<RouteImportInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    if input.routes.is_empty() || input.routes.len() > 200 {
        return Err(ApiError::BadRequest("导入路由需在 1–200 条之间".into()));
    }
    let mut imported = 0_usize;
    let mut skipped = 0_usize;
    for route in &input.routes {
        let (method, path, kind, _tested) = validate_route(route)?;
        let source = if route.source.trim().is_empty() {
            "manual"
        } else {
            route.source.trim()
        };
        if !ROUTE_SOURCES.contains(&source) {
            return Err(ApiError::BadRequest("路由来源不合法".into()));
        }
        let now = sqlite_time_now();
        // 导入只登记图谱，已测标记保持未测，不冒充测过。
        let result = sqlx::query(
            "INSERT OR IGNORE INTO app_routes(id, project_id, method, path, kind, title, \
             source, source_ref, asset_id, tested_status, tested_note, tested_by, \
             tested_at, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'untested', '', '', '', ?, ?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(&project_id)
        .bind(&method)
        .bind(&path)
        .bind(&kind)
        .bind(clean(&route.title, 200))
        .bind(source)
        .bind(clean(&route.source_ref, 500))
        .bind(clean(&route.asset_id, 100))
        .bind(&now)
        .bind(&now)
        .execute(state.db.pool())
        .await?;
        if result.rows_affected() > 0 {
            imported += 1;
        } else {
            skipped += 1;
        }
    }
    overview_with(
        &state,
        &project_id,
        json!({ "imported": imported, "skipped": skipped }),
    )
    .await
}

pub async fn update_route(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, route_id)): Path<(String, String)>,
    Json(input): Json<RouteInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let (method, path, kind, tested) = validate_route(&input)?;
    let now = sqlite_time_now();
    let marked = tested != "untested";
    let result = sqlx::query(
        "UPDATE app_routes SET method = ?, path = ?, kind = ?, title = ?, \
         tested_status = ?, tested_note = ?, tested_by = ?, tested_at = ?, \
         updated_at = ? WHERE id = ? AND project_id = ?",
    )
    .bind(&method)
    .bind(&path)
    .bind(&kind)
    .bind(clean(&input.title, 200))
    .bind(&tested)
    .bind(clean(&input.tested_note, 1000))
    .bind(if marked {
        actor(&authenticated)
    } else {
        String::new()
    })
    .bind(if marked { now.clone() } else { String::new() })
    .bind(&now)
    .bind(&route_id)
    .bind(&project_id)
    .execute(state.db.pool())
    .await;
    match result {
        Ok(result) if result.rows_affected() > 0 => {
            overview_with(&state, &project_id, json!({})).await
        }
        Ok(_) => Err(ApiError::NotFound("路由不存在".into())),
        Err(error) if error.to_string().contains("UNIQUE") => Err(ApiError::Conflict(
            format!("路由 {method} {path} 已在图谱中"),
        )),
        Err(error) => Err(error.into()),
    }
}

pub async fn delete_route(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, route_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    sqlx::query("DELETE FROM route_findings WHERE route_id = ? AND project_id = ?")
        .bind(&route_id)
        .bind(&project_id)
        .execute(state.db.pool())
        .await?;
    sqlx::query("DELETE FROM app_routes WHERE id = ? AND project_id = ?")
        .bind(&route_id)
        .bind(&project_id)
        .execute(state.db.pool())
        .await?;
    overview_with(&state, &project_id, json!({})).await
}

#[derive(Debug, Deserialize, Default)]
pub struct RouteFindingInput {
    #[serde(default)]
    vulnerability_id: String,
    #[serde(default)]
    note: String,
}

pub async fn create_route_finding(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, route_id)): Path<(String, String)>,
    Json(input): Json<RouteFindingInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let route_exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM app_routes WHERE id = ? AND project_id = ?",
    )
    .bind(&route_id)
    .bind(&project_id)
    .fetch_one(state.db.pool())
    .await?;
    if route_exists == 0 {
        return Err(ApiError::NotFound("路由不存在".into()));
    }
    let vulnerability_id = clean(&input.vulnerability_id, 100);
    if vulnerability_id.is_empty() {
        return Err(ApiError::BadRequest("请选择要关联的发现（漏洞）".into()));
    }
    let vuln_exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM vulnerabilities WHERE id = ? AND project_id = ?",
    )
    .bind(&vulnerability_id)
    .bind(&project_id)
    .fetch_one(state.db.pool())
    .await?;
    if vuln_exists == 0 {
        return Err(ApiError::BadRequest("发现不存在或不属于本项目".into()));
    }
    let id = Uuid::new_v4().to_string();
    let result = sqlx::query(
        "INSERT INTO route_findings(id, route_id, project_id, vulnerability_id, note, \
         created_by, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&route_id)
    .bind(&project_id)
    .bind(&vulnerability_id)
    .bind(clean(&input.note, 1000))
    .bind(actor(&authenticated))
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await;
    match result {
        Ok(_) => {
            // 关联发现即该路由已测出问题，同步标记（保留原说明时补注）。
            sqlx::query(
                "UPDATE app_routes SET tested_status = 'finding', \
                 tested_note = CASE WHEN tested_note = '' THEN ? ELSE tested_note END, \
                 tested_by = ?, tested_at = ?, updated_at = ? WHERE id = ?",
            )
            .bind(clean(&input.note, 1000))
            .bind(actor(&authenticated))
            .bind(sqlite_time_now())
            .bind(sqlite_time_now())
            .bind(&route_id)
            .execute(state.db.pool())
            .await?;
            overview_with(&state, &project_id, json!({ "finding_id": id })).await
        }
        Err(error) if error.to_string().contains("UNIQUE") => {
            Err(ApiError::Conflict("该发现已关联到此路由".into()))
        }
        Err(error) => Err(error.into()),
    }
}

pub async fn delete_route_finding(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, finding_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    sqlx::query("DELETE FROM route_findings WHERE id = ? AND project_id = ?")
        .bind(&finding_id)
        .bind(&project_id)
        .execute(state.db.pool())
        .await?;
    overview_with(&state, &project_id, json!({})).await
}

/* ---------------- 流量标记头 ---------------- */

#[derive(Debug, Clone)]
pub struct MarkerConfig {
    pub header_name: String,
    pub marker_value: String,
}

/// 工具层注入用：项目标记启用时返回 (头名, 标记值)。
pub async fn active_marker(
    pool: &sqlx::SqlitePool,
    project_id: &str,
) -> Option<MarkerConfig> {
    if project_id.trim().is_empty() {
        return None;
    }
    let row = sqlx::query(
        "SELECT header_name, marker_value FROM engagement_markers \
         WHERE project_id = ? AND enabled = 1",
    )
    .bind(project_id)
    .fetch_optional(pool)
    .await
    .ok()??;
    let header_name: String = row.get("header_name");
    let marker_value: String = row.get("marker_value");
    if validate_marker_header(&header_name).is_err()
        || validate_marker_value(&marker_value).is_err()
    {
        return None;
    }
    Some(MarkerConfig {
        header_name,
        marker_value,
    })
}

#[derive(Debug, Deserialize, Default)]
pub struct MarkerInput {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    header_name: String,
    #[serde(default)]
    marker_value: String,
    #[serde(default)]
    regenerate: bool,
    #[serde(default)]
    note: String,
}

pub async fn put_marker(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(input): Json<MarkerInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let header_name = validate_marker_header(&input.header_name).map_err(ApiError::BadRequest)?;
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT marker_value FROM engagement_markers WHERE project_id = ?",
    )
    .bind(&project_id)
    .fetch_optional(state.db.pool())
    .await?;
    let marker_value = if input.regenerate {
        generate_marker_value(&project_id)
    } else if !input.marker_value.trim().is_empty() {
        validate_marker_value(&input.marker_value).map_err(ApiError::BadRequest)?
    } else if let Some(existing) = existing.filter(|v| !v.trim().is_empty()) {
        existing
    } else {
        generate_marker_value(&project_id)
    };
    sqlx::query(
        "INSERT INTO engagement_markers(project_id, enabled, header_name, marker_value, \
         note, updated_by, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(project_id) DO UPDATE SET enabled = excluded.enabled, \
         header_name = excluded.header_name, marker_value = excluded.marker_value, \
         note = excluded.note, updated_by = excluded.updated_by, \
         updated_at = excluded.updated_at",
    )
    .bind(&project_id)
    .bind(i64::from(input.enabled))
    .bind(&header_name)
    .bind(&marker_value)
    .bind(clean(&input.note, 500))
    .bind(actor(&authenticated))
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await?;
    overview_with(&state, &project_id, json!({})).await
}

/* ---------------- 花费预算与价格表 ---------------- */

#[derive(Debug, Deserialize, Default)]
pub struct BudgetInput {
    #[serde(default)]
    budget_cents: i64,
    #[serde(default)]
    currency: String,
    #[serde(default)]
    warn_percent: i64,
    #[serde(default)]
    enforcement: String,
}

pub async fn put_budget(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(input): Json<BudgetInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    crate::scope_guard::validate_budgets(0, input.budget_cents)
        .map_err(ApiError::BadRequest)?;
    let warn_percent = if input.warn_percent == 0 {
        80
    } else {
        input.warn_percent
    };
    if !(1..=100).contains(&warn_percent) {
        return Err(ApiError::BadRequest("提醒阈值需在 1–100% 之间".into()));
    }
    let enforcement = if input.enforcement.trim().is_empty() {
        "warn"
    } else {
        input.enforcement.trim()
    };
    if !["warn", "block"].contains(&enforcement) {
        return Err(ApiError::BadRequest(
            "超预算口径必须是 warn（提醒）或 block（阻断新启动）".into(),
        ));
    }
    let currency = {
        let value = clean(&input.currency, 10).to_ascii_uppercase();
        if value.is_empty() {
            "CNY".to_owned()
        } else {
            value
        }
    };
    sqlx::query(
        "INSERT INTO project_cost_budgets(project_id, budget_cents, currency, \
         warn_percent, enforcement, updated_by, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(project_id) DO UPDATE SET budget_cents = excluded.budget_cents, \
         currency = excluded.currency, warn_percent = excluded.warn_percent, \
         enforcement = excluded.enforcement, updated_by = excluded.updated_by, \
         updated_at = excluded.updated_at",
    )
    .bind(&project_id)
    .bind(input.budget_cents)
    .bind(&currency)
    .bind(warn_percent)
    .bind(enforcement)
    .bind(actor(&authenticated))
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await?;
    overview_with(&state, &project_id, json!({})).await
}

#[derive(Debug, Deserialize, Default)]
pub struct PriceInput {
    #[serde(default)]
    model: String,
    #[serde(default)]
    currency: String,
    #[serde(default)]
    input_cents_per_million: i64,
    #[serde(default)]
    output_cents_per_million: i64,
    #[serde(default)]
    note: String,
}

pub async fn put_model_price(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(input): Json<PriceInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let model = clean(&input.model, 200);
    if model.is_empty() {
        return Err(ApiError::BadRequest("模型名不能为空".into()));
    }
    if !(0..=100_000_000).contains(&input.input_cents_per_million)
        || !(0..=100_000_000).contains(&input.output_cents_per_million)
    {
        return Err(ApiError::BadRequest(
            "价格需在 0–100000000 分/百万 token 之间".into(),
        ));
    }
    if input.input_cents_per_million == 0 && input.output_cents_per_million == 0 {
        return Err(ApiError::BadRequest(
            "输入与输出价格不能同时为 0（免费模型请在备注说明并设最小价，或不登记保持未定价）"
                .into(),
        ));
    }
    let currency = {
        let value = clean(&input.currency, 10).to_ascii_uppercase();
        if value.is_empty() {
            "CNY".to_owned()
        } else {
            value
        }
    };
    sqlx::query(
        "INSERT INTO model_prices(model, currency, input_cents_per_million, \
         output_cents_per_million, note, updated_by, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(model) DO UPDATE SET currency = excluded.currency, \
         input_cents_per_million = excluded.input_cents_per_million, \
         output_cents_per_million = excluded.output_cents_per_million, \
         note = excluded.note, updated_by = excluded.updated_by, \
         updated_at = excluded.updated_at",
    )
    .bind(&model)
    .bind(&currency)
    .bind(input.input_cents_per_million)
    .bind(input.output_cents_per_million)
    .bind(clean(&input.note, 500))
    .bind(actor(&authenticated))
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await?;
    overview_with(&state, &project_id, json!({})).await
}

#[derive(Debug, Deserialize, Default)]
pub struct PriceDeleteInput {
    #[serde(default)]
    model: String,
}

pub async fn delete_model_price(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(input): Json<PriceDeleteInput>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let model = clean(&input.model, 200);
    if model.is_empty() {
        return Err(ApiError::BadRequest("模型名不能为空".into()));
    }
    sqlx::query("DELETE FROM model_prices WHERE model = ?")
        .bind(&model)
        .execute(state.db.pool())
        .await?;
    overview_with(&state, &project_id, json!({})).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_value_rejects_secrets_and_bad_chars() {
        assert!(validate_marker_value("csai-engagement-p1-ab12cd34").is_ok());
        assert!(validate_marker_value("my-secret-token-value").is_err());
        assert!(validate_marker_value("has space value").is_err());
        assert!(validate_marker_value("abc").is_err());
        assert!(validate_marker_header("Authorization").is_err());
        assert!(validate_marker_header("X-CyberStrike-Engagement").is_ok());
        let generated = generate_marker_value("proj-1234");
        assert!(validate_marker_value(&generated).is_ok());
        assert!(!generated.contains("secret"));
    }

    #[test]
    fn verdict_gate_requires_both_perspectives_actually_run() {
        let human = |p: &str| (p.to_owned(), "human".to_owned(), "manual".to_owned());
        assert!(verdict_gate(&[human("advocate"), human("skeptic")]).is_ok());
        assert!(verdict_gate(&[human("advocate")]).is_err());
        let pending = (
            "skeptic".to_owned(),
            "agent".to_owned(),
            "pending_run".to_owned(),
        );
        assert!(verdict_gate(&[human("advocate"), pending]).is_err());
        let ran = (
            "skeptic".to_owned(),
            "skill".to_owned(),
            "completed".to_owned(),
        );
        assert!(verdict_gate(&[human("advocate"), ran]).is_ok());
    }

    #[test]
    fn poc_and_cost_and_route_rules() {
        assert!(validate_poc_verdict("before_after", "fixed", "复现", "未复现", "差异明确").is_ok());
        assert!(validate_poc_verdict("with_without", "fixed", "a", "b", "c").is_err());
        assert!(validate_poc_verdict("before_after", "reproduced", "", "x", "y").is_err());
        assert!(validate_poc_verdict("before_after", "pending", "", "", "").is_ok());
        assert_eq!(estimate_cost_cents(1_000_000, 500_000, Some((200, 800))), Some(600.0));
        assert_eq!(estimate_cost_cents(100, 100, None), None);
        assert_eq!(budget_status(900.0, 1000, 80, false), "warn");
        assert_eq!(budget_status(1000.0, 1000, 80, false), "over");
        assert_eq!(budget_status(10.0, 0, 80, true), "unpriced");
        assert_eq!(normalize_route_path("/api/users/?page=1").unwrap(), "/api/users");
        assert!(normalize_route_path("api/users").is_err());
        assert_eq!(infer_route_kind("/api/users"), "api");
        assert_eq!(infer_route_kind("/login"), "page");
    }
}
