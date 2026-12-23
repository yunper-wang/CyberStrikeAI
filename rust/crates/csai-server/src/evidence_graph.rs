//! 证据图与独立复核（增强第二轮第二批）。
//!
//! 借鉴“事实带版本、能力显式登记、矛盾要校准、复核要负对照”的工作
//! 模式（自有实现，不复制任何外部项目代码/文案）：
//! - 事实版本：`project_fact_versions` 快照（写入钩子在 projects.rs），
//!   修订保留原因与影响范围，历史可查；存量事实首次快照如实标注基线。
//! - 能力登记：已验证身份/角色/接口/解密链登记为能力，必须带可核验
//!   的证据引用（事实/证据/执行/漏洞，逐个校验存在与项目归属）与版本；
//!   任务队列/深度测评/逻辑用例以能力引用显式声明前提（记录引用时版本）。
//! - 矛盾校准：同上下文（同分类同主题，或同关联漏洞）且极性相反、或
//!   已确认与已废弃并存的事实，自动生成校准待办（事实写入与手动扫描
//!   均触发，幂等）；启发式只生成待办，不自动改事实、不下结论。
//! - 独立复核：基线事实 + 负对照事实引用必填且互不相同；原始发现
//!   不能自证——引用事实不得关联该漏洞本身、不得就是漏洞 id；结论
//!   已验证/未复现/待补证映射到既有漏洞验证状态机
//!   （confirmed/excluded/manual_review），不绕过证据门槛。

use axum::Json;
use axum::extract::{Path, State};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::db::{DatabaseError, sqlite_time_now};
use crate::server::{ApiError, AppState, Authenticated, ensure_permission as require};

pub const CAPABILITY_KINDS: &[&str] = &["identity", "role", "endpoint", "decryption_chain"];
pub const CAPABILITY_STATUSES: &[&str] = &["verified", "stale", "revoked"];
pub const REFERENCE_KINDS: &[&str] = &["task_queue", "deep_assessment", "logic_case"];
pub const REVIEW_VERDICTS: &[&str] = &["verified", "not_reproduced", "needs_evidence"];

/// 复核结论 → 既有漏洞验证状态。
pub fn verdict_to_verification(verdict: &str) -> Option<&'static str> {
    match verdict {
        "verified" => Some("confirmed"),
        "not_reproduced" => Some("excluded"),
        "needs_evidence" => Some("manual_review"),
        _ => None,
    }
}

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

/* ---------------- 矛盾断言检测（纯函数，可单测） ---------------- */

