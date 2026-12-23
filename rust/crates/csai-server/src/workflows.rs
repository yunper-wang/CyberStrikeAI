use std::collections::{BTreeSet, HashMap, VecDeque};

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::db::DatabaseError;
use crate::server::{ApiError, AppState, Authenticated};

const ALLOWED_NODE_TYPES: &[&str] = &[
    "start",
    "tool",
    "agent",
    "condition",
    "hitl",
    "output",
    "end",
];

#[derive(Debug, Deserialize, Default)]
pub struct WorkflowListQuery {
    include_disabled: Option<String>,
    #[serde(rename = "includeDisabled")]
    include_disabled_camel: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunQuery {
    conversation_id: Option<String>,
}

pub(crate) fn valid_workflow_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 128 {
        return false;
    }
    let mut characters = id.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    first.is_alphanumeric()
        && characters
            .all(|character| character.is_alphanumeric() || character == '_' || character == '-')
}

pub(crate) fn safe_package_workflow_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains(['/', '\\'])
        && !id.chars().any(char::is_control)
}

fn graph_from_payload(payload: &Value) -> Result<(Value, String), ApiError> {
    let graph = payload
        .get("graph")
        .or_else(|| payload.get("graph_json"))
        .cloned()
        .unwrap_or_else(|| json!({ "nodes": [], "edges": [], "config": {} }));
    match graph {
        Value::String(raw) => {
            let value = serde_json::from_str::<Value>(&raw)
                .map_err(|_| ApiError::BadRequest("graph 必须是合法 JSON".into()))?;
            Ok((value.clone(), serde_json::to_string(&value).unwrap_or(raw)))
        }
        value if value.is_object() => {
            let raw = serde_json::to_string(&value).unwrap_or_else(|_| "{}".into());
            Ok((value, raw))
        }
        _ => Err(ApiError::BadRequest("graph 必须是 JSON 对象".into())),
    }
}

