use super::*;

pub(super) fn config_base(state: &AppState) -> PathBuf {
    state
        .config_path
        .as_deref()
        .and_then(FsPath::parent)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| FsPath::new("."))
        .to_path_buf()
}

pub(super) fn directory_stats(root: &FsPath) -> (u64, u64) {
    fn visit(path: &FsPath, files: &mut u64, bytes: &mut u64) {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                visit(&path, files, bytes);
            } else if metadata.is_file() {
                *files += 1;
                *bytes += metadata.len();
            }
        }
    }
    let mut files = 0;
    let mut bytes = 0;
    visit(root, &mut files, &mut bytes);
    (files, bytes)
}

pub(super) const STORAGE_CATEGORIES: &[(&str, &str, &str, u64)] = &[
    (
        "workspace",
        "Agent 工作区",
        "Agent 运行产生的临时工作文件。",
        30,
    ),
    ("reduction", "上下文压缩", "上下文压缩派生记录。", 7),
    (
        "conversation_artifacts",
        "会话产物",
        "摘要记录与超长输入台账。",
        30,
    ),
    ("plantask", "计划任务看板", "Agent 计划任务派生文件。", 30),
    (
        "c2_artifacts",
        "C2 产物",
        "C2 回传文件、上传件和生成的 payload。",
        30,
    ),
    ("chat_uploads", "对话上传文件", "用户上传的附件。", 90),
    (
        "workflow_checkpoints",
        "工作流检查点",
        "工作流中断恢复文件。",
        7,
    ),
    ("diagnostic_logs", "诊断日志", "按天轮转的诊断日志。", 14),
];

pub(super) fn storage_root(state: &AppState, category: &str) -> PathBuf {
    let base = config_base(state);
    match category {
        "workspace" => PathBuf::from(&state.config.agent.workspace_root_dir),
        "reduction" => base.join("tmp/reduction"),
        "conversation_artifacts" => base.join("data/conversation_artifacts"),
        "plantask" => {
            let configured = state
                .config_document
                .read()
                .ok()
                .and_then(|document| {
                    document
                        .get("skills_dir")
                        .and_then(serde_yaml::Value::as_str)
                        .map(str::to_owned)
                })
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "skills".into());
            let skills = PathBuf::from(configured);
            let skills = if skills.is_absolute() {
                skills
            } else {
                base.join(skills)
            };
            let current = skills.join(".agent/plantask");
            let legacy = skills.join(".pi/plantask");
            if !current.exists() && legacy.exists() {
                legacy
            } else {
                current
            }
        }
        "c2_artifacts" => PathBuf::from(&state.config.agent.workspace_root_dir).join("c2-payloads"),
        "chat_uploads" => base.join("chat_uploads"),
        "workflow_checkpoints" => base.join("data/workflow-checkpoints"),
        "diagnostic_logs" => base.join("log"),
        _ => PathBuf::new(),
    }
}

pub(super) async fn storage_meta(
    State(_state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "storage:read")?;
    let categories = STORAGE_CATEGORIES
        .iter()
        .map(|(key, label, hint, retention)| {
            json!({
                "key": key,
                "label": label,
                "hint": hint,
                "enabled": true,
                "retention_days": retention,
                "default_retention": retention,
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "auto_clean": false,
        "interval_minutes": 360,
        "orphan_grace_days": 7,
        "active_grace_hours": 1,
        "categories": categories,
    })))
}

pub(super) async fn storage_status(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "storage:read")?;
    let started = Instant::now();
    let mut categories = Vec::new();
    let mut total_files = 0_u64;
    let mut total_bytes = 0_u64;
    for (key, label, _, retention) in STORAGE_CATEGORIES {
        let root = storage_root(&state, key);
        let (files, bytes) = directory_stats(&root);
        total_files += files;
        total_bytes += bytes;
        categories.push(json!({
            "key": key,
            "label": label,
            "path": root,
            "retention_days": retention,
            "file_count": files,
            "total_bytes": bytes,
            "removable_bytes": bytes,
        }));
    }
    Ok(Json(json!({
        "filesystem": {
            "path": state.config_path.as_deref().and_then(FsPath::parent).unwrap_or_else(|| FsPath::new(".")),
        },
        "categories": categories,
        "totals": {
            "file_count": total_files,
            "total_bytes": total_bytes,
            "removable_bytes": total_bytes,
        },
        "scanned_at": Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        "duration_ms": started.elapsed().as_millis() as u64,
    })))
}