const NEGATIVE_MARKERS: &[&str] = &[
    "不可访问", "无法访问", "无权限", "不存在", "已修复", "失效", "拒绝访问",
    "denied", "forbidden", "not_found", "not-found", "missing", "invalid",
    "blocked", "unavailable", "403",
];
const POSITIVE_MARKERS: &[&str] = &[
    "可访问", "有权限", "可利用", "成功访问", "存在", "有效",
    "allowed", "success", "exists", "valid", "available", "200",
];
/// 主题归一时剔除的极性词（中英），使「auth/admin-denied」与
/// 「auth/admin-allowed」归到同一上下文。
const POLARITY_WORDS: &[&str] = &[
    "denied", "allowed", "forbidden", "exists", "missing", "valid", "invalid",
    "success", "failed", "blocked", "available", "unavailable", "ok", "no",
    "不可访问", "可访问", "无权限", "有权限", "不存在", "存在", "失效", "有效",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Polarity {
    Positive,
    Negative,
    Unknown,
}

pub fn fact_polarity(fact_key: &str, summary: &str) -> Polarity {
    let mut text = format!("{} {}", fact_key, summary).to_ascii_lowercase();
    let negative = NEGATIVE_MARKERS.iter().any(|m| text.contains(m));
    // 先剔除否定短语，避免「不存在」被「存在」误判为正极性。
    for marker in NEGATIVE_MARKERS {
        text = text.replace(marker, " ");
    }
    let positive = POSITIVE_MARKERS.iter().any(|m| text.contains(m));
    match (positive, negative) {
        (true, false) => Polarity::Positive,
        (false, true) => Polarity::Negative,
        _ => Polarity::Unknown,
    }
}

/// 上下文键：分类 + 归一主题（fact_key 分段剔除极性词后拼接）。
pub fn fact_context_key(category: &str, fact_key: &str) -> String {
    let subject = fact_key
        .to_ascii_lowercase()
        .split(['/', ':', '-', '_', '.'])
        .filter(|seg| !seg.is_empty() && !POLARITY_WORDS.contains(seg))
        .collect::<Vec<_>>()
        .join("/");
    format!("{}:{}", category.trim().to_ascii_lowercase(), subject)
}

#[derive(Debug, Clone)]
pub struct FactLite {
    pub id: String,
    pub fact_key: String,
    pub category: String,
    pub summary: String,
    pub confidence: String,
    pub related_vulnerability_id: String,
}

/// 两条事实是否构成需校准的矛盾；返回 (上下文键, 原因)。
pub fn contradiction(a: &FactLite, b: &FactLite) -> Option<(String, String)> {
    if a.id == b.id {
        return None;
    }
    let same_vuln = !a.related_vulnerability_id.is_empty()
        && a.related_vulnerability_id == b.related_vulnerability_id;
    let context_a = fact_context_key(&a.category, &a.fact_key);
    let context_b = fact_context_key(&b.category, &b.fact_key);
    let same_context = context_a == context_b && !context_a.ends_with(':');
    if !same_vuln && !same_context {
        return None;
    }
    let context = if same_context {
        context_a
    } else {
        format!("vulnerability:{}", a.related_vulnerability_id)
    };
    let confidence_conflict = (a.confidence == "confirmed" && b.confidence == "deprecated")
        || (a.confidence == "deprecated" && b.confidence == "confirmed");
    if confidence_conflict {
        return Some((
            context,
            format!(
                "同上下文事实置信度冲突：「{}」为 {}，「{}」为 {}，需校准哪条仍成立",
                a.fact_key, a.confidence, b.fact_key, b.confidence
            ),
        ));
    }
    let pa = fact_polarity(&a.fact_key, &a.summary);
    let pb = fact_polarity(&b.fact_key, &b.summary);
    if matches!(
        (&pa, &pb),
        (Polarity::Positive, Polarity::Negative) | (Polarity::Negative, Polarity::Positive)
    ) {
        return Some((
            context,
            format!(
                "同上下文断言极性相反：「{}」与「{}」一正一反，需以基线/负对照复核校准",
                a.fact_key, b.fact_key
            ),
        ));
    }
    None
}

/// 扫描项目事实并自动生成校准待办（幂等，UNIQUE 去重）。
/// 事实写入钩子与手动扫描共用；只生成待办，不改事实。
pub async fn scan_contradictions(
    pool: &sqlx::SqlitePool,
    project_id: &str,
    created_by: &str,
) -> Result<usize, DatabaseError> {
    let rows = sqlx::query(
        "SELECT id, fact_key, category, summary, confidence, \
         COALESCE(related_vulnerability_id, '') AS related_vulnerability_id \
         FROM project_facts WHERE project_id = ? ORDER BY fact_key LIMIT 500",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;
    let facts: Vec<FactLite> = rows
        .iter()
        .map(|r| FactLite {
            id: r.get("id"),
            fact_key: r.get("fact_key"),
            category: r.get("category"),
            summary: r.get("summary"),
            confidence: r.get("confidence"),
            related_vulnerability_id: r.get("related_vulnerability_id"),
        })
        .collect();
    let now = sqlite_time_now();
    let mut created = 0usize;
    for i in 0..facts.len() {
        for j in (i + 1)..facts.len() {
            let Some((context, reason)) = contradiction(&facts[i], &facts[j]) else {
                continue;
            };
            let (a, b) = if facts[i].id < facts[j].id {
                (&facts[i], &facts[j])
            } else {
                (&facts[j], &facts[i])
            };
            let result = sqlx::query(
                "INSERT OR IGNORE INTO fact_calibration_tasks \
                 (id, project_id, fact_a_id, fact_b_id, context_key, reason, status, \
                  origin, created_by, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, 'open', 'auto', ?, ?, ?)",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(project_id)
            .bind(&a.id)
            .bind(&b.id)
            .bind(&context)
            .bind(&reason)
            .bind(created_by)
            .bind(&now)
            .bind(&now)
            .execute(pool)
            .await?;
            created += result.rows_affected() as usize;
        }
    }
    Ok(created)
}

/* ---------------- 总览 ---------------- */

fn capability_json(r: &sqlx::sqlite::SqliteRow, references: &[Value]) -> Value {
    let refs: Value = serde_json::from_str(&r.get::<String, _>("evidence_refs_json"))
        .unwrap_or_else(|_| json!([]));
    json!({
        "id": r.get::<String,_>("id"), "project_id": r.get::<String,_>("project_id"),
        "kind": r.get::<String,_>("kind"), "name": r.get::<String,_>("name"),
        "description": r.get::<String,_>("description"),
        "status": r.get::<String,_>("status"), "version": r.get::<i64,_>("version"),
        "fact_id": r.get::<String,_>("fact_id"), "fact_key": r.get::<String,_>("fact_key"),
        "precondition": r.get::<String,_>("precondition"),
        "evidence_refs": refs,
        "references": references,
        "created_by": r.get::<String,_>("created_by"),
        "created_at": r.get::<String,_>("created_at"),
        "updated_at": r.get::<String,_>("updated_at"),
    })
}

async fn overview_payload(state: &AppState, project_id: &str) -> Result<Value, ApiError> {
    let pool = state.db.pool();
    // 存量事实基线快照：首次打开证据图时为无版本事实补 v1（如实标注）。
    let facts = state
        .db
        .list_project_facts(project_id, "", "", "", false, 200, 0)
        .await?;
    for fact in &facts {
        state
            .db
            .snapshot_project_fact_version(fact, "", "", "")
            .await?;
    }
    let version_rows = sqlx::query(
        "SELECT fact_id, COUNT(*) AS n, MAX(version) AS latest \
         FROM project_fact_versions WHERE project_id = ? GROUP BY fact_id",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;
    let fact_values: Vec<Value> = facts
        .iter()
        .map(|f| {
            let row = version_rows
                .iter()
                .find(|r| r.get::<String, _>("fact_id") == f.id);
            json!({
                "id": f.id, "fact_key": f.fact_key, "category": f.category,
                "summary": f.summary, "body": f.body, "confidence": f.confidence,
                "related_vulnerability_id": f.related_vulnerability_id,
                "source_conversation_id": f.source_conversation_id,
                "execution_ids": f.execution_ids, "asset_ids": f.asset_ids,
                "version_count": row.map(|r| r.get::<i64,_>("n")).unwrap_or(0),
                "latest_version": row.map(|r| r.get::<i64,_>("latest")).unwrap_or(0),
                "updated_at": f.updated_at,
            })
        })
        .collect();

    let ref_rows = sqlx::query(
        "SELECT * FROM capability_references WHERE project_id = ? ORDER BY created_at, id",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;
    let reference_values: Vec<Value> = ref_rows
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<String,_>("id"),
                "capability_id": r.get::<String,_>("capability_id"),
                "ref_kind": r.get::<String,_>("ref_kind"),
                "ref_id": r.get::<String,_>("ref_id"),
                "ref_label": r.get::<String,_>("ref_label"),
                "capability_version": r.get::<i64,_>("capability_version"),
                "note": r.get::<String,_>("note"),
                "created_by": r.get::<String,_>("created_by"),
                "created_at": r.get::<String,_>("created_at"),
            })
        })
        .collect();
    let cap_rows = sqlx::query(
        "SELECT * FROM project_capabilities WHERE project_id = ? ORDER BY kind, name",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;
    let capabilities: Vec<Value> = cap_rows
        .iter()
        .map(|r| {
            let id = r.get::<String, _>("id");
            let refs: Vec<Value> = reference_values
                .iter()
                .filter(|v| v["capability_id"] == id.as_str())
                .cloned()
                .collect();
            capability_json(r, &refs)
        })
        .collect();

    let calibration_rows = sqlx::query(
        r#"SELECT t.*, fa.fact_key AS fact_a_key, fa.summary AS fact_a_summary,
                  fb.fact_key AS fact_b_key, fb.summary AS fact_b_summary
           FROM fact_calibration_tasks t
           LEFT JOIN project_facts fa ON fa.id = t.fact_a_id
           LEFT JOIN project_facts fb ON fb.id = t.fact_b_id
           WHERE t.project_id = ? ORDER BY t.status = 'open' DESC, t.created_at DESC
           LIMIT 200"#,
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;
    let calibrations: Vec<Value> = calibration_rows
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<String,_>("id"),
                "fact_a_id": r.get::<String,_>("fact_a_id"),
                "fact_b_id": r.get::<String,_>("fact_b_id"),
                "fact_a_key": r.get::<Option<String>,_>("fact_a_key").unwrap_or_default(),
                "fact_b_key": r.get::<Option<String>,_>("fact_b_key").unwrap_or_default(),
                "fact_a_summary": r.get::<Option<String>,_>("fact_a_summary").unwrap_or_default(),
                "fact_b_summary": r.get::<Option<String>,_>("fact_b_summary").unwrap_or_default(),
                "context_key": r.get::<String,_>("context_key"),
                "reason": r.get::<String,_>("reason"),
                "status": r.get::<String,_>("status"),
                "resolution": r.get::<String,_>("resolution"),
                "origin": r.get::<String,_>("origin"),
                "created_by": r.get::<String,_>("created_by"),
                "resolved_by": r.get::<String,_>("resolved_by"),
                "created_at": r.get::<String,_>("created_at"),
                "updated_at": r.get::<String,_>("updated_at"),
            })
        })
        .collect();

    let review_rows = sqlx::query(
        r#"SELECT r.*, v.title AS vuln_title,
                  fb.fact_key AS baseline_key, fn.fact_key AS negative_key
           FROM independent_reviews r
           LEFT JOIN vulnerabilities v ON v.id = r.vulnerability_id
           LEFT JOIN project_facts fb ON fb.id = r.baseline_fact_id
           LEFT JOIN project_facts fn ON fn.id = r.negative_control_fact_id
           WHERE r.project_id = ? ORDER BY r.created_at DESC LIMIT 100"#,
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;
    let reviews: Vec<Value> = review_rows
        .iter()
        .map(review_json)
        .collect();

    let vuln_rows = sqlx::query(
        "SELECT id, title, severity, COALESCE(verification_status,'pending') AS vs, \
         COALESCE(evidence_level,'L1') AS el FROM vulnerabilities \
         WHERE project_id = ? ORDER BY updated_at DESC LIMIT 200",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;
    let vulnerabilities: Vec<Value> = vuln_rows
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<String,_>("id"), "title": r.get::<String,_>("title"),
                "severity": r.get::<String,_>("severity"),
                "verification_status": r.get::<String,_>("vs"),
                "evidence_level": r.get::<String,_>("el"),
            })
        })
        .collect();

    let queue_rows = sqlx::query(
        "SELECT id, COALESCE(title,'') AS title, status FROM batch_task_queues \
         WHERE project_id = ? ORDER BY created_at DESC LIMIT 100",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;
    let assessment_rows = sqlx::query(
        "SELECT id, name, status FROM deep_assessments \
         WHERE project_id = ? ORDER BY updated_at DESC LIMIT 100",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;
    let case_rows = sqlx::query(
        "SELECT id, title, status, conclusion FROM logic_test_cases \
         WHERE project_id = ? ORDER BY created_at DESC LIMIT 100",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;

    let version_total: i64 = version_rows.iter().map(|r| r.get::<i64, _>("n")).sum();
    let open_calibrations = calibrations
        .iter()
        .filter(|c| c["status"] == "open")
        .count();
    Ok(json!({
        "project_id": project_id,
        "facts": fact_values,
        "capabilities": capabilities,
        "capability_references": reference_values,
        "calibrations": calibrations,
        "reviews": reviews,
        "vulnerabilities": vulnerabilities,
        "available_refs": {
            "task_queues": queue_rows.iter().map(|r| json!({
                "id": r.get::<String,_>("id"), "label": r.get::<String,_>("title"),
                "status": r.get::<String,_>("status"),
            })).collect::<Vec<_>>(),
            "deep_assessments": assessment_rows.iter().map(|r| json!({
                "id": r.get::<String,_>("id"), "label": r.get::<String,_>("name"),
                "status": r.get::<String,_>("status"),
            })).collect::<Vec<_>>(),
            "logic_cases": case_rows.iter().map(|r| json!({
                "id": r.get::<String,_>("id"), "label": r.get::<String,_>("title"),
                "status": r.get::<String,_>("status"),
                "conclusion": r.get::<String,_>("conclusion"),
            })).collect::<Vec<_>>(),
        },
        "counts": {
            "fact_count": facts.len(),
            "version_count": version_total,
            "capability_count": capabilities.len(),
            "verified_capability_count": capabilities.iter()
                .filter(|c| c["status"] == "verified").count(),
            "reference_count": reference_values.len(),
            "open_calibrations": open_calibrations,
            "calibration_count": calibrations.len(),
            "review_count": reviews.len(),
        },
        "note": "能力登记必须带可核验证据引用；矛盾检测为启发式，只生成校准待办不自动改事实；独立复核强制基线+负对照，原始发现不能自证。",
    }))
}

fn review_json(r: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": r.get::<String,_>("id"),
        "project_id": r.get::<String,_>("project_id"),
        "vulnerability_id": r.get::<String,_>("vulnerability_id"),
        "vulnerability_title": r.try_get::<Option<String>,_>("vuln_title")
            .ok().flatten().unwrap_or_default(),
        "verdict": r.get::<String,_>("verdict"),
        "baseline_fact_id": r.get::<String,_>("baseline_fact_id"),
        "negative_control_fact_id": r.get::<String,_>("negative_control_fact_id"),
        "baseline_fact_key": r.try_get::<Option<String>,_>("baseline_key")
            .ok().flatten().unwrap_or_default(),
        "negative_control_fact_key": r.try_get::<Option<String>,_>("negative_key")
            .ok().flatten().unwrap_or_default(),
        "method": r.get::<String,_>("method"),
        "note": r.get::<String,_>("note"),
        "reviewer": r.get::<String,_>("reviewer"),
        "verification_status_after": r.get::<String,_>("verification_status_after"),
        "evidence_level_after": r.get::<String,_>("evidence_level_after"),
        "created_at": r.get::<String,_>("created_at"),
    })
}

