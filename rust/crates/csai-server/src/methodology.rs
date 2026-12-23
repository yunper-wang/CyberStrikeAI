//! 方法论覆盖与血缘（增强第三批）。
//!
//! 22 阶段覆盖清单：阶段定义适配本项目（侦察到报告全链路）。
//! 判定口径（诚实口径，不假装覆盖）：
//! - `tested`（测过）：该阶段在当前范围内有工具执行记录、漏洞记录或
//!   已绑定证据记录命中阶段关键词（见 [`STAGES`] 的 keywords），计数如实返回；
//! - `untested`（未测）：无任何命中记录；
//! - `not_applicable`（不适用）：人工标记并填写说明。已有证据命中的阶段
//!   不允许标记不适用（409），避免把测过的阶段藏起来。
//!   关键词命中是启发式归类：工具名/参数片段、漏洞类型/标题命中才计数，
//!   通用工具（如普通 HTTP 请求）不归入任何具体阶段，宁可未测也不虚报。
//!
//! 血缘回溯：只展示数据库里真实存在的关联（漏洞的会话/项目/测评来源、
//! `operation_evidence_bindings` 绑定、证据的 execution_id、攻击链节点、
//! 项目事实、资产绑定）；查不到的类别返回空数组并由前端明示「无记录」。

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::{Path, Query, State};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

use crate::db::sqlite_time_now;
use crate::server::{ApiError, AppState, Authenticated, ensure_permission as require};

pub struct StageDef {
    pub key: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub keywords: &'static [&'static str],
}

/// 22 阶段：侦察 → 发现 → 认证授权 → 注入与客户端 → 服务端 → 业务 →
/// 凭据配置供应链 → 提权横向 → 报告复测。中文名 + 说明为本项目自有文案。
pub const STAGES: &[StageDef] = &[
    StageDef { key: "recon", name: "目标与资产侦察", description: "确认授权目标、资产范围与公开信息收集", keywords: &["recon", "osint", "whois", "asset_discovery", "资产侦察", "信息收集"] },
    StageDef { key: "subdomain", name: "域名与子域发现", description: "子域枚举、DNS 记录与域名资产扩展", keywords: &["subdomain", "subfinder", "amass", "dns_enum", "子域", "域名枚举"] },
    StageDef { key: "port_service", name: "端口与服务扫描", description: "端口开放、服务版本与 Banner 识别", keywords: &["nmap", "port_scan", "masscan", "banner_grab", "端口扫描", "服务扫描"] },
    StageDef { key: "fingerprint", name: "Web 指纹与技术栈", description: "框架、中间件、CMS 等技术栈指纹识别", keywords: &["fingerprint", "whatweb", "wappalyzer", "httpx_probe", "指纹", "技术栈"] },
    StageDef { key: "content_discovery", name: "目录与接口发现", description: "目录、文件、接口与参数的发现枚举", keywords: &["dirsearch", "gobuster", "ffuf", "dirbuster", "directory_scan", "endpoint_discovery", "crawler", "spider", "目录扫描", "接口发现", "爬虫"] },
    StageDef { key: "auth_session", name: "认证与会话", description: "登录、会话、令牌与验证码等认证机制", keywords: &["auth_bypass", "session_fixation", "jwt", "oauth", "captcha", "login_bypass", "认证绕过", "会话固定", "验证码"] },
    StageDef { key: "access_control", name: "授权与越权", description: "水平/垂直越权、IDOR 与功能级授权", keywords: &["idor", "bola", "access_control", "authorization_bypass", "越权", "权限绕过"] },
    StageDef { key: "injection", name: "注入类漏洞", description: "SQL/NoSQL/LDAP 等注入与查询拼接问题", keywords: &["sqlmap", "sqli", "sql_injection", "nosql", "ldap_injection", "注入"] },
    StageDef { key: "xss_client", name: "XSS 与客户端安全", description: "跨站脚本、CSRF、点击劫持与 CORS", keywords: &["xss", "cross_site_scripting", "csrf", "clickjacking", "cors_misconfig", "跨站脚本", "点击劫持"] },
    StageDef { key: "ssrf", name: "SSRF 与请求伪造", description: "服务端请求伪造与内网访问面", keywords: &["ssrf", "server_side_request", "请求伪造"] },
    StageDef { key: "file_upload", name: "文件上传与下载", description: "上传类型校验、存储与任意文件下载", keywords: &["file_upload", "unrestricted_upload", "upload_bypass", "文件上传", "任意文件下载"] },
    StageDef { key: "path_traversal", name: "路径穿越与文件读取", description: "目录穿越、本地/远程文件包含", keywords: &["path_traversal", "directory_traversal", "lfi", "rfi", "local_file", "路径穿越", "文件读取", "文件包含"] },
    StageDef { key: "rce", name: "命令与代码执行", description: "命令注入、远程代码执行与表达式执行", keywords: &["rce", "command_injection", "code_execution", "remote_code", "命令执行", "代码执行", "命令注入"] },
    StageDef { key: "deserialization_ssti", name: "反序列化/模板/XXE", description: "反序列化、模板注入与 XML 外部实体", keywords: &["deserialization", "ssti", "template_injection", "xxe", "反序列化", "模板注入"] },
    StageDef { key: "api_security", name: "API 与接口安全", description: "REST/GraphQL 接口鉴权、限流与数据暴露", keywords: &["api_security", "graphql", "swagger", "openapi", "接口安全", "接口越权"] },
    StageDef { key: "business_logic", name: "业务逻辑", description: "流程绕过、竞态、金额与状态机逻辑", keywords: &["business_logic", "race_condition", "logic_flaw", "业务逻辑", "竞态", "逻辑漏洞"] },
    StageDef { key: "info_disclosure", name: "敏感信息泄露", description: "调试信息、备份文件、源码与数据泄露", keywords: &["info_disclosure", "information_disclosure", "sensitive_data", "信息泄露", "敏感信息", "备份文件", "源码泄露"] },
    StageDef { key: "credential", name: "凭据与密钥", description: "弱口令、凭据填充、密钥与令牌泄露", keywords: &["credential", "secret_scan", "trufflehog", "gitleaks", "hydra", "brute_force", "弱口令", "凭据", "密钥泄露"] },
    StageDef { key: "config_hardening", name: "配置与加固", description: "安全头、TLS、默认配置与加固基线", keywords: &["misconfiguration", "hardening", "security_header", "tls_check", "ssl_check", "配置不当", "安全头", "默认口令配置"] },
    StageDef { key: "supply_chain", name: "供应链与组件漏洞", description: "第三方组件、依赖与已知 CVE 影响面", keywords: &["supply_chain", "dependency_check", "sbom", "component_vuln", "供应链", "组件漏洞", "依赖漏洞"] },
    StageDef { key: "privilege_lateral", name: "提权、横向与持久化", description: "权限提升、横向移动、持久化与 C2 面", keywords: &["privilege_escalation", "lateral_movement", "persistence", "提权", "横向移动", "持久化", "webshell"] },
    StageDef { key: "report_retest", name: "报告与复测", description: "已确认结论汇总、报告导出与修复复测", keywords: &["report_export", "retest", "复测", "报告生成", "报告导出"] },
];

