use super::*;

pub(super) const CONTINUATION_AUTO: &str = "auto";
pub(super) const CONTINUATION_NOTIFY_ONLY: &str = "notify_only";
pub(super) const CONTINUATION_NONE: &str = "none";
pub(super) const DELIVERY_AFTER_TURN: &str = "after_turn";
pub(super) const DELIVERY_NEXT_CHECKPOINT: &str = "next_checkpoint";

pub(super) const DEFAULT_RUNNING_PROMPT: &str = "ASM 扫描结果已完成并已自动同步至统一资产库与漏洞库。\n平台：{{provider}}\n类型：{{task_type}}\n任务 ID：{{task_id}}\n任务名称：{{task_name}}\n目标：{{targets}}\n结果同步状态：{{sync_status}}\n\n你收到本消息时该对话仍有任务在运行。请先完成正在进行的工作，随后结合已自动汇入的统一资产库/漏洞管理（query_assets / list_vulnerabilities）与 ASM MCP（asm_list_assets）继续深度验证，并将关键结论写入项目黑板（upsert_project_fact）。";
pub(super) const DEFAULT_IDLE_PROMPT: &str = "ASM 扫描结果已完成并已自动同步至统一资产库与漏洞库。\n平台：{{provider}}\n类型：{{task_type}}\n任务 ID：{{task_id}}\n任务名称：{{task_name}}\n目标：{{targets}}\n结果同步状态：{{sync_status}}\n\n继续原任务。发现的站点/IP/服务与低危以上漏洞已自动沉淀至平台统一资产库与漏洞管理；请结合 query_assets、list_vulnerabilities 及 asm_list_assets 读取详细结果，开展重点验证并及时调用 upsert_project_fact 更新项目黑板。";
pub(super) const DEFAULT_TASK_CENTER_PROMPT: &str = "ASM 扫描结果已完成并已本地化及自动入库。\n平台：{{provider}}\n资源 ID：{{resource_id}}\n类型：{{task_type}}\n任务 ID：{{task_id}}\n任务名称：{{task_name}}\n目标：{{targets}}\n结果同步状态：{{sync_status}}\n\n这是由 ASM 扫描中心在扫描结果与截图全部本地化后启动的自动分析任务（站点/IP/服务与漏洞已自动同步至统一资产库和漏洞管理）。请使用上述资源 ID 与任务 ID，通过 asm_list_assets、query_assets、list_vulnerabilities 核查高价值攻击面与风险证据，完成复核并沉淀项目事实。";

#[derive(Debug, Clone)]
pub(super) struct AgentContinuationSettings {
    pub(super) behavior: String,
    pub(super) delivery_mode: String,
    pub(super) running_prompt: String,
    pub(super) idle_prompt: String,
}

impl Default for AgentContinuationSettings {
    fn default() -> Self {
        Self {
            behavior: CONTINUATION_AUTO.to_owned(),
            delivery_mode: DELIVERY_AFTER_TURN.to_owned(),
            running_prompt: DEFAULT_RUNNING_PROMPT.to_owned(),
            idle_prompt: DEFAULT_IDLE_PROMPT.to_owned(),
        }
    }
}

pub(super) fn truncate_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

pub(super) fn normalize_continuation_behavior(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | CONTINUATION_AUTO => CONTINUATION_AUTO.to_owned(),
        CONTINUATION_NOTIFY_ONLY => CONTINUATION_NOTIFY_ONLY.to_owned(),
        CONTINUATION_NONE => CONTINUATION_NONE.to_owned(),
        _ => CONTINUATION_NONE.to_owned(),
    }
}

pub(super) fn normalize_delivery_mode(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        DELIVERY_NEXT_CHECKPOINT => DELIVERY_NEXT_CHECKPOINT.to_owned(),
        _ => DELIVERY_AFTER_TURN.to_owned(),
    }
}