pub async fn get_overview(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, false).await?;
    Ok(Json(overview_payload(&state, &project_id).await?))
}

/* ---------------- 事实版本与修订 ---------------- */

pub async fn list_fact_versions(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, fact_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, false).await?;
    let fact = state
        .db
        .get_project_fact_by_id(&fact_id)
        .await?
        .filter(|f| f.project_id == project_id)
        .ok_or_else(|| ApiError::NotFound("事实不存在".into()))?;
    state
        .db
        .snapshot_project_fact_version(&fact, "", "", "")
        .await?;
    let rows = sqlx::query(
        "SELECT * FROM project_fact_versions WHERE fact_id = ? ORDER BY version DESC",
    )
    .bind(&fact_id)
    .fetch_all(state.db.pool())
    .await?;
    let versions: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<String,_>("id"), "version": r.get::<i64,_>("version"),
                "fact_key": r.get::<String,_>("fact_key"),
                "category": r.get::<String,_>("category"),
                "summary": r.get::<String,_>("summary"),
                "body": r.get::<String,_>("body"),
                "confidence": r.get::<String,_>("confidence"),
                "change_reason": r.get::<String,_>("change_reason"),
                "impact_scope": r.get::<String,_>("impact_scope"),
                "changed_by": r.get::<String,_>("changed_by"),
                "created_at": r.get::<String,_>("created_at"),
            })
        })
        .collect();
    Ok(Json(json!({
        "fact_id": fact.id, "fact_key": fact.fact_key, "versions": versions,
    })))
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct ReviseFactRequest {
    pub category: String,
    pub summary: String,
    pub body: String,
    pub confidence: String,
    pub change_reason: String,
    pub impact_scope: String,
}