fn stage_by_key(key: &str) -> Option<&'static StageDef> {
    STAGES.iter().find(|stage| stage.key == key)
}

/// 文本命中阶段关键词（小写包含匹配；中文关键词原样包含）。
pub fn matches_stage(stage: &StageDef, text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    stage.keywords.iter().any(|keyword| {
        if keyword.is_ascii() {
            lower.contains(keyword)
        } else {
            text.contains(keyword)
        }
    })
}

#[derive(Debug, Deserialize, Default)]
pub struct CoverageQuery {
    project_id: Option<String>,
    conversation_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct Scope {
    project_id: String,
    conversation_id: String,
}

impl Scope {
    fn key(&self) -> String {
        if !self.conversation_id.is_empty() {
            format!("conversation:{}", self.conversation_id)
        } else if !self.project_id.is_empty() {
            format!("project:{}", self.project_id)
        } else {
            "global".to_owned()
        }
    }
    fn label(&self) -> &'static str {
        if !self.conversation_id.is_empty() {
            "conversation"
        } else if !self.project_id.is_empty() {
            "project"
        } else {
            "global"
        }
    }
}

async fn resolve_scope(
    state: &AppState,
    authenticated: &Authenticated,
    project_id: Option<&str>,
    conversation_id: Option<&str>,
) -> Result<Scope, ApiError> {
    let scope = Scope {
        project_id: project_id.unwrap_or_default().trim().to_owned(),
        conversation_id: conversation_id.unwrap_or_default().trim().to_owned(),
    };
    if !scope.project_id.is_empty()
        && !state
            .db
            .user_can_access_project(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                &scope.project_id,
            )
            .await?
    {
        return Err(ApiError::NotFound("项目不存在或无权访问".into()));
    }
    if !scope.conversation_id.is_empty()
        && !state
            .db
            .user_can_access(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                "conversation",
                &scope.conversation_id,
            )
            .await?
    {
        return Err(ApiError::NotFound("会话不存在或无权访问".into()));
    }
    // BE-014: global 范围仅限 vulnerability all scope，防全库计数泄露/全局标记篡改。
    if scope.project_id.is_empty()
        && scope.conversation_id.is_empty()
        && authenticated.0.scope_for("vulnerability:read") != "all"
        && authenticated.0.scope_for("vulnerability:write") != "all"
    {
        return Err(ApiError::Forbidden(
            "全局方法论覆盖仅限全部范围权限，请指定项目或会话".into(),
        ));
    }
    // BE-014: 同时传 project+conversation 时校验会话归属该项目。
    if !scope.project_id.is_empty() && !scope.conversation_id.is_empty() {
        let owner: Option<Option<String>> = sqlx::query_scalar(
            "SELECT project_id FROM conversations WHERE id = ?",
        )
        .bind(&scope.conversation_id)
        .fetch_optional(state.db.pool())
        .await?;
        match owner {
            Some(Some(project_id)) if project_id == scope.project_id => {}
            _ => return Err(ApiError::NotFound("会话不属于该项目".into())),
        }
    }
    Ok(scope)
}

#[derive(Debug, Default, Clone)]
struct StageCounts {
    tool_executions: i64,
    vulnerabilities: i64,
    bound_evidence: i64,
}

impl StageCounts {
    fn total(&self) -> i64 {
        self.tool_executions + self.vulnerabilities + self.bound_evidence
    }
}