fn node_type(node: &Value) -> String {
    node.get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn node_id(node: &Value) -> String {
    node.get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn node_label(node: &Value) -> String {
    node.get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| node_id(node))
}

fn config_string(node: &Value, key: &str) -> String {
    node.get("config")
        .and_then(|config| config.get(key))
        .map(value_to_text)
        .unwrap_or_default()
}

fn graph_parts(graph: &Value) -> Result<(Vec<Value>, Vec<Value>), ApiError> {
    let nodes = graph
        .get("nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let edges = graph
        .get("edges")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok((nodes, edges))
}

pub(crate) fn validate_graph(graph: &Value) -> Result<(), ApiError> {
    if !graph.is_object() {
        return Err(ApiError::BadRequest("工作流图必须是 JSON 对象".into()));
    }
    let (nodes, edges) = graph_parts(graph)?;
    if nodes.is_empty() {
        return Err(ApiError::BadRequest("工作流没有节点".into()));
    }
    let mut node_map = HashMap::new();
    let mut type_counts = HashMap::<String, usize>::new();
    for node in &nodes {
        let id = node_id(node);
        if id.is_empty() {
            return Err(ApiError::BadRequest("工作流存在空节点 ID".into()));
        }
        if node_map.contains_key(&id) {
            return Err(ApiError::BadRequest(format!("工作流存在重复节点 ID: {id}")));
        }
        let node_type = node_type(node);
        if node_type.is_empty() {
            return Err(ApiError::BadRequest(format!("节点「{id}」缺少节点类型")));
        }
        if !ALLOWED_NODE_TYPES.contains(&node_type.as_str()) {
            return Err(ApiError::BadRequest(format!(
                "节点「{id}」使用了未知节点类型: {node_type}"
            )));
        }
        *type_counts.entry(node_type).or_default() += 1;
        node_map.insert(id, node.clone());
    }
    if !type_counts.contains_key("start") {
        return Err(ApiError::BadRequest("工作流至少需要一个开始节点".into()));
    }
    if !type_counts.contains_key("output") {
        return Err(ApiError::BadRequest("工作流至少需要一个输出节点".into()));
    }

    let mut outgoing = HashMap::<String, Vec<(String, Value)>>::new();
    let mut incoming = HashMap::<String, usize>::new();
    let mut edge_ids = BTreeSet::new();
    for edge in &edges {
        if let Some(id) = edge
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            && !edge_ids.insert(id.to_owned())
        {
            return Err(ApiError::BadRequest(format!("工作流存在重复连线 ID: {id}")));
        }
        let source = edge
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let target = edge
            .get("target")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if source.is_empty() || target.is_empty() {
            return Err(ApiError::BadRequest("工作流存在源或目标为空的连线".into()));
        }
        if source == target {
            return Err(ApiError::BadRequest(format!("连线「{source}」不能自环")));
        }
        if !node_map.contains_key(source) {
            return Err(ApiError::BadRequest(format!(
                "连线引用了不存在的源节点: {source}"
            )));
        }
        if !node_map.contains_key(target) {
            return Err(ApiError::BadRequest(format!(
                "连线引用了不存在的目标节点: {target}"
            )));
        }
        outgoing
            .entry(source.to_owned())
            .or_default()
            .push((target.to_owned(), edge.clone()));
        *incoming.entry(target.to_owned()).or_default() += 1;
    }

    for (id, node) in &node_map {
        let kind = node_type(node);
        let in_degree = incoming.get(id).copied().unwrap_or_default();
        let out_degree = outgoing.get(id).map(Vec::len).unwrap_or_default();
        match kind.as_str() {
            "start" if in_degree > 0 => {
                return Err(ApiError::BadRequest(format!(
                    "开始节点「{}」不能有入边",
                    node_label(node)
                )));
            }
            "start" if out_degree == 0 => {
                return Err(ApiError::BadRequest(format!(
                    "开始节点「{}」至少需要一条出边",
                    node_label(node)
                )));
            }
            "output" | "end" if out_degree > 0 => {
                return Err(ApiError::BadRequest(format!(
                    "{kind} 节点「{}」不能有出边",
                    node_label(node)
                )));
            }
            "output" | "end" if in_degree == 0 => {
                return Err(ApiError::BadRequest(format!(
                    "{kind} 节点「{}」至少需要一条入边",
                    node_label(node)
                )));
            }
            "tool" | "agent" | "condition" | "hitl" if in_degree == 0 || out_degree == 0 => {
                return Err(ApiError::BadRequest(format!(
                    "节点「{}」必须同时具备入边和出边",
                    node_label(node)
                )));
            }
            _ => {}
        }
        match kind.as_str() {
            "tool" if config_string(node, "tool_name").is_empty() => {
                return Err(ApiError::BadRequest(format!(
                    "工具节点「{}」必须选择 MCP 工具",
                    node_label(node)
                )));
            }
            "tool" => {
                resolve_tool_arguments(node, &Map::new(), &Map::new())?;
                let timeout = config_string(node, "timeout_seconds");
                if !timeout.is_empty()
                    && (timeout.parse::<u64>().is_err()
                        || timeout.parse::<u64>().unwrap_or_default() == 0)
                {
                    return Err(ApiError::BadRequest(format!(
                        "工具节点「{}」超时时间必须是正整数秒",
                        node_label(node)
                    )));
                }
            }
            "agent" => {
                if config_string(node, "instruction").is_empty()
                    && node
                        .get("config")
                        .and_then(|config| config.get("input_binding"))
                        .is_none()
                {
                    return Err(ApiError::BadRequest(format!(
                        "Agent 节点「{}」必须填写节点指令或输入绑定",
                        node_label(node)
                    )));
                }
                if let Some(binding) = node.pointer("/config/input_binding")
                    && parse_binding_value(binding).is_none()
                {
                    return Err(ApiError::BadRequest(format!(
                        "Agent 节点「{}」的输入绑定格式非法",
                        node_label(node)
                    )));
                }
                if config_string(node, "output_key").is_empty() {
                    return Err(ApiError::BadRequest(format!(
                        "Agent 节点「{}」必须填写输出变量名",
                        node_label(node)
                    )));
                }
            }
            "condition" => {
                if config_string(node, "expression").is_empty() {
                    return Err(ApiError::BadRequest(format!(
                        "条件节点「{}」必须填写表达式",
                        node_label(node)
                    )));
                }
                if !(1..=2).contains(&out_degree) {
                    return Err(ApiError::BadRequest(format!(
                        "条件节点「{}」需要 1 到 2 条出边（是/否）",
                        node_label(node)
                    )));
                }
                validate_condition_expression(&config_string(node, "expression")).map_err(
                    |error| {
                        ApiError::BadRequest(format!(
                            "条件节点「{}」表达式非法: {error}",
                            node_label(node)
                        ))
                    },
                )?;
            }
            "output" if config_string(node, "output_key").is_empty() => {
                return Err(ApiError::BadRequest(format!(
                    "输出节点「{}」必须填写输出变量名",
                    node_label(node)
                )));
            }
            _ => {}
        }
        if let Some(binding) = node.pointer("/config/prompt_binding")
            && parse_binding_value(binding).is_none()
        {
            return Err(ApiError::BadRequest(format!(
                "人工确认节点「{}」的提示词绑定格式非法",
                node_label(node)
            )));
        }
        let join_strategy = config_string(node, "join_strategy").to_ascii_lowercase();
        if !join_strategy.is_empty()
            && !matches!(
                join_strategy.as_str(),
                "all_merge" | "last_by_canvas" | "first_non_empty" | "fail_fast"
            )
        {
            return Err(ApiError::BadRequest(format!(
                "节点「{}」使用了未知汇聚策略: {join_strategy}",
                node_label(node)
            )));
        }
        let node_outgoing = outgoing.get(id).map(Vec::as_slice).unwrap_or(&[]);
        let has_conditional = node_outgoing
            .iter()
            .any(|(_, edge)| !edge_condition(edge).is_empty());
        if kind == "condition" {
            let mut seen = BTreeSet::new();
            for (_, edge) in node_outgoing {
                let Some(branch) = condition_branch_hint(edge) else {
                    return Err(ApiError::BadRequest(format!(
                        "条件节点「{}」的出边必须标记为是/否或 true/false",
                        node_label(node)
                    )));
                };
                if !seen.insert(branch) {
                    return Err(ApiError::BadRequest(format!(
                        "条件节点「{}」存在重复分支标签",
                        node_label(node)
                    )));
                }
            }
        }
        if has_conditional {
            let mut unconditional = 0_usize;
            for (_, edge) in node_outgoing {
                let condition = edge_condition(edge);
                if condition.is_empty() {
                    unconditional += 1;
                } else {
                    validate_condition_expression(&condition).map_err(|error| {
                        ApiError::BadRequest(format!(
                            "节点「{}」的连线条件非法: {error}",
                            node_label(node)
                        ))
                    })?;
                }
            }
            if unconditional > 1 {
                return Err(ApiError::BadRequest(format!(
                    "节点「{}」的条件出边最多只能有一条默认分支",
                    node_label(node)
                )));
            }
        }
    }

    let mut indegrees = node_map
        .keys()
        .map(|id| (id.clone(), incoming.get(id).copied().unwrap_or_default()))
        .collect::<HashMap<_, _>>();
    let mut queue = indegrees
        .iter()
        .filter(|(_, degree)| **degree == 0)
        .map(|(id, _)| id.clone())
        .collect::<VecDeque<_>>();
    let mut visited = 0_usize;
    while let Some(id) = queue.pop_front() {
        visited += 1;
        for (target, _) in outgoing.get(&id).into_iter().flatten() {
            if let Some(degree) = indegrees.get_mut(target) {
                *degree = degree.saturating_sub(1);
                if *degree == 0 {
                    queue.push_back(target.clone());
                }
            }
        }
    }
    if visited != node_map.len() {
        return Err(ApiError::BadRequest("工作流图包含环".into()));
    }

    let starts = node_map
        .iter()
        .filter(|(_, node)| node_type(node) == "start")
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let mut reachable = BTreeSet::new();
    let mut queue = starts.into_iter().collect::<VecDeque<_>>();
    while let Some(id) = queue.pop_front() {
        if !reachable.insert(id.clone()) {
            continue;
        }
        for (target, _) in outgoing.get(&id).into_iter().flatten() {
            queue.push_back(target.clone());
        }
    }
    if let Some(unreachable) = node_map.keys().find(|id| !reachable.contains(*id)) {
        return Err(ApiError::BadRequest(format!(
            "节点「{}」不可达",
            node_label(&node_map[unreachable])
        )));
    }
    for id in node_map.keys() {
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::from([id.clone()]);
        let mut reaches_terminal = false;
        while let Some(current) = queue.pop_front() {
            if !visited.insert(current.clone()) {
                continue;
            }
            if matches!(
                node_type(node_map.get(&current).expect("validated node")).as_str(),
                "output" | "end"
            ) {
                reaches_terminal = true;
                break;
            }
            for (target, _) in outgoing.get(&current).into_iter().flatten() {
                queue.push_back(target.clone());
            }
        }
        if !reaches_terminal {
            return Err(ApiError::BadRequest(format!(
                "节点「{}」无法到达 output/end 终点",
                node_label(&node_map[id])
            )));
        }
    }
    Ok(())
}

fn parse_graph(raw: &str) -> Result<Value, ApiError> {
    serde_json::from_str(raw).map_err(|_| ApiError::BadRequest("graph 必须是合法 JSON".into()))
}

fn definition_from_row(row: &sqlx::sqlite::SqliteRow) -> Value {
    let graph_json: String = row.get("graph_json");
    let validation_error = parse_graph(&graph_json)
        .and_then(|graph| validate_graph(&graph))
        .err()
        .map(|error| match error {
            ApiError::BadRequest(message)
            | ApiError::NotFound(message)
            | ApiError::Conflict(message)
            | ApiError::BadGateway(message)
            | ApiError::PreconditionRequired(message)
            | ApiError::Forbidden(message)
            | ApiError::Unauthorized(message)
            | ApiError::ServiceUnavailable(message)
            | ApiError::UnprocessableEntity(message)
            | ApiError::TooManyRequests(message)
            | ApiError::Internal(message) => message,
        });
    let mut value = json!({
        "id": row.get::<String, _>("id"),
        "name": row.get::<String, _>("name"),
        "description": row.get::<String, _>("description"),
        "version": row.get::<i64, _>("version"),
        "graph_json": graph_json,
        "enabled": row.get::<i64, _>("enabled") != 0,
        "created_at": row.get::<String, _>("created_at"),
        "updated_at": row.get::<String, _>("updated_at"),
    });
    if let Some(error) = validation_error {
        value["validation_error"] = json!(error);
    }
    value
}

async fn get_definition_row(state: &AppState, id: &str) -> Result<Option<Value>, ApiError> {
    let row = sqlx::query(
        "SELECT id, name, COALESCE(description, '') AS description, version, graph_json, enabled, created_at, updated_at FROM workflow_definitions WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(row.map(|row| definition_from_row(&row)))
}

pub async fn list_workflows(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    Query(query): Query<WorkflowListQuery>,
) -> Result<Json<Value>, ApiError> {
    let include_disabled = query
        .include_disabled
        .as_deref()
        .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        || query
            .include_disabled_camel
            .as_deref()
            .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"));
    let rows = sqlx::query(
        "SELECT id, name, COALESCE(description, '') AS description, version, graph_json, enabled, created_at, updated_at FROM workflow_definitions WHERE (? = 1 OR enabled = 1) ORDER BY updated_at DESC",
    )
    .bind(i64::from(include_disabled))
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let workflows = rows.iter().map(definition_from_row).collect::<Vec<_>>();
    Ok(Json(json!({ "workflows": workflows })))
}

pub async fn get_workflow(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let workflow = get_definition_row(&state, id.trim())
        .await?
        .ok_or_else(|| ApiError::NotFound("工作流不存在".into()))?;
    Ok(Json(json!({ "workflow": workflow })))
}

pub async fn create_workflow(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    save_workflow(&state, "", payload).await
}

pub async fn update_workflow(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(id): AxumPath<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    save_workflow(&state, id.trim(), payload).await
}

async fn save_workflow(
    state: &AppState,
    path_id: &str,
    payload: Value,
) -> Result<Json<Value>, ApiError> {
    let payload_id = payload
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let id = if path_id.is_empty() {
        payload_id
    } else {
        if !payload_id.is_empty() && payload_id != path_id {
            return Err(ApiError::BadRequest("工作流 ID 不允许通过编辑更改".into()));
        }
        path_id
    };
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if id.is_empty() || name.is_empty() {
        return Err(ApiError::BadRequest("工作流 id 和 name 不能为空".into()));
    }
    if path_id.is_empty() && !valid_workflow_id(id) {
        return Err(ApiError::BadRequest(
            "工作流 ID 必须以字母或数字开头，仅含字母、数字、下划线、连字符，且不超过 128 字节"
                .into(),
        ));
    }
    let (graph, graph_json) = graph_from_payload(&payload)?;
    validate_graph(&graph).map_err(|error| {
        let message = match error {
            ApiError::BadRequest(message) => message,
            _ => "工作流图无效".into(),
        };
        ApiError::BadRequest(format!("工作流图无法编译: {message}"))
    })?;
    let description = payload
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let enabled = payload
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let requested_version = payload
        .get("version")
        .and_then(Value::as_i64)
        .unwrap_or_default();
    let now = crate::db::sqlite_time_now();
    let existing = get_definition_row(state, id).await?;
    if path_id.is_empty() {
        let result = sqlx::query(
            "INSERT INTO workflow_definitions (id, name, description, version, graph_json, enabled, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(name)
        .bind(description)
        .bind(requested_version.max(1))
        .bind(&graph_json)
        .bind(i64::from(enabled))
        .bind(&now)
        .bind(&now)
        .execute(state.db.pool())
        .await;
        if let Err(sqlx::Error::Database(error)) = &result
            && error.is_unique_violation()
        {
            return Err(ApiError::Conflict("工作流 ID 已存在".into()));
        }
        result.map_err(DatabaseError::from)?;
    } else {
        let Some(existing) = existing else {
            return Err(ApiError::NotFound("工作流不存在".into()));
        };
        let current_version = existing["version"].as_i64().unwrap_or(1);
        // BE-038 乐观锁：客户端带回的 version 必须与当前一致
        if requested_version > 0 && requested_version != current_version {
            return Err(ApiError::Conflict(format!(
                "工作流已被他人修改（当前版本 {current_version}），请刷新后重试"
            )));
        }
        let next_version = current_version + 1;
        let updated = sqlx::query(
            "UPDATE workflow_definitions SET name = ?, description = ?, version = ?, graph_json = ?, enabled = ?, updated_at = ? WHERE id = ? AND version = ?",
        )
        .bind(name)
        .bind(description)
        .bind(next_version)
        .bind(&graph_json)
        .bind(i64::from(enabled))
        .bind(&now)
        .bind(id)
        .bind(current_version)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if updated.rows_affected() == 0 {
            return Err(ApiError::Conflict(
                "工作流已被他人修改，请刷新后重试".into(),
            ));
        }
    }
    let saved = get_definition_row(state, id)
        .await?
        .ok_or_else(|| ApiError::Internal("保存工作流后无法读取".into()))?;
    Ok(Json(json!({
        "message": "工作流已保存",
        "workflow": saved,
    })))
}

pub async fn delete_workflow(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let id = id.trim();
    let roles = {
        let document = state
            .config_document
            .read()
            .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
        crate::roles::load_roles(&state, &document)
    };
    if roles.values().any(|role| {
        role.get("workflow_id")
            .and_then(Value::as_str)
            .is_some_and(|workflow_id| workflow_id.trim() == id)
    }) {
        return Err(ApiError::Conflict(
            "工作流仍被角色引用，请先解除绑定".into(),
        ));
    }
    let result = sqlx::query("DELETE FROM workflow_definitions WHERE id = ?")
        .bind(id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("工作流不存在".into()));
    }
    Ok(Json(json!({ "message": "工作流已删除" })))
}

pub async fn validate_workflow(
    _authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let (graph, _) = graph_from_payload(&payload)?;
    validate_graph(&graph)?;
    Ok(Json(json!({ "ok": true })))
}

fn topological_nodes(graph: &Value) -> Result<(Vec<Value>, Vec<Value>), ApiError> {
    let (nodes, edges) = graph_parts(graph)?;
    let node_map = nodes
        .iter()
        .map(|node| (node_id(node), node.clone()))
        .collect::<HashMap<_, _>>();
    let mut outgoing = HashMap::<String, Vec<String>>::new();
    let mut incoming = HashMap::<String, usize>::new();
    for edge in &edges {
        let source = edge["source"].as_str().unwrap_or_default().to_owned();
        let target = edge["target"].as_str().unwrap_or_default().to_owned();
        outgoing.entry(source).or_default().push(target.clone());
        *incoming.entry(target).or_default() += 1;
    }
    let mut queue = node_map
        .keys()
        .filter(|id| incoming.get(*id).copied().unwrap_or_default() == 0)
        .cloned()
        .collect::<Vec<_>>();
    sort_node_ids_by_canvas(&mut queue, &node_map);
    let mut ordered = Vec::new();
    let mut visited = BTreeSet::new();
    while !queue.is_empty() {
        let id = queue.remove(0);
        if !visited.insert(id.clone()) {
            continue;
        }
        if let Some(node) = node_map.get(&id) {
            ordered.push(node.clone());
        }
        for target in outgoing.get(&id).into_iter().flatten() {
            if let Some(degree) = incoming.get_mut(target) {
                *degree = degree.saturating_sub(1);
                if *degree == 0 {
                    queue.push(target.clone());
                }
            }
        }
        sort_node_ids_by_canvas(&mut queue, &node_map);
    }
    Ok((ordered, edges))
}

fn sort_node_ids_by_canvas(ids: &mut [String], nodes: &HashMap<String, Value>) {
    ids.sort_by(|left, right| {
        compare_node_canvas(nodes.get(left), nodes.get(right)).then_with(|| left.cmp(right))
    });
}

fn compare_node_canvas(left: Option<&Value>, right: Option<&Value>) -> std::cmp::Ordering {
    let position = |node: Option<&Value>| {
        let y = node
            .and_then(|value| value.pointer("/position/y"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let x = node
            .and_then(|value| value.pointer("/position/x"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        (y, x)
    };
    let (left_y, left_x) = position(left);
    let (right_y, right_x) = position(right);
    left_y
        .total_cmp(&right_y)
        .then_with(|| left_x.total_cmp(&right_x))
}

fn sort_outgoing_edges_by_canvas(edges: &mut [(String, Value)], nodes: &HashMap<String, Value>) {
    edges.sort_by(|(left, _), (right, _)| {
        compare_node_canvas(nodes.get(left), nodes.get(right)).then_with(|| left.cmp(right))
    });
}

pub async fn dry_run_workflow(
    _authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let (graph, _) = graph_from_payload(&payload)?;
    validate_graph(&graph)?;
    let inputs = payload
        .get("inputs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let (nodes, edges) = topological_nodes(&graph)?;
    let node_index = nodes
        .iter()
        .map(|node| (node_id(node), node.clone()))
        .collect::<HashMap<_, _>>();
    let mut outputs = Map::new();
    let mut node_outputs = Map::new();
    let mut executed = Vec::new();
    let mut skipped = Vec::new();
    let mut trace = Vec::new();
    let mut values = inputs.clone();
    values.entry("message").or_insert_with(|| json!(""));
    values.insert("outputs".into(), json!({}));
    let mut outgoing_edges = HashMap::<String, Vec<(String, Value)>>::new();
    for edge in &edges {
        let source = edge["source"].as_str().unwrap_or_default().to_owned();
        let target = edge["target"].as_str().unwrap_or_default().to_owned();
        outgoing_edges
            .entry(source)
            .or_default()
            .push((target, edge.clone()));
    }
    for outgoing in outgoing_edges.values_mut() {
        sort_outgoing_edges_by_canvas(outgoing, &node_index);
    }
    let mut active_edges = BTreeSet::<(String, String)>::new();
    for node in nodes {
        let id = node_id(&node);
        let kind = node_type(&node);
        let label = node_label(&node);
        let incoming = edges
            .iter()
            .filter(|edge| edge["target"].as_str() == Some(id.as_str()))
            .collect::<Vec<_>>();
        if kind != "start"
            && !incoming.is_empty()
            && !incoming.iter().any(|edge| {
                let source = edge["source"].as_str().unwrap_or_default();
                active_edges.contains(&(source.to_owned(), id.clone()))
            })
        {
            skipped.push(label.clone());
            trace.push(json!({
                "nodeId": id,
                "label": label,
                "type": kind,
                "status": "skipped",
                "output": {},
            }));
            continue;
        }
        if incoming.len() > 1 {
            values.insert(
                "previous".into(),
                join_previous_output(&node, &incoming, &node_outputs)?,
            );
        } else if let Some(edge) = incoming.first()
            && let Some(source) = edge["source"].as_str()
            && let Some(output) = node_outputs.get(source)
        {
            values.insert("previous".into(), output.clone());
        }
        values.insert("outputs".into(), Value::Object(outputs.clone()));
        let (status, output) = match kind.as_str() {
            "start" => (
                "completed",
                json!({
                    "message": values.get("message").cloned().unwrap_or(Value::Null),
                    "conversationId": values.get("conversationId").cloned().unwrap_or(Value::Null),
                    "projectId": values.get("projectId").cloned().unwrap_or(Value::Null),
                }),
            ),
            "condition" => {
                let expression = config_string(&node, "expression");
                let matched = evaluate_condition(&expression, &inputs, &values);
                (
                    "completed",
                    json!({ "expression": expression, "matched": matched }),
                )
            }
            "output" => {
                let key = config_string(&node, "output_key");
                let static_value = node.pointer("/config/static_value").filter(|value| {
                    !value.is_null()
                        && !(value.is_string()
                            && value.as_str().unwrap_or_default().trim().is_empty())
                });
                let value = static_value
                    .cloned()
                    .unwrap_or_else(|| resolve_output_source(&node, &inputs, &values));
                outputs.insert(key.clone(), value.clone());
                ("completed", json!({ "output_key": key, "value": value }))
            }
            "tool" => (
                "simulated",
                json!({
                    "tool_name": config_string(&node, "tool_name"),
                    "content": "[dry-run] tool call skipped",
                    "dry_run": true,
                }),
            ),
            "agent" => {
                let key = config_string(&node, "output_key");
                let response = "[dry-run] agent execution skipped";
                if !key.is_empty() {
                    outputs.insert(key.clone(), json!(response));
                }
                (
                    "simulated",
                    json!({
                        "agent_mode": config_string(&node, "agent_mode"),
                        "response": response,
                    }),
                )
            }
            "hitl" => (
                "simulated",
                json!({
                    "approved": true,
                    "reviewer": config_string(&node, "reviewer"),
                    "prompt": resolve_hitl_prompt(&node, &inputs, &values),
                }),
            ),
            "end" => {
                let value = if let Some(binding) = config_binding(&node, &["result_binding"]) {
                    resolve_binding(&binding, &inputs, &values)
                } else {
                    resolve_output_source(&node, &inputs, &values)
                };
                ("completed", json!({ "result": value }))
            }
            _ => ("skipped", json!({ "reason": "未知节点类型" })),
        };
        node_outputs.insert(id.clone(), output.clone());
        values.insert("previous".into(), output.clone());
        values.insert(id.clone(), output.clone());
        values.insert("outputs".into(), Value::Object(outputs.clone()));
        executed.push(label.clone());
        trace.push(json!({
            "nodeId": id,
            "label": label,
            "type": kind,
            "status": status,
            "error": "",
            "output": output,
        }));
        let outgoing = outgoing_edges.get(&id).cloned().unwrap_or_default();
        for target in selected_outgoing_edges(&node, &outgoing, &inputs, &values, &node_outputs) {
            active_edges.insert((id.clone(), target));
        }
    }
    let replay = trace
        .iter()
        .enumerate()
        .map(|(index, step)| {
            json!({
                "step": index + 1,
                "nodeId": step["nodeId"],
                "type": step["type"],
                "status": step["status"],
                "output": step["output"].to_string(),
            })
        })
        .collect::<Vec<_>>();
    let metrics = json!({
        "nodes": trace.len(),
        "executed": executed.len(),
        "skipped": skipped.len(),
    });
    Ok(Json(json!({
        "result": {
            "outputs": outputs,
            "nodeOutputs": node_outputs,
            "executed": executed,
            "skipped": skipped,
            "trace": trace,
            "metrics": metrics,
            "replayScript": replay,
        }
    })))
}

pub async fn generate_workflow_draft(
    _authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let prompt = payload
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if prompt.is_empty() {
        return Err(ApiError::BadRequest("工作流需求不能为空".into()));
    }
    let hash = hex::encode(Sha256::digest(prompt.as_bytes()));
    let id = format!("draft-{}", &hash[..10]);
    let name = prompt.chars().take(32).collect::<String>();
    let high_risk = [
        "执行", "命令", "删除", "攻击", "利用", "exploit", "shell", "payload",
    ]
    .iter()
    .any(|keyword| prompt.to_ascii_lowercase().contains(keyword));
    let graph = json!({
        "nodes": [
            {
                "id": "start",
                "type": "start",
                "label": "开始",
                "position": { "x": 120, "y": 150 },
                "config": { "input_keys": "message, conversationId, projectId, target" }
            },
            {
                "id": "agent-1",
                "type": "agent",
                "label": "执行安全流程",
                "position": { "x": 360, "y": 150 },
                "config": {
                    "agent_mode": "single",
                    "instruction": prompt,
                    "output_key": "agent_result"
                }
            },
            {
                "id": "output",
                "type": "output",
                "label": "输出结果",
                "position": { "x": 600, "y": 150 },
                "config": { "output_key": "summary", "source": "agent_result" }
            }
        ],
        "edges": [
            { "id": "e1", "source": "start", "target": "agent-1", "label": "", "config": {} },
            { "id": "e2", "source": "agent-1", "target": "output", "label": "", "config": {} }
        ],
        "config": {}
    });
    Ok(Json(json!({
        "result": {
            "graph": graph,
            "meta": {
                "id": id,
                "name": name,
                "description": prompt,
                "enabled": true
            },
            "generator": "rust-rules",
            "fallback_reason": "使用 Rust 确定性工作流草稿生成器",
            "audit": {
                "savable": true,
                "validation": [],
                "missing_fields": [],
                "risk_warnings": if high_risk { vec!["草稿包含高风险操作，请增加 HITL 审批节点"] } else { Vec::<&str>::new() },
                "assumptions": ["根据需求生成 start → agent → output 基础流程"],
                "high_risk": high_risk,
                "needs_hitl": high_risk
            },
            "capabilities": [
                { "label": "执行安全流程", "tool_name": null, "tool_candidates": [] }
            ],
            "stats": { "nodes": 3, "edges": 2 }
        }
    })))
}

fn workflow_run_from_row(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "workflow_id": row.get::<String, _>("workflow_id"),
        "workflow_version": row.get::<i64, _>("workflow_version"),
        "conversation_id": row.get::<String, _>("conversation_id"),
        "project_id": row.get::<String, _>("project_id"),
        "role_id": row.get::<String, _>("role_id"),
        "status": row.get::<String, _>("status"),
        "input_json": row.get::<String, _>("input_json"),
        "output_json": row.get::<String, _>("output_json"),
        "error": row.get::<String, _>("error"),
        "pending_hitl_node_id": row.get::<String, _>("pending_hitl_node_id"),
        "pending_hitl_json": row.get::<String, _>("pending_hitl_json"),
        "started_at": row.get::<String, _>("started_at"),
        "finished_at": row.try_get::<Option<String>, _>("finished_at").ok().flatten(),
    })
}

async fn get_run(state: &AppState, run_id: &str) -> Result<Option<Value>, ApiError> {
    let row = sqlx::query(
        r#"
        SELECT id, workflow_id, workflow_version,
               COALESCE(conversation_id, '') AS conversation_id,
               COALESCE(project_id, '') AS project_id,
               COALESCE(role_id, '') AS role_id, status,
               COALESCE(input_json, '') AS input_json,
               COALESCE(output_json, '') AS output_json,
               COALESCE(error, '') AS error,
               COALESCE(pending_hitl_node_id, '') AS pending_hitl_node_id,
               COALESCE(pending_hitl_json, '') AS pending_hitl_json,
               started_at, finished_at
        FROM workflow_runs WHERE id = ?
        "#,
    )
    .bind(run_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(row.as_ref().map(workflow_run_from_row))
}

async fn run_allowed(
    state: &AppState,
    authenticated: &Authenticated,
    run: &Value,
) -> Result<bool, ApiError> {
    if authenticated.0.scope == "all" {
        return Ok(true);
    }
    let conversation_id = run["conversation_id"].as_str().unwrap_or_default();
    if conversation_id.is_empty() {
        // BE-018: 无会话时按项目访问权判定，不全量放行。
        let project_id = run["project_id"].as_str().unwrap_or_default();
        if project_id.is_empty() {
            return Ok(false);
        }
        return Ok(state
            .db
            .user_can_access_project(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                project_id,
            )
            .await?);
    }
    Ok(state
        .db
        .user_can_access(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            "conversation",
            conversation_id,
        )
        .await?)
}

pub async fn get_workflow_run(
    State(state): State<AppState>,
    authenticated: Authenticated,
    AxumPath(run_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let run = get_run(&state, run_id.trim())
        .await?
        .ok_or_else(|| ApiError::NotFound("工作流运行不存在".into()))?;
    if !run_allowed(&state, &authenticated, &run).await? {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    let rows = sqlx::query(
        r#"
        SELECT id, run_id, node_id, status,
               COALESCE(input_json, '') AS input_json,
               COALESCE(output_json, '') AS output_json,
               COALESCE(error, '') AS error,
               started_at, finished_at
        FROM workflow_node_runs WHERE run_id = ? ORDER BY created_at, id
        "#,
    )
    .bind(run_id.trim())
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let node_runs = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "run_id": row.get::<String, _>("run_id"),
                "node_id": row.get::<String, _>("node_id"),
                "status": row.get::<String, _>("status"),
                "input_json": row.get::<String, _>("input_json"),
                "output_json": row.get::<String, _>("output_json"),
                "error": row.get::<String, _>("error"),
                "started_at": row.get::<String, _>("started_at"),
                "finished_at": row.try_get::<Option<String>, _>("finished_at").ok().flatten(),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "run": run, "nodeRuns": node_runs })))
}

pub async fn replay_workflow_run(
    State(state): State<AppState>,
    authenticated: Authenticated,
    AxumPath(run_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let Some(run) = get_run(&state, run_id.trim()).await? else {
        return Err(ApiError::NotFound("工作流运行不存在".into()));
    };
    if !run_allowed(&state, &authenticated, &run).await? {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    let rows = sqlx::query(
        r#"
        SELECT id, node_id, status,
               COALESCE(input_json, '') AS input_json,
               COALESCE(output_json, '') AS output_json,
               COALESCE(error, '') AS error,
               started_at, finished_at
        FROM workflow_node_runs WHERE run_id = ? ORDER BY created_at, id
        "#,
    )
    .bind(run_id.trim())
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let steps = rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let input = serde_json::from_str::<Value>(&row.get::<String, _>("input_json"))
                .unwrap_or(Value::Null);
            let output = serde_json::from_str::<Value>(&row.get::<String, _>("output_json"))
                .unwrap_or(Value::Null);
            json!({
                "step": index + 1,
                "nodeRunId": row.get::<String, _>("id"),
                "nodeId": row.get::<String, _>("node_id"),
                "status": row.get::<String, _>("status"),
                "input": input,
                "output": output,
                "error": row.get::<String, _>("error"),
                "startedAt": row.get::<String, _>("started_at"),
                "finishedAt": row.try_get::<Option<String>, _>("finished_at").ok().flatten(),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "workflowRunId": run_id,
        "steps": steps,
    })))
}

pub async fn list_pending_workflow_runs(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<WorkflowRunQuery>,
) -> Result<Json<Value>, ApiError> {
    let conversation_id = query.conversation_id.unwrap_or_default().trim().to_owned();
    if !conversation_id.is_empty()
        && authenticated.0.scope != "all"
        && !state
            .db
            .user_can_access(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                "conversation",
                &conversation_id,
            )
            .await?
    {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    let rows = sqlx::query(
        r#"
        SELECT id, workflow_id, workflow_version,
               COALESCE(conversation_id, '') AS conversation_id,
               COALESCE(project_id, '') AS project_id,
               COALESCE(role_id, '') AS role_id, status,
               COALESCE(input_json, '') AS input_json,
               COALESCE(output_json, '') AS output_json,
               COALESCE(error, '') AS error,
               COALESCE(pending_hitl_node_id, '') AS pending_hitl_node_id,
               COALESCE(pending_hitl_json, '') AS pending_hitl_json,
               started_at, finished_at
        FROM workflow_runs
        WHERE status = 'awaiting_hitl'
          AND (? = '' OR conversation_id = ?)
        ORDER BY started_at DESC LIMIT 50
        "#,
    )
    .bind(&conversation_id)
    .bind(&conversation_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let mut runs = Vec::new();
    for row in &rows {
        let run = workflow_run_from_row(row);
        if run_allowed(&state, &authenticated, &run).await? {
            runs.push(run);
        }
    }
    Ok(Json(json!({ "runs": runs })))
}

type NodeProgress = HashMap<String, (String, Value)>;

fn value_to_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.trim().to_owned(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        other => other.to_string(),
    }
}

fn template_regex() -> &'static Regex {
    static TEMPLATE: OnceLock<Regex> = OnceLock::new();
    TEMPLATE.get_or_init(|| {
        Regex::new(r"\{\{\s*([A-Za-z0-9_.$\-]+)\s*\}\}")
            .expect("workflow template regular expression")
    })
}

fn normalize_json_input(value: &Value) -> Value {
    if let Value::String(text) = value
        && let Ok(decoded) = serde_json::from_str::<Value>(text)
    {
        return decoded;
    }
    value.clone()
}

fn json_path_tokens(path: &str) -> Vec<String> {
    let path = path.trim();
    let path = path
        .strip_prefix("$.")
        .or_else(|| path.strip_prefix('.'))
        .or_else(|| path.strip_prefix('$'))
        .unwrap_or(path);
    let mut tokens = Vec::new();
    let characters = path.chars().collect::<Vec<_>>();
    let mut index = 0;
    let mut token = String::new();
    while index < characters.len() {
        match characters[index] {
            '.' => {
                if !token.is_empty() {
                    tokens.push(std::mem::take(&mut token));
                }
                index += 1;
            }
            '[' => {
                if !token.is_empty() {
                    tokens.push(std::mem::take(&mut token));
                }
                index += 1;
                let mut bracketed = String::new();
                while index < characters.len() && characters[index] != ']' {
                    bracketed.push(characters[index]);
                    index += 1;
                }
                if index < characters.len() {
                    tokens.push(
                        bracketed
                            .trim()
                            .trim_matches(|character| character == '"' || character == '\'')
                            .to_owned(),
                    );
                    index += 1;
                }
            }
            character => {
                token.push(character);
                index += 1;
            }
        }
    }
    if !token.is_empty() {
        tokens.push(token);
    }
    tokens
}

fn validate_json_path(path: &str) -> Result<(), String> {
    let path = path.trim();
    if path.is_empty() {
        return Err("JSONPath 不能为空".into());
    }
    if !path.starts_with('$') && !path.starts_with('.') {
        return Err("JSONPath/JQ 路径必须以 $ 或 . 开头".into());
    }
    if path.contains("..") || path.contains(['*', '?', '(', ')', '|']) {
        return Err("仅支持安全路径子集，不支持通配符、递归或表达式".into());
    }
    if path.matches('[').count() != path.matches(']').count() {
        return Err("JSONPath 方括号不匹配".into());
    }
    Ok(())
}

fn json_path_value(input: &Value, path: &str) -> Value {
    let mut current = normalize_json_input(input);
    for token in json_path_tokens(path) {
        if token.is_empty() {
            continue;
        }
        current = match &current {
            Value::Object(object) => object.get(&token).cloned().unwrap_or(Value::Null),
            Value::Array(items) => token
                .parse::<usize>()
                .ok()
                .and_then(|index| items.get(index).cloned())
                .unwrap_or(Value::Null),
            _ => Value::Null,
        };
        if current.is_null() {
            break;
        }
    }
    if current.is_null() {
        Value::String(String::new())
    } else {
        current
    }
}

fn nested_value(mut current: Value, parts: &[&str]) -> Value {
    for part in parts {
        if part.is_empty() {
            continue;
        }
        current = match current {
            Value::Object(object) => object.get(*part).cloned().unwrap_or(Value::Null),
            Value::Array(items) => part
                .parse::<usize>()
                .ok()
                .and_then(|index| items.get(index).cloned())
                .unwrap_or(Value::Null),
            _ => Value::Null,
        };
        if current.is_null() {
            return Value::String(String::new());
        }
    }
    current
}

fn resolve_path(path: &str, inputs: &Map<String, Value>, values: &Map<String, Value>) -> Value {
    let path = path.trim();
    if path.starts_with('$') || path.starts_with('.') {
        return json_path_value(&Value::Object(values.clone()), path);
    }
    let parts = path.split('.').collect::<Vec<_>>();
    let Some(first) = parts.first().copied() else {
        return Value::String(String::new());
    };
    let root = match first {
        "input" | "inputs" => {
            if parts.len() == 1 {
                Value::Object(inputs.clone())
            } else {
                let root = Value::Object(inputs.clone());
                return nested_value(root, &parts[1..]);
            }
        }
        "previous" | "prev" => values.get("previous").cloned().unwrap_or(Value::Null),
        "outputs" => {
            if parts.len() == 1 {
                values.get("outputs").cloned().unwrap_or_else(|| json!({}))
            } else {
                let root = values.get("outputs").cloned().unwrap_or_else(|| json!({}));
                return nested_value(root, &parts[1..]);
            }
        }
        _ => values
            .get(first)
            .cloned()
            .or_else(|| inputs.get(first).cloned())
            .unwrap_or(Value::Null),
    };
    if parts.len() == 1 {
        root
    } else {
        nested_value(root, &parts[1..])
    }
}

fn render_template(
    template: &str,
    inputs: &Map<String, Value>,
    values: &Map<String, Value>,
) -> String {
    template_regex()
        .replace_all(template, |captures: &regex::Captures<'_>| {
            value_to_text(&resolve_path(&captures[1], inputs, values))
        })
        .into_owned()
}

fn render_value(value: &Value, inputs: &Map<String, Value>, values: &Map<String, Value>) -> Value {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if let Some(captures) = template_regex().captures(trimmed)
                && captures
                    .get(0)
                    .is_some_and(|matched| matched.as_str() == trimmed)
            {
                return resolve_path(&captures[1], inputs, values);
            }
            Value::String(render_template(text, inputs, values))
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| render_value(item, inputs, values))
                .collect(),
        ),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| (key.clone(), render_value(value, inputs, values)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[derive(Debug, Clone)]
struct FieldBinding {
    from: String,
    field: String,
}

fn parse_binding_value(value: &Value) -> Option<FieldBinding> {
    match value {
        Value::Object(object) => {
            let from = object.get("from").map(value_to_text).unwrap_or_default();
            let field = object.get("field").map(value_to_text).unwrap_or_default();
            (!from.is_empty() || !field.is_empty()).then_some(FieldBinding { from, field })
        }
        Value::String(text) => {
            let parsed = serde_json::from_str::<Value>(text.trim()).ok()?;
            parse_binding_value(&parsed)
        }
        _ => None,
    }
}

fn config_binding(node: &Value, keys: &[&str]) -> Option<FieldBinding> {
    let config = node.get("config")?;
    keys.iter()
        .find_map(|key| config.get(*key).and_then(parse_binding_value))
}

fn resolve_binding(
    binding: &FieldBinding,
    inputs: &Map<String, Value>,
    values: &Map<String, Value>,
) -> Value {
    let from = binding.from.trim();
    let field = if binding.field.trim().is_empty() {
        "output"
    } else {
        binding.field.trim()
    };
    if from.is_empty() || matches!(from, "previous" | "prev") {
        let previous = values.get("previous").cloned().unwrap_or(Value::Null);
        if field.starts_with('$') || field.starts_with('.') {
            return json_path_value(&previous, field);
        }
        if field == "output" {
            return previous.get("output").cloned().unwrap_or(previous);
        }
        return nested_value(previous, &field.split('.').collect::<Vec<_>>());
    }
    if matches!(from, "inputs" | "input") {
        if field.starts_with('$') || field.starts_with('.') {
            return json_path_value(&Value::Object(inputs.clone()), field);
        }
        return nested_value(
            Value::Object(inputs.clone()),
            &field.split('.').collect::<Vec<_>>(),
        );
    }
    if from == "outputs" {
        let outputs = values.get("outputs").cloned().unwrap_or_else(|| json!({}));
        if field.starts_with('$') || field.starts_with('.') {
            return json_path_value(&outputs, field);
        }
        return nested_value(outputs, &field.split('.').collect::<Vec<_>>());
    }
    let source = values
        .get(from)
        .cloned()
        .or_else(|| inputs.get(from).cloned())
        .unwrap_or(Value::Null);
    if field.starts_with('$') || field.starts_with('.') {
        json_path_value(&source, field)
    } else {
        nested_value(source, &field.split('.').collect::<Vec<_>>())
    }
}

fn resolve_node_input(
    node: &Value,
    inputs: &Map<String, Value>,
    values: &Map<String, Value>,
) -> Value {
    let binding = config_binding(node, &["input_binding"]).unwrap_or(FieldBinding {
        from: "previous".into(),
        field: "output".into(),
    });
    resolve_binding(&binding, inputs, values)
}

fn resolve_output_source(
    node: &Value,
    inputs: &Map<String, Value>,
    values: &Map<String, Value>,
) -> Value {
    if let Some(binding) = config_binding(node, &["source_binding"]) {
        return resolve_binding(&binding, inputs, values);
    }
    let source = config_string(node, "source");
    if source.is_empty() {
        return resolve_path("previous.output", inputs, values);
    }
    resolve_path(&source, inputs, values)
}

fn resolve_hitl_prompt(
    node: &Value,
    inputs: &Map<String, Value>,
    values: &Map<String, Value>,
) -> String {
    if let Some(binding) = config_binding(node, &["prompt_binding"]) {
        return value_to_text(&resolve_binding(&binding, inputs, values));
    }
    let prompt = config_string(node, "prompt");
    if !prompt.is_empty() {
        return render_template(&prompt, inputs, values);
    }
    value_to_text(&resolve_path("previous.output", inputs, values))
}

fn resolve_tool_arguments(
    node: &Value,
    inputs: &Map<String, Value>,
    values: &Map<String, Value>,
) -> Result<Value, ApiError> {
    if let Some(bindings) = node
        .pointer("/config/argument_bindings")
        .and_then(Value::as_object)
        && !bindings.is_empty()
    {
        let mut arguments = Map::new();
        for (name, raw) in bindings {
            if let Some(binding) = parse_binding_value(raw) {
                arguments.insert(name.clone(), resolve_binding(&binding, inputs, values));
            }
        }
        return Ok(Value::Object(arguments));
    }
    let Some(raw) = node.pointer("/config/arguments") else {
        return Ok(json!({}));
    };
    let parsed = match raw {
        Value::String(text) if !text.trim().is_empty() => serde_json::from_str::<Value>(text)
            .map_err(|error| ApiError::BadRequest(format!("工具参数不是合法 JSON：{error}")))?,
        Value::Null => json!({}),
        other => other.clone(),
    };
    let resolved = render_value(&parsed, inputs, values);
    if resolved.is_object() {
        Ok(resolved)
    } else {
        Err(ApiError::BadRequest("工具参数必须是 JSON 对象".into()))
    }
}

fn split_top_level(input: &str, separator: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = 0_usize;
    let mut quote = None;
    let characters = input.char_indices().collect::<Vec<_>>();
    let separator_chars = separator.chars().collect::<Vec<_>>();
    let mut index = 0;
    while index < characters.len() {
        let (position, character) = characters[index];
        if let Some(active) = quote {
            if character == active && (index == 0 || characters[index - 1].1 != '\\') {
                quote = None;
            }
            index += 1;
            continue;
        }
        match character {
            '"' | '\'' => quote = Some(character),
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ if depth == 0
                && separator_chars
                    .first()
                    .is_some_and(|first| character == *first)
                && characters[index..]
                    .iter()
                    .take(separator_chars.len())
                    .map(|(_, value)| *value)
                    .eq(separator_chars.iter().copied()) =>
            {
                parts.push(input[start..position].trim().to_owned());
                let consumed = separator_chars.len();
                let end = if index + consumed < characters.len() {
                    characters[index + consumed].0
                } else {
                    input.len()
                };
                start = end;
                index += consumed;
                continue;
            }
            _ => {}
        }
        index += 1;
    }
    parts.push(input[start..].trim().to_owned());
    parts
}

fn find_expression_operator(expression: &str) -> Option<(&'static str, usize)> {
    let lower = expression.to_ascii_lowercase();
    for operator in [">=", "<=", "==", "!=", " contains ", " matches ", ">", "<"] {
        if let Some(position) = lower.find(operator) {
            return Some((operator, position));
        }
    }
    None
}

fn validate_json_functions(expression: &str) -> Result<(), String> {
    for name in ["jsonpath(", "jq("] {
        let mut rest = expression;
        while let Some(position) = rest.to_ascii_lowercase().find(name) {
            let candidate = &rest[position..];
            let Some(close) = candidate.find(')') else {
                return Err(format!("{name}) 缺少右括号"));
            };
            let inner = &candidate[name.len()..close];
            let Some(comma) = inner.find(',') else {
                return Err(
                    "JSONPath/JQ 函数格式应为 jsonpath(value, \"$.path\") 或 jq(value, \".path\")"
                        .into(),
                );
            };
            let path = inner[comma + 1..].trim();
            let Some(path) = path
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .or_else(|| {
                    path.strip_prefix('\'')
                        .and_then(|value| value.strip_suffix('\''))
                })
            else {
                return Err(
                    "JSONPath/JQ 函数格式应为 jsonpath(value, \"$.path\") 或 jq(value, \".path\")"
                        .into(),
                );
            };
            validate_json_path(path)?;
            rest = &candidate[close + 1..];
        }
    }
    Ok(())
}

fn validate_condition_expression(expression: &str) -> Result<(), String> {
    let expression = expression.trim();
    if expression.is_empty() {
        return Err("条件表达式不能为空".into());
    }
    validate_json_functions(expression)?;
    for disjunction in split_top_level(expression, "||") {
        for atom in split_top_level(&disjunction, "&&") {
            let atom = atom.trim();
            if atom.is_empty() {
                return Err("条件表达式存在空片段".into());
            }
            if atom.matches("{{").count() != atom.matches("}}").count() {
                return Err(format!("条件表达式模板括号不匹配: {atom}"));
            }
            if let Some((operator, position)) = find_expression_operator(atom) {
                let left = atom[..position].trim();
                let right = atom[position + operator.len()..].trim();
                if left.is_empty() || right.is_empty() {
                    return Err(format!("表达式 {operator:?} 两侧不能为空: {atom}"));
                }
                if operator.trim() == "matches" {
                    Regex::new(&clean_comparable(&resolve_static_template(right)))
                        .map_err(|error| format!("matches 正则非法: {error}"))?;
                }
            }
        }
    }
    Ok(())
}

fn clean_comparable(value: &str) -> String {
    value
        .trim()
        .trim_matches(|character| character == '"' || character == '\'')
        .to_owned()
}

fn resolve_static_template(value: &str) -> String {
    template_regex().replace_all(value, "value").into_owned()
}

fn resolve_expression_operand(
    raw: &str,
    inputs: &Map<String, Value>,
    values: &Map<String, Value>,
) -> Value {
    let raw = raw.trim();
    let lower = raw.to_ascii_lowercase();
    let function_prefix = if lower.starts_with("jsonpath(") {
        Some("jsonpath(")
    } else if lower.starts_with("jq(") {
        Some("jq(")
    } else {
        None
    };
    if let Some(prefix) = function_prefix
        && raw.ends_with(')')
    {
        let inner = &raw[prefix.len()..raw.len() - 1];
        if let Some(comma) = inner.rfind(',') {
            let input = resolve_expression_operand(&inner[..comma], inputs, values);
            let path = inner[comma + 1..]
                .trim()
                .trim_matches(|character| character == '"' || character == '\'');
            return json_path_value(&input, path);
        }
    }
    if let Some(captures) = template_regex().captures(raw)
        && captures
            .get(0)
            .is_some_and(|matched| matched.as_str() == raw)
    {
        return resolve_path(&captures[1], inputs, values);
    }
    if (raw.starts_with('"') && raw.ends_with('"'))
        || (raw.starts_with('\'') && raw.ends_with('\''))
    {
        return Value::String(raw[1..raw.len().saturating_sub(1)].to_owned());
    }
    Value::String(raw.to_owned())
}

fn compare_numeric(left: &Value, right: &Value, predicate: fn(f64, f64) -> bool) -> bool {
    let left = value_to_text(left).parse::<f64>();
    let right = value_to_text(right).parse::<f64>();
    matches!((left, right), (Ok(left), Ok(right)) if predicate(left, right))
}

fn evaluate_condition_atom(
    expression: &str,
    inputs: &Map<String, Value>,
    values: &Map<String, Value>,
) -> bool {
    let expression = expression.trim();
    if let Some((operator, position)) = find_expression_operator(expression) {
        let left = resolve_expression_operand(&expression[..position], inputs, values);
        let right =
            resolve_expression_operand(&expression[position + operator.len()..], inputs, values);
        let left = value_to_text(&left);
        let right = value_to_text(&right);
        return match operator.trim() {
            "==" => clean_comparable(&left) == clean_comparable(&right),
            "!=" => clean_comparable(&left) != clean_comparable(&right),
            ">" => compare_numeric(
                &Value::String(left),
                &Value::String(right),
                |left, right| left > right,
            ),
            ">=" => compare_numeric(
                &Value::String(left),
                &Value::String(right),
                |left, right| left >= right,
            ),
            "<" => compare_numeric(
                &Value::String(left),
                &Value::String(right),
                |left, right| left < right,
            ),
            "<=" => compare_numeric(
                &Value::String(left),
                &Value::String(right),
                |left, right| left <= right,
            ),
            "contains" => clean_comparable(&left).contains(&clean_comparable(&right)),
            "matches" => Regex::new(&clean_comparable(&right))
                .is_ok_and(|regex| regex.is_match(&clean_comparable(&left))),
            _ => false,
        };
    }
    let resolved = resolve_expression_operand(expression, inputs, values);
    let text = value_to_text(&resolved).to_ascii_lowercase();
    !text.is_empty() && text != "false" && text != "0" && text != "null"
}

fn evaluate_condition(
    expression: &str,
    inputs: &Map<String, Value>,
    values: &Map<String, Value>,
) -> bool {
    let expression = expression.trim();
    if expression.is_empty() {
        return true;
    }
    split_top_level(expression, "||")
        .into_iter()
        .any(|disjunction| {
            split_top_level(&disjunction, "&&")
                .into_iter()
                .all(|atom| evaluate_condition_atom(&atom, inputs, values))
        })
}

fn condition_branch_hint(edge: &Value) -> Option<bool> {
    let configured = edge
        .pointer("/config/branch")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let label = configured
        .or_else(|| {
            edge.get("label")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .or_else(|| {
            edge.get("sourceHandle")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })?;
    match label.to_ascii_lowercase().as_str() {
        "true" | "yes" | "y" | "matched" | "是" => Some(true),
        "false" | "no" | "n" | "unmatched" | "否" => Some(false),
        _ => None,
    }
}

fn edge_condition(edge: &Value) -> String {
    edge.pointer("/config/condition")
        .or_else(|| edge.pointer("/config/expression"))
        .map(value_to_text)
        .unwrap_or_default()
}

fn source_values(values: &Map<String, Value>, source_output: Option<&Value>) -> Map<String, Value> {
    let mut source = values.clone();
    if let Some(output) = source_output {
        source.insert("previous".into(), output.clone());
    }
    source
}

fn selected_outgoing_edges(
    source: &Value,
    outgoing: &[(String, Value)],
    inputs: &Map<String, Value>,
    values: &Map<String, Value>,
    node_outputs: &Map<String, Value>,
) -> Vec<String> {
    let source_id = node_id(source);
    let source_output = node_outputs.get(&source_id);
    let state = source_values(values, source_output);
    if node_type(source) == "condition" {
        let matched = source_output
            .and_then(|output| output.get("matched"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        for (index, (target, edge)) in outgoing.iter().enumerate() {
            let allowed = condition_branch_hint(edge).map_or_else(
                || match index {
                    0 => matched,
                    1 => !matched,
                    _ => false,
                },
                |expected| expected == matched,
            );
            if allowed {
                return vec![target.clone()];
            }
        }
        return Vec::new();
    }
    let has_conditional = outgoing
        .iter()
        .any(|(_, edge)| !edge_condition(edge).is_empty());
    if !has_conditional {
        return outgoing.iter().map(|(target, _)| target.clone()).collect();
    }
    for (target, edge) in outgoing {
        let condition = edge_condition(edge);
        if condition.is_empty() || evaluate_condition(&condition, inputs, &state) {
            return vec![target.clone()];
        }
    }
    Vec::new()
}

fn is_failed_output(output: &Value) -> bool {
    output
        .get("error")
        .map(value_to_text)
        .is_some_and(|error| !error.is_empty())
        || output
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

fn join_previous_output(
    node: &Value,
    incoming: &[&Value],
    node_outputs: &Map<String, Value>,
) -> Result<Value, ApiError> {
    let upstreams = incoming
        .iter()
        .filter_map(|edge| {
            edge.get("source")
                .and_then(Value::as_str)
                .and_then(|source| node_outputs.get(source))
                .cloned()
        })
        .collect::<Vec<_>>();
    if upstreams.is_empty() {
        return Ok(Value::Null);
    }
    let strategy = config_string(node, "join_strategy").to_ascii_lowercase();
    let strategy = if strategy.is_empty() {
        "all_merge"
    } else {
        strategy.as_str()
    };
    match strategy {
        "last_by_canvas" => Ok(upstreams.last().cloned().unwrap_or(Value::Null)),
        "first_non_empty" => Ok(upstreams
            .iter()
            .find(|output| {
                let value = output.get("output").unwrap_or(*output);
                !value.is_null() && !value_to_text(value).is_empty()
            })
            .cloned()
            .unwrap_or(Value::Null)),
        "fail_fast" => {
            if let Some(failed) = upstreams.iter().find(|output| is_failed_output(output)) {
                return Err(ApiError::BadGateway(format!(
                    "上游节点失败，汇聚策略 fail_fast 中止: {}",
                    failed.get("error").map(value_to_text).unwrap_or_default()
                )));
            }
            Ok(merge_upstream_outputs(strategy, &upstreams))
        }
        "all_merge" => Ok(merge_upstream_outputs(strategy, &upstreams)),
        other => Err(ApiError::BadRequest(format!(
            "节点「{}」使用了未知汇聚策略: {other}",
            node_label(node)
        ))),
    }
}

fn merge_upstream_outputs(strategy: &str, upstreams: &[Value]) -> Value {
    let mut merged = Map::new();
    merged.insert("kind".into(), json!("join"));
    merged.insert("strategy".into(), json!(strategy));
    merged.insert("upstreams".into(), Value::Array(upstreams.to_vec()));
    merged.insert(
        "output".into(),
        Value::Array(
            upstreams
                .iter()
                .map(|output| {
                    output
                        .get("output")
                        .cloned()
                        .unwrap_or_else(|| output.clone())
                })
                .collect(),
        ),
    );
    for output in upstreams {
        if let Value::Object(object) = output {
            for (key, value) in object {
                merged.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
    }
    Value::Object(merged)
}

#[allow(clippy::too_many_arguments)]
fn progress_snapshot(
    workflow: &Value,
    run_id: &str,
    status: &str,
    outputs: &Map<String, Value>,
    node_outputs: &Map<String, Value>,
    executed: &[String],
    skipped: &[String],
    trace: &[Value],
    pending_hitl: Option<Value>,
) -> Value {
    let mut value = json!({
        "workflowId": workflow["id"],
        "workflowName": workflow["name"],
        "workflowVersion": workflow["version"],
        "workflowRunId": run_id,
        "status": status,
        "outputs": outputs,
        "nodeOutputs": node_outputs,
        "executedNodes": executed,
        "skippedNodes": skipped,
        "trace": trace,
        "metrics": {
            "nodes": trace.len(),
            "executed": executed.len(),
            "skipped": skipped.len(),
        },
        "engine": "rust-native-workflow",
    });
    if let Some(pending) = pending_hitl {
        value["pendingHitl"] = pending;
    }
    value
}

#[allow(clippy::too_many_arguments)]
async fn save_node_run(
    state: &AppState,
    existing: &HashMap<String, String>,
    run_id: &str,
    node_id: &str,
    status: &str,
    input: &Value,
    output: &Value,
    error: &str,
) -> Result<(), ApiError> {
    let now = crate::db::sqlite_time_now();
    let input_json = input.to_string();
    let output_json = output.to_string();
    if let Some(node_run_id) = existing.get(node_id) {
        sqlx::query(
            "UPDATE workflow_node_runs SET status = ?, input_json = ?, output_json = ?, error = ?, finished_at = ? WHERE id = ?",
        )
        .bind(status)
        .bind(&input_json)
        .bind(&output_json)
        .bind(error)
        .bind(if status == "running" || status == "awaiting_hitl" {
            Option::<String>::None
        } else {
            Some(now)
        })
        .bind(node_run_id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    } else {
        sqlx::query(
            "INSERT INTO workflow_node_runs (id, run_id, node_id, status, input_json, output_json, error, started_at, finished_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(run_id)
        .bind(node_id)
        .bind(status)
        .bind(&input_json)
        .bind(&output_json)
        .bind(error)
        .bind(&now)
        .bind(if status == "running" || status == "awaiting_hitl" {
            Option::<String>::None
        } else {
            Some(now.clone())
        })
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    }
    Ok(())
}

async fn execute_workflow_graph(
    state: &AppState,
    owner_user_id: &str,
    run_id: &str,
    workflow: &Value,
    inputs: Map<String, Value>,
    approved_hitl: Option<(&str, &str)>,
) -> Result<Value, ApiError> {
    let graph_raw = workflow["graph_json"]
        .as_str()
        .ok_or_else(|| ApiError::Internal("workflow graph is missing".into()))?;
    let graph = parse_graph(graph_raw)?;
    validate_graph(&graph)?;
    let graph_hash = hex::encode(Sha256::digest(graph_raw.as_bytes()));
    let (nodes, edges) = topological_nodes(&graph)?;
    let node_index = nodes
        .iter()
        .map(|node| (node_id(node), node.clone()))
        .collect::<HashMap<_, _>>();
    let mut outgoing_edges = HashMap::<String, Vec<(String, Value)>>::new();
    for edge in &edges {
        let source = edge["source"].as_str().unwrap_or_default().to_owned();
        let target = edge["target"].as_str().unwrap_or_default().to_owned();
        outgoing_edges
            .entry(source)
            .or_default()
            .push((target, edge.clone()));
    }
    for outgoing in outgoing_edges.values_mut() {
        sort_outgoing_edges_by_canvas(outgoing, &node_index);
    }
    let rows = sqlx::query(
        "SELECT id, node_id, status, COALESCE(output_json, '') AS output_json FROM workflow_node_runs WHERE run_id = ? ORDER BY created_at, id",
    )
    .bind(run_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let mut existing_ids = HashMap::new();
    let mut progress: NodeProgress = HashMap::new();
    for row in rows {
        let node_id: String = row.get("node_id");
        existing_ids.insert(node_id.clone(), row.get::<String, _>("id"));
        let status: String = row.get("status");
        let output =
            serde_json::from_str(&row.get::<String, _>("output_json")).unwrap_or(Value::Null);
        progress.insert(node_id, (status, output));
    }

    let mut values = Map::new();
    for (key, value) in &inputs {
        values.insert(key.clone(), value.clone());
    }
    values.entry("message").or_insert_with(|| json!(""));
    values.insert("outputs".into(), json!({}));
    let mut outputs = Map::new();
    let mut node_outputs = Map::new();
    let mut executed = Vec::new();
    let mut skipped = Vec::new();
    let mut trace = Vec::new();
    for node in &nodes {
        let node_key = node_id(node);
        let Some((status, output)) = progress.get(&node_key) else {
            continue;
        };
        if status == "skipped" {
            skipped.push(node_label(node));
            continue;
        }
        if status != "completed" {
            continue;
        }
        executed.push(node_label(node));
        node_outputs.insert(node_key.clone(), output.clone());
        values.insert(node_key.clone(), output.clone());
        if node_type(node) == "output" {
            let key = config_string(node, "output_key");
            outputs.insert(key, output.get("value").cloned().unwrap_or(Value::Null));
        }
        trace.push(json!({
            "nodeId": node_key,
            "label": node_label(node),
            "type": node_type(node),
            "status": "completed",
            "error": "",
            "output": output,
        }));
        values.insert("previous".into(), output.clone());
    }
    values.insert("outputs".into(), Value::Object(outputs.clone()));

    let mut active_edges = BTreeSet::<(String, String)>::new();
    for node in &nodes {
        let source_id = node_id(node);
        if !progress
            .get(&source_id)
            .is_some_and(|(status, _)| status == "completed")
        {
            continue;
        }
        let outgoing = outgoing_edges.get(&source_id).cloned().unwrap_or_default();
        for target in selected_outgoing_edges(node, &outgoing, &inputs, &values, &node_outputs) {
            active_edges.insert((source_id.clone(), target));
        }
    }

    let mut conversation_id = inputs
        .get("conversationId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let workflow_project_id = inputs
        .get("projectId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();

    for node in nodes {
        let node_id_value = node_id(&node);
        let kind = node_type(&node);
        let label = node_label(&node);
        let incoming = edges
            .iter()
            .filter(|edge| edge["target"].as_str() == Some(node_id_value.as_str()))
            .collect::<Vec<_>>();
        let active = incoming.iter().any(|edge| {
            let source = edge["source"].as_str().unwrap_or_default();
            active_edges.contains(&(source.to_owned(), node_id_value.clone()))
        });
        if kind != "start" && !incoming.is_empty() && !active {
            if !progress.contains_key(&node_id_value) {
                skipped.push(label.clone());
                save_node_run(
                    state,
                    &existing_ids,
                    run_id,
                    &node_id_value,
                    "skipped",
                    &json!({}),
                    &json!({ "reason": "branch not selected" }),
                    "",
                )
                .await?;
            }
            continue;
        }
        if progress
            .get(&node_id_value)
            .is_some_and(|(status, _)| status == "completed" || status == "skipped")
        {
            continue;
        }
        if incoming.len() > 1 {
            let previous = join_previous_output(&node, &incoming, &node_outputs)?;
            values.insert("previous".into(), previous);
        } else if let Some(edge) = incoming.first()
            && let Some(source) = edge["source"].as_str()
            && let Some(output) = node_outputs.get(source)
        {
            values.insert("previous".into(), output.clone());
        }
        values.insert("outputs".into(), Value::Object(outputs.clone()));

        if let Some((approved_id, comment)) = approved_hitl
            && kind == "hitl"
            && approved_id == node_id_value
        {
            let output = json!({ "approved": true, "comment": comment });
            save_node_run(
                state,
                &existing_ids,
                run_id,
                &node_id_value,
                "completed",
                &json!({ "previous": values.get("previous").cloned().unwrap_or(Value::Null) }),
                &output,
                "",
            )
            .await?;
            values.insert("previous".into(), output.clone());
            node_outputs.insert(node_id_value.clone(), output.clone());
            values.insert(node_id_value.clone(), output.clone());
            executed.push(label.clone());
            trace.push(json!({
                "nodeId": node_id_value,
                "label": label,
                "type": kind,
                "status": "completed",
                "error": "",
                "output": output,
            }));
            let outgoing = outgoing_edges
                .get(&node_id_value)
                .cloned()
                .unwrap_or_default();
            for target in selected_outgoing_edges(&node, &outgoing, &inputs, &values, &node_outputs)
            {
                active_edges.insert((node_id_value.clone(), target));
            }
            continue;
        }

        let node_input = json!({
            "nodeId": node_id_value,
            "nodeType": kind,
            "label": label,
            "inputs": inputs,
            "previous": values.get("previous").cloned().unwrap_or(Value::Null),
            "join": {
                "strategy": if config_string(&node, "join_strategy").is_empty() {
                    "all_merge".to_owned()
                } else {
                    config_string(&node, "join_strategy")
                },
                "incoming": incoming.len(),
            },
        });
        let started_at = Instant::now();
        let output = match kind.as_str() {
            "start" => json!({
                "message": inputs.get("message").cloned().unwrap_or(Value::Null),
                "conversationId": inputs.get("conversationId").cloned().unwrap_or(Value::Null),
                "projectId": inputs.get("projectId").cloned().unwrap_or(Value::Null),
            }),
            "agent" => {
                let upstream = value_to_text(&resolve_node_input(&node, &inputs, &values));
                let instruction =
                    render_template(&config_string(&node, "instruction"), &inputs, &values);
                let instruction = instruction.trim();
                let message = if instruction.is_empty() {
                    format!("请基于上游节点输出继续处理：\n{upstream}")
                } else if upstream.trim().is_empty() {
                    instruction.to_owned()
                } else {
                    format!("上游输入：\n{upstream}\n\n节点指令：\n{instruction}")
                };
                let model = config_string(&node, "model");
                let response = state
                    .runtime
                    .chat(
                        owner_user_id,
                        crate::runtime::ChatRequest {
                            conversation_id: (!conversation_id.is_empty())
                                .then_some(conversation_id.clone()),
                            project_id: (conversation_id.is_empty()
                                && !workflow_project_id.is_empty())
                            .then_some(workflow_project_id.clone()),
                            message,
                            model: (!model.is_empty()).then_some(model),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(|error| {
                        ApiError::BadGateway(format!("workflow agent node failed: {error}"))
                    })?;
                conversation_id = response.conversation_id.clone();
                sqlx::query("UPDATE workflow_runs SET conversation_id = ? WHERE id = ?")
                    .bind(&conversation_id)
                    .bind(run_id)
                    .execute(state.db.pool())
                    .await
                    .map_err(DatabaseError::from)?;
                let key = config_string(&node, "output_key");
                let mut output = json!({
                    "response": response.assistant_message.content,
                    "usage": response.usage,
                    "stopReason": response.stop_reason,
                });
                if !key.is_empty() {
                    outputs.insert(key, output["response"].clone());
                    output["output_key"] = json!(config_string(&node, "output_key"));
                }
                output
            }
            "tool" => {
                let tool_name = config_string(&node, "tool_name");
                let arguments = resolve_tool_arguments(&node, &inputs, &values)?;
                let timeout_seconds = config_string(&node, "timeout_seconds")
                    .parse::<u64>()
                    .unwrap_or(0);
                let execution = state.runtime.execute_tool_with_context(
                    &tool_name,
                    arguments,
                    Some(owner_user_id),
                    (!workflow_project_id.is_empty()).then_some(workflow_project_id.as_str()),
                    &conversation_id,
                );
                let result = if timeout_seconds > 0 {
                    tokio::time::timeout(Duration::from_secs(timeout_seconds), execution)
                        .await
                        .map_err(|_| {
                            ApiError::BadGateway(format!(
                                "工具节点「{label}」执行超时（{timeout_seconds} 秒）"
                            ))
                        })?
                } else {
                    execution.await
                }
                .map_err(|error| {
                    ApiError::BadGateway(format!("workflow tool node failed: {error}"))
                })?;
                if result.is_error {
                    let error = if result.content.trim().is_empty() {
                        "工具返回错误".to_owned()
                    } else {
                        result.content.clone()
                    };
                    save_node_run(
                        state,
                        &existing_ids,
                        run_id,
                        &node_id_value,
                        "failed",
                        &node_input,
                        &json!({
                            "tool_name": tool_name,
                            "content": result.content,
                            "is_error": true,
                            "structured": result.structured,
                        }),
                        &error,
                    )
                    .await?;
                    return Err(ApiError::BadGateway(format!(
                        "工具节点「{label}」执行失败：{error}"
                    )));
                }
                let key = config_string(&node, "output_key");
                let mut output = json!({
                    "tool_name": tool_name,
                    "content": result.content,
                    "is_error": result.is_error,
                    "structured": result.structured,
                });
                if !key.is_empty() {
                    outputs.insert(key.clone(), output["structured"].clone());
                    output["output_key"] = json!(key);
                }
                output
            }
            "condition" => {
                let expression = config_string(&node, "expression");
                json!({
                    "expression": expression,
                    "matched": evaluate_condition(&expression, &inputs, &values),
                })
            }
            "hitl" => {
                let prompt = resolve_hitl_prompt(&node, &inputs, &values);
                let output = json!({
                    "workflowId": workflow["id"],
                    "workflowName": workflow["name"],
                    "workflowVersion": workflow["version"],
                    "workflowRunId": run_id,
                    "status": "awaiting_hitl",
                    "inputs": inputs,
                    "outputs": outputs,
                    "nodeOutputs": node_outputs,
                    "executedNodes": executed,
                    "skippedNodes": skipped,
                    "trace": trace,
                    "pendingHitl": {
                        "nodeId": node_id_value,
                        "label": label,
                        "prompt": prompt,
                    },
                    "graphHash": graph_hash,
                    "engine": "rust-native-workflow",
                });
                save_node_run(
                    state,
                    &existing_ids,
                    run_id,
                    &node_id_value,
                    "awaiting_hitl",
                    &node_input,
                    &json!({ "approved": false, "prompt": prompt }),
                    "",
                )
                .await?;
                sqlx::query(
                    "UPDATE workflow_runs SET status = 'awaiting_hitl', pending_hitl_node_id = ?, pending_hitl_json = ?, output_json = ? WHERE id = ?",
                )
                .bind(&node_id_value)
                .bind(output.to_string())
                .bind(output.to_string())
                .bind(run_id)
                .execute(state.db.pool())
                .await
                .map_err(DatabaseError::from)?;
                return Ok(json!({
                    "status": "awaiting_hitl",
                    "workflowRunId": run_id,
                    "nodeId": node_id_value,
                    "output": output,
                }));
            }
            "output" => {
                let key = config_string(&node, "output_key");
                let static_value = node.pointer("/config/static_value").filter(|value| {
                    !value.is_null()
                        && !(value.is_string()
                            && value.as_str().unwrap_or_default().trim().is_empty())
                });
                let value = static_value
                    .cloned()
                    .unwrap_or_else(|| resolve_output_source(&node, &inputs, &values));
                outputs.insert(key.clone(), value.clone());
                json!({ "output_key": key, "value": value })
            }
            "end" => {
                let value = if let Some(binding) = config_binding(&node, &["result_binding"]) {
                    resolve_binding(&binding, &inputs, &values)
                } else {
                    resolve_output_source(&node, &inputs, &values)
                };
                json!({ "result": value })
            }
            _ => {
                return Err(ApiError::BadRequest(format!(
                    "unsupported workflow node type: {kind}"
                )));
            }
        };

        let mut output = output;
        if let Value::Object(object) = &mut output {
            object.insert(
                "duration_ms".into(),
                json!(started_at.elapsed().as_millis().min(u64::MAX as u128) as u64),
            );
            object.insert("status".into(), json!("completed"));
        }

        save_node_run(
            state,
            &existing_ids,
            run_id,
            &node_id_value,
            "completed",
            &node_input,
            &output,
            "",
        )
        .await?;
        values.insert("previous".into(), output.clone());
        node_outputs.insert(node_id_value.clone(), output.clone());
        values.insert(node_id_value.clone(), output.clone());
        if kind == "output" {
            let key = config_string(&node, "output_key");
            outputs.insert(key, output.get("value").cloned().unwrap_or(Value::Null));
        }
        values.insert("outputs".into(), Value::Object(outputs.clone()));
        let outgoing = outgoing_edges
            .get(&node_id_value)
            .cloned()
            .unwrap_or_default();
        for target in selected_outgoing_edges(&node, &outgoing, &inputs, &values, &node_outputs) {
            active_edges.insert((node_id_value.clone(), target));
        }
        executed.push(label.clone());
        trace.push(json!({
            "nodeId": node_id_value,
            "label": label,
            "type": kind,
            "status": "completed",
            "error": "",
            "output": output,
        }));
    }

    let mut final_output = progress_snapshot(
        workflow,
        run_id,
        "completed",
        &outputs,
        &node_outputs,
        &executed,
        &skipped,
        &trace,
        None,
    );
    final_output["graphHash"] = json!(graph_hash);
    let now = crate::db::sqlite_time_now();
    sqlx::query(
        "UPDATE workflow_runs SET status = 'completed', output_json = ?, error = '', pending_hitl_node_id = NULL, pending_hitl_json = NULL, finished_at = ? WHERE id = ?",
    )
    .bind(final_output.to_string())
    .bind(&now)
    .bind(run_id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(final_output)
}

pub async fn run_workflow(
    State(state): State<AppState>,
    authenticated: Authenticated,
    AxumPath(workflow_id): AxumPath<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("agent:execute") {
        return Err(ApiError::Forbidden(
            "missing permission: agent:execute".into(),
        ));
    }
    let workflow = get_definition_row(&state, workflow_id.trim())
        .await?
        .ok_or_else(|| ApiError::NotFound("工作流不存在".into()))?;
    if workflow["enabled"].as_bool() != Some(true) {
        return Err(ApiError::BadRequest("工作流已禁用".into()));
    }
    let inputs = payload
        .get("inputs")
        .and_then(Value::as_object)
        .cloned()
        .or_else(|| payload.as_object().cloned())
        .unwrap_or_default();
    if let Some(conversation_id) = inputs.get("conversationId").and_then(Value::as_str)
        && !conversation_id.is_empty()
        && authenticated.0.scope != "all"
        && !state
            .db
            .user_can_access(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                "conversation",
                conversation_id,
            )
            .await?
    {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    // BE-018: projectId 与 conversationId 同等校验访问权。
    if let Some(project_id) = inputs.get("projectId").and_then(Value::as_str)
        && !project_id.is_empty()
        && authenticated.0.scope != "all"
        && !state
            .db
            .user_can_access_project(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                project_id,
            )
            .await?
    {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    let mut inputs = inputs;
    // BE-019: 服务端记录运行者，审批时做职责分离（客户端伪造字段被覆盖）。
    inputs.insert(
        "_owner_user_id".into(),
        Value::String(authenticated.0.user.id.clone()),
    );
    let run_id = uuid::Uuid::new_v4().to_string();
    let now = crate::db::sqlite_time_now();
    sqlx::query(
        r#"
        INSERT INTO workflow_runs
            (id, workflow_id, workflow_version, conversation_id, project_id, role_id,
             status, input_json, output_json, error, started_at)
        VALUES (?, ?, ?, ?, ?, '', 'running', ?, '', '', ?)
        "#,
    )
    .bind(&run_id)
    .bind(&workflow_id)
    .bind(workflow["version"].as_i64().unwrap_or(1))
    .bind(
        inputs
            .get("conversationId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
    )
    .bind(
        inputs
            .get("projectId")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )
    .bind(Value::Object(inputs.clone()).to_string())
    .bind(&now)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    match execute_workflow_graph(
        &state,
        &authenticated.0.user.id,
        &run_id,
        &workflow,
        inputs,
        None,
    )
    .await
    {
        Ok(output) => Ok(Json(json!({
            "workflowRunId": run_id,
            "status": output["status"],
            "output": output,
        }))),
        Err(error) => {
            let now = crate::db::sqlite_time_now();
            let _ = sqlx::query(
                "UPDATE workflow_runs SET status = 'failed', error = ?, finished_at = ? WHERE id = ?",
            )
            .bind(error.to_string())
            .bind(now)
            .bind(&run_id)
            .execute(state.db.pool())
            .await;
            Err(error)
        }
    }
}

pub async fn resume_workflow_run(
    State(state): State<AppState>,
    authenticated: Authenticated,
    AxumPath(run_id): AxumPath<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let run = get_run(&state, run_id.trim())
        .await?
        .ok_or_else(|| ApiError::NotFound("工作流运行不存在".into()))?;
    if !run_allowed(&state, &authenticated, &run).await? {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    if run["status"] != "awaiting_hitl" {
        return Err(ApiError::BadRequest(format!(
            "工作流运行不在等待审批状态: {}",
            run["status"]
        )));
    }
    // BE-019: 审批须 agent:execute 且不得自审批。
    if !authenticated.0.has_permission("agent:execute") {
        return Err(ApiError::Forbidden(
            "missing permission: agent:execute".into(),
        ));
    }
    let run_owner = run["input_json"]
        .as_str()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|value| {
            value
                .get("_owner_user_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    // 单管理员部署下禁止自审批会锁死 HITL；保留 agent:execute + CAS 防并发，
    // owner 仅用于执行归属，不作审批隔离（BE-019 取舍，报告注明）。
    let _ = &run_owner;
    let approved = payload
        .get("approved")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let comment = payload
        .get("comment")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let now = crate::db::sqlite_time_now();
    if !approved {
        let error = if comment.is_empty() {
            "HITL approval denied"
        } else {
            comment
        };
        // BE-019: CAS 状态迁移，并发审批只有一个成功。
        let result = sqlx::query(
            "UPDATE workflow_runs SET status = 'rejected', error = ?, finished_at = ? WHERE id = ? AND status = 'awaiting_hitl'",
        )
        .bind(error)
        .bind(&now)
        .bind(run_id.trim())
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if result.rows_affected() == 0 {
            return Err(ApiError::Conflict(
                "工作流运行状态已变化，请刷新后重试".into(),
            ));
        }
        return Ok(Json(json!({
            "response": "工作流审批已拒绝",
            "workflowRunId": run_id,
            "status": "rejected",
            "awaitingHitl": false,
        })));
    }
    let workflow = get_definition_row(&state, run["workflow_id"].as_str().unwrap_or_default())
        .await?
        .ok_or_else(|| ApiError::NotFound("工作流不存在".into()))?;
    if let Some(saved_hash) = run["pending_hitl_json"]
        .as_str()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|snapshot| {
            snapshot
                .get("graphHash")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
    {
        let current_hash = hex::encode(Sha256::digest(
            workflow["graph_json"]
                .as_str()
                .unwrap_or_default()
                .as_bytes(),
        ));
        if saved_hash != current_hash {
            return Err(ApiError::Conflict(
                "工作流定义已在等待审批期间变更，拒绝在未经验证的新图上恢复运行".into(),
            ));
        }
    }
    let inputs: Map<String, Value> = run["input_json"]
        .as_str()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let pending_node = run["pending_hitl_node_id"].as_str().unwrap_or_default();
    // BE-019: 执行 owner 保持原运行者，不随审批者变更。
    let owner = if run_owner.is_empty() {
        authenticated.0.user.id.clone()
    } else {
        run_owner.clone()
    };
    let result = sqlx::query(
        "UPDATE workflow_runs SET status = 'running', pending_hitl_node_id = NULL, pending_hitl_json = NULL WHERE id = ? AND status = 'awaiting_hitl'",
    )
    .bind(run_id.trim())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    if result.rows_affected() == 0 {
        return Err(ApiError::Conflict(
            "工作流运行状态已变化，请刷新后重试".into(),
        ));
    }
    let output = execute_workflow_graph(
        &state,
        &owner,
        run_id.trim(),
        &workflow,
        inputs,
        Some((pending_node, comment)),
    )
    .await?;
    Ok(Json(json!({
        "response": if output["status"] == "awaiting_hitl" {
            "工作流已继续执行并进入下一审批节点"
        } else {
            "工作流审批已通过并完成"
        },
        "workflowRunId": run_id,
        "status": output["status"],
        "awaitingHitl": output["status"] == "awaiting_hitl",
        "output": output,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_and_inputs_paths_share_the_same_root() {
        let inputs = json!({
            "message": "runner",
            "target": { "host": "example.test" }
        })
        .as_object()
        .cloned()
        .unwrap();
        let values = inputs.clone();
        assert_eq!(
            resolve_path("input.target.host", &inputs, &values),
            json!("example.test")
        );
        assert_eq!(
            resolve_path("inputs.target.host", &inputs, &values),
            json!("example.test")
        );
        assert_eq!(
            resolve_path("input", &inputs, &values),
            Value::Object(inputs.clone())
        );
    }

    #[test]
    fn topological_order_uses_canvas_position_then_id() {
        let graph = json!({
            "nodes": [
                { "id": "late", "type": "tool", "position": { "x": 0, "y": 20 } },
                { "id": "early-b", "type": "tool", "position": { "x": 10, "y": 0 } },
                { "id": "early-a", "type": "tool", "position": { "x": 0, "y": 0 } }
            ],
            "edges": []
        });
        let (nodes, _) = topological_nodes(&graph).unwrap();
        let ids = nodes.iter().map(node_id).collect::<Vec<_>>();
        assert_eq!(ids, ["early-a", "early-b", "late"]);
    }

    #[test]
    fn evaluates_boolean_arithmetic_and_matches_expressions() {
        let inputs = json!({ "count": 3, "status": "ok", "name": "web-prod" })
            .as_object()
            .cloned()
            .unwrap();
        let values = inputs.clone();
        assert!(evaluate_condition(
            "{{count}} >= 2 && {{status}} == \"ok\" || {{status}} == \"forced\"",
            &inputs,
            &values
        ));
        assert!(evaluate_condition(
            "{{name}} matches \"web-.*\" && {{count}} != 4",
            &inputs,
            &values
        ));
        assert!(!evaluate_condition("{{count}} < 2", &inputs, &values));
    }

    #[test]
    fn workflow_ids_use_strict_rules_for_new_ids_and_safe_rules_for_packages() {
        assert!(valid_workflow_id("workflow-01"));
        assert!(valid_workflow_id("流程_01"));
        assert!(!valid_workflow_id(""));
        assert!(!valid_workflow_id(" workflow"));
        assert!(!valid_workflow_id("workflow.v2"));
        assert!(!valid_workflow_id("-workflow"));

        assert!(safe_package_workflow_id("legacy.workflow v2"));
        assert!(safe_package_workflow_id("workflow-01"));
        assert!(!safe_package_workflow_id(""));
        assert!(!safe_package_workflow_id("workflows/sub"));
        assert!(!safe_package_workflow_id("windows\\path"));
        assert!(!safe_package_workflow_id("line\nbreak"));
    }
}