pub async fn revise_fact(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, fact_id)): Path<(String, String)>,
    Json(payload): Json<ReviseFactRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let existing = state
        .db
        .get_project_fact_by_id(&fact_id)
        .await?
        .filter(|f| f.project_id == project_id)
        .ok_or_else(|| ApiError::NotFound("事实不存在".into()))?;
    if payload.change_reason.trim().is_empty() {
        return Err(ApiError::BadRequest("修订事实必须填写修订原因".into()));
    }
    if payload.impact_scope.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "修订事实必须填写影响范围（受影响的能力/用例/结论）".into(),
        ));
    }
    if payload.summary.trim().is_empty() {
        return Err(ApiError::BadRequest("事实摘要不能为空".into()));
    }
    let confidence = clean(&payload.confidence, 32);
    if !confidence.is_empty()
        && !matches!(confidence.as_str(), "tentative" | "confirmed" | "deprecated")
    {
        return Err(ApiError::BadRequest(
            "confidence 须为 tentative/confirmed/deprecated".into(),
        ));
    }
    // 先补基线快照，再修订并以原因/影响范围落新版本。
    state
        .db
        .snapshot_project_fact_version(&existing, "", "", "")
        .await?;
    let updated = state
        .db
        .update_project_fact(
            &fact_id,
            crate::projects::ProjectFactUpdate {
                fact_key: None,
                category: Some(clean(&payload.category, 64))
                    .filter(|v| !v.is_empty()),
                summary: Some(clean(&payload.summary, 2000)),
                body: Some(payload.body.chars().take(100_000).collect()),
                clear_body: false,
                confidence: Some(confidence).filter(|v| !v.is_empty()),
                pinned: None,
                related_vulnerability_id: None,
                confirmation_note: Some(clean(&payload.change_reason, 2000)),
                asset_ids: None,
                execution_ids: None,
            },
        )
        .await?
        .ok_or_else(|| ApiError::NotFound("事实不存在".into()))?;
    // update 钩子已按内容落版本；把原因/影响范围/修订人写到最新版本上。
    sqlx::query(
        "UPDATE project_fact_versions SET change_reason = ?, impact_scope = ?, \
         changed_by = ? WHERE fact_id = ? AND version = \
         (SELECT MAX(version) FROM project_fact_versions WHERE fact_id = ?)",
    )
    .bind(clean(&payload.change_reason, 2000))
    .bind(clean(&payload.impact_scope, 2000))
    .bind(actor(&authenticated))
    .bind(&fact_id)
    .bind(&fact_id)
    .execute(state.db.pool())
    .await?;
    let created = scan_contradictions(
        state.db.pool(),
        &project_id,
        &actor(&authenticated),
    )
    .await?;
    let mut overview = overview_payload(&state, &project_id).await?;
    overview["revised_fact_id"] = json!(updated.id);
    overview["new_calibrations"] = json!(created);
    Ok(Json(overview))
}