pub(super) fn normalize_continuation_settings(input: Option<&Value>) -> AgentContinuationSettings {
    let defaults = AgentContinuationSettings::default();
    let Some(input) = input else {
        return defaults;
    };
    let running_prompt = input
        .get("running_prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| truncate_chars(value, 8000))
        .unwrap_or(defaults.running_prompt);
    let idle_prompt = input
        .get("idle_prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| truncate_chars(value, 8000))
        .unwrap_or(defaults.idle_prompt);
    AgentContinuationSettings {
        behavior: normalize_continuation_behavior(
            input.get("behavior").and_then(Value::as_str).unwrap_or(""),
        ),
        delivery_mode: normalize_delivery_mode(
            input
                .get("delivery_mode")
                .and_then(Value::as_str)
                .unwrap_or(""),
        ),
        running_prompt,
        idle_prompt,
    }
}

pub(super) fn settings_json(settings: &AgentContinuationSettings) -> Value {
    json!({
        "behavior": settings.behavior,
        "delivery_mode": settings.delivery_mode,
        "running_prompt": settings.running_prompt,
        "idle_prompt": settings.idle_prompt,
    })
}

pub(super) fn resource_continuation_settings(metadata: &Value) -> AgentContinuationSettings {
    normalize_continuation_settings(metadata.get("agent_continuation"))
}

pub(super) fn merge_resource_continuation_metadata(mut metadata: Value, payload: &Value) -> Value {
    if !metadata.is_object() {
        metadata = json!({});
    }
    if let Some(settings) = payload.get("agent_continuation") {
        let normalized = normalize_continuation_settings(Some(settings));
        if let Some(object) = metadata.as_object_mut() {
            object.insert("agent_continuation".into(), settings_json(&normalized));
        }
    }
    metadata
}

#[derive(Debug, Clone)]
pub(super) struct AsmContinuation {
    pub(super) id: String,
    pub(super) task_ids_json: String,
    pub(super) conversation_id: String,
    pub(super) owner_user_id: String,
    pub(super) trigger_source: String,
    pub(super) behavior: String,
    pub(super) delivery_mode: String,
    pub(super) running_prompt: String,
    pub(super) idle_prompt: String,
    pub(super) status: String,
    pub(super) agent_was_running: bool,
    pub(super) agent_started_at: Option<String>,
    pub(super) consumed_task_ids_json: String,
    pub(super) consumed_at: Option<String>,
    pub(super) consumed_tool: String,
    pub(super) attempts: i64,
    pub(super) last_error: String,
    pub(super) ready_at: Option<String>,
    pub(super) completed_at: Option<String>,
    pub(super) created_at: String,
    pub(super) updated_at: String,
}

pub(super) const CONTINUATION_SELECT: &str = "SELECT id, task_ids_json, conversation_id, owner_user_id, trigger_source, behavior, delivery_mode, running_prompt, idle_prompt, status, agent_was_running, agent_started_at, consumed_task_ids_json, consumed_at, consumed_tool, attempts, last_error, ready_at, completed_at, created_at, updated_at FROM asm_agent_continuations";

pub(super) fn continuation_from_row(row: &sqlx::sqlite::SqliteRow) -> AsmContinuation {
    let mut trigger_source = row.get::<String, _>("trigger_source");
    if trigger_source.trim().is_empty() {
        trigger_source = "agent_mcp".into();
    }
    let mut delivery_mode = row.get::<String, _>("delivery_mode");
    if delivery_mode.trim().is_empty() {
        delivery_mode = DELIVERY_AFTER_TURN.into();
    }
    let mut consumed_task_ids_json = row.get::<String, _>("consumed_task_ids_json");
    if consumed_task_ids_json.trim().is_empty() {
        consumed_task_ids_json = "[]".into();
    }
    AsmContinuation {
        id: row.get("id"),
        task_ids_json: row.get("task_ids_json"),
        conversation_id: row.get("conversation_id"),
        owner_user_id: row.get("owner_user_id"),
        trigger_source,
        behavior: row.get("behavior"),
        delivery_mode,
        running_prompt: row.get("running_prompt"),
        idle_prompt: row.get("idle_prompt"),
        status: row.get("status"),
        agent_was_running: row.get::<i64, _>("agent_was_running") != 0,
        agent_started_at: row
            .try_get::<Option<String>, _>("agent_started_at")
            .ok()
            .flatten(),
        consumed_task_ids_json,
        consumed_at: row
            .try_get::<Option<String>, _>("consumed_at")
            .ok()
            .flatten(),
        consumed_tool: row.get("consumed_tool"),
        attempts: row.get("attempts"),
        last_error: row.get("last_error"),
        ready_at: row.try_get::<Option<String>, _>("ready_at").ok().flatten(),
        completed_at: row
            .try_get::<Option<String>, _>("completed_at")
            .ok()
            .flatten(),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

pub(super) fn continuation_task_ids(raw: &str) -> Vec<String> {
    let parsed = serde_json::from_str::<Vec<String>>(raw).unwrap_or_default();
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for value in parsed {
        let value = value.trim().to_owned();
        if value.is_empty() || !seen.insert(value.clone()) {
            continue;
        }
        result.push(value);
    }
    result
}

pub(super) fn continuation_task_set(raw: &str) -> HashSet<String> {
    continuation_task_ids(raw).into_iter().collect()
}

pub(super) fn new_continuation_id() -> String {
    let value = uuid::Uuid::new_v4().simple().to_string();
    format!("asmcont_{}", &value[..20])
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn insert_continuation(
    state: &AppState,
    task_ids: &[String],
    conversation_id: &str,
    owner_user_id: &str,
    trigger_source: &str,
    behavior: &str,
    delivery_mode: &str,
    running_prompt: &str,
    idle_prompt: &str,
) -> Result<AsmContinuation, ApiError> {
    let item = AsmContinuation {
        id: new_continuation_id(),
        task_ids_json: serde_json::to_string(task_ids).unwrap_or_else(|_| "[]".into()),
        conversation_id: conversation_id.trim().to_owned(),
        owner_user_id: owner_user_id.trim().to_owned(),
        trigger_source: trigger_source.trim().to_owned(),
        behavior: behavior.trim().to_owned(),
        delivery_mode: delivery_mode.trim().to_owned(),
        running_prompt: running_prompt.to_owned(),
        idle_prompt: idle_prompt.to_owned(),
        status: "waiting".into(),
        agent_was_running: false,
        agent_started_at: None,
        consumed_task_ids_json: "[]".into(),
        consumed_at: None,
        consumed_tool: String::new(),
        attempts: 0,
        last_error: String::new(),
        ready_at: None,
        completed_at: None,
        created_at: now(),
        updated_at: now(),
    };
    sqlx::query(
        r#"
        INSERT INTO asm_agent_continuations
            (id, task_ids_json, conversation_id, owner_user_id, trigger_source, behavior,
             delivery_mode, running_prompt, idle_prompt, status, agent_was_running,
             agent_started_at, consumed_task_ids_json, consumed_at, consumed_tool,
             attempts, last_error, ready_at, completed_at, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'waiting', 0, NULL, '[]', NULL, '', 0, '', NULL, NULL, ?, ?)
        "#,
    )
    .bind(&item.id)
    .bind(&item.task_ids_json)
    .bind(&item.conversation_id)
    .bind(&item.owner_user_id)
    .bind(&item.trigger_source)
    .bind(&item.behavior)
    .bind(&item.delivery_mode)
    .bind(&item.running_prompt)
    .bind(&item.idle_prompt)
    .bind(&item.created_at)
    .bind(&item.updated_at)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(item)
}

pub(super) async fn get_continuation(state: &AppState, id: &str) -> Result<Option<AsmContinuation>, ApiError> {
    let row = sqlx::query(&format!("{CONTINUATION_SELECT} WHERE id = ?"))
        .bind(id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(row.as_ref().map(continuation_from_row))
}

pub(super) async fn update_continuation(state: &AppState, item: &AsmContinuation) -> Result<(), ApiError> {
    let updated_at = now();
    sqlx::query(
        r#"
        UPDATE asm_agent_continuations
        SET status = ?, agent_was_running = ?, agent_started_at = ?, attempts = ?,
            last_error = ?, ready_at = ?, completed_at = ?, updated_at = ?
        WHERE id = ? AND status NOT IN ('user_stopped', 'agent_consumed')
        "#,
    )
    .bind(&item.status)
    .bind(i64::from(item.agent_was_running))
    .bind(&item.agent_started_at)
    .bind(item.attempts)
    .bind(&item.last_error)
    .bind(&item.ready_at)
    .bind(&item.completed_at)
    .bind(&updated_at)
    .bind(&item.id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(())
}

pub(super) async fn list_pending_continuations(
    state: &AppState,
    limit: i64,
) -> Result<Vec<AsmContinuation>, ApiError> {
    let limit = limit.clamp(1, 100);
    let rows = sqlx::query(&format!(
        "{CONTINUATION_SELECT} WHERE status IN ('waiting','ready','retry','queued') ORDER BY created_at ASC LIMIT ?"
    ))
    .bind(limit)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(rows.iter().map(continuation_from_row).collect())
}

pub(super) async fn recover_stale_continuations(state: &AppState, before: &str) -> Result<u64, ApiError> {
    let result = sqlx::query(
        "UPDATE asm_agent_continuations SET status = 'retry', last_error = '服务重启后恢复续跑', updated_at = ? WHERE status = 'running' AND updated_at < ?",
    )
    .bind(now())
    .bind(before)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(result.rows_affected())
}

pub(super) async fn claim_continuation_for_delivery(
    state: &AppState,
    id: &str,
) -> Result<(AsmContinuation, bool), ApiError> {
    let result = sqlx::query(
        "UPDATE asm_agent_continuations SET status = 'running', attempts = attempts + 1, last_error = '', updated_at = ? WHERE id = ? AND status IN ('ready','retry','queued')",
    )
    .bind(now())
    .bind(id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let item = get_continuation(state, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("ASM Agent 联动记录不存在".into()))?;
    Ok((item, result.rows_affected() > 0))
}

pub(crate) async fn stop_continuations_for_conversation(
    state: &AppState,
    conversation_id: &str,
    reason: &str,
) -> Result<u64, ApiError> {
    let conversation_id = conversation_id.trim();
    if conversation_id.is_empty() {
        return Ok(0);
    }
    let reason = if reason.trim().is_empty() {
        "用户主动停止来源 Agent 对话，不再自动恢复"
    } else {
        reason.trim()
    };
    let timestamp = now();
    let result = sqlx::query(
        "UPDATE asm_agent_continuations SET status = 'user_stopped', last_error = ?, completed_at = ?, updated_at = ? WHERE conversation_id = ? AND status IN ('waiting','ready','retry','queued','running')",
    )
    .bind(reason)
    .bind(&timestamp)
    .bind(&timestamp)
    .bind(conversation_id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(result.rows_affected())
}

#[derive(Debug, Clone, Default)]
pub struct ContinuationConsumption {
    pub consumed: bool,
    pub task_id: String,
    pub matched_continuation_ids: Vec<String>,
    pub suppressed_continuation_ids: Vec<String>,
    pub message: String,
}

pub async fn consume_continuation_task(
    state: &AppState,
    conversation_id: &str,
    task_id: &str,
    tool_name: &str,
) -> Result<ContinuationConsumption, ApiError> {
    let conversation_id = conversation_id.trim();
    let task_id = task_id.trim();
    if conversation_id.is_empty() || task_id.is_empty() {
        return Ok(ContinuationConsumption {
            task_id: task_id.to_owned(),
            ..Default::default()
        });
    }
    let tool_name = if tool_name.trim().is_empty() {
        "asm_list_assets"
    } else {
        tool_name.trim()
    };
    let mut transaction = state.db.pool().begin().await.map_err(DatabaseError::from)?;
    let candidates = sqlx::query(
        "SELECT id, task_ids_json, consumed_task_ids_json, status FROM asm_agent_continuations WHERE conversation_id = ? AND status IN ('waiting','ready','retry','queued') ORDER BY created_at ASC",
    )
    .bind(conversation_id)
    .fetch_all(&mut *transaction)
    .await
    .map_err(DatabaseError::from)?;
    let mut result = ContinuationConsumption {
        task_id: task_id.to_owned(),
        ..Default::default()
    };
    let timestamp = now();
    for row in candidates {
        let id: String = row.get("id");
        let task_ids = continuation_task_ids(&row.get::<String, _>("task_ids_json"));
        if !task_ids.iter().any(|value| value == task_id) {
            continue;
        }
        let status: String = row.get("status");
        let mut consumed = continuation_task_ids(&row.get::<String, _>("consumed_task_ids_json"));
        if !consumed.iter().any(|value| value == task_id) {
            consumed.push(task_id.to_owned());
        }
        let ordered = task_ids
            .iter()
            .filter(|value| consumed.iter().any(|item| item == *value))
            .cloned()
            .collect::<Vec<_>>();
        let fully_consumed = !task_ids.is_empty() && ordered.len() == task_ids.len();
        let next_status = if fully_consumed {
            "agent_consumed"
        } else {
            status.as_str()
        };
        let consumed_json = serde_json::to_string(&ordered).unwrap_or_else(|_| "[]".into());
        let update = sqlx::query(
            "UPDATE asm_agent_continuations SET consumed_task_ids_json = ?, consumed_at = ?, consumed_tool = ?, status = ?, completed_at = CASE WHEN ? = 'agent_consumed' THEN ? ELSE completed_at END, last_error = '', updated_at = ? WHERE id = ? AND status = ?",
        )
        .bind(&consumed_json)
        .bind(&timestamp)
        .bind(tool_name)
        .bind(next_status)
        .bind(next_status)
        .bind(&timestamp)
        .bind(&timestamp)
        .bind(&id)
        .bind(&status)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
        if update.rows_affected() == 0 {
            continue;
        }
        result.matched_continuation_ids.push(id.clone());
        if fully_consumed {
            result.suppressed_continuation_ids.push(id);
        }
    }
    transaction.commit().await.map_err(DatabaseError::from)?;
    result.consumed = !result.matched_continuation_ids.is_empty();
    if !result.suppressed_continuation_ids.is_empty() {
        result.message = "Agent 已主动读取全部关联扫描结果，系统不会重复插入 ASM 完成通知".into();
    } else if result.consumed {
        result.message = "Agent 已主动读取该扫描结果；多任务联动仅保留尚未读取的任务".into();
    }
    Ok(result)
}

pub(super) fn provider_display_name(provider: &str) -> String {
    match asm_upstream::normalize_provider(provider) {
        Some(asm_upstream::PROVIDER_ARL) => "ARL 灯塔".into(),
        Some(asm_upstream::PROVIDER_XINGRIN) => "XingRin 星环".into(),
        Some(asm_upstream::PROVIDER_SCOPESENTRY) => "ScopeSentry".into(),
        _ => provider.to_owned(),
    }
}

pub(super) fn continuation_task_type(options: &Value, provider: &str) -> String {
    for key in [
        "task_type",
        "task_mode",
        "port_scan_type",
        "required_port_scope",
    ] {
        if let Some(value) = options.get(key).and_then(Value::as_str)
            && !value.trim().is_empty()
        {
            return value.trim().to_owned();
        }
    }
    asm_upstream::normalize_provider(provider)
        .unwrap_or("asset_discovery")
        .to_owned()
}

pub(super) fn render_continuation_prompt(
    template: &str,
    tasks: &[sqlx::sqlite::SqliteRow],
    sync_status: &str,
) -> String {
    let Some(first) = tasks.first() else {
        return template.to_owned();
    };
    let ids = tasks
        .iter()
        .map(|task| task.get::<String, _>("id"))
        .collect::<Vec<_>>()
        .join(", ");
    let targets = tasks
        .iter()
        .map(|task| task.get::<String, _>("target").trim().to_owned())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    let options = serde_json::from_str::<Value>(&first.get::<String, _>("options_json"))
        .unwrap_or_else(|_| json!({}));
    let provider: String = first.get("provider");
    let replacements = [
        ("{{provider}}", provider_display_name(&provider)),
        ("{{resource_id}}", first.get::<String, _>("resource_id")),
        ("{{task_type}}", continuation_task_type(&options, &provider)),
        ("{{task_id}}", ids),
        ("{{task_name}}", first.get::<String, _>("name")),
        ("{{targets}}", targets),
        ("{{sync_status}}", sync_status.to_owned()),
    ];
    let mut rendered = template.to_owned();
    for (placeholder, value) in replacements {
        rendered = rendered.replace(placeholder, &value);
    }
    rendered
}

pub(super) fn result_sync_json(
    provider: &str,
    task_status: &str,
    states: &[sqlx::sqlite::SqliteRow],
) -> Value {
    let types = asm_upstream::result_types(provider);
    let total_types = types.len();
    let mut completed_types = 0_usize;
    let mut failed = 0_usize;
    let mut item_count = 0_i64;
    let mut current_type = String::new();
    let mut status = "pending".to_owned();
    let mut last_error = String::new();
    let mut started_at: Option<String> = None;
    let mut synced_at: Option<String> = None;
    let mut type_views = Vec::new();
    for row in states {
        let state_status: String = row.get("status");
        item_count += row.get::<i64, _>("item_count");
        let row_started: Option<String> = row
            .try_get::<Option<String>, _>("started_at")
            .ok()
            .flatten();
        if let Some(value) = row_started.as_ref()
            && started_at.as_ref().is_none_or(|current| value > current)
        {
            started_at = Some(value.clone());
        }
        let row_synced: Option<String> =
            row.try_get::<Option<String>, _>("synced_at").ok().flatten();
        if let Some(value) = row_synced.as_ref()
            && synced_at.as_ref().is_none_or(|current| value > current)
        {
            synced_at = Some(value.clone());
        }
        match state_status.as_str() {
            "completed" => completed_types += 1,
            "syncing" | "running" => {
                status = "syncing".into();
                current_type = row.get::<String, _>("asset_type");
            }
            "failed" => {
                failed += 1;
                if last_error.is_empty() {
                    last_error = row.get::<String, _>("last_error");
                }
            }
            _ => {}
        }
        type_views.push(json!({
            "asset_type": row.get::<String, _>("asset_type"),
            "status": state_status,
            "item_count": row.get::<i64, _>("item_count"),
            "last_error": row.get::<String, _>("last_error"),
            "started_at": row.try_get::<Option<String>, _>("started_at").ok().flatten(),
            "synced_at": row.try_get::<Option<String>, _>("synced_at").ok().flatten(),
            "updated_at": row.get::<String, _>("updated_at"),
        }));
    }
    if status != "syncing" {
        status = if total_types > 0 && completed_types >= total_types {
            "completed".into()
        } else if failed > 0 && completed_types > 0 {
            "partial".into()
        } else if failed > 0 {
            "failed".into()
        } else if task_status != "completed" {
            "waiting".into()
        } else {
            "pending".into()
        };
    }
    json!({
        "status": status,
        "current_type": current_type,
        "completed_types": completed_types,
        "total_types": total_types,
        "item_count": item_count,
        "last_error": last_error,
        "started_at": started_at,
        "synced_at": synced_at,
        "types": type_views,
    })
}

pub(super) async fn result_sync_view(
    state: &AppState,
    task: &sqlx::sqlite::SqliteRow,
) -> Result<Value, ApiError> {
    let rows = sqlx::query(
        "SELECT asset_type, status, item_count, last_error, started_at, synced_at, updated_at FROM asm_result_sync_states WHERE task_id = ? ORDER BY asset_type",
    )
    .bind(task.get::<String, _>("id"))
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let provider =
        asm_upstream::normalize_provider(&task.get::<String, _>("provider")).unwrap_or("arl");
    Ok(result_sync_json(
        provider,
        &task.get::<String, _>("status"),
        &rows,
    ))
}

pub(super) async fn screenshot_sync_state(
    state: &AppState,
    task_id: &str,
) -> Result<(bool, String), ApiError> {
    let row =
        sqlx::query("SELECT status, last_error FROM asm_screenshot_sync_states WHERE task_id = ?")
            .bind(task_id)
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
    let Some(row) = row else {
        return Ok((false, String::new()));
    };
    let status: String = row.get("status");
    let last_error: String = row.get("last_error");
    match status.as_str() {
        "completed" | "failed" => Ok((false, last_error)),
        _ => Ok((true, last_error)),
    }
}

pub(super) fn continuation_history_phase(item: &AsmContinuation, tasks: &[Value]) -> String {
    match item.status.as_str() {
        "ready" => "awaiting_agent".into(),
        "retry" => "retry_wait".into(),
        "queued" => {
            if item.delivery_mode == DELIVERY_NEXT_CHECKPOINT && item.agent_was_running {
                "checkpoint_pending".into()
            } else {
                "queued_active".into()
            }
        }
        "running" => "resuming".into(),
        "completed" => {
            if item.behavior == CONTINUATION_NOTIFY_ONLY {
                "recorded".into()
            } else {
                "success".into()
            }
        }
        "agent_consumed" => "agent_consumed".into(),
        "user_stopped" => "user_stopped".into(),
        "cancelled" => "scan_cancelled".into(),
        "failed" => "failed".into(),
        "waiting" => {
            if tasks.is_empty() {
                return "waiting_scan".into();
            }
            let mut all_completed = true;
            for task in tasks {
                match task["status"].as_str().unwrap_or("") {
                    "completed" => {}
                    "failed" | "stopped" => return "scan_cancelled".into(),
                    _ => all_completed = false,
                }
            }
            if all_completed {
                "localizing".into()
            } else {
                "scanning".into()
            }
        }
        _ => "failed".into(),
    }
}

pub(super) fn continuation_interaction_mode(item: &AsmContinuation) -> String {
    let consumed = continuation_task_ids(&item.consumed_task_ids_json);
    if item.status == "agent_consumed" {
        "agent_query".into()
    } else if !consumed.is_empty() {
        "mixed".into()
    } else if item.behavior == CONTINUATION_NOTIFY_ONLY {
        "record_only".into()
    } else {
        "system_push".into()
    }
}