async fn compute_counts(state: &AppState, scope: &Scope) -> Result<Vec<StageCounts>, ApiError> {
    // 工具执行：全局全量；项目范围经会话归属过滤；会话范围直接过滤。
    let tool_rows = sqlx::query(
        r#"
        SELECT t.tool_name AS tool_name, substr(t.arguments, 1, 8000) AS arguments
        FROM tool_executions t
        LEFT JOIN conversations c ON c.id = t.conversation_id
        WHERE t.status IN ('completed', 'success')
          AND (? = '' OR t.conversation_id = ?)
          AND (? = '' OR c.project_id = ?)
        LIMIT 20001
        "#,
    )
    .bind(&scope.conversation_id)
    .bind(&scope.conversation_id)
    .bind(&scope.project_id)
    .bind(&scope.project_id)
    .fetch_all(state.db.pool())
    .await?;
    let vuln_rows = sqlx::query(
        r#"
        SELECT id, COALESCE(vulnerability_type, '') AS vtype, title,
               COALESCE(verification_status, 'pending') AS verification_status
        FROM vulnerabilities
        WHERE (? = '' OR conversation_id = ?)
          AND (? = '' OR project_id = ?)
        LIMIT 20001
        "#,
    )
    .bind(&scope.conversation_id)
    .bind(&scope.conversation_id)
    .bind(&scope.project_id)
    .bind(&scope.project_id)
    .fetch_all(state.db.pool())
    .await?;
    // 已绑定证据计数（按漏洞归属阶段）：绑定关系是真实留痕，未绑定的不计。
    let binding_rows = sqlx::query(
        "SELECT vulnerability_id, COUNT(*) AS n FROM operation_evidence_bindings GROUP BY vulnerability_id",
    )
    .fetch_all(state.db.pool())
    .await?;
    let bindings: BTreeMap<String, i64> = binding_rows
        .iter()
        .map(|row| (row.get::<String, _>("vulnerability_id"), row.get::<i64, _>("n")))
        .collect();
    let retest_count: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*) FROM vulnerability_retest_results r
        JOIN vulnerabilities v ON v.id = r.vulnerability_id
        WHERE (? = '' OR v.conversation_id = ?)
          AND (? = '' OR v.project_id = ?)
        "#,
    )
    .bind(&scope.conversation_id)
    .bind(&scope.conversation_id)
    .bind(&scope.project_id)
    .bind(&scope.project_id)
    .fetch_one(state.db.pool())
    .await?;

    let mut counts = vec![StageCounts::default(); STAGES.len()];
    for row in &tool_rows {
        let text = format!(
            "{} {}",
            row.get::<String, _>("tool_name"),
            row.get::<String, _>("arguments")
        );
        for (index, stage) in STAGES.iter().enumerate() {
            if matches_stage(stage, &text) {
                counts[index].tool_executions += 1;
            }
        }
    }
    let mut confirmed = 0i64;
    for row in &vuln_rows {
        if row.get::<String, _>("verification_status") == "confirmed" {
            confirmed += 1;
        }
        let text = format!(
            "{} {}",
            row.get::<String, _>("vtype"),
            row.get::<String, _>("title")
        );
        let bound = bindings
            .get(&row.get::<String, _>("id"))
            .copied()
            .unwrap_or(0);
        for (index, stage) in STAGES.iter().enumerate() {
            if stage.key == "report_retest" {
                continue;
            }
            if matches_stage(stage, &text) {
                counts[index].vulnerabilities += 1;
                counts[index].bound_evidence += bound;
            }
        }
    }
    // 报告与复测阶段口径：已复现确认漏洞数 + 复测记录数（工具执行仍按关键词）。
    if let Some(index) = STAGES.iter().position(|stage| stage.key == "report_retest") {
        counts[index].vulnerabilities = confirmed;
        counts[index].bound_evidence = retest_count;
    }
    Ok(counts)
}

async fn load_marks(
    state: &AppState,
    scope: &Scope,
) -> Result<BTreeMap<String, (String, String, String)>, ApiError> {
    let rows = sqlx::query(
        "SELECT stage_key, reason, marked_by, marked_at FROM methodology_stage_marks WHERE scope_key = ?",
    )
    .bind(scope.key())
    .fetch_all(state.db.pool())
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            (
                row.get::<String, _>("stage_key"),
                (
                    row.get::<String, _>("reason"),
                    row.get::<String, _>("marked_by"),
                    row.get::<String, _>("marked_at"),
                ),
            )
        })
        .collect())
}

