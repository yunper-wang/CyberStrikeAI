//! 业务逻辑挖洞（增强第二轮第一批）。
//!
//! 借鉴“先建模业务链路、再以假设驱动逐项验证”的工作模式（自有实现，
//! 不复制任何外部项目代码/文案）：
//! - 业务链路建模：流程（flow）+ 节点（接口/角色/状态/步骤）+ 边
//!   （依赖/允许/状态流转/先后），人工可编辑；资产端点、项目事实、
//!   工具执行记录只作为“候选建议”呈现，人工确认后才落为节点，
//!   不把启发式提取冒充已建模事实。
//! - 假设驱动用例：假设/预期/实际/结论四段，按六类逻辑场景生成模板
//!   用例（越权、流程绕过、金额数量篡改、重复提交、状态篡改、
//!   多租户隔离），可转批量任务（未确认授权队列，不能直接启动）或
//!   由前端经既有深度测评 add_intent 动作转意图。
//! - 逻辑检查清单：六场景 × 每场景条目，人工标记
//!   未测/已测/发现问题/不适用（不适用须说明），覆盖统计如实计数：
//!   已测+发现问题计入已覆盖，未测不冒充覆盖。

use axum::Json;
use axum::extract::{Path, State};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::db::sqlite_time_now;
use crate::server::{ApiError, AppState, Authenticated, ensure_permission as require};

pub struct ScenarioDef {
    pub key: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub checklist: &'static [(&'static str, &'static str)],
    /// (标题模板, 假设, 预期)；{target} 替换为链路/目标引用。
    pub templates: &'static [(&'static str, &'static str, &'static str)],
}

pub const SCENARIOS: &[ScenarioDef] = &[
    ScenarioDef {
        key: "privilege_escalation",
        name: "越权访问",
        description: "水平/垂直越权：低权限或他人身份访问不应可见的数据与功能",
        checklist: &[
            ("idor_object", "对象级授权：替换他人对象 ID 后服务端拒绝或不返回数据"),
            ("function_level", "功能级授权：低权限角色调用管理接口被拒绝"),
            ("role_param", "角色参数不可篡改：请求中改 role/is_admin 等字段不生效"),
        ],
        templates: &[
            ("水平越权：替换他人对象标识访问 {target}",
             "服务端只校验登录态、不校验对象归属，替换对象 ID 即可读到他人数据",
             "替换为他人对象 ID 时返回拒绝（403/404）或空数据，且不泄露存在性细节"),
            ("垂直越权：低权限角色调用高权限功能 {target}",
             "高权限接口只在前端隐藏入口，服务端未做角色校验",
             "低权限会话直接调用时被服务端拒绝并留审计记录"),
        ],
    },
    ScenarioDef {
        key: "flow_bypass",
        name: "流程绕过",
        description: "跳过前置步骤、乱序提交或直达终态接口完成业务流程",
        checklist: &[
            ("skip_step", "跳步：未完成前置步骤直接调用后续/终态接口被拒绝"),
            ("out_of_order", "乱序：步骤乱序或回退重提交不产生非法状态"),
            ("direct_final", "直达终态：绕过审批/支付等关卡直接置为完成态被拒绝"),
        ],
        templates: &[
            ("流程跳步：跳过前置步骤直达 {target}",
             "服务端只按单接口校验、不校验流程所处阶段，可跳过关键关卡",
             "未满足前置条件时后续接口拒绝执行并说明缺少的步骤"),
            ("流程乱序：逆序/重复回放步骤 {target}",
             "步骤接口无序约束，乱序提交可拼出非法业务结果",
             "乱序请求被拒绝或幂等处理，业务状态保持合法"),
        ],
    },
    ScenarioDef {
        key: "amount_tampering",
        name: "金额数量篡改",
        description: "金额、数量、折扣、积分等关键数值由客户端传入且服务端不复核",
        checklist: &[
            ("price_recalc", "价格复核：改价提交后服务端按目录价重算"),
            ("quantity_bounds", "数量边界：负数/零/超大数量被拒绝或钳制"),
            ("discount_stack", "优惠叠加：优惠券/折扣不可重复叠加或超额抵扣"),
        ],
        templates: &[
            ("金额篡改：下调提交金额验证 {target}",
             "订单金额取自客户端参数，服务端未按商品目录复算",
             "服务端以自身定价为准，篡改金额不影响应付总额"),
            ("数量边界：负数/零/超大数量提交 {target}",
             "数量字段缺少下限/上限校验，异常值可造成负总额或库存异常",
             "异常数量被拒绝或钳制到合法区间并明确报错"),
        ],
    },
    ScenarioDef {
        key: "duplicate_submit",
        name: "重复提交与竞态",
        description: "重复请求、并发提交导致重复扣款/发奖/创建等竞态问题",
        checklist: &[
            ("idempotency", "幂等：同一请求重复提交只生效一次"),
            ("race_window", "竞态窗口：并发提交不突破余额/库存/次数上限"),
            ("replay_token", "防重放：一次性令牌/验证码不可重复使用"),
        ],
        templates: &[
            ("重复提交：同一请求连发验证 {target}",
             "接口无幂等键与去重，重复提交会重复生效",
             "重复请求只产生一次业务效果，其余返回已处理结果"),
            ("并发竞态：并行提交突破上限 {target}",
             "校验与扣减非原子，并发下可突破余额/库存/限次",
             "并发提交后总额不超上限，失败请求得到明确拒绝"),
        ],
    },
    ScenarioDef {
        key: "state_tampering",
        name: "状态篡改",
        description: "客户端直接改状态字段或调用状态接口跳变到非法状态",
        checklist: &[
            ("state_field", "状态字段：请求中改 status/state 字段不被直接采纳"),
            ("transition_guard", "流转守卫：非法状态迁移（如已取消→已完成）被拒绝"),
            ("terminal_lock", "终态锁定：终态单据不可再改金额/收货等关键字段"),
        ],
        templates: &[
            ("状态字段篡改：直改状态参数 {target}",
             "更新接口整体接收对象，状态字段可被客户端直接改写",
             "状态只能经合法流转接口变更，直改字段被忽略或拒绝"),
            ("非法迁移：终态回退/跳变 {target}",
             "状态机缺少迁移白名单，终态可回退或跳变",
             "非法迁移被拒绝且原状态不变"),
        ],
    },
    ScenarioDef {
        key: "tenant_isolation",
        name: "多租户隔离",
        description: "跨租户/跨组织数据可见、串租户调用与共享资源污染",
        checklist: &[
            ("cross_tenant_read", "跨租户读：A 租户身份读不到 B 租户数据"),
            ("cross_tenant_write", "跨租户写：A 租户改不动 B 租户数据"),
            ("tenant_context", "租户上下文：改租户标识参数不切换数据域"),
        ],
        templates: &[
            ("跨租户读：以 A 租户身份访问 B 租户 {target}",
             "查询未带租户过滤或租户标识可由客户端指定",
             "跨租户访问返回拒绝/空结果，不泄露 B 租户数据"),
            ("租户上下文篡改：改租户参数 {target}",
             "服务端信任请求中的租户标识而非会话绑定关系",
             "篡改租户标识不生效，数据域仍为会话所属租户"),
        ],
    },
];