/* ---------------- 能力登记与引用 ---------------- */

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(default)]
pub struct EvidenceRef {
    pub kind: String,
    pub id: String,
    pub label: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct CapabilityRequest {
    pub kind: String,
    pub name: String,
    pub description: String,
    pub status: String,
    pub fact_id: String,
    pub precondition: String,
    pub evidence_refs: Vec<EvidenceRef>,
    pub change_reason: String,
}

/// 逐个校验能力证据引用存在且归属本项目；返回归一后的引用 JSON。
async fn validate_evidence_refs(
    state: &AppState,
    project_id: &str,
    refs: &[EvidenceRef],
) -> Result<Value, ApiError> {
    if refs.is_empty() {
        return Err(ApiError::BadRequest(
            "登记能力必须带至少一条证据引用（事实/证据/工具执行/漏洞）".into(),
        ));
    }
    if refs.len() > 20 {
        return Err(ApiError::BadRequest("证据引用最多 20 条".into()));
    }
    let pool = state.db.pool();
    let mut normalized = Vec::new();
    for r in refs {
        let kind = clean(&r.kind, 32);
        let id = clean(&r.id, 200);
        if id.is_empty() {
            return Err(ApiError::BadRequest("证据引用 id 不能为空".into()));
        }
        let found_label: Option<String> = match kind.as_str() {
            "fact" => sqlx::query_scalar(
                "SELECT fact_key FROM project_facts WHERE id = ? AND project_id = ?",
            )
            .bind(&id)
            .bind(project_id)
            .fetch_optional(pool)
            .await?,
            "evidence" => sqlx::query_scalar(
                "SELECT COALESCE(NULLIF(url,''), kind) FROM operation_evidence \
                 WHERE id = ? AND (project_id = ? OR COALESCE(project_id,'') = '')",
            )
            .bind(&id)
            .bind(project_id)
            .fetch_optional(pool)
            .await?,
            "execution" => sqlx::query_scalar(
                "SELECT t.tool_name FROM tool_executions t \
                 LEFT JOIN conversations c ON c.id = t.conversation_id \
                 WHERE t.id = ? AND (c.project_id = ? OR c.id IS NULL)",
            )
            .bind(&id)
            .bind(project_id)
            .fetch_optional(pool)
            .await?,
            "vulnerability" => sqlx::query_scalar(
                "SELECT title FROM vulnerabilities WHERE id = ? AND project_id = ?",
            )
            .bind(&id)
            .bind(project_id)
            .fetch_optional(pool)
            .await?,
            _ => {
                return Err(ApiError::BadRequest(
                    "证据引用 kind 须为 fact/evidence/execution/vulnerability".into(),
                ));
            }
        };
        let Some(found_label) = found_label else {
            return Err(ApiError::BadRequest(format!(
                "证据引用不存在或不属于本项目：{kind}:{id}"
            )));
        };
        normalized.push(json!({
            "kind": kind, "id": id,
            "label": if r.label.trim().is_empty() { found_label } else { clean(&r.label, 300) },
        }));
    }
    Ok(json!(normalized))
}

async fn validate_capability_payload(
    state: &AppState,
    project_id: &str,
    payload: &CapabilityRequest,
) -> Result<(String, String, String, String, Value), ApiError> {
    let kind = clean(&payload.kind, 32);
    if !CAPABILITY_KINDS.contains(&kind.as_str()) {
        return Err(ApiError::BadRequest(
            "能力 kind 须为 identity/role/endpoint/decryption_chain（身份/角色/接口/解密链）"
                .into(),
        ));
    }
    let name = clean(&payload.name, 300);
    if name.is_empty() {
        return Err(ApiError::BadRequest("能力名称不能为空".into()));
    }
    let status = if payload.status.trim().is_empty() {
        "verified".to_owned()
    } else {
        clean(&payload.status, 32)
    };
    if !CAPABILITY_STATUSES.contains(&status.as_str()) {
        return Err(ApiError::BadRequest(
            "能力 status 须为 verified/stale/revoked".into(),
        ));
    }
    let fact_id = clean(&payload.fact_id, 200);
    let mut fact_key = String::new();
    if !fact_id.is_empty() {
        let fact = state
            .db
            .get_project_fact_by_id(&fact_id)
            .await?
            .filter(|f| f.project_id == project_id)
            .ok_or_else(|| {
                ApiError::BadRequest("关联事实不存在或不属于本项目".into())
            })?;
        if status == "verified" && fact.confidence != "confirmed" {
            return Err(ApiError::BadRequest(
                "已验证能力关联的事实须为已确认（confirmed）；先校准确认事实或把能力标为 stale"
                    .into(),
            ));
        }
        fact_key = fact.fact_key;
    }
    let refs = validate_evidence_refs(state, project_id, &payload.evidence_refs).await?;
    Ok((kind, name, status, fact_key, refs))
}

async fn snapshot_capability_version(
    state: &AppState,
    capability_id: &str,
    change_reason: &str,
    changed_by: &str,
) -> Result<(), ApiError> {
    let row = sqlx::query("SELECT * FROM project_capabilities WHERE id = ?")
        .bind(capability_id)
        .fetch_one(state.db.pool())
        .await?;
    sqlx::query(
        "INSERT OR REPLACE INTO project_capability_versions \
         (id, capability_id, project_id, version, kind, name, description, status, \
          fact_id, fact_key, precondition, evidence_refs_json, change_reason, \
          changed_by, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(capability_id)
    .bind(row.get::<String, _>("project_id"))
    .bind(row.get::<i64, _>("version"))
    .bind(row.get::<String, _>("kind"))
    .bind(row.get::<String, _>("name"))
    .bind(row.get::<String, _>("description"))
    .bind(row.get::<String, _>("status"))
    .bind(row.get::<String, _>("fact_id"))
    .bind(row.get::<String, _>("fact_key"))
    .bind(row.get::<String, _>("precondition"))
    .bind(row.get::<String, _>("evidence_refs_json"))
    .bind(clean(change_reason, 2000))
    .bind(changed_by)
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await?;
    Ok(())
}

pub async fn create_capability(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(payload): Json<CapabilityRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let (kind, name, status, fact_key, refs) =
        validate_capability_payload(&state, &project_id, &payload).await?;
    let duplicate: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM project_capabilities \
         WHERE project_id = ? AND kind = ? AND name = ?",
    )
    .bind(&project_id)
    .bind(&kind)
    .bind(&name)
    .fetch_one(state.db.pool())
    .await?;
    if duplicate > 0 {
        return Err(ApiError::Conflict(
            "同项目同类型同名能力已登记，请编辑既有能力（版本递增）".into(),
        ));
    }
    let id = Uuid::new_v4().to_string();
    let now = sqlite_time_now();
    sqlx::query(
        "INSERT INTO project_capabilities \
         (id, project_id, kind, name, description, status, version, fact_id, fact_key, \
          precondition, evidence_refs_json, created_by, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&project_id)
    .bind(&kind)
    .bind(&name)
    .bind(clean(&payload.description, 4000))
    .bind(&status)
    .bind(clean(&payload.fact_id, 200))
    .bind(&fact_key)
    .bind(clean(&payload.precondition, 2000))
    .bind(refs.to_string())
    .bind(actor(&authenticated))
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await?;
    let reason = if payload.change_reason.trim().is_empty() {
        "首次登记"
    } else {
        payload.change_reason.trim()
    };
    snapshot_capability_version(&state, &id, reason, &actor(&authenticated)).await?;
    let mut overview = overview_payload(&state, &project_id).await?;
    overview["capability_id"] = json!(id);
    Ok(Json(overview))
}

pub async fn update_capability(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, capability_id)): Path<(String, String)>,
    Json(payload): Json<CapabilityRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM project_capabilities WHERE id = ? AND project_id = ?",
    )
    .bind(&capability_id)
    .bind(&project_id)
    .fetch_one(state.db.pool())
    .await?;
    if exists == 0 {
        return Err(ApiError::NotFound("能力不存在".into()));
    }
    if payload.change_reason.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "修订能力必须填写变更原因（版本历史保留）".into(),
        ));
    }
    let (kind, name, status, fact_key, refs) =
        validate_capability_payload(&state, &project_id, &payload).await?;
    let duplicate: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM project_capabilities \
         WHERE project_id = ? AND kind = ? AND name = ? AND id != ?",
    )
    .bind(&project_id)
    .bind(&kind)
    .bind(&name)
    .bind(&capability_id)
    .fetch_one(state.db.pool())
    .await?;
    if duplicate > 0 {
        return Err(ApiError::Conflict("同项目同类型同名能力已存在".into()));
    }
    sqlx::query(
        "UPDATE project_capabilities SET kind = ?, name = ?, description = ?, \
         status = ?, version = version + 1, fact_id = ?, fact_key = ?, \
         precondition = ?, evidence_refs_json = ?, updated_at = ? WHERE id = ?",
    )
    .bind(&kind)
    .bind(&name)
    .bind(clean(&payload.description, 4000))
    .bind(&status)
    .bind(clean(&payload.fact_id, 200))
    .bind(&fact_key)
    .bind(clean(&payload.precondition, 2000))
    .bind(refs.to_string())
    .bind(sqlite_time_now())
    .bind(&capability_id)
    .execute(state.db.pool())
    .await?;
    snapshot_capability_version(
        &state,
        &capability_id,
        payload.change_reason.trim(),
        &actor(&authenticated),
    )
    .await?;
    Ok(Json(overview_payload(&state, &project_id).await?))
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct ReferenceRequest {
    pub ref_kind: String,
    pub ref_id: String,
    pub note: String,
}

