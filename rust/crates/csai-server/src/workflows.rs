use std::collections::{BTreeSet, HashMap, VecDeque};

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;

use crate::db::DatabaseError;
use crate::server::{ApiError, AppState, Authenticated};

const ALLOWED_NODE_TYPES: &[&str] = &[
    "start", "tool", "agent", "condition", "hitl", "output", "end",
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

fn valid_workflow_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 128 {
        return false;
    }
    let mut characters = id.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    first.is_alphanumeric()
        && characters.all(|character| {
            character.is_alphanumeric() || character == '_' || character == '-'
        })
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
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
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
            return Err(ApiError::BadRequest(format!(
                "工作流存在重复连线 ID: {id}"
            )));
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
            return Err(ApiError::BadRequest(
                "工作流存在源或目标为空的连线".into(),
            ));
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
            }
            "output" if config_string(node, "output_key").is_empty() => {
                return Err(ApiError::BadRequest(format!(
                    "输出节点「{}」必须填写输出变量名",
                    node_label(node)
                )));
            }
            _ => {}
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

async fn get_definition_row(
    state: &AppState,
    id: &str,
) -> Result<Option<Value>, ApiError> {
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
    let workflows = rows
        .iter()
        .map(definition_from_row)
        .collect::<Vec<_>>();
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
            return Err(ApiError::BadRequest(
                "工作流 ID 不允许通过编辑更改".into(),
            ));
        }
        path_id
    };
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if id.is_empty() || name.is_empty() {
        return Err(ApiError::BadRequest(
            "工作流 id 和 name 不能为空".into(),
        ));
    }
    if path_id.is_empty() && !valid_workflow_id(id) {
        return Err(ApiError::BadRequest(
            "工作流 ID 必须以字母或数字开头，仅含字母、数字、下划线、连字符，且不超过 128 字节".into(),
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
        let next_version = requested_version.max(current_version + 1);
        sqlx::query(
            "UPDATE workflow_definitions SET name = ?, description = ?, version = ?, graph_json = ?, enabled = ?, updated_at = ? WHERE id = ?",
        )
        .bind(name)
        .bind(description)
        .bind(next_version)
        .bind(&graph_json)
        .bind(i64::from(enabled))
        .bind(&now)
        .bind(id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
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
    let mut node_map = nodes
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
        .collect::<VecDeque<_>>();
    let mut ordered = Vec::new();
    let mut visited = BTreeSet::new();
    while let Some(id) = queue.pop_front() {
        if !visited.insert(id.clone()) {
            continue;
        }
        if let Some(node) = node_map.remove(&id) {
            ordered.push(node);
        }
        for target in outgoing.get(&id).into_iter().flatten() {
            if let Some(degree) = incoming.get_mut(target) {
                *degree = degree.saturating_sub(1);
                if *degree == 0 {
                    queue.push_back(target.clone());
                }
            }
        }
    }
    Ok((ordered, edges))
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
    let mut outputs = Map::new();
    let mut node_outputs = Map::new();
    let mut executed = Vec::new();
    let mut skipped = Vec::new();
    let mut trace = Vec::new();
    let mut values = inputs.clone();
    values
        .entry("message")
        .or_insert_with(|| json!(""));
    let matches = edges
        .iter()
        .filter_map(|edge| {
            Some((
                edge["source"].as_str()?.to_owned(),
                edge["target"].as_str().map(str::to_owned)?,
            ))
        })
        .collect::<Vec<_>>();
    let mut allowed = BTreeSet::new();
    for node in nodes {
        let id = node_id(&node);
        let kind = node_type(&node);
        let label = node_label(&node);
        let kind_has_pred = matches.iter().any(|(_, target)| target == &id);
        let kind_has_next = matches.iter().any(|(source, _)| source == &id);
        if kind != "start"
            && kind_has_pred
            && !matches
                .iter()
                .filter(|(_, target)| target == &id)
                .any(|(source, _)| allowed.contains(source))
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
                let matched = expression.contains("contains")
                    && expression
                        .split('"')
                        .nth(1)
                        .is_some_and(|needle| {
                            values
                                .values()
                                .any(|value| value.to_string().contains(needle))
                        });
                ("completed", json!({ "expression": expression, "matched": matched }))
            }
            "output" => {
                let key = config_string(&node, "output_key");
                let value = node
                    .get("config")
                    .and_then(|config| config.get("static_value"))
                    .cloned()
                    .or_else(|| values.get("previous").cloned())
                    .unwrap_or(Value::Null);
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
                }),
            ),
            "end" => ("completed", json!({ "result": values.get("previous").cloned().unwrap_or(Value::Null) })),
            _ => ("skipped", json!({ "reason": "未知节点类型" })),
        };
        node_outputs.insert(id.clone(), output.clone());
        values.insert("previous".into(), output.clone());
        executed.push(label.clone());
        trace.push(json!({
            "nodeId": id,
            "label": label,
            "type": kind,
            "status": status,
            "error": "",
            "output": output,
        }));
        if kind_has_next && status != "skipped" {
            allowed.insert(id);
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
    let high_risk = ["执行", "命令", "删除", "攻击", "利用", "exploit", "shell", "payload"]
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
        return Ok(false);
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
            let input = serde_json::from_str::<Value>(&row.get::<String, _>("input_json")).unwrap_or(Value::Null);
            let output = serde_json::from_str::<Value>(&row.get::<String, _>("output_json")).unwrap_or(Value::Null);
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
    let approved = payload
        .get("approved")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let comment = payload
        .get("comment")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let status = if approved { "completed" } else { "failed" };
    let now = crate::db::sqlite_time_now();
    sqlx::query(
        "UPDATE workflow_runs SET status = ?, output_json = ?, error = ?, finished_at = ? WHERE id = ?",
    )
    .bind(status)
    .bind(if approved {
        json!({ "hitl": { "approved": true, "comment": comment } }).to_string()
    } else {
        String::new()
    })
    .bind(if approved { "" } else { "HITL approval denied" })
    .bind(&now)
    .bind(run_id.trim())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "response": if approved { "工作流审批已通过" } else { "工作流审批已拒绝" },
        "workflowRunId": run_id,
        "status": status,
        "awaitingHitl": false,
    })))
}