fn scenario_by_key(key: &str) -> Option<&'static ScenarioDef> {
    SCENARIOS.iter().find(|s| s.key == key)
}

const NODE_KINDS: &[&str] = &["endpoint", "role", "state", "step"];
const EDGE_RELATIONS: &[&str] = &["depends", "allows", "transitions", "precedes"];
const CONCLUSIONS: &[&str] = &["pending", "confirmed", "excluded", "inconclusive"];
const CASE_STATUSES: &[&str] = &["draft", "ready", "converted_task", "converted_deep", "done"];
const CHECK_STATUSES: &[&str] = &["untested", "tested", "issue_found", "not_applicable"];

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

async fn flow_project(state: &AppState, flow_id: &str) -> Result<Option<String>, ApiError> {
    let row: Option<String> =
        sqlx::query_scalar("SELECT project_id FROM business_flows WHERE id = ?")
            .bind(flow_id)
            .fetch_optional(state.db.pool())
            .await?;
    Ok(row)
}

async fn guard_flow(
    state: &AppState,
    authenticated: &Authenticated,
    project_id: &str,
    flow_id: &str,
    write: bool,
) -> Result<(), ApiError> {
    guard_project(state, authenticated, project_id, write).await?;
    match flow_project(state, flow_id).await? {
        Some(owner) if owner == project_id => Ok(()),
        _ => Err(ApiError::NotFound("业务链路不存在".into())),
    }
}

/* ---------------- 派生候选（资产/事实/工具记录，只建议不落库） ---------------- */

/// 从文本里提取疑似接口路径（/ 开头的路径片段），去重保序，上限 40。
pub fn extract_paths(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'/' {
            i += 1;
            continue;
        }
        // 跳过 URL 的 "//host" 部分：从 host 后的第一个 / 开始取路径。
        let start = i;
        let mut end = i;
        while end < bytes.len()
            && (bytes[end].is_ascii_alphanumeric()
                || b"/-_.~:{}".contains(&bytes[end]))
        {
            end += 1;
        }
        let mut path = &text[start..end];
        // "//example.com/api/x" 形态：去掉 //host 前缀。
        if let Some(rest) = path.strip_prefix("//") {
            path = match rest.find('/') {
                Some(idx) => &rest[idx..],
                None => "",
            };
        }
        let path = path.trim_end_matches(['.', ':', '!', '?', '/']);
        i = end.max(i + 1);
        if path.len() < 2
            || path.len() > 200
            || path.contains("..")
            || !path.chars().any(|c| c.is_ascii_alphabetic())
            || path.matches('/').count() < 1
        {
            continue;
        }
        let lower = path.to_ascii_lowercase();
        if [".js", ".css", ".png", ".jpg", ".svg", ".ico", ".woff", ".map"]
            .iter()
            .any(|ext| lower.ends_with(ext))
        {
            continue;
        }
        if !out.iter().any(|p| p == path) {
            out.push(path.to_owned());
            if out.len() >= 40 {
                break;
            }
        }
    }
    out
}

