#![forbid(unsafe_code)]

use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use agent_core::{ToolCall, ToolContext, ToolResult, ToolSpec};
use agent_tools::{ToolError, ToolExecutor, ToolRegistry};
use async_trait::async_trait;
use regex::RegexBuilder;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_READ_BYTES: usize = 200 * 1024;
const MAX_SEARCH_FILES: usize = 5_000;

pub struct BuiltinToolset {
    pub registry: ToolRegistry,
    pub specs: Vec<ToolSpec>,
}

impl BuiltinToolset {
    pub fn new(
        workspace_root: impl AsRef<Path>,
        shell_enabled: bool,
        network_enabled: bool,
    ) -> std::io::Result<Self> {
        std::fs::create_dir_all(workspace_root.as_ref())?;
        let root = workspace_root.as_ref().canonicalize()?;
        let mut registry = ToolRegistry::new();
        registry.register("read_file", Arc::new(ReadFileTool { root: root.clone() }));
        registry.register("write_file", Arc::new(WriteFileTool { root: root.clone() }));
        registry.register("list_files", Arc::new(ListFilesTool { root: root.clone() }));
        registry.register("grep", Arc::new(GrepTool { root: root.clone() }));
        let mut specs = vec![
            read_file_spec(),
            write_file_spec(),
            list_files_spec(),
            grep_spec(),
        ];
        if shell_enabled {
            registry.register("shell", Arc::new(ShellTool { root: root.clone() }));
            specs.push(shell_spec());
        }
        if network_enabled {
            registry.register("http_fetch", Arc::new(HttpFetchTool));
            specs.push(http_fetch_spec());
        }
        Ok(Self { registry, specs })
    }
}

pub fn builtin_tool_specs(shell_enabled: bool, network_enabled: bool) -> Vec<ToolSpec> {
    let mut specs = vec![
        read_file_spec(),
        write_file_spec(),
        list_files_spec(),
        grep_spec(),
    ];
    if shell_enabled {
        specs.push(shell_spec());
    }
    if network_enabled {
        specs.push(http_fetch_spec());
    }
    specs
}

struct ReadFileTool {
    root: PathBuf,
}

#[async_trait]
impl ToolExecutor for ReadFileTool {
    async fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        if context.cancel.is_cancelled() {
            return Ok(ToolResult::error("tool call cancelled"));
        }
        let result = async {
            let relative = required_string(&call.arguments, "path")?;
            let path = resolve_existing(&self.root, relative)?;
            let limit = call
                .arguments
                .get("max_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_READ_BYTES as u64)
                .clamp(1, MAX_TEXT_BYTES as u64) as usize;
            let file = tokio::fs::File::open(&path)
                .await
                .map_err(|error| format!("failed to open file: {error}"))?;
            let mut content = Vec::new();
            file.take((limit + 1) as u64)
                .read_to_end(&mut content)
                .await
                .map_err(|error| format!("failed to read file: {error}"))?;
            let truncated = content.len() > limit;
            content.truncate(limit);
            let text = String::from_utf8_lossy(&content).into_owned();
            Ok::<_, String>(json!({
                "path": relative,
                "content": text,
                "truncated": truncated,
            }))
        }
        .await;
        Ok(json_result(result))
    }
}

struct WriteFileTool {
    root: PathBuf,
}

#[async_trait]
impl ToolExecutor for WriteFileTool {
    async fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        if context.cancel.is_cancelled() {
            return Ok(ToolResult::error("tool call cancelled"));
        }
        let result = async {
            let relative = required_string(&call.arguments, "path")?;
            let content = required_string(&call.arguments, "content")?;
            if content.len() > MAX_TEXT_BYTES {
                return Err("content exceeds the 2 MiB limit".into());
            }
            let path = resolve_for_write(&self.root, relative)?;
            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|error| format!("failed to create parent directory: {error}"))?;
            }
            let mut file = tokio::fs::File::create(&path)
                .await
                .map_err(|error| format!("failed to create file: {error}"))?;
            file.write_all(content.as_bytes())
                .await
                .map_err(|error| format!("failed to write file: {error}"))?;
            file.flush()
                .await
                .map_err(|error| format!("failed to flush file: {error}"))?;
            Ok::<_, String>(json!({
                "path": relative,
                "bytes_written": content.len(),
            }))
        }
        .await;
        Ok(json_result(result))
    }
}