pub async fn create_capability_reference(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, capability_id)): Path<(String, String)>,
    Json(payload): Json<ReferenceRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let capability = sqlx::query(
        "SELECT version, status FROM project_capabilities \
         WHERE id = ? AND project_id = ?",
    )
    .bind(&capability_id)
    .bind(&project_id)
    .fetch_optional(state.db.pool())
    .await?
    .ok_or_else(|| ApiError::NotFound("能力不存在".into()))?;
    if capability.get::<String, _>("status") == "revoked" {
        return Err(ApiError::BadRequest(
            "已撤销能力不能再作为任务/测评前提引用".into(),
        ));
    }
    let ref_kind = clean(&payload.ref_kind, 32);
    let ref_id = clean(&payload.ref_id, 200);
    if !REFERENCE_KINDS.contains(&ref_kind.as_str()) || ref_id.is_empty() {
        return Err(ApiError::BadRequest(
            "引用 ref_kind 须为 task_queue/deep_assessment/logic_case 且 ref_id 必填"
                .into(),
        ));
    }
    let pool = state.db.pool();
    let label: Option<String> = match ref_kind.as_str() {
        "task_queue" => sqlx::query_scalar(
            "SELECT COALESCE(title,'') FROM batch_task_queues \
             WHERE id = ? AND project_id = ?",
        )
        .bind(&ref_id)
        .bind(&project_id)
        .fetch_optional(pool)
        .await?,
        "deep_assessment" => sqlx::query_scalar(
            "SELECT name FROM deep_assessments WHERE id = ? AND project_id = ?",
        )
        .bind(&ref_id)
        .bind(&project_id)
        .fetch_optional(pool)
        .await?,
        _ => sqlx::query_scalar(
            "SELECT title FROM logic_test_cases WHERE id = ? AND project_id = ?",
        )
        .bind(&ref_id)
        .bind(&project_id)
        .fetch_optional(pool)
        .await?,
    };
    let Some(label) = label else {
        return Err(ApiError::BadRequest(
            "引用目标不存在或不属于本项目（任务/深度测评/用例须先在本项目创建）".into(),
        ));
    };
    let id = Uuid::new_v4().to_string();
    let result = sqlx::query(
        "INSERT OR IGNORE INTO capability_references \
         (id, capability_id, project_id, ref_kind, ref_id, ref_label, \
          capability_version, note, created_by, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&capability_id)
    .bind(&project_id)
    .bind(&ref_kind)
    .bind(&ref_id)
    .bind(clean(&label, 300))
    .bind(capability.get::<i64, _>("version"))
    .bind(clean(&payload.note, 2000))
    .bind(actor(&authenticated))
    .bind(sqlite_time_now())
    .execute(pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::Conflict("该能力已被同一目标引用".into()));
    }
    let mut overview = overview_payload(&state, &project_id).await?;
    overview["reference_id"] = json!(id);
    Ok(Json(overview))
}