async fn derived_suggestions(state: &AppState, project_id: &str) -> Result<Value, ApiError> {
    let endpoints = sqlx::query(
        r#"SELECT e.id AS id, e.method AS method, e.path AS path, e.title AS title,
                  a.id AS asset_id, a.host AS host, a.domain AS domain, a.port AS port,
                  a.protocol AS protocol, a.business_system AS business_system
           FROM asset_endpoints e JOIN assets a ON a.id = e.asset_id
           WHERE a.project_id = ? ORDER BY e.last_seen_at DESC LIMIT 100"#,
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let assets = sqlx::query(
        r#"SELECT id, host, domain, ip, port, protocol, title, business_system
           FROM assets WHERE project_id = ? ORDER BY updated_at DESC LIMIT 50"#,
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let facts = sqlx::query(
        r#"SELECT id, fact_key, category, summary, substr(COALESCE(body,''),1,4000) AS body
           FROM project_facts WHERE project_id = ?
             AND confidence != 'deprecated'
           ORDER BY updated_at DESC LIMIT 100"#,
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let tools = sqlx::query(
        r#"SELECT t.id AS id, t.tool_name AS tool_name,
                  substr(t.arguments,1,4000) AS arguments, t.status AS status,
                  t.start_time AS start_time
           FROM tool_executions t JOIN conversations c ON c.id = t.conversation_id
           WHERE c.project_id = ? AND t.status IN ('completed','success')
           ORDER BY t.start_time DESC LIMIT 100"#,
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;

    let mut fact_paths: Vec<Value> = Vec::new();
    for fact in &facts {
        let text = format!(
            "{} {}",
            fact.get::<String, _>("summary"),
            fact.get::<String, _>("body")
        );
        for path in extract_paths(&text) {
            if fact_paths.len() < 60
                && !fact_paths
                    .iter()
                    .any(|v| v["path"].as_str() == Some(path.as_str()))
            {
                fact_paths.push(json!({
                    "path": path,
                    "fact_id": fact.get::<String, _>("id"),
                    "fact_key": fact.get::<String, _>("fact_key"),
                    "category": fact.get::<String, _>("category"),
                    "summary": fact.get::<String, _>("summary"),
                }));
            }
        }
    }
    let mut tool_paths: Vec<Value> = Vec::new();
    for tool in &tools {
        for path in extract_paths(&tool.get::<String, _>("arguments")) {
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
            "id": r.get::<String,_>("id"), "method": r.get::<String,_>("method"),
            "path": r.get::<String,_>("path"), "title": r.get::<String,_>("title"),
            "asset_id": r.get::<String,_>("asset_id"), "host": r.get::<String,_>("host"),
            "domain": r.get::<String,_>("domain"), "port": r.get::<i64,_>("port"),
            "protocol": r.get::<String,_>("protocol"),
            "business_system": r.get::<String,_>("business_system"),
        })).collect::<Vec<_>>(),
        "assets": assets.iter().map(|r| json!({
            "id": r.get::<String,_>("id"), "host": r.get::<String,_>("host"),
            "domain": r.get::<String,_>("domain"), "ip": r.get::<String,_>("ip"),
            "port": r.get::<i64,_>("port"), "protocol": r.get::<String,_>("protocol"),
            "title": r.get::<String,_>("title"),
            "business_system": r.get::<String,_>("business_system"),
        })).collect::<Vec<_>>(),
        "fact_paths": fact_paths,
        "tool_paths": tool_paths,
        "fact_count": facts.len(),
        "tool_execution_count": tools.len(),
        "note": "候选来自资产端点、项目事实与工具执行记录的启发式提取，仅供人工确认后加入链路；未确认不计入建模覆盖。",
    }))
}

/* ---------------- 总览 ---------------- */

fn node_json(r: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": r.get::<String,_>("id"), "flow_id": r.get::<String,_>("flow_id"),
        "kind": r.get::<String,_>("kind"), "name": r.get::<String,_>("name"),
        "method": r.get::<String,_>("method"), "path": r.get::<String,_>("path"),
        "asset_id": r.get::<String,_>("asset_id"),
        "role_name": r.get::<String,_>("role_name"),
        "state_name": r.get::<String,_>("state_name"),
        "description": r.get::<String,_>("description"),
        "source": r.get::<String,_>("source"),
        "source_ref": r.get::<String,_>("source_ref"),
        "sort_order": r.get::<i64,_>("sort_order"),
        "created_at": r.get::<String,_>("created_at"),
        "updated_at": r.get::<String,_>("updated_at"),
    })
}

fn case_json(r: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": r.get::<String,_>("id"), "project_id": r.get::<String,_>("project_id"),
        "flow_id": r.get::<String,_>("flow_id"),
        "scenario": r.get::<String,_>("scenario"),
        "scenario_name": scenario_by_key(&r.get::<String,_>("scenario"))
            .map(|s| s.name).unwrap_or("自定义"),
        "title": r.get::<String,_>("title"),
        "hypothesis": r.get::<String,_>("hypothesis"),
        "expected": r.get::<String,_>("expected"),
        "actual": r.get::<String,_>("actual"),
        "conclusion": r.get::<String,_>("conclusion"),
        "status": r.get::<String,_>("status"),
        "target_ref": r.get::<String,_>("target_ref"),
        "role_context": r.get::<String,_>("role_context"),
        "converted_ref": r.get::<String,_>("converted_ref"),
        "created_by": r.get::<String,_>("created_by"),
        "created_at": r.get::<String,_>("created_at"),
        "updated_at": r.get::<String,_>("updated_at"),
    })
}