struct ListFilesTool {
    root: PathBuf,
}

#[async_trait]
impl ToolExecutor for ListFilesTool {
    async fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        if context.cancel.is_cancelled() {
            return Ok(ToolResult::error("tool call cancelled"));
        }
        let root = self.root.clone();
        let result = tokio::task::spawn_blocking(move || {
            let relative = optional_string(&call.arguments, "path").unwrap_or(".");
            let start = resolve_existing(&root, relative)?;
            if !start.is_dir() {
                return Err("path is not a directory".into());
            }
            let depth = call
                .arguments
                .get("max_depth")
                .and_then(Value::as_u64)
                .unwrap_or(2)
                .min(8) as usize;
            let limit = call
                .arguments
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(500)
                .clamp(1, 5_000) as usize;
            let mut entries = Vec::new();
            list_recursive(&root, &start, depth, limit, &mut entries)?;
            Ok::<_, String>(json!({
                "root": relative,
                "entries": entries,
                "truncated": entries.len() >= limit,
            }))
        })
        .await
        .map_err(|error| ToolError::Execution(error.to_string()))?;
        Ok(json_result(result))
    }
}

struct GrepTool {
    root: PathBuf,
}

#[async_trait]
impl ToolExecutor for GrepTool {
    async fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        if context.cancel.is_cancelled() {
            return Ok(ToolResult::error("tool call cancelled"));
        }
        let root = self.root.clone();
        let result = tokio::task::spawn_blocking(move || {
            let pattern = required_string(&call.arguments, "pattern")?;
            let relative = optional_string(&call.arguments, "path").unwrap_or(".");
            let case_sensitive = call
                .arguments
                .get("case_sensitive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let limit = call
                .arguments
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(100)
                .clamp(1, 1_000) as usize;
            let regex = RegexBuilder::new(pattern)
                .case_insensitive(!case_sensitive)
                .build()
                .map_err(|error| format!("invalid regular expression: {error}"))?;
            let start = resolve_existing(&root, relative)?;
            let files = collect_files(&root, &start, MAX_SEARCH_FILES)?;
            let mut matches = Vec::new();
            for file in files {
                if matches.len() >= limit {
                    break;
                }
                let Ok(bytes) = std::fs::read(&file) else {
                    continue;
                };
                if bytes.len() > MAX_TEXT_BYTES {
                    continue;
                }
                let Ok(text) = String::from_utf8(bytes) else {
                    continue;
                };
                for (index, line) in text.lines().enumerate() {
                    if regex.is_match(line) {
                        matches.push(json!({
                            "path": relative_path(&root, &file),
                            "line": index + 1,
                            "text": line.chars().take(500).collect::<String>(),
                        }));
                        if matches.len() >= limit {
                            break;
                        }
                    }
                }
            }
            Ok::<_, String>(json!({
                "matches": matches,
                "truncated": matches.len() >= limit,
            }))
        })
        .await
        .map_err(|error| ToolError::Execution(error.to_string()))?;
        Ok(json_result(result))
    }
}

struct ShellTool {
    root: PathBuf,
}