pub(super) fn collect_old_files(root: &FsPath, cutoff: std::time::SystemTime, out: &mut Vec<(PathBuf, u64)>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            collect_old_files(&path, cutoff, out);
        } else if metadata.is_file() && metadata.modified().is_ok_and(|modified| modified < cutoff)
        {
            out.push((path, metadata.len()));
        }
    }
}

pub(super) async fn storage_cleanup(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "storage:write")?;
    let dry_run = payload
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let confirm = payload
        .get("confirm")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !dry_run && !confirm {
        return Err(ApiError::BadRequest(
            "real cleanup requires dry_run=false and confirm=true".into(),
        ));
    }
    let requested = payload
        .get("categories")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let selected = if requested.is_empty() {
        STORAGE_CATEGORIES
            .iter()
            .map(|(key, _, _, _)| (*key).to_owned())
            .collect::<Vec<_>>()
    } else {
        for key in &requested {
            if !STORAGE_CATEGORIES
                .iter()
                .any(|(known, _, _, _)| known == key)
            {
                return Err(ApiError::BadRequest(format!(
                    "unknown storage category: {key}"
                )));
            }
        }
        requested
    };
    let now = std::time::SystemTime::now();
    let mut candidates = Vec::new();
    for key in &selected {
        let retention = STORAGE_CATEGORIES
            .iter()
            .find(|(known, _, _, _)| known == key)
            .map(|(_, _, _, days)| *days)
            .unwrap_or(30);
        let cutoff = now
            .checked_sub(Duration::from_secs(retention.saturating_mul(86_400)))
            .unwrap_or(now);
        collect_old_files(&storage_root(&state, key), cutoff, &mut candidates);
    }
    let mut seen = HashSet::new();
    candidates.retain(|(path, _)| seen.insert(path.clone()));
    let mut deleted_files = 0_u64;
    let mut deleted_bytes = 0_u64;
    if !dry_run {
        for (path, size) in &candidates {
            if tokio::fs::remove_file(path).await.is_ok() {
                deleted_files += 1;
                deleted_bytes += *size;
            }
        }
    }
    Ok(Json(json!({
        "dry_run": dry_run,
        "selected_categories": selected,
        "matched_files": candidates.len(),
        "matched_bytes": candidates.iter().map(|(_, size)| *size).sum::<u64>(),
        "deleted_files": deleted_files,
        "deleted_bytes": deleted_bytes,
    })))
}

pub(super) async fn terminal_run(
    State(_state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "terminal:execute")?;
    let result = execute_terminal_payload(payload).await?;
    Ok(Json(result))
}

pub(super) fn terminal_command(payload: &Value) -> Result<(String, String, Option<PathBuf>), ApiError> {
    let command = required(payload, "command")?;
    if command.len() > 4096 {
        return Err(ApiError::BadRequest("command is too long".into()));
    }
    let mut shell = text(payload, "shell");
    if shell.is_empty() {
        shell = if cfg!(windows) {
            "cmd".into()
        } else {
            "sh".into()
        };
    }
    if !matches!(
        shell.as_str(),
        "sh" | "bash" | "zsh" | "cmd" | "powershell" | "pwsh"
    ) {
        return Err(ApiError::BadRequest("unsupported shell".into()));
    }
    let cwd = text(payload, "cwd");
    let cwd = if cwd.is_empty() {
        None
    } else {
        let current =
            std::env::current_dir().map_err(|error| ApiError::Internal(error.to_string()))?;
        let candidate = if FsPath::new(&cwd).is_absolute() {
            PathBuf::from(&cwd)
        } else {
            current.join(&cwd)
        };
        let canonical = candidate
            .canonicalize()
            .map_err(|_| ApiError::BadRequest("invalid working directory".into()))?;
        let current = current
            .canonicalize()
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        if !canonical.starts_with(&current) {
            return Err(ApiError::BadRequest(
                "working directory must remain inside the process directory".into(),
            ));
        }
        Some(canonical)
    };
    Ok((command, shell, cwd))
}

pub(super) fn terminal_program(shell: &str, command: &str) -> Command {
    let mut process = Command::new(shell);
    if cfg!(windows) {
        if shell == "cmd" {
            process.arg("/c").arg(command);
        } else {
            process.arg("-Command").arg(command);
        }
    } else {
        process.arg("-c").arg(command);
        process
            .env("COLUMNS", "256")
            .env("LINES", "40")
            .env("TERM", "xterm-256color");
    }
    process
}