async fn overview_payload(state: &AppState, project_id: &str) -> Result<Value, ApiError> {
    // 存量自愈：队列已被删除（旧版本删队列未回退用例）的用例，
    // 回退待执行并清关联，不再显示「已转任务」指向不存在的队列。
    sqlx::query(
        "UPDATE logic_test_cases SET status = 'ready', converted_ref = '', \
         updated_at = ? WHERE project_id = ? AND status = 'converted_task' \
         AND converted_ref != '' AND NOT EXISTS \
         (SELECT 1 FROM batch_task_queues q WHERE q.id = logic_test_cases.converted_ref)",
    )
    .bind(sqlite_time_now())
    .bind(project_id)
    .execute(state.db.pool())
    .await?;
    let flows = sqlx::query(
        "SELECT * FROM business_flows WHERE project_id = ? ORDER BY created_at, id",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let nodes = sqlx::query(
        r#"SELECT n.* FROM business_flow_nodes n
           JOIN business_flows f ON f.id = n.flow_id
           WHERE f.project_id = ? ORDER BY n.sort_order, n.created_at, n.id"#,
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let edges = sqlx::query(
        r#"SELECT e.* FROM business_flow_edges e
           JOIN business_flows f ON f.id = e.flow_id
           WHERE f.project_id = ? ORDER BY e.created_at, e.id"#,
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let cases = sqlx::query(
        "SELECT * FROM logic_test_cases WHERE project_id = ? ORDER BY created_at, id",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;
    let marks = sqlx::query(
        "SELECT * FROM logic_checklist_marks WHERE project_id = ?",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await?;

    let flow_values: Vec<Value> = flows
        .iter()
        .map(|f| {
            let fid = f.get::<String, _>("id");
            json!({
                "id": fid, "project_id": project_id,
                "name": f.get::<String,_>("name"),
                "description": f.get::<String,_>("description"),
                "created_by": f.get::<String,_>("created_by"),
                "created_at": f.get::<String,_>("created_at"),
                "updated_at": f.get::<String,_>("updated_at"),
                "nodes": nodes.iter()
                    .filter(|n| n.get::<String,_>("flow_id") == fid)
                    .map(node_json).collect::<Vec<_>>(),
                "edges": edges.iter()
                    .filter(|e| e.get::<String,_>("flow_id") == fid)
                    .map(|e| json!({
                        "id": e.get::<String,_>("id"), "flow_id": fid,
                        "source_node_id": e.get::<String,_>("source_node_id"),
                        "target_node_id": e.get::<String,_>("target_node_id"),
                        "relation": e.get::<String,_>("relation"),
                        "condition_text": e.get::<String,_>("condition_text"),
                        "created_at": e.get::<String,_>("created_at"),
                    })).collect::<Vec<_>>(),
            })
        })
        .collect();

    // 检查清单与覆盖统计：已测/发现问题计覆盖，不适用单列，未测不冒充。
    let mut total_items = 0i64;
    let mut covered = 0i64;
    let mut not_applicable = 0i64;
    let mut issue_found = 0i64;
    let checklist: Vec<Value> = SCENARIOS
        .iter()
        .map(|scenario| {
            let items: Vec<Value> = scenario
                .checklist
                .iter()
                .map(|(item_key, label)| {
                    total_items += 1;
                    let mark = marks.iter().find(|m| {
                        m.get::<String, _>("scenario") == scenario.key
                            && m.get::<String, _>("item_key") == *item_key
                    });
                    let status = mark
                        .map(|m| m.get::<String, _>("status"))
                        .unwrap_or_else(|| "untested".into());
                    match status.as_str() {
                        "tested" => covered += 1,
                        "issue_found" => {
                            covered += 1;
                            issue_found += 1;
                        }
                        "not_applicable" => not_applicable += 1,
                        _ => {}
                    }
                    json!({
                        "item_key": item_key, "label": label, "status": status,
                        "note": mark.map(|m| m.get::<String,_>("note")).unwrap_or_default(),
                        "marked_by": mark.map(|m| m.get::<String,_>("marked_by")).unwrap_or_default(),
                        "marked_at": mark.map(|m| m.get::<String,_>("marked_at")).unwrap_or_default(),
                    })
                })
                .collect();
            let scenario_cases: Vec<&sqlx::sqlite::SqliteRow> = cases
                .iter()
                .filter(|c| c.get::<String, _>("scenario") == scenario.key)
                .collect();
            json!({
                "key": scenario.key, "name": scenario.name,
                "description": scenario.description, "items": items,
                "case_count": scenario_cases.len(),
                "confirmed_count": scenario_cases.iter()
                    .filter(|c| c.get::<String,_>("conclusion") == "confirmed").count(),
                "pending_count": scenario_cases.iter()
                    .filter(|c| c.get::<String,_>("conclusion") == "pending").count(),
            })
        })
        .collect();
    let applicable = total_items - not_applicable;
    Ok(json!({
        "project_id": project_id,
        "flows": flow_values,
        "cases": cases.iter().map(case_json).collect::<Vec<_>>(),
        "scenarios": SCENARIOS.iter().map(|s| json!({
            "key": s.key, "name": s.name, "description": s.description,
            "template_count": s.templates.len(),
        })).collect::<Vec<_>>(),
        "checklist": checklist,
        "coverage": {
            "total_items": total_items, "applicable_items": applicable,
            "covered_items": covered, "untested_items": applicable - covered,
            "not_applicable_items": not_applicable, "issue_found_items": issue_found,
            "coverage_percent": if applicable > 0 {
                (covered as f64 * 100.0 / applicable as f64).round() as i64
            } else { 100 },
            "flow_count": flows.len(), "node_count": nodes.len(),
            "edge_count": edges.len(), "case_count": cases.len(),
            "confirmed_cases": cases.iter()
                .filter(|c| c.get::<String,_>("conclusion") == "confirmed").count(),
            "pending_cases": cases.iter()
                .filter(|c| c.get::<String,_>("conclusion") == "pending").count(),
            "criterion": "覆盖 = 检查条目已标记已测或发现问题；不适用须人工说明并从分母剔除；未测不计覆盖。用例结论以人工回填的实际结果为准，生成用例本身不算测过。",
        },
        "derived": derived_suggestions(state, project_id).await?,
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

/* ---------------- 链路 / 节点 / 边 CRUD ---------------- */

#[derive(Debug, Deserialize, Default)]
pub struct FlowRequest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
}

pub async fn create_flow(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(request): Json<FlowRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let name = clean(&request.name, 120);
    if name.is_empty() {
        return Err(ApiError::BadRequest("业务链路名称不能为空".into()));
    }
    let id = Uuid::new_v4().to_string();
    let now = sqlite_time_now();
    sqlx::query(
        "INSERT INTO business_flows(id, project_id, name, description, created_by, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&project_id)
    .bind(&name)
    .bind(clean(&request.description, 2000))
    .bind(actor(&authenticated))
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await?;
    Ok(Json(json!({ "id": id, "overview": overview_payload(&state, &project_id).await? })))
}

pub async fn update_flow(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, flow_id)): Path<(String, String)>,
    Json(request): Json<FlowRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_flow(&state, &authenticated, &project_id, &flow_id, true).await?;
    let name = clean(&request.name, 120);
    if name.is_empty() {
        return Err(ApiError::BadRequest("业务链路名称不能为空".into()));
    }
    sqlx::query(
        "UPDATE business_flows SET name = ?, description = ?, updated_at = ? WHERE id = ?",
    )
    .bind(&name)
    .bind(clean(&request.description, 2000))
    .bind(sqlite_time_now())
    .bind(&flow_id)
    .execute(state.db.pool())
    .await?;
    Ok(Json(overview_payload(&state, &project_id).await?))
}

pub async fn delete_flow(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, flow_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    guard_flow(&state, &authenticated, &project_id, &flow_id, true).await?;
    // 用例保留但解除链路关联，避免删链路连带丢假设记录。
    sqlx::query("UPDATE logic_test_cases SET flow_id = '' WHERE flow_id = ?")
        .bind(&flow_id)
        .execute(state.db.pool())
        .await?;
    sqlx::query("DELETE FROM business_flows WHERE id = ?")
        .bind(&flow_id)
        .execute(state.db.pool())
        .await?;
    Ok(Json(overview_payload(&state, &project_id).await?))
}

#[derive(Debug, Deserialize, Default)]
pub struct NodeRequest {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    method: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    asset_id: String,
    #[serde(default)]
    role_name: String,
    #[serde(default)]
    state_name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    source_ref: String,
    #[serde(default)]
    sort_order: i64,
}

fn validate_node(request: &NodeRequest) -> Result<(String, String), ApiError> {
    let kind = clean(&request.kind, 20);
    if !NODE_KINDS.contains(&kind.as_str()) {
        return Err(ApiError::BadRequest(
            "节点类型须为 endpoint/role/state/step".into(),
        ));
    }
    let mut name = clean(&request.name, 200);
    if name.is_empty() {
        name = match kind.as_str() {
            "endpoint" => clean(&request.path, 200),
            "role" => clean(&request.role_name, 200),
            "state" => clean(&request.state_name, 200),
            _ => String::new(),
        };
    }
    if name.is_empty() {
        return Err(ApiError::BadRequest("节点名称不能为空".into()));
    }
    if kind == "endpoint" && clean(&request.path, 300).is_empty() {
        return Err(ApiError::BadRequest("接口节点必须填写路径".into()));
    }
    Ok((kind, name))
}

pub async fn create_node(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, flow_id)): Path<(String, String)>,
    Json(request): Json<NodeRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_flow(&state, &authenticated, &project_id, &flow_id, true).await?;
    let (kind, name) = validate_node(&request)?;
    let source = {
        let s = clean(&request.source, 20);
        if ["manual", "asset", "fact", "tool"].contains(&s.as_str()) {
            s
        } else {
            "manual".into()
        }
    };
    let id = Uuid::new_v4().to_string();
    let now = sqlite_time_now();
    sqlx::query(
        r#"INSERT INTO business_flow_nodes
           (id, flow_id, kind, name, method, path, asset_id, role_name, state_name,
            description, source, source_ref, sort_order, created_at, updated_at)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
    )
    .bind(&id)
    .bind(&flow_id)
    .bind(&kind)
    .bind(&name)
    .bind(clean(&request.method, 10).to_ascii_uppercase())
    .bind(clean(&request.path, 300))
    .bind(clean(&request.asset_id, 80))
    .bind(clean(&request.role_name, 120))
    .bind(clean(&request.state_name, 120))
    .bind(clean(&request.description, 2000))
    .bind(&source)
    .bind(clean(&request.source_ref, 200))
    .bind(request.sort_order)
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await?;
    Ok(Json(json!({ "id": id, "overview": overview_payload(&state, &project_id).await? })))
}

pub async fn update_node(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, node_id)): Path<(String, String)>,
    Json(request): Json<NodeRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let (kind, name) = validate_node(&request)?;
    let result = sqlx::query(
        r#"UPDATE business_flow_nodes SET kind = ?, name = ?, method = ?, path = ?,
             asset_id = ?, role_name = ?, state_name = ?, description = ?,
             sort_order = ?, updated_at = ?
           WHERE id = ? AND flow_id IN
             (SELECT id FROM business_flows WHERE project_id = ?)"#,
    )
    .bind(&kind)
    .bind(&name)
    .bind(clean(&request.method, 10).to_ascii_uppercase())
    .bind(clean(&request.path, 300))
    .bind(clean(&request.asset_id, 80))
    .bind(clean(&request.role_name, 120))
    .bind(clean(&request.state_name, 120))
    .bind(clean(&request.description, 2000))
    .bind(request.sort_order)
    .bind(sqlite_time_now())
    .bind(&node_id)
    .bind(&project_id)
    .execute(state.db.pool())
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("节点不存在".into()));
    }
    Ok(Json(overview_payload(&state, &project_id).await?))
}

pub async fn delete_node(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, node_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let result = sqlx::query(
        r#"DELETE FROM business_flow_nodes WHERE id = ? AND flow_id IN
             (SELECT id FROM business_flows WHERE project_id = ?)"#,
    )
    .bind(&node_id)
    .bind(&project_id)
    .execute(state.db.pool())
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("节点不存在".into()));
    }
    Ok(Json(overview_payload(&state, &project_id).await?))
}