pub async fn delete_capability_reference(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, reference_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let result = sqlx::query(
        "DELETE FROM capability_references WHERE id = ? AND project_id = ?",
    )
    .bind(&reference_id)
    .bind(&project_id)
    .execute(state.db.pool())
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("能力引用不存在".into()));
    }
    Ok(Json(overview_payload(&state, &project_id).await?))
}

/* ---------------- 矛盾校准待办 ---------------- */

pub async fn scan_calibrations(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let created = scan_contradictions(
        state.db.pool(),
        &project_id,
        &actor(&authenticated),
    )
    .await?;
    let mut overview = overview_payload(&state, &project_id).await?;
    overview["new_calibrations"] = json!(created);
    Ok(Json(overview))
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct CalibrationRequest {
    pub fact_a_id: String,
    pub fact_b_id: String,
    pub context_key: String,
    pub reason: String,
}

pub async fn create_calibration(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(payload): Json<CalibrationRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let a_id = clean(&payload.fact_a_id, 200);
    let b_id = clean(&payload.fact_b_id, 200);
    if a_id.is_empty() || b_id.is_empty() || a_id == b_id {
        return Err(ApiError::BadRequest(
            "校准待办须选两条不同事实".into(),
        ));
    }
    if payload.reason.trim().is_empty() {
        return Err(ApiError::BadRequest("校准待办须填写矛盾说明".into()));
    }
    for id in [&a_id, &b_id] {
        let fact = state.db.get_project_fact_by_id(id).await?;
        if fact.filter(|f| f.project_id == project_id).is_none() {
            return Err(ApiError::BadRequest(
                "校准事实不存在或不属于本项目".into(),
            ));
        }
    }
    let (first, second) = if a_id < b_id {
        (a_id, b_id)
    } else {
        (b_id, a_id)
    };
    let context = if payload.context_key.trim().is_empty() {
        "manual".to_owned()
    } else {
        clean(&payload.context_key, 300)
    };
    let now = sqlite_time_now();
    let result = sqlx::query(
        "INSERT OR IGNORE INTO fact_calibration_tasks \
         (id, project_id, fact_a_id, fact_b_id, context_key, reason, status, \
          origin, created_by, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, 'open', 'manual', ?, ?, ?)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(&project_id)
    .bind(&first)
    .bind(&second)
    .bind(&context)
    .bind(clean(&payload.reason, 2000))
    .bind(actor(&authenticated))
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::Conflict("同上下文校准待办已存在".into()));
    }
    Ok(Json(overview_payload(&state, &project_id).await?))
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct CalibrationUpdateRequest {
    pub status: String,
    pub resolution: String,
}

pub async fn update_calibration(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, calibration_id)): Path<(String, String)>,
    Json(payload): Json<CalibrationUpdateRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let status = clean(&payload.status, 32);
    if !matches!(status.as_str(), "open" | "resolved" | "dismissed") {
        return Err(ApiError::BadRequest(
            "校准状态须为 open/resolved/dismissed".into(),
        ));
    }
    if status != "open" && payload.resolution.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "关闭校准待办必须填写校准结论（哪条成立、依据什么）".into(),
        ));
    }
    let result = sqlx::query(
        "UPDATE fact_calibration_tasks SET status = ?, resolution = ?, \
         resolved_by = ?, updated_at = ? WHERE id = ? AND project_id = ?",
    )
    .bind(&status)
    .bind(clean(&payload.resolution, 2000))
    .bind(if status == "open" {
        String::new()
    } else {
        actor(&authenticated)
    })
    .bind(sqlite_time_now())
    .bind(&calibration_id)
    .bind(&project_id)
    .execute(state.db.pool())
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("校准待办不存在".into()));
    }
    Ok(Json(overview_payload(&state, &project_id).await?))
}

/* ---------------- 独立复核（负对照强制） ---------------- */

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct ReviewRequest {
    pub vulnerability_id: String,
    pub verdict: String,
    pub baseline_fact_id: String,
    pub negative_control_fact_id: String,
    pub method: String,
    pub note: String,
}