pub(super) async fn execute_terminal_payload(payload: Value) -> Result<Value, ApiError> {
    let (command, shell, cwd) = terminal_command(&payload)?;
    let mut process = terminal_program(&shell, &command);
    process.kill_on_drop(true);
    if let Some(cwd) = cwd {
        process.current_dir(cwd);
    }
    process.stdout(Stdio::piped()).stderr(Stdio::piped());
    match tokio::time::timeout(Duration::from_secs(1800), process.output()).await {
        Ok(Ok(output)) => {
            let stdout = truncate_terminal_output(&output.stdout);
            let stderr = truncate_terminal_output(&output.stderr);
            let exit_code = output.status.code().unwrap_or(-1);
            Ok(json!({
                "stdout": stdout,
                "stderr": stderr,
                "exit_code": exit_code,
                "error": if output.status.success() { Value::Null } else { Value::String(format!("process exited with status {exit_code}")) },
            }))
        }
        Ok(Err(error)) => Err(ApiError::Internal(format!(
            "failed to start terminal command: {error}"
        ))),
        Err(_) => Ok(json!({
            "stdout": "",
            "stderr": "",
            "exit_code": -1,
            "error": "command execution timed out after 1800 seconds",
        })),
    }
}

pub(super) fn truncate_terminal_output(bytes: &[u8]) -> String {
    const LIMIT: usize = 256 * 1024;
    let truncated = bytes.len() > LIMIT;
    let slice = &bytes[..bytes.len().min(LIMIT)];
    let mut value = String::from_utf8_lossy(slice)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if truncated {
        value.push_str("\n...(输出已截断)\n");
    }
    value
}

pub(super) async fn terminal_run_stream(
    State(_state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Response, ApiError> {
    require(&authenticated, "terminal:execute")?;
    let result = execute_terminal_payload(payload).await?;
    let mut body = String::new();
    for (kind, field) in [("out", "stdout"), ("err", "stderr")] {
        let data = result
            .get(field)
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !data.is_empty() {
            body.push_str("data: ");
            body.push_str(&json!({"t": kind, "d": data, "c": 0}).to_string());
            body.push_str("\n\n");
        }
    }
    body.push_str("data: ");
    body.push_str(
        &json!({
            "t": "exit",
            "c": result.get("exit_code").and_then(Value::as_i64).unwrap_or(-1),
        })
        .to_string(),
    );
    body.push_str("\n\n");
    let mut response = Response::new(Body::from(body));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Ok(response)
}

pub(super) async fn terminal_ws(
    websocket: WebSocketUpgrade,
    authenticated: Authenticated,
) -> Result<Response, ApiError> {
    require(&authenticated, "terminal:execute")?;
    Ok(websocket.on_upgrade(handle_terminal_websocket))
}

pub(super) async fn handle_terminal_websocket(socket: axum::extract::ws::WebSocket) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let shell = if cfg!(windows) { "powershell" } else { "bash" };
    let Ok(mut child) = Command::new(shell)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    else {
        return;
    };
    let Some(mut stdin) = child.stdin.take() else {
        return;
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut stdout_lines = stdout.map(|stream| BufReader::new(stream).lines());
    let mut stderr_lines = stderr.map(|stream| BufReader::new(stream).lines());
    let (mut sink, mut stream) = socket.split();
    loop {
        tokio::select! {
            incoming = stream.next() => {
                let Some(Ok(message)) = incoming else { break };
                match message {
                    Message::Text(value) => {
                        if let Ok(value) = serde_json::from_str::<Value>(&value)
                            && value.get("type").and_then(Value::as_str) == Some("resize")
                        {
                            continue;
                        }
                        if stdin.write_all(value.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                    Message::Binary(value) => {
                        if stdin.write_all(&value).await.is_err() {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            line = async {
                match stdout_lines.as_mut() {
                    Some(lines) => lines.next_line().await,
                    None => std::future::pending().await,
                }
            } => {
                match line {
                    Ok(Some(line)) => {
                        if sink.send(Message::Text(format!("{line}\n").into())).await.is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            }
            line = async {
                match stderr_lines.as_mut() {
                    Some(lines) => lines.next_line().await,
                    None => std::future::pending().await,
                }
            } => {
                match line {
                    Ok(Some(line)) => {
                        if sink.send(Message::Text(format!("{line}\n").into())).await.is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        }
    }
    let _ = child.kill().await;
}