#[derive(Debug, Deserialize, Default)]
pub struct EdgeRequest {
    #[serde(default)]
    source_node_id: String,
    #[serde(default)]
    target_node_id: String,
    #[serde(default)]
    relation: String,
    #[serde(default)]
    condition_text: String,
}

pub async fn create_edge(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, flow_id)): Path<(String, String)>,
    Json(request): Json<EdgeRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_flow(&state, &authenticated, &project_id, &flow_id, true).await?;
    let relation = clean(&request.relation, 20);
    if !EDGE_RELATIONS.contains(&relation.as_str()) {
        return Err(ApiError::BadRequest(
            "关系须为 depends/allows/transitions/precedes".into(),
        ));
    }
    if request.source_node_id == request.target_node_id {
        return Err(ApiError::BadRequest("边的两端不能是同一节点".into()));
    }
    for node_id in [&request.source_node_id, &request.target_node_id] {
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM business_flow_nodes WHERE id = ? AND flow_id = ?",
        )
        .bind(node_id)
        .bind(&flow_id)
        .fetch_one(state.db.pool())
        .await?;
        if exists == 0 {
            return Err(ApiError::BadRequest("边引用的节点不在该链路中".into()));
        }
    }
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        r#"INSERT INTO business_flow_edges
           (id, flow_id, source_node_id, target_node_id, relation, condition_text, created_at)
           VALUES (?, ?, ?, ?, ?, ?, ?)"#,
    )
    .bind(&id)
    .bind(&flow_id)
    .bind(clean(&request.source_node_id, 80))
    .bind(clean(&request.target_node_id, 80))
    .bind(&relation)
    .bind(clean(&request.condition_text, 500))
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await?;
    Ok(Json(json!({ "id": id, "overview": overview_payload(&state, &project_id).await? })))
}