#[async_trait]
impl ToolExecutor for ShellTool {
    async fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        if context.cancel.is_cancelled() {
            return Ok(ToolResult::error("tool call cancelled"));
        }
        let command = required_string(&call.arguments, "command");
        let command = match command {
            Ok(value) if !value.trim().is_empty() => value,
            Ok(_) => return Ok(ToolResult::error("command must not be empty")),
            Err(error) => return Ok(ToolResult::error(error)),
        };
        let timeout_seconds = call
            .arguments
            .get("timeout_seconds")
            .and_then(Value::as_u64)
            .unwrap_or(60)
            .clamp(1, 300);
        let mut process = if cfg!(windows) {
            let mut process = tokio::process::Command::new("cmd");
            process.arg("/C").arg(command);
            process
        } else {
            let mut process = tokio::process::Command::new("/bin/sh");
            process.arg("-c").arg(command);
            process
        };
        process
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = process
            .spawn()
            .map_err(|error| ToolError::Execution(error.to_string()))?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdout_task = tokio::spawn(read_limited(stdout, 1024 * 1024));
        let stderr_task = tokio::spawn(read_limited(stderr, 1024 * 1024));
        let status = tokio::select! {
            status = child.wait() => status.map_err(|error| ToolError::Execution(error.to_string()))?,
            _ = tokio::time::sleep(Duration::from_secs(timeout_seconds)) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Ok(ToolResult::error(format!("command timed out after {timeout_seconds} seconds")));
            }
            _ = context.cancel.cancelled() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Ok(ToolResult::error("tool call cancelled"));
            }
        };
        let (stdout, _) = stdout_task.await.unwrap_or_default();
        let (stderr, _) = stderr_task.await.unwrap_or_default();
        let result = json!({
            "exit_code": status.code().unwrap_or(-1),
            "stdout": String::from_utf8_lossy(&stdout),
            "stderr": String::from_utf8_lossy(&stderr),
        });
        let mut result = ToolResult::ok(result.to_string());
        result.structured = Some(result_json_with_success(&result.content));
        if !status.success() {
            result.is_error = true;
        }
        Ok(result)
    }
}

struct HttpFetchTool;

#[async_trait]
impl ToolExecutor for HttpFetchTool {
    async fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        if context.cancel.is_cancelled() {
            return Ok(ToolResult::error("tool call cancelled"));
        }
        let result = async {
            let raw_url = required_string(&call.arguments, "url")?;
            let url = reqwest::Url::parse(raw_url)
                .map_err(|error| format!("invalid URL: {error}"))?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err("only http and https URLs are supported".into());
            }
            if !url.username().is_empty() || url.password().is_some() {
                return Err("URL credentials are not allowed".into());
            }
            let timeout = call
                .arguments
                .get("timeout_seconds")
                .and_then(Value::as_u64)
                .unwrap_or(20)
                .clamp(1, 120);
            let max_bytes = call
                .arguments
                .get("max_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(512 * 1024)
                .clamp(1, MAX_TEXT_BYTES as u64) as usize;
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(timeout))
                .redirect(reqwest::redirect::Policy::limited(5))
                .build()
                .map_err(|error| error.to_string())?;
            let mut response = tokio::select! {
                response = client.get(url).send() => response.map_err(|error| error.to_string())?,
                _ = context.cancel.cancelled() => return Err("tool call cancelled".into()),
            };
            let status = response.status().as_u16();
            let content_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let mut body = Vec::new();
            let mut truncated = false;
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|error| error.to_string())?
            {
                let remaining = max_bytes.saturating_sub(body.len());
                if chunk.len() > remaining {
                    body.extend_from_slice(&chunk[..remaining]);
                    truncated = true;
                    break;
                }
                body.extend_from_slice(&chunk);
            }
            Ok::<_, String>(json!({
                "status": status,
                "content_type": content_type,
                "body": String::from_utf8_lossy(&body),
                "truncated": truncated,
            }))
        }
        .await;
        Ok(json_result(result))
    }
}

async fn read_limited<R>(reader: Option<R>, limit: usize) -> (Vec<u8>, bool)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(reader) = reader else {
        return (Vec::new(), false);
    };
    let mut output = Vec::new();
    let mut limited = reader.take((limit + 1) as u64);
    if limited.read_to_end(&mut output).await.is_err() {
        return (output, false);
    }
    let truncated = output.len() > limit;
    output.truncate(limit);
    (output, truncated)
}

fn json_result(result: Result<Value, String>) -> ToolResult {
    match result {
        Ok(value) => {
            let content = value.to_string();
            let mut result = ToolResult::ok(content);
            result.structured = Some(value);
            result
        }
        Err(error) => ToolResult::error(error),
    }
}

fn result_json_with_success(content: &str) -> Value {
    serde_json::from_str(content).unwrap_or_else(|_| json!({ "content": content }))
}

fn required_string<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, String> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("{key} must be a non-empty string"))
}

fn optional_string<'a>(arguments: &'a Value, key: &str) -> Option<&'a str> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
}