async fn coverage_payload(state: &AppState, scope: &Scope) -> Result<Value, ApiError> {
    let counts = compute_counts(state, scope).await?;
    let marks = load_marks(state, scope).await?;
    let mut tested = 0i64;
    let mut untested = 0i64;
    let mut not_applicable = 0i64;
    let stages = STAGES
        .iter()
        .enumerate()
        .map(|(index, stage)| {
            let count = &counts[index];
            let mark = marks.get(stage.key);
            // BE-028: 已有证据时 tested 优先，旧 not-applicable 标记失效
            let status = if count.total() > 0 {
                tested += 1;
                "tested"
            } else if mark.is_some() {
                not_applicable += 1;
                "not_applicable"
            } else {
                untested += 1;
                "untested"
            };
            json!({
                "key": stage.key,
                "name": stage.name,
                "description": stage.description,
                "status": status,
                "tool_execution_count": count.tool_executions,
                "vulnerability_count": count.vulnerabilities,
                "bound_evidence_count": count.bound_evidence,
                "not_applicable_reason": if count.total() > 0 {
                    String::new()
                } else {
                    mark.map(|m| m.0.clone()).unwrap_or_default()
                },
                "stale_not_applicable_mark": mark.is_some() && count.total() > 0,
                "marked_by": mark.map(|m| m.1.clone()).unwrap_or_default(),
                "marked_at": mark.map(|m| m.2.clone()).unwrap_or_default(),
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "scope": scope.label(),
        "scope_key": scope.key(),
        "project_id": scope.project_id,
        "conversation_id": scope.conversation_id,
        "total_stages": STAGES.len(),
        "tested": tested,
        "untested": untested,
        "not_applicable": not_applicable,
        "criterion": "测过 = 该阶段在当前范围内有工具执行、漏洞或已绑定证据记录命中阶段关键词；无记录即未测，不以计划或口头说明冒充覆盖；不适用须人工标记并说明，已有证据的阶段不能标记不适用。报告与复测阶段按已复现确认漏洞数与复测记录数判定。",
        "stages": stages,
    }))
}

pub async fn get_coverage(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<CoverageQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:read")?;
    let scope = resolve_scope(
        &state,
        &authenticated,
        query.project_id.as_deref(),
        query.conversation_id.as_deref(),
    )
    .await?;
    Ok(Json(coverage_payload(&state, &scope).await?))
}

#[derive(Debug, Deserialize)]
pub struct MarkRequest {
    stage_key: String,
    not_applicable: bool,
    #[serde(default)]
    reason: String,
    project_id: Option<String>,
    conversation_id: Option<String>,
}

pub async fn put_coverage_mark(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(request): Json<MarkRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:write")?;
    let stage = stage_by_key(request.stage_key.trim())
        .ok_or_else(|| ApiError::BadRequest("阶段不存在".into()))?;
    let scope = resolve_scope(
        &state,
        &authenticated,
        request.project_id.as_deref(),
        request.conversation_id.as_deref(),
    )
    .await?;
    if request.not_applicable {
        let reason = request.reason.trim();
        if reason.is_empty() {
            return Err(ApiError::BadRequest("标记不适用必须填写说明".into()));
        }
        if reason.chars().count() > 500 {
            return Err(ApiError::BadRequest("不适用说明过长（上限 500 字）".into()));
        }
        let counts = compute_counts(&state, &scope).await?;
        let index = STAGES.iter().position(|s| s.key == stage.key).unwrap_or(0);
        if counts[index].total() > 0 {
            return Err(ApiError::Conflict(
                "该阶段已有工具执行/漏洞/证据记录，不能标记为不适用".into(),
            ));
        }
        let marked_by = if authenticated.0.user.display_name.trim().is_empty() {
            authenticated.0.user.username.clone()
        } else {
            authenticated.0.user.display_name.clone()
        };
        sqlx::query(
            r#"
            INSERT INTO methodology_stage_marks(scope_key, stage_key, reason, marked_by, marked_at)
            VALUES (?, ?, ?, ?, ?)
            ON CONFLICT(scope_key, stage_key)
            DO UPDATE SET reason = excluded.reason, marked_by = excluded.marked_by,
                          marked_at = excluded.marked_at
            "#,
        )
        .bind(scope.key())
        .bind(stage.key)
        .bind(reason)
        .bind(marked_by)
        .bind(sqlite_time_now())
        .execute(state.db.pool())
        .await?;
    } else {
        sqlx::query(
            "DELETE FROM methodology_stage_marks WHERE scope_key = ? AND stage_key = ?",
        )
        .bind(scope.key())
        .bind(stage.key)
        .execute(state.db.pool())
        .await?;
    }
    Ok(Json(coverage_payload(&state, &scope).await?))
}

/// BE-029: 证据可见性（与 evidence can_view_record 同口径）。
async fn evidence_visible(
    state: &AppState,
    session: &crate::auth::Session,
    owner_id: &str,
    conversation_id: &str,
    project_id: &str,
) -> bool {
    if owner_id == session.user.id {
        return true;
    }
    let scope = session.scope_for("monitor:read");
    if scope == "all" {
        return true;
    }
    if !conversation_id.is_empty()
        && state
            .db
            .user_can_access(&session.user.id, scope, "conversation", conversation_id)
            .await
            .unwrap_or(false)
    {
        return true;
    }
    if !project_id.is_empty()
        && session.has_permission("project:read")
        && state
            .db
            .user_can_access_project(
                &session.user.id,
                session.scope_for("project:read"),
                project_id,
            )
            .await
            .unwrap_or(false)
    {
        return true;
    }
    false
}

/// 漏洞血缘：来源线索 / 工具执行 / 会话 / 证据绑定，只回真实关联。
pub async fn vulnerability_lineage(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:read")?;
    if !state
        .db
        .user_can_access_vulnerability(&authenticated.0.user.id, &authenticated.0.scope, &id)
        .await?
    {
        return Err(ApiError::NotFound("漏洞不存在".into()));
    }
    let vuln = sqlx::query(
        r#"
        SELECT id, title, severity, status, COALESCE(vulnerability_type, '') AS vtype,
               COALESCE(target, '') AS target,
               COALESCE(conversation_id, '') AS conversation_id,
               COALESCE(project_id, '') AS project_id,
               COALESCE(manually_archived, 0) AS archived,
               COALESCE(verification_status, 'pending') AS verification_status,
               COALESCE(evidence_level, 'L1') AS evidence_level,
               COALESCE(request_evidence, '') AS request_evidence,
               COALESCE(response_evidence, '') AS response_evidence,
               COALESCE(case_id, '') AS case_id,
               created_at
        FROM vulnerabilities WHERE id = ?
        "#,
    )
    .bind(&id)
    .fetch_optional(state.db.pool())
    .await?
    .ok_or_else(|| ApiError::NotFound("漏洞不存在".into()))?;
    let conversation_id: String = vuln.get("conversation_id");
    let project_id: String = vuln.get("project_id");
    let archived = vuln.get::<i64, _>("archived") != 0;

    let conversation = if conversation_id.is_empty() {
        None
    } else {
        sqlx::query("SELECT id, title, created_at FROM conversations WHERE id = ?")
            .bind(&conversation_id)
            .fetch_optional(state.db.pool())
            .await?
            .map(|row| {
                json!({
                    "id": row.get::<String, _>("id"),
                    "title": row.get::<String, _>("title"),
                    "created_at": row.get::<String, _>("created_at"),
                })
            })
    };
    let project = if project_id.is_empty() {
        None
    } else {
        sqlx::query("SELECT id, name FROM projects WHERE id = ?")
            .bind(&project_id)
            .fetch_optional(state.db.pool())
            .await?
            .map(|row| {
                json!({
                    "id": row.get::<String, _>("id"),
                    "name": row.get::<String, _>("name"),
                })
            })
    };
    let assessment_source = sqlx::query(
        "SELECT assessment_id, assessment_name, step_id, step_title, conversation_id FROM vulnerability_assessment_sources WHERE vulnerability_id = ?",
    )
    .bind(&id)
    .fetch_optional(state.db.pool())
    .await?
    .map(|row| {
        json!({
            "assessment_id": row.get::<String, _>("assessment_id"),
            "assessment_name": row.get::<String, _>("assessment_name"),
            "step_id": row.get::<String, _>("step_id"),
            "step_title": row.get::<String, _>("step_title"),
            "conversation_id": row.get::<String, _>("conversation_id"),
        })
    });

    // 已绑定证据（operation_evidence_bindings 真实绑定）。
    let bound_rows = sqlx::query(
        r#"
        SELECT e.id, e.owner_id, e.kind, e.source, e.method, e.url, e.status, e.duration_ms,
               e.truncated, e.sha256, e.created_at, e.conversation_id, e.project_id,
               e.execution_id, b.role, b.note
        FROM operation_evidence_bindings b
        JOIN operation_evidence e ON e.id = b.evidence_id
        WHERE b.vulnerability_id = ?
        ORDER BY e.created_at DESC
        "#,
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await?;
    // BE-029: 过滤无权查看的他人证据
    let mut visible_bound = Vec::new();
    for row in bound_rows {
        if evidence_visible(
            &state,
            &authenticated.0,
            &row.get::<String, _>("owner_id"),
            &row.get::<String, _>("conversation_id"),
            &row.get::<String, _>("project_id"),
        )
        .await
        {
            visible_bound.push(row);
        }
    }
    let bound_rows = visible_bound;
    let bound_evidence = bound_rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "kind": row.get::<String, _>("kind"),
                "source": row.get::<String, _>("source"),
                "method": row.get::<String, _>("method"),
                "url": row.get::<String, _>("url"),
                "status": row.get::<i64, _>("status"),
                "duration_ms": row.get::<i64, _>("duration_ms"),
                "truncated": row.get::<i64, _>("truncated") != 0,
                "sha256": row.get::<String, _>("sha256"),
                "created_at": row.get::<String, _>("created_at"),
                "conversation_id": row.get::<String, _>("conversation_id"),
                "project_id": row.get::<String, _>("project_id"),
                "execution_id": row.get::<String, _>("execution_id"),
                "role": row.get::<String, _>("role"),
                "note": row.get::<String, _>("note"),
            })
        })
        .collect::<Vec<_>>();
    let linked_execution_ids: BTreeSet<String> = bound_rows
        .iter()
        .map(|row| row.get::<String, _>("execution_id"))
        .filter(|value| !value.is_empty())
        .collect();

    // 可绑定候选：同会话或同项目的 HTTP 证据（未绑定本漏洞），口径与 bind 一致。
    let candidate_rows = sqlx::query(
        r#"
        SELECT e.id, e.owner_id, e.kind, e.source, e.method, e.url, e.status, e.created_at,
               e.conversation_id, e.project_id, e.execution_id
        FROM operation_evidence e
        WHERE e.kind = 'http'
          AND ((? <> '' AND e.conversation_id = ?) OR (? <> '' AND e.project_id = ?))
          AND e.id NOT IN (SELECT evidence_id FROM operation_evidence_bindings WHERE vulnerability_id = ?)
        ORDER BY e.created_at DESC
        LIMIT 21
        "#,
    )
    .bind(&conversation_id)
    .bind(&conversation_id)
    .bind(&project_id)
    .bind(&project_id)
    .bind(&id)
    .fetch_all(state.db.pool())
    .await?;
    let candidate_truncated = candidate_rows.len() > 20;
    let mut visible_candidates = Vec::new();
    for row in candidate_rows.into_iter().take(20) {
        if evidence_visible(
            &state,
            &authenticated.0,
            &row.get::<String, _>("owner_id"),
            &row.get::<String, _>("conversation_id"),
            &row.get::<String, _>("project_id"),
        )
        .await
        {
            visible_candidates.push(row);
        }
    }
    let candidate_rows = visible_candidates;
    let candidate_evidence = candidate_rows
        .iter()
        .map(|row| {
            let source: String = row.get("source");
            json!({
                "id": row.get::<String, _>("id"),
                "kind": row.get::<String, _>("kind"),
                "source": source,
                "method": row.get::<String, _>("method"),
                "url": row.get::<String, _>("url"),
                "status": row.get::<i64, _>("status"),
                "created_at": row.get::<String, _>("created_at"),
                "conversation_id": row.get::<String, _>("conversation_id"),
                "project_id": row.get::<String, _>("project_id"),
                "execution_id": row.get::<String, _>("execution_id"),
                // web_fetch 来源仅可作 supporting（与 bind_evidence 口径一致）。
                "bindable": !archived,
                "supporting_only": source == "web_fetch",
            })
        })
        .collect::<Vec<_>>();

    // 工具执行：证据 execution_id 直连（basis=evidence_execution）优先，
    // 其余同会话执行标 basis=same_conversation，不冒充直连因果。
    let mut executions = Vec::new();
    let mut executions_truncated = false;
    let mut seen_executions = BTreeSet::new();
    for execution_id in &linked_execution_ids {
        if let Some(row) = sqlx::query(
            "SELECT id, tool_name, status, start_time, end_time, COALESCE(conversation_id, '') AS conversation_id FROM tool_executions WHERE id = ?",
        )
        .bind(execution_id)
        .fetch_optional(state.db.pool())
        .await?
        {
            seen_executions.insert(execution_id.clone());
            executions.push(json!({
                "id": row.get::<String, _>("id"),
                "tool_name": row.get::<String, _>("tool_name"),
                "status": row.get::<String, _>("status"),
                "start_time": row.get::<String, _>("start_time"),
                "end_time": row.get::<Option<String>, _>("end_time"),
                "conversation_id": row.get::<String, _>("conversation_id"),
                "basis": "evidence_execution",
            }));
        }
    }
    if !conversation_id.is_empty() {
        let rows = sqlx::query(
            "SELECT id, tool_name, status, start_time, end_time FROM tool_executions WHERE conversation_id = ? ORDER BY start_time ASC LIMIT 51",
        )
        .bind(&conversation_id)
        .fetch_all(state.db.pool())
        .await?;
        executions_truncated = rows.len() > 50;
        for row in rows.iter().take(50) {
            let execution_id: String = row.get("id");
            if seen_executions.contains(&execution_id) {
                continue;
            }
            executions.push(json!({
                "id": execution_id,
                "tool_name": row.get::<String, _>("tool_name"),
                "status": row.get::<String, _>("status"),
                "start_time": row.get::<String, _>("start_time"),
                "end_time": row.get::<Option<String>, _>("end_time"),
                "conversation_id": conversation_id,
                "basis": "same_conversation",
            }));
        }
    }

    // 攻击链节点：漏洞节点 id 形如 vuln:{id}，工具节点带 tool_execution_id。
    let chain_rows = sqlx::query(
        r#"
        SELECT id, conversation_id, node_type, node_name,
               COALESCE(tool_execution_id, '') AS tool_execution_id
        FROM attack_chain_nodes
        WHERE id = ? OR metadata LIKE ? ESCAPE '\'
        ORDER BY created_at ASC
        LIMIT 20
        "#,
    )
    .bind(format!("vuln:{id}"))
    // BE-046: id 中的 _/% 转义，避免 legacy ID 拉到他人攻击链节点。
    .bind(format!(
        "%\"vulnerability_id\":\"{}\"%",
        id.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
    ))
    .fetch_all(state.db.pool())
    .await?;
    let attack_chain_nodes = chain_rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "conversation_id": row.get::<String, _>("conversation_id"),
                "node_type": row.get::<String, _>("node_type"),
                "label": row.get::<String, _>("node_name"),
                "tool_execution_id": row.get::<String, _>("tool_execution_id"),
            })
        })
        .collect::<Vec<_>>();

    let fact_rows = sqlx::query(
        "SELECT id, project_id, fact_key, summary, COALESCE(source_conversation_id, '') AS source_conversation_id, created_at FROM project_facts WHERE related_vulnerability_id = ? ORDER BY created_at DESC LIMIT 20",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await?;
    let related_facts = fact_rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "project_id": row.get::<String, _>("project_id"),
                "fact_key": row.get::<String, _>("fact_key"),
                "summary": row.get::<String, _>("summary"),
                "source_conversation_id": row.get::<String, _>("source_conversation_id"),
                "created_at": row.get::<String, _>("created_at"),
            })
        })
        .collect::<Vec<_>>();

    let asset_rows = sqlx::query(
        r#"
        SELECT a.id, a.host, a.ip, a.port, a.domain, a.protocol, a.title
        FROM vulnerability_assets va JOIN assets a ON a.id = va.asset_id
        WHERE va.vulnerability_id = ?
        LIMIT 20
        "#,
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await?;
    let assets = asset_rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "host": row.get::<String, _>("host"),
                "ip": row.get::<String, _>("ip"),
                "port": row.get::<i64, _>("port"),
                "domain": row.get::<String, _>("domain"),
                "protocol": row.get::<String, _>("protocol"),
                "title": row.get::<String, _>("title"),
            })
        })
        .collect::<Vec<_>>();

    // 全链回溯（证据图第二批）：漏洞→意图/用例→事实/能力→工具执行→会话→报告。
    // 只回真实关联，查不到的环节在 chain 中 found=false 由前端明示。
    let assessment_id = assessment_source
        .as_ref()
        .and_then(|v| v["assessment_id"].as_str())
        .unwrap_or_default()
        .to_owned();
    let step_id = assessment_source
        .as_ref()
        .and_then(|v| v["step_id"].as_str())
        .unwrap_or_default()
        .to_owned();
    let mut intents = Vec::new();
    if !assessment_id.is_empty() {
        let payload: Option<String> = sqlx::query_scalar(
            "SELECT payload FROM deep_assessments WHERE id = ?",
        )
        .bind(&assessment_id)
        .fetch_optional(state.db.pool())
        .await?;
        let mut step_found = false;
        if let Some(payload) = &payload
            && let Ok(task) = serde_json::from_str::<Value>(payload)
            && let Some(steps) = task["steps"].as_array()
        {
            for step in steps {
                if step["id"].as_str() == Some(step_id.as_str()) {
                    step_found = true;
                    intents.push(json!({
                        "assessment_id": assessment_id,
                        "assessment_name": assessment_source.as_ref()
                            .and_then(|v| v["assessment_name"].as_str())
                            .unwrap_or_default(),
                        "step_id": step_id,
                        "title": step["title"].as_str().unwrap_or_default(),
                        "status": step["status"].as_str().unwrap_or_default(),
                        "basis": "assessment_source_step",
                    }));
                }
            }
        }
        if !step_found {
            // 来源快照在测评删除后仍保留，如实标注快照口径。
            intents.push(json!({
                "assessment_id": assessment_id,
                "assessment_name": assessment_source.as_ref()
                    .and_then(|v| v["assessment_name"].as_str()).unwrap_or_default(),
                "step_id": step_id,
                "title": assessment_source.as_ref()
                    .and_then(|v| v["step_title"].as_str()).unwrap_or_default(),
                "status": "",
                "basis": "assessment_source_snapshot",
            }));
        }
    }

    let vuln_title: String = vuln.get("title");
    let mut logic_cases = Vec::new();
    if !project_id.is_empty() {
        let case_rows = sqlx::query(
            "SELECT id, title, scenario, conclusion, status, target_ref, actual, \
             converted_ref FROM logic_test_cases WHERE project_id = ? \
             ORDER BY created_at DESC LIMIT 100",
        )
        .bind(&project_id)
        .fetch_all(state.db.pool())
        .await
        .unwrap_or_default();
        for row in &case_rows {
            let converted: String = row.get("converted_ref");
            let title: String = row.get("title");
            let actual: String = row.get("actual");
            let basis = if !assessment_id.is_empty() && converted == assessment_id {
                Some("converted_deep")
            } else if (!vuln_title.is_empty()
                && (title.contains(&vuln_title) || actual.contains(&vuln_title)))
                || title.contains(&id)
                || actual.contains(&id)
            {
                Some("exact_text_match")
            } else {
                None
            };
            if let Some(basis) = basis {
                logic_cases.push(json!({
                    "id": row.get::<String,_>("id"), "title": title,
                    "scenario": row.get::<String,_>("scenario"),
                    "conclusion": row.get::<String,_>("conclusion"),
                    "status": row.get::<String,_>("status"),
                    "target_ref": row.get::<String,_>("target_ref"),
                    "basis": basis,
                }));
            }
        }
    }

    let related_fact_ids: BTreeSet<String> = related_facts
        .iter()
        .filter_map(|f| f["id"].as_str().map(str::to_owned))
        .collect();
    let mut capabilities = Vec::new();
    if !project_id.is_empty() {
        let cap_rows = sqlx::query(
            "SELECT c.id, c.kind, c.name, c.status, c.version, c.fact_id, \
             c.fact_key, c.evidence_refs_json, \
             EXISTS(SELECT 1 FROM capability_references r \
                    WHERE r.capability_id = c.id AND r.ref_kind = 'deep_assessment' \
                      AND r.ref_id = ?) AS ref_deep \
             FROM project_capabilities c WHERE c.project_id = ? \
             ORDER BY c.kind, c.name LIMIT 200",
        )
        .bind(&assessment_id)
        .bind(&project_id)
        .fetch_all(state.db.pool())
        .await
        .unwrap_or_default();
        for row in &cap_rows {
            let refs_json: String = row.get("evidence_refs_json");
            let refs: Value = serde_json::from_str(&refs_json).unwrap_or_else(|_| json!([]));
            let cites_vuln = refs.as_array().is_some_and(|arr| {
                arr.iter().any(|r| {
                    r["kind"] == "vulnerability" && r["id"].as_str() == Some(id.as_str())
                })
            });
            let fact_id: String = row.get("fact_id");
            let basis = if row.get::<i64, _>("ref_deep") != 0 {
                Some("referenced_by_assessment")
            } else if cites_vuln {
                Some("evidence_cites_vulnerability")
            } else if related_fact_ids.contains(&fact_id) {
                Some("linked_fact")
            } else {
                None
            };
            if let Some(basis) = basis {
                capabilities.push(json!({
                    "id": row.get::<String,_>("id"),
                    "kind": row.get::<String,_>("kind"),
                    "name": row.get::<String,_>("name"),
                    "status": row.get::<String,_>("status"),
                    "version": row.get::<i64,_>("version"),
                    "fact_key": row.get::<String,_>("fact_key"),
                    "basis": basis,
                }));
            }
        }
    }

    let review_rows = sqlx::query(
        r#"SELECT r.id, r.verdict, r.method, r.note, r.reviewer,
                  r.verification_status_after, r.evidence_level_after, r.created_at,
                  fb.fact_key AS baseline_key, fn.fact_key AS negative_key
           FROM independent_reviews r
           LEFT JOIN project_facts fb ON fb.id = r.baseline_fact_id
           LEFT JOIN project_facts fn ON fn.id = r.negative_control_fact_id
           WHERE r.vulnerability_id = ? ORDER BY r.created_at DESC LIMIT 50"#,
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    let independent_reviews: Vec<Value> = review_rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String,_>("id"),
                "verdict": row.get::<String,_>("verdict"),
                "method": row.get::<String,_>("method"),
                "note": row.get::<String,_>("note"),
                "reviewer": row.get::<String,_>("reviewer"),
                "baseline_fact_key": row.get::<Option<String>,_>("baseline_key")
                    .unwrap_or_default(),
                "negative_control_fact_key": row.get::<Option<String>,_>("negative_key")
                    .unwrap_or_default(),
                "verification_status_after": row.get::<String,_>("verification_status_after"),
                "evidence_level_after": row.get::<String,_>("evidence_level_after"),
                "created_at": row.get::<String,_>("created_at"),
            })
        })
        .collect();

    let case_id: String = vuln.get("case_id");
    let report_rows = sqlx::query(
        "SELECT id, title, report_version, updated_at, \
         LENGTH(COALESCE(report_markdown,'')) AS report_len \
         FROM vulnerability_cases \
         WHERE (? != '' AND id = ?) OR (? != '' AND assessment_id = ?) \
         ORDER BY updated_at DESC LIMIT 20",
    )
    .bind(&case_id)
    .bind(&case_id)
    .bind(&assessment_id)
    .bind(&assessment_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    let reports: Vec<Value> = report_rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String,_>("id"),
                "title": row.get::<String,_>("title"),
                "report_version": row.get::<i64,_>("report_version"),
                "has_report_markdown": row.get::<i64,_>("report_len") > 0,
                "updated_at": row.get::<Option<String>,_>("updated_at")
                    .unwrap_or_default(),
            })
        })
        .collect();

    let chain = json!([
        {"key": "vulnerability", "label": "漏洞", "found": true, "count": 1},
        {"key": "intent_case", "label": "意图/用例",
         "found": !intents.is_empty() || !logic_cases.is_empty(),
         "count": intents.len() + logic_cases.len()},
        {"key": "fact_capability", "label": "事实/能力",
         "found": !related_facts.is_empty() || !capabilities.is_empty(),
         "count": related_facts.len() + capabilities.len()},
        {"key": "tool_execution", "label": "工具执行",
         "found": !executions.is_empty(), "count": executions.len()},
        {"key": "conversation", "label": "会话",
         "found": conversation.is_some(), "count": usize::from(conversation.is_some())},
        {"key": "report", "label": "报告",
         "found": reports.iter().any(|r| r["has_report_markdown"] == true),
         "count": reports.len()},
    ]);

    let has_request = !vuln.get::<String, _>("request_evidence").trim().is_empty();
    let has_response = !vuln.get::<String, _>("response_evidence").trim().is_empty();
    Ok(Json(json!({
        "vulnerability": {
            "id": vuln.get::<String, _>("id"),
            "title": vuln.get::<String, _>("title"),
            "severity": vuln.get::<String, _>("severity"),
            "status": vuln.get::<String, _>("status"),
            "type": vuln.get::<String, _>("vtype"),
            "target": vuln.get::<String, _>("target"),
            "conversation_id": conversation_id,
            "project_id": project_id,
            "archived": archived,
            "verification_status": vuln.get::<String, _>("verification_status"),
            "evidence_level": vuln.get::<String, _>("evidence_level"),
            "has_request_evidence": has_request,
            "has_response_evidence": has_response,
            "created_at": vuln.get::<String, _>("created_at"),
        },
        "conversation": conversation,
        "project": project,
        "assessment_source": assessment_source,
        "bound_evidence": bound_evidence,
        "candidate_evidence": candidate_evidence,
        "candidate_evidence_truncated": candidate_truncated,
        "tool_executions_truncated": executions_truncated,
        "tool_executions": executions,
        "attack_chain_nodes": attack_chain_nodes,
        "related_facts": related_facts,
        "assets": assets,
        "intents": intents,
        "logic_cases": logic_cases,
        "capabilities": capabilities,
        "independent_reviews": independent_reviews,
        "reports": reports,
        "report_export_available": true,
        "chain": chain,
        "evidence_binding": {
            "bound_count": bound_rows.len(),
            "has_inline_request_response": has_request || has_response,
            "boundary": "流量留痕仅覆盖经平台 HTTP 工具/证据导入且已记录的请求响应（operation_evidence），以及漏洞上手工填写的请求/响应证据；浏览器、外部工具或未开启记录的流量不会自动留痕。未绑定即显示未绑定，不代表已全量留痕。",
        },
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_are_22_with_unique_keys() {
        assert_eq!(STAGES.len(), 22);
        let keys: BTreeSet<&str> = STAGES.iter().map(|s| s.key).collect();
        assert_eq!(keys.len(), 22);
        assert!(STAGES.iter().all(|s| !s.name.is_empty() && !s.description.is_empty()));
    }

    #[test]
    fn keyword_matching_is_specific() {
        let injection = stage_by_key("injection").unwrap();
        assert!(matches_stage(injection, "sqlmap -u https://example.com"));
        assert!(matches_stage(injection, "SQL注入漏洞"));
        assert!(!matches_stage(injection, "http_request GET /index"));
        let recon = stage_by_key("recon").unwrap();
        assert!(!matches_stage(recon, "http_request GET /index"));
    }
}