pub async fn delete_edge(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, edge_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let result = sqlx::query(
        r#"DELETE FROM business_flow_edges WHERE id = ? AND flow_id IN
             (SELECT id FROM business_flows WHERE project_id = ?)"#,
    )
    .bind(&edge_id)
    .bind(&project_id)
    .execute(state.db.pool())
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("关系不存在".into()));
    }
    Ok(Json(overview_payload(&state, &project_id).await?))
}

/* ---------------- 假设驱动用例 ---------------- */

#[derive(Debug, Deserialize, Default)]
pub struct CaseRequest {
    #[serde(default)]
    flow_id: String,
    #[serde(default)]
    scenario: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    hypothesis: String,
    #[serde(default)]
    expected: String,
    #[serde(default)]
    actual: String,
    #[serde(default)]
    conclusion: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    target_ref: String,
    #[serde(default)]
    role_context: String,
    #[serde(default)]
    converted_ref: String,
}

fn validate_case(request: &CaseRequest) -> Result<(String, String, String), ApiError> {
    let scenario = clean(&request.scenario, 40);
    if scenario_by_key(&scenario).is_none() && scenario != "custom" {
        return Err(ApiError::BadRequest("未知逻辑场景".into()));
    }
    if clean(&request.title, 300).is_empty() {
        return Err(ApiError::BadRequest("用例标题不能为空".into()));
    }
    if clean(&request.hypothesis, 4000).is_empty() {
        return Err(ApiError::BadRequest("假设不能为空（先写清怀疑什么）".into()));
    }
    let conclusion = if request.conclusion.trim().is_empty() {
        "pending".into()
    } else {
        clean(&request.conclusion, 20)
    };
    if !CONCLUSIONS.contains(&conclusion.as_str()) {
        return Err(ApiError::BadRequest(
            "结论须为 pending/confirmed/excluded/inconclusive".into(),
        ));
    }
    // 结论非待验证必须有实际结果，避免无证据下结论。
    if conclusion != "pending" && clean(&request.actual, 8000).is_empty() {
        return Err(ApiError::BadRequest(
            "给出结论前必须填写实际结果".into(),
        ));
    }
    let status = if request.status.trim().is_empty() {
        "draft".into()
    } else {
        clean(&request.status, 20)
    };
    if !CASE_STATUSES.contains(&status.as_str()) {
        return Err(ApiError::BadRequest("未知用例状态".into()));
    }
    Ok((scenario, conclusion, status))
}

async fn check_case_flow(
    state: &AppState,
    project_id: &str,
    flow_id: &str,
) -> Result<(), ApiError> {
    if flow_id.is_empty() {
        return Ok(());
    }
    match flow_project(state, flow_id).await? {
        Some(owner) if owner == project_id => Ok(()),
        _ => Err(ApiError::BadRequest("用例引用的链路不在该项目中".into())),
    }
}

pub async fn create_case(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(request): Json<CaseRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let (scenario, conclusion, status) = validate_case(&request)?;
    check_case_flow(&state, &project_id, request.flow_id.trim()).await?;
    let id = Uuid::new_v4().to_string();
    let now = sqlite_time_now();
    sqlx::query(
        r#"INSERT INTO logic_test_cases
           (id, project_id, flow_id, scenario, title, hypothesis, expected, actual,
            conclusion, status, target_ref, role_context, converted_ref,
            created_by, created_at, updated_at)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
    )
    .bind(&id)
    .bind(&project_id)
    .bind(clean(&request.flow_id, 80))
    .bind(&scenario)
    .bind(clean(&request.title, 300))
    .bind(clean(&request.hypothesis, 4000))
    .bind(clean(&request.expected, 4000))
    .bind(clean(&request.actual, 8000))
    .bind(&conclusion)
    .bind(&status)
    .bind(clean(&request.target_ref, 300))
    .bind(clean(&request.role_context, 300))
    .bind(clean(&request.converted_ref, 200))
    .bind(actor(&authenticated))
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await?;
    Ok(Json(json!({ "id": id, "overview": overview_payload(&state, &project_id).await? })))
}

pub async fn update_case(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, case_id)): Path<(String, String)>,
    Json(request): Json<CaseRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let (scenario, conclusion, status) = validate_case(&request)?;
    check_case_flow(&state, &project_id, request.flow_id.trim()).await?;
    let result = sqlx::query(
        r#"UPDATE logic_test_cases SET flow_id = ?, scenario = ?, title = ?,
             hypothesis = ?, expected = ?, actual = ?, conclusion = ?, status = ?,
             target_ref = ?, role_context = ?, converted_ref = ?, updated_at = ?
           WHERE id = ? AND project_id = ?"#,
    )
    .bind(clean(&request.flow_id, 80))
    .bind(&scenario)
    .bind(clean(&request.title, 300))
    .bind(clean(&request.hypothesis, 4000))
    .bind(clean(&request.expected, 4000))
    .bind(clean(&request.actual, 8000))
    .bind(&conclusion)
    .bind(&status)
    .bind(clean(&request.target_ref, 300))
    .bind(clean(&request.role_context, 300))
    .bind(clean(&request.converted_ref, 200))
    .bind(sqlite_time_now())
    .bind(&case_id)
    .bind(&project_id)
    .execute(state.db.pool())
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("用例不存在".into()));
    }
    Ok(Json(overview_payload(&state, &project_id).await?))
}

pub async fn delete_case(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, case_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let result = sqlx::query("DELETE FROM logic_test_cases WHERE id = ? AND project_id = ?")
        .bind(&case_id)
        .bind(&project_id)
        .execute(state.db.pool())
        .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("用例不存在".into()));
    }
    Ok(Json(overview_payload(&state, &project_id).await?))
}