fn ensure_relative(raw: &str) -> Result<PathBuf, String> {
    let path = Path::new(raw);
    if path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
    {
        return Err("path must stay inside the workspace".into());
    }
    Ok(path.to_path_buf())
}

fn resolve_existing(root: &Path, raw: &str) -> Result<PathBuf, String> {
    let relative = ensure_relative(raw)?;
    let candidate = root.join(relative);
    let canonical = candidate
        .canonicalize()
        .map_err(|error| format!("path does not exist: {error}"))?;
    if !canonical.starts_with(root) {
        return Err("path must stay inside the workspace".into());
    }
    Ok(canonical)
}

fn resolve_for_write(root: &Path, raw: &str) -> Result<PathBuf, String> {
    let relative = ensure_relative(raw)?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            continue;
        };
        current.push(part);
        if current.exists() {
            let canonical = current
                .canonicalize()
                .map_err(|error| format!("failed to resolve path: {error}"))?;
            if !canonical.starts_with(root) {
                return Err("path must stay inside the workspace".into());
            }
            current = canonical;
        }
    }
    if !current.starts_with(root) {
        return Err("path must stay inside the workspace".into());
    }
    Ok(current)
}

fn list_recursive(
    root: &Path,
    directory: &Path,
    depth: usize,
    limit: usize,
    entries: &mut Vec<Value>,
) -> Result<(), String> {
    if depth == 0 || entries.len() >= limit {
        return Ok(());
    }
    let mut children = std::fs::read_dir(directory)
        .map_err(|error| format!("failed to list directory: {error}"))?
        .filter_map(Result::ok)
        .collect::<Vec<_>>();
    children.sort_by_key(|entry| entry.file_name());
    for child in children {
        if entries.len() >= limit {
            break;
        }
        let file_type = match child.file_type() {
            Ok(file_type) if !file_type.is_symlink() => file_type,
            _ => continue,
        };
        let path = child.path();
        let metadata = child.metadata().ok();
        entries.push(json!({
            "path": relative_path(root, &path),
            "kind": if file_type.is_dir() { "directory" } else { "file" },
            "size": metadata.map(|value| value.len()).unwrap_or(0),
        }));
        if file_type.is_dir() {
            list_recursive(root, &path, depth.saturating_sub(1), limit, entries)?;
        }
    }
    Ok(())
}

fn collect_files(root: &Path, start: &Path, limit: usize) -> Result<Vec<PathBuf>, String> {
    if start.is_file() {
        return Ok(vec![start.to_path_buf()]);
    }
    let mut files = Vec::new();
    let mut stack = vec![start.to_path_buf()];
    while let Some(directory) = stack.pop() {
        if files.len() >= limit {
            break;
        }
        let children = std::fs::read_dir(&directory)
            .map_err(|error| format!("failed to list directory: {error}"))?;
        for child in children.filter_map(Result::ok) {
            let Ok(file_type) = child.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let path = child.path();
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file() && path.starts_with(root) {
                files.push(path);
                if files.len() >= limit {
                    break;
                }
            }
        }
    }
    Ok(files)
}

fn relative_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn read_file_spec() -> ToolSpec {
    ToolSpec {
        name: "read_file".into(),
        description: "Read a UTF-8 or binary file from the workspace with bounded output.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative path" },
                "max_bytes": { "type": "integer", "minimum": 1, "maximum": MAX_TEXT_BYTES }
            },
            "required": ["path"],
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

fn write_file_spec() -> ToolSpec {
    ToolSpec {
        name: "write_file".into(),
        description: "Create or replace a file inside the workspace.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative path" },
                "content": { "type": "string" }
            },
            "required": ["path", "content"],
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