pub async fn create_review(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(payload): Json<ReviewRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    require(&authenticated.0, "vulnerability:write")?;
    let verdict = clean(&payload.verdict, 32);
    let Some(target_status) = verdict_to_verification(&verdict) else {
        return Err(ApiError::BadRequest(
            "复核结论须为 verified/not_reproduced/needs_evidence（已验证/未复现/待补证）"
                .into(),
        ));
    };
    if payload.note.trim().is_empty() {
        return Err(ApiError::BadRequest("独立复核必须填写复核说明".into()));
    }
    let vuln_id = clean(&payload.vulnerability_id, 200);
    let baseline_id = clean(&payload.baseline_fact_id, 200);
    let negative_id = clean(&payload.negative_control_fact_id, 200);
    if vuln_id.is_empty() {
        return Err(ApiError::BadRequest("复核须指定漏洞".into()));
    }
    if baseline_id.is_empty() || negative_id.is_empty() {
        return Err(ApiError::BadRequest(
            "独立复核强制负对照：基线事实与负对照事实引用必填".into(),
        ));
    }
    if baseline_id == negative_id {
        return Err(ApiError::BadRequest(
            "基线与负对照不能是同一条事实".into(),
        ));
    }
    // 原始发现不能自证：引用不得为漏洞自身。
    if baseline_id == vuln_id || negative_id == vuln_id {
        return Err(ApiError::BadRequest(
            "原始发现不能自证：基线/负对照引用不得为漏洞自身".into(),
        ));
    }
    let vuln = state
        .db
        .get_vulnerability(&vuln_id)
        .await?
        .filter(|v| v.project_id == project_id)
        .ok_or_else(|| ApiError::NotFound("漏洞不存在或不属于本项目".into()))?;
    for (label, fact_id) in [
        ("基线", &baseline_id),
        ("负对照", &negative_id),
    ] {
        let fact = state
            .db
            .get_project_fact_by_id(fact_id)
            .await?
            .filter(|f| f.project_id == project_id)
            .ok_or_else(|| {
                ApiError::BadRequest(format!(
                    "{label}事实不存在或不属于本项目"
                ))
            })?;
        if fact.related_vulnerability_id == vuln_id {
            return Err(ApiError::BadRequest(format!(
                "原始发现不能自证：{label}事实「{}」关联的正是被复核漏洞，请改用独立基线/负对照事实",
                fact.fact_key
            )));
        }
    }
    // 先校验目标状态可达（不绕过既有证据门槛），再落复核记录。
    if verdict == "verified" {
        let has_evidence = !vuln.poc_script.trim().is_empty()
            || (!vuln.request_evidence.trim().is_empty()
                && !vuln.response_evidence.trim().is_empty())
            || !vuln.evidence.trim().is_empty();
        if !has_evidence {
            return Err(ApiError::BadRequest(
                "结论为已验证但漏洞无 PoC/请求响应/证据概述，请先补证或改判待补证".into(),
            ));
        }
    }
    let reviewer = actor(&authenticated);
    let note = format!(
        "独立复核（{}）：{}",
        match verdict.as_str() {
            "verified" => "已验证",
            "not_reproduced" => "未复现",
            _ => "待补证",
        },
        clean(&payload.note, 1800)
    );
    // 状态机：confirmed/excluded 互转须经 manual_review 中转，如实留痕。
    let current = crate::vulnerabilities::normalize_verification_status(
        &vuln.verification_status,
    )
    .unwrap_or_else(|| "pending".into());
    if matches!(
        (current.as_str(), target_status),
        ("confirmed", "excluded") | ("excluded", "confirmed")
    ) {
        state
            .db
            .set_vulnerability_verification(
                &vuln_id,
                "manual_review",
                None,
                Some("独立复核中转：原结论与复核结论相反，先转人工复核再落新结论"),
                &reviewer,
            )
            .await
            .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    }
    let evidence_level = if verdict == "verified" {
        // 独立复现确认对应既有 L4 定义。
        Some("L4")
    } else {
        None
    };
    let updated = state
        .db
        .set_vulnerability_verification(
            &vuln_id,
            target_status,
            evidence_level,
            Some(&note),
            &reviewer,
        )
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?
        .ok_or_else(|| ApiError::NotFound("漏洞不存在".into()))?;

    let review_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO independent_reviews \
         (id, project_id, vulnerability_id, verdict, baseline_fact_id, \
          negative_control_fact_id, method, note, reviewer, \
          verification_status_after, evidence_level_after, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&review_id)
    .bind(&project_id)
    .bind(&vuln_id)
    .bind(&verdict)
    .bind(&baseline_id)
    .bind(&negative_id)
    .bind(clean(&payload.method, 2000))
    .bind(clean(&payload.note, 2000))
    .bind(&reviewer)
    .bind(&updated.verification_status)
    .bind(&updated.evidence_level)
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await?;
    let mut overview = overview_payload(&state, &project_id).await?;
    overview["review_id"] = json!(review_id);
    overview["verification_status"] = json!(updated.verification_status);
    overview["evidence_level"] = json!(updated.evidence_level);
    Ok(Json(overview))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(id: &str, key: &str, summary: &str, confidence: &str) -> FactLite {
        FactLite {
            id: id.into(),
            fact_key: key.into(),
            category: "auth".into(),
            summary: summary.into(),
            confidence: confidence.into(),
            related_vulnerability_id: String::new(),
        }
    }

    #[test]
    fn polarity_and_context_normalization() {
        assert_eq!(
            fact_polarity("auth/admin", "管理员接口可访问，返回 200"),
            Polarity::Positive
        );
        assert_eq!(
            fact_polarity("auth/admin", "管理员接口无权限，返回 403"),
            Polarity::Negative
        );
        // 「不存在」不被「存在」误判
        assert_eq!(
            fact_polarity("auth/ghost", "该接口不存在"),
            Polarity::Negative
        );
        assert_eq!(
            fact_context_key("auth", "auth/admin-denied"),
            fact_context_key("auth", "auth/admin-allowed")
        );
    }

    #[test]
    fn contradiction_requires_same_context_and_opposite() {
        let a = fact("1", "auth/admin-allowed", "普通用户可访问管理接口", "confirmed");
        let b = fact("2", "auth/admin-denied", "普通用户无权限访问管理接口", "tentative");
        assert!(contradiction(&a, &b).is_some());
        // 不同上下文不误报
        let c = fact("3", "auth/user-denied", "访客无权限", "tentative");
        assert!(contradiction(&a, &c).is_none());
        // 同极性不误报
        let d = fact("4", "auth/admin-allowed-2", "低权限也可访问", "tentative");
        assert!(contradiction(&a, &d).is_none());
        // 置信度冲突
        let e = fact("5", "auth/admin", "管理接口说明", "deprecated");
        let f = fact("6", "auth/admin", "管理接口说明", "confirmed");
        assert!(contradiction(&e, &f).is_some());
    }

    #[test]
    fn verdict_mapping_covers_three_outcomes() {
        assert_eq!(verdict_to_verification("verified"), Some("confirmed"));
        assert_eq!(verdict_to_verification("not_reproduced"), Some("excluded"));
        assert_eq!(verdict_to_verification("needs_evidence"), Some("manual_review"));
        assert_eq!(verdict_to_verification("whatever"), None);
    }
}