#[derive(Debug, Deserialize, Default)]
pub struct GenerateRequest {
    #[serde(default)]
    flow_id: String,
    #[serde(default)]
    scenarios: Vec<String>,
    #[serde(default)]
    target_ref: String,
    #[serde(default)]
    role_context: String,
}

/// 按场景模板生成用例；同项目同链路同标题已存在则跳过（幂等，不重复刷）。
pub async fn generate_cases(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(request): Json<GenerateRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    check_case_flow(&state, &project_id, request.flow_id.trim()).await?;
    let wanted: Vec<&ScenarioDef> = if request.scenarios.is_empty() {
        SCENARIOS.iter().collect()
    } else {
        let mut list = Vec::new();
        for key in &request.scenarios {
            match scenario_by_key(key.trim()) {
                Some(s) => list.push(s),
                None => return Err(ApiError::BadRequest(format!("未知逻辑场景：{key}"))),
            }
        }
        list
    };
    // 目标引用优先人工填写，其次链路名 + 接口节点，最后占位说明。
    let mut target = clean(&request.target_ref, 300);
    if target.is_empty() && !request.flow_id.trim().is_empty() {
        let flow_name: Option<String> =
            sqlx::query_scalar("SELECT name FROM business_flows WHERE id = ?")
                .bind(request.flow_id.trim())
                .fetch_optional(state.db.pool())
                .await?;
        let endpoints = sqlx::query(
            "SELECT method, path FROM business_flow_nodes WHERE flow_id = ? AND kind = 'endpoint' ORDER BY sort_order, created_at LIMIT 3",
        )
        .bind(request.flow_id.trim())
        .fetch_all(state.db.pool())
        .await?;
        let paths: Vec<String> = endpoints
            .iter()
            .map(|r| {
                let method = r.get::<String, _>("method");
                let path = r.get::<String, _>("path");
                if method.is_empty() { path } else { format!("{method} {path}") }
            })
            .collect();
        target = match (flow_name, paths.is_empty()) {
            (Some(name), false) => format!("链路「{name}」（{}）", paths.join("、")),
            (Some(name), true) => format!("链路「{name}」"),
            _ => String::new(),
        };
    }
    if target.is_empty() {
        target = "目标业务接口（生成后请补具体接口）".into();
    }
    let mut created = 0i64;
    let mut skipped = 0i64;
    let now = sqlite_time_now();
    for scenario in wanted {
        for (title_tpl, hypothesis, expected) in scenario.templates {
            let title = clean(&title_tpl.replace("{target}", &target), 300);
            let exists: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM logic_test_cases WHERE project_id = ? AND flow_id = ? AND title = ?",
            )
            .bind(&project_id)
            .bind(clean(&request.flow_id, 80))
            .bind(&title)
            .fetch_one(state.db.pool())
            .await?;
            if exists > 0 {
                skipped += 1;
                continue;
            }
            sqlx::query(
                r#"INSERT INTO logic_test_cases
                   (id, project_id, flow_id, scenario, title, hypothesis, expected, actual,
                    conclusion, status, target_ref, role_context, converted_ref,
                    created_by, created_at, updated_at)
                   VALUES (?, ?, ?, ?, ?, ?, ?, '', 'pending', 'draft', ?, ?, '', ?, ?, ?)"#,
            )
            .bind(Uuid::new_v4().to_string())
            .bind(&project_id)
            .bind(clean(&request.flow_id, 80))
            .bind(scenario.key)
            .bind(&title)
            .bind(*hypothesis)
            .bind(*expected)
            .bind(&target)
            .bind(clean(&request.role_context, 300))
            .bind(actor(&authenticated))
            .bind(&now)
            .bind(&now)
            .execute(state.db.pool())
            .await?;
            created += 1;
        }
    }
    Ok(Json(json!({
        "created": created, "skipped": skipped,
        "overview": overview_payload(&state, &project_id).await?,
    })))
}