fn list_files_spec() -> ToolSpec {
    ToolSpec {
        name: "list_files".into(),
        description: "List files and directories beneath a workspace-relative path.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "default": "." },
                "max_depth": { "type": "integer", "minimum": 0, "maximum": 8 },
                "limit": { "type": "integer", "minimum": 1, "maximum": 5000 }
            },
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

fn grep_spec() -> ToolSpec {
    ToolSpec {
        name: "grep".into(),
        description: "Search text files in the workspace with a regular expression.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string" },
                "path": { "type": "string", "default": "." },
                "case_sensitive": { "type": "boolean", "default": false },
                "limit": { "type": "integer", "minimum": 1, "maximum": 1000 }
            },
            "required": ["pattern"],
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

fn shell_spec() -> ToolSpec {
    ToolSpec {
        name: "shell".into(),
        description: "Run a command in the workspace with a strict timeout.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "command": { "type": "string" },
                "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 300 }
            },
            "required": ["command"],
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

fn http_fetch_spec() -> ToolSpec {
    ToolSpec {
        name: "http_fetch".into(),
        description: "Fetch an HTTP or HTTPS URL with bounded response size and timeout.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "url": { "type": "string" },
                "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 120 },
                "max_bytes": { "type": "integer", "minimum": 1, "maximum": MAX_TEXT_BYTES }
            },
            "required": ["url"],
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_core::ToolCall;
    use tokio_util::sync::CancellationToken;

    fn context() -> ToolContext {
        ToolContext {
            run_id: "run".into(),
            conversation_id: "conversation".into(),
            call_id: "call".into(),
            execution_id: "run:call".into(),
            cancel: CancellationToken::new(),
            session_entry_id: None,
            model: None,
            tools: None,
        }
    }

    fn call(name: &str, arguments: Value) -> ToolCall {
        ToolCall {
            id: "call".into(),
            name: name.into(),
            arguments,
            provider_id: None,
        }
    }

    #[tokio::test]
    async fn file_tools_round_trip_inside_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let tools = BuiltinToolset::new(temp.path(), false, false).unwrap();
        let write = tools
            .registry
            .execute(
                call(
                    "write_file",
                    json!({ "path": "notes/findings.txt", "content": "alpha\nbravo\n" }),
                ),
                context(),
            )
            .await;
        assert!(!write.is_error, "{}", write.content);
        let read = tools
            .registry
            .execute(
                call("read_file", json!({ "path": "notes/findings.txt" })),
                context(),
            )
            .await;
        assert!(!read.is_error);
        assert_eq!(read.structured.as_ref().unwrap()["content"], "alpha\nbravo\n");
        let search = tools
            .registry
            .execute(
                call("grep", json!({ "pattern": "^BRAVO$" })),
                context(),
            )
            .await;
        assert!(!search.is_error, "{}", search.content);
        assert_eq!(
            search.structured.as_ref().unwrap()["matches"][0]["path"],
            "notes/findings.txt"
        );
        let listing = tools
            .registry
            .execute(call("list_files", json!({})), context())
            .await;
        assert!(!listing.is_error);
        assert!(
            listing.structured.as_ref().unwrap()["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["path"] == "notes/findings.txt")
        );
    }

    #[tokio::test]
    async fn rejects_parent_traversal() {
        let temp = tempfile::tempdir().unwrap();
        let tools = BuiltinToolset::new(temp.path(), false, false).unwrap();
        let result = tools
            .registry
            .execute(
                call("read_file", json!({ "path": "../outside.txt" })),
                context(),
            )
            .await;
        assert!(result.is_error);
        assert!(result.content.contains("inside the workspace"));
    }

    #[tokio::test]
    async fn shell_is_opt_in_and_cancellable() {
        let temp = tempfile::tempdir().unwrap();
        let disabled = BuiltinToolset::new(temp.path(), false, false).unwrap();
        assert!(!disabled.registry.contains("shell"));

        let enabled = BuiltinToolset::new(temp.path(), true, false).unwrap();
        let result = enabled
            .registry
            .execute(
                call(
                    "shell",
                    json!({ "command": "printf 'tool-ok'", "timeout_seconds": 5 }),
                ),
                context(),
            )
            .await;
        assert!(!result.is_error, "{}", result.content);
        assert_eq!(result.structured.as_ref().unwrap()["stdout"], "tool-ok");

        let cancelled = context();
        cancelled.cancel.cancel();
        let result = enabled
            .registry
            .execute(call("shell", json!({ "command": "sleep 30" })), cancelled)
            .await;
        assert!(result.is_error);
        assert!(result.content.contains("cancelled"));
    }
}