/// 用例转批量任务：建未确认授权的 pending 队列（沿用范围纪律，
/// 未补授权确认前不能启动），子任务文本含假设/预期与回填要求。
pub async fn convert_case_to_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, case_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    require(&authenticated.0, "tasks:write")?;
    let case = sqlx::query(
        "SELECT * FROM logic_test_cases WHERE id = ? AND project_id = ?",
    )
    .bind(&case_id)
    .bind(&project_id)
    .fetch_optional(state.db.pool())
    .await?
    .ok_or_else(|| ApiError::NotFound("用例不存在".into()))?;
    if case.get::<String, _>("status") == "converted_task"
        && !case.get::<String, _>("converted_ref").is_empty()
    {
        // 仅当队列仍存在才算已转；队列已删的存量孤儿允许重新转。
        let queue_exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM batch_task_queues WHERE id = ?",
        )
        .bind(case.get::<String, _>("converted_ref"))
        .fetch_one(state.db.pool())
        .await?;
        if queue_exists > 0 {
            return Err(ApiError::Conflict("该用例已转过批量任务".into()));
        }
    }
    let title = case.get::<String, _>("title");
    let message = format!(
        "业务逻辑假设验证：{title}\n场景：{}\n目标：{}\n角色上下文：{}\n假设：{}\n预期（安全行为）：{}\n要求：仅在已授权范围内验证；记录实际请求/响应与实际结果；完成后回填用例的实际结果与结论（确认/排除/无法判定），无实际证据不得下确认结论。",
        scenario_by_key(&case.get::<String, _>("scenario"))
            .map(|s| s.name)
            .unwrap_or("自定义"),
        case.get::<String, _>("target_ref"),
        case.get::<String, _>("role_context"),
        case.get::<String, _>("hypothesis"),
        case.get::<String, _>("expected"),
    );
    let queue_id = Uuid::new_v4().to_string();
    let now = sqlite_time_now();
    let acceptance = json!([{
        "id": "logic-case", "text": format!("用例「{title}」已回填实际结果与结论"),
        "achieved": false, "evidenceNote": "", "achievedBy": "", "achievedAt": "",
    }])
    .to_string();
    let mut tx = state.db.pool().begin().await?;
    sqlx::query(
        r#"INSERT INTO batch_task_queues
           (id, title, role, agent_mode, hitl_policy, schedule_mode, cron_expr,
            next_run_at, schedule_enabled, project_id, concurrency, status,
            created_at, current_index, owner_user_id, collection_id,
            authorized_targets, authorizer, authorization_confirmed,
            authorization_confirmed_by, authorization_confirmed_at, scope_hash,
            acceptance_items, time_budget_minutes, cost_budget_cents, cost_currency)
           VALUES (?, ?, '', 'single', '', 'manual', NULL, NULL, 1, ?, 1, 'pending',
                   ?, 0, ?, NULL, '[]', '', 0, '', '', '', ?, 0, 0, 'CNY')"#,
    )
    .bind(&queue_id)
    .bind(clean(&format!("逻辑用例：{title}"), 200))
    .bind(&project_id)
    .bind(&now)
    .bind(&authenticated.0.user.id)
    .bind(&acceptance)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO batch_tasks (id, queue_id, message, status) VALUES (?, ?, ?, 'pending')")
        .bind(Uuid::new_v4().to_string())
        .bind(&queue_id)
        .bind(&message)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT OR IGNORE INTO rbac_resource_assignments (id, user_id, resource_type, resource_id, created_at)
         VALUES (?, ?, 'batch_task', ?, ?)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(&authenticated.0.user.id)
    .bind(&queue_id)
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE logic_test_cases SET status = 'converted_task', converted_ref = ?, updated_at = ? WHERE id = ?",
    )
    .bind(&queue_id)
    .bind(&now)
    .bind(&case_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({
        "queue_id": queue_id,
        "note": "已创建待授权确认的批量任务队列；补齐授权范围并确认后才能启动。",
        "overview": overview_payload(&state, &project_id).await?,
    })))
}

/* ---------------- 检查清单标记 ---------------- */

#[derive(Debug, Deserialize, Default)]
pub struct CheckMarkRequest {
    #[serde(default)]
    scenario: String,
    #[serde(default)]
    item_key: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    note: String,
}

pub async fn put_checklist_mark(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(request): Json<CheckMarkRequest>,
) -> Result<Json<Value>, ApiError> {
    guard_project(&state, &authenticated, &project_id, true).await?;
    let scenario = scenario_by_key(request.scenario.trim())
        .ok_or_else(|| ApiError::BadRequest("未知逻辑场景".into()))?;
    if !scenario
        .checklist
        .iter()
        .any(|(key, _)| *key == request.item_key.trim())
    {
        return Err(ApiError::BadRequest("检查条目不存在".into()));
    }
    let status = clean(&request.status, 20);
    if !CHECK_STATUSES.contains(&status.as_str()) {
        return Err(ApiError::BadRequest(
            "状态须为 untested/tested/issue_found/not_applicable".into(),
        ));
    }
    let note = clean(&request.note, 1000);
    if status == "not_applicable" && note.is_empty() {
        return Err(ApiError::BadRequest("标记不适用必须填写说明".into()));
    }
    if status == "issue_found" && note.is_empty() {
        return Err(ApiError::BadRequest("标记发现问题必须填写说明（证据/用例引用）".into()));
    }
    if status == "untested" {
        sqlx::query(
            "DELETE FROM logic_checklist_marks WHERE project_id = ? AND scenario = ? AND item_key = ?",
        )
        .bind(&project_id)
        .bind(scenario.key)
        .bind(request.item_key.trim())
        .execute(state.db.pool())
        .await?;
    } else {
        sqlx::query(
            r#"INSERT INTO logic_checklist_marks
               (project_id, scenario, item_key, status, note, marked_by, marked_at)
               VALUES (?, ?, ?, ?, ?, ?, ?)
               ON CONFLICT(project_id, scenario, item_key)
               DO UPDATE SET status = excluded.status, note = excluded.note,
                             marked_by = excluded.marked_by, marked_at = excluded.marked_at"#,
        )
        .bind(&project_id)
        .bind(scenario.key)
        .bind(request.item_key.trim())
        .bind(&status)
        .bind(&note)
        .bind(actor(&authenticated))
        .bind(sqlite_time_now())
        .execute(state.db.pool())
        .await?;
    }
    Ok(Json(overview_payload(&state, &project_id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_paths_finds_api_paths_and_skips_static() {
        let paths = extract_paths(
            "GET https://example.com/api/orders/123?id=1 然后 POST /api/pay/confirm，\
             页面 /static/app.js 与 /api/orders/123 重复",
        );
        assert_eq!(paths, vec!["/api/orders/123", "/api/pay/confirm"]);
    }

    #[test]
    fn scenarios_cover_six_logic_categories_with_checklist() {
        assert_eq!(SCENARIOS.len(), 6);
        for scenario in SCENARIOS {
            assert_eq!(scenario.checklist.len(), 3, "{}", scenario.key);
            assert!(!scenario.templates.is_empty(), "{}", scenario.key);
        }
        let keys: Vec<&str> = SCENARIOS.iter().map(|s| s.key).collect();
        assert_eq!(
            keys,
            vec![
                "privilege_escalation",
                "flow_bypass",
                "amount_tampering",
                "duplicate_submit",
                "state_tampering",
                "tenant_isolation"
            ]
        );
    }

    #[test]
    fn case_conclusion_requires_actual() {
        let mut request = CaseRequest {
            scenario: "flow_bypass".into(),
            title: "跳步".into(),
            hypothesis: "可跳过支付".into(),
            conclusion: "confirmed".into(),
            ..Default::default()
        };
        assert!(validate_case(&request).is_err());
        request.actual = "直达完成接口返回 200".into();
        assert!(validate_case(&request).is_ok());
    }
}
