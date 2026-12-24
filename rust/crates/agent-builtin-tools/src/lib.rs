#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use agent_core::{ToolCall, ToolContext, ToolResult, ToolSpec};
use agent_tools::{
    ProcessGroupGuard, ToolError, ToolExecutor, ToolRegistry, configure_process_group,
    terminate_process_group,
};
use async_trait::async_trait;
use base64::Engine;
use regex::RegexBuilder;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_READ_BYTES: usize = 200 * 1024;
const MAX_SEARCH_FILES: usize = 5_000;

/// 本机文件/Shell builtin 工具名（`multi_agent.skills.filesystem_tools`
/// 关闭时整组不注册、不下发；http_fetch 由 network 开关独立控制，不在此列）。
pub const FILESYSTEM_TOOL_NAMES: &[&str] = &[
    "read_file",
    "write_file",
    "edit_file",
    "list_files",
    "ls",
    "glob",
    "grep",
    "shell",
    "execute",
];

pub struct BuiltinToolset {
    pub registry: ToolRegistry,
    pub specs: Vec<ToolSpec>,
}

impl BuiltinToolset {
    pub fn new(
        workspace_root: impl AsRef<Path>,
        shell_enabled: bool,
        network_enabled: bool,
        filesystem_tools: bool,
    ) -> std::io::Result<Self> {
        std::fs::create_dir_all(workspace_root.as_ref())?;
        let root = workspace_root.as_ref().canonicalize()?;
        let mut registry = ToolRegistry::new();
        let mut specs = Vec::new();
        if filesystem_tools {
            let read_file: Arc<dyn ToolExecutor> =
                Arc::new(ReadFileTool { root: root.clone() });
            let write_file: Arc<dyn ToolExecutor> =
                Arc::new(WriteFileTool { root: root.clone() });
            let edit_file: Arc<dyn ToolExecutor> =
                Arc::new(EditFileTool { root: root.clone() });
            let list_files: Arc<dyn ToolExecutor> =
                Arc::new(ListFilesTool { root: root.clone() });
            let ls: Arc<dyn ToolExecutor> = Arc::new(LsTool { root: root.clone() });
            let glob: Arc<dyn ToolExecutor> = Arc::new(GlobTool { root: root.clone() });
            let grep: Arc<dyn ToolExecutor> = Arc::new(GrepTool { root: root.clone() });
            registry.register("read_file", read_file);
            registry.register("write_file", write_file);
            registry.register("edit_file", edit_file);
            registry.register("list_files", list_files.clone());
            registry.register("ls", ls);
            registry.register("glob", glob);
            registry.register("grep", grep);
            specs.extend([
                read_file_spec(),
                write_file_spec(),
                edit_file_spec(),
                list_files_spec(),
                ls_spec(),
                glob_spec(),
                grep_spec(),
            ]);
            if shell_enabled {
                let shell: Arc<dyn ToolExecutor> = Arc::new(ShellTool { root: root.clone() });
                registry.register("shell", shell.clone());
                registry.register("execute", shell);
                specs.push(execute_spec());
                specs.push(shell_spec());
            }
        }
        if network_enabled {
            registry.register("http_fetch", Arc::new(HttpFetchTool));
            specs.push(http_fetch_spec());
        }
        Ok(Self { registry, specs })
    }
}

pub fn builtin_tool_specs(
    shell_enabled: bool,
    network_enabled: bool,
    filesystem_tools: bool,
) -> Vec<ToolSpec> {
    let mut specs = Vec::new();
    if filesystem_tools {
        specs.extend([
            read_file_spec(),
            write_file_spec(),
            edit_file_spec(),
            list_files_spec(),
            ls_spec(),
            glob_spec(),
            grep_spec(),
        ]);
        if shell_enabled {
            specs.push(execute_spec());
            specs.push(shell_spec());
        }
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
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
        if context.cancel.is_cancelled() {
            return Ok(ToolResult::error("tool call cancelled"));
        }
        let result = async {
            let relative = required_string(&call.arguments, "path")?;
            let path = resolve_existing(&self.root, relative)?;
            if let Some(mime) = image_mime(&path) {
                let metadata = tokio::fs::metadata(&path)
                    .await
                    .map_err(|error| format!("failed to inspect image: {error}"))?;
                if !metadata.is_file() {
                    return Err("path is not a regular file".into());
                }
                if metadata.len() > 16 * 1024 * 1024 {
                    return Err("image exceeds the 16 MiB read limit".into());
                }
                let bytes = tokio::fs::read(&path)
                    .await
                    .map_err(|error| format!("failed to read image: {error}"))?;
                let mut tool_result = ToolResult::ok(format!(
                    "Loaded image {relative} ({mime}, {} bytes)",
                    bytes.len()
                ));
                tool_result.images.push(agent_core::ImageData {
                    mime_type: mime.to_owned(),
                    data: base64::engine::general_purpose::STANDARD.encode(bytes),
                });
                tool_result.structured = Some(json!({
                    "path": relative,
                    "mimeType": mime,
                    "image": true,
                }));
                return Ok::<ToolResult, String>(tool_result);
            }
            let limit = call
                .arguments
                .get("max_bytes")
                .and_then(Value::as_u64)
                .or_else(|| {
                    call.arguments
                        .get("limit")
                        .and_then(Value::as_u64)
                        .map(|_| MAX_TEXT_BYTES as u64)
                })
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
            let offset = call
                .arguments
                .get("offset")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .max(1) as usize;
            let line_limit = call
                .arguments
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(2000) as usize;
            if line_limit == 0 && offset == 1 {
                let mut result = ToolResult::ok(text.clone());
                result.structured = Some(json!({
                    "path": relative,
                    "content": text,
                    "truncated": truncated,
                }));
                return Ok(result);
            }
            let lines = text.lines().collect::<Vec<_>>();
            let page_limit = if line_limit == 0 { 1000 } else { line_limit };
            let selected = lines
                .iter()
                .skip(offset.saturating_sub(1))
                .take(page_limit)
                .copied()
                .collect::<Vec<_>>();
            let page = selected.join("\n");
            let has_more = offset.saturating_sub(1).saturating_add(selected.len()) < lines.len();
            let mut notice = if has_more || truncated {
                format!(
                    "\n[lines {}-{} of {}; next offset {}]",
                    offset,
                    offset.saturating_add(selected.len().saturating_sub(1)),
                    lines.len(),
                    offset.saturating_add(selected.len())
                )
            } else {
                String::new()
            };
            if truncated {
                notice.push_str("\n[file read truncated by max_bytes]");
            }
            let content = format!("{page}{notice}");
            let mut result = ToolResult::ok(content.clone());
            result.structured = Some(json!({
                "path": relative,
                "content": content,
                "offset": offset,
                "limit": page_limit,
                "totalLines": lines.len(),
                "truncated": truncated || has_more,
            }));
            Ok(result)
        }
        .await;
        match result {
            Ok(value) => Ok(value),
            Err(error) => Ok(ToolResult::error(error)),
        }
    }
}

fn image_mime(path: &Path) -> Option<&'static str> {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => Some("image/png"),
        Some("jpg" | "jpeg") => Some("image/jpeg"),
        Some("gif") => Some("image/gif"),
        Some("webp") => Some("image/webp"),
        _ => None,
    }
}

struct WriteFileTool {
    root: PathBuf,
}

#[async_trait]
impl ToolExecutor for WriteFileTool {
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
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

struct EditFileTool {
    root: PathBuf,
}

#[async_trait]
impl ToolExecutor for EditFileTool {
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
        if context.cancel.is_cancelled() {
            return Ok(ToolResult::error("tool call cancelled"));
        }
        let root = self.root.clone();
        let result = tokio::task::spawn_blocking(move || {
            let relative = required_string(&call.arguments, "path")?;
            let path = resolve_existing(&root, relative)?;
            let original = std::fs::read_to_string(&path)
                .map_err(|error| format!("failed to read file: {error}"))?;
            let crlf = original.contains("\r\n");
            let normalized = original.replace("\r\n", "\n");
            let mut edits = Vec::<(String, String)>::new();
            if let Some(items) = call.arguments.get("edits") {
                let items = items
                    .as_array()
                    .ok_or_else(|| "edits must be an array".to_string())?;
                if items.is_empty() {
                    return Err("edits must not be empty".into());
                }
                for item in items {
                    let old_text = item
                        .get("old_text")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "edits entries require old_text".to_string())?;
                    let new_text = item
                        .get("new_text")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    edits.push((old_text.to_owned(), new_text.to_owned()));
                }
            } else {
                let old_text = call
                    .arguments
                    .get("old_text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "old_text is required".to_string())?;
                let new_text = call
                    .arguments
                    .get("new_text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                edits.push((old_text.to_owned(), new_text.to_owned()));
            }
            let mut current = normalized.clone();
            for (old_text, new_text) in &edits {
                let old_text = old_text.replace("\r\n", "\n");
                let new_text = new_text.replace("\r\n", "\n");
                if old_text.is_empty() {
                    return Err("old_text must not be empty".into());
                }
                current = replace_unique(&current, &old_text, &new_text)?;
            }
            let summary = edit_summary(relative, &normalized, &current);
            let final_text = if crlf {
                current.replace('\n', "\r\n")
            } else {
                current
            };
            std::fs::write(&path, final_text)
                .map_err(|error| format!("failed to write file: {error}"))?;
            Ok::<_, String>(json!({
                "path": relative,
                "edits_applied": edits.len(),
                "summary": summary,
            }))
        })
        .await
        .map_err(|error| ToolError::Execution(error.to_string()))?;
        Ok(json_result(result))
    }
}

fn replace_unique(content: &str, old_text: &str, new_text: &str) -> Result<String, String> {
    let matches = content.matches(old_text).count();
    if matches == 1 {
        return Ok(content.replacen(old_text, new_text, 1));
    }
    let escaped = old_text
        .split('\n')
        .map(|line| {
            format!(
                "{}[ \\t]*",
                regex::escape(line.trim_end_matches([' ', '\t']))
            )
        })
        .collect::<Vec<_>>()
        .join("\\n");
    let regex = regex::Regex::new(&escaped)
        .map_err(|error| format!("failed to build flexible matcher: {error}"))?;
    let locations = regex.find_iter(content).collect::<Vec<_>>();
    if locations.len() != 1 {
        return Err(format!(
            "old_text must match exactly once (found {})",
            locations.len()
        ));
    }
    let location = locations[0];
    let mut output = String::with_capacity(content.len() - location.len() + new_text.len());
    output.push_str(&content[..location.start()]);
    output.push_str(new_text);
    output.push_str(&content[location.end()..]);
    Ok(output)
}

fn edit_summary(path: &str, old: &str, new: &str) -> String {
    if old == new {
        return format!("Updated {path} (no line changes)");
    }
    let old_lines = old.lines().collect::<Vec<_>>();
    let new_lines = new.lines().collect::<Vec<_>>();
    let prefix = old_lines
        .iter()
        .zip(new_lines.iter())
        .take_while(|(left, right)| left == right)
        .count();
    let mut output = format!("Updated {path} (first changed line {})\n", prefix + 1);
    for line in old_lines.iter().skip(prefix.saturating_sub(2)).take(2) {
        output.push_str("  ");
        output.push_str(line);
        output.push('\n');
    }
    for line in old_lines.iter().skip(prefix).take(16) {
        output.push('-');
        output.push_str(line);
        output.push('\n');
    }
    for line in new_lines.iter().skip(prefix).take(16) {
        output.push('+');
        output.push_str(line);
        output.push('\n');
    }
    output.trim_end().to_owned()
}

struct ListFilesTool {
    root: PathBuf,
}

#[async_trait]
impl ToolExecutor for ListFilesTool {
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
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

struct LsTool {
    root: PathBuf,
}

#[async_trait]
impl ToolExecutor for LsTool {
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
        if context.cancel.is_cancelled() {
            return Ok(ToolResult::error("tool call cancelled"));
        }
        let root = self.root.clone();
        let result = tokio::task::spawn_blocking(move || {
            let relative = optional_string(&call.arguments, "path").unwrap_or(".");
            let path = resolve_existing(&root, relative)?;
            if !path.is_dir() {
                return Err("path is not a directory".into());
            }
            let mut entries = BTreeMap::<String, Value>::new();
            for child in std::fs::read_dir(&path)
                .map_err(|error| format!("failed to list directory: {error}"))?
                .filter_map(Result::ok)
            {
                let name = child.file_name().to_string_lossy().into_owned();
                let metadata = child.metadata().ok();
                let directory = metadata.as_ref().is_some_and(|value| value.is_dir());
                entries.insert(
                    name.clone(),
                    json!({
                        "name": name,
                        "kind": if directory { "directory" } else { "file" },
                        "size": metadata.as_ref().map(|value| value.len()).unwrap_or(0),
                    }),
                );
            }
            Ok::<_, String>(json!({
                "path": relative,
                "entries": entries.into_values().collect::<Vec<_>>(),
            }))
        })
        .await
        .map_err(|error| ToolError::Execution(error.to_string()))?;
        Ok(json_result(result))
    }
}

struct GlobTool {
    root: PathBuf,
}

#[async_trait]
impl ToolExecutor for GlobTool {
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
        if context.cancel.is_cancelled() {
            return Ok(ToolResult::error("tool call cancelled"));
        }
        let root = self.root.clone();
        let result = tokio::task::spawn_blocking(move || {
            let relative = optional_string(&call.arguments, "path").unwrap_or(".");
            let pattern = required_string(&call.arguments, "pattern")?;
            let pattern = pattern.replace('\\', "/");
            if pattern.starts_with('/') {
                return Err("glob pattern must be relative to path".into());
            }
            let start = resolve_existing(&root, relative)?;
            if !start.is_dir() {
                return Err("path is not a directory".into());
            }
            let files = collect_files(&root, &start, MAX_SEARCH_FILES)?;
            let mut matches = files
                .into_iter()
                .filter_map(|file| {
                    let path = file
                        .strip_prefix(&start)
                        .unwrap_or(&file)
                        .to_string_lossy()
                        .replace('\\', "/");
                    glob_matches(&pattern, &path).then(|| relative_path(&root, &file))
                })
                .collect::<Vec<_>>();
            matches.sort();
            Ok::<_, String>(json!({
                "path": relative,
                "pattern": pattern,
                "matches": matches,
            }))
        })
        .await
        .map_err(|error| ToolError::Execution(error.to_string()))?;
        Ok(json_result(result))
    }
}

fn glob_matches(pattern: &str, path: &str) -> bool {
    fn segment(pattern: &[&str], path: &[&str]) -> bool {
        match pattern.first() {
            None => path.is_empty(),
            Some(&"**") => (0..=path.len()).any(|index| segment(&pattern[1..], &path[index..])),
            Some(pattern_segment) => {
                let Some(path_segment) = path.first() else {
                    return false;
                };
                if path_segment.starts_with('.') && !pattern_segment.starts_with('.') {
                    return false;
                }
                wildcard_match(pattern_segment, path_segment) && segment(&pattern[1..], &path[1..])
            }
        }
    }
    segment(
        &pattern.split('/').collect::<Vec<_>>(),
        &path.split('/').collect::<Vec<_>>(),
    )
}

fn wildcard_match(pattern: &str, value: &str) -> bool {
    fn inner(pattern: &[u8], value: &[u8]) -> bool {
        match (pattern.first(), value.first()) {
            (None, None) => true,
            (Some(b'*'), Some(_)) => inner(&pattern[1..], value) || inner(pattern, &value[1..]),
            (Some(b'?'), Some(_)) => inner(&pattern[1..], &value[1..]),
            (Some(&expected), Some(&actual)) if expected == actual => {
                inner(&pattern[1..], &value[1..])
            }
            _ => false,
        }
    }
    inner(pattern.as_bytes(), value.as_bytes())
}

struct GrepTool {
    root: PathBuf,
}

#[async_trait]
impl ToolExecutor for GrepTool {
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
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
            let include = optional_string(&call.arguments, "include")
                .map(str::trim)
                .filter(|value| !value.is_empty());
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
                if let Some(include) = include {
                    let name = file
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or_default();
                    if !include.split(',').any(|pattern| {
                        let pattern = pattern.trim();
                        !pattern.is_empty() && wildcard_match(pattern, name)
                    }) {
                        continue;
                    }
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
                            "text": line.chars().take(4096).collect::<String>(),
                            "line_truncated": line.chars().count() > 4096,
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
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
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
            .or_else(|| call.arguments.get("timeout"))
            .and_then(Value::as_u64)
            .unwrap_or(60)
            .clamp(1, 300);
        let output_limit = call
            .arguments
            .get("max_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(256 * 1024)
            .clamp(1, 2 * 1024 * 1024) as usize;
        let cwd = match optional_string(&call.arguments, "cwd") {
            Some(cwd) => match resolve_existing(&self.root, cwd) {
                Ok(path) if path.is_dir() => path,
                Ok(_) => return Ok(ToolResult::error("cwd is not a directory")),
                Err(error) => return Ok(ToolResult::error(error)),
            },
            None => self.root.clone(),
        };
        // 独立进程组（Unix process_group(0)，不依赖 setsid 二进制）：
        // 取消/超时整组终止；runtime 取消时直接 drop 本 future，取消分支
        // 不会运行，故另挂 ProcessGroupGuard 在 Drop 时整组 SIGKILL，
        // 后台孙进程不残留。
        let mut process = if cfg!(windows) {
            let mut process = tokio::process::Command::new("cmd");
            process.arg("/C").arg(command);
            process
        } else {
            let mut process = tokio::process::Command::new("/bin/sh");
            process.arg("-c").arg(command);
            process
        };
        configure_process_group(&mut process);
        apply_child_env(&mut process);
        process
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = process
            .spawn()
            .map_err(|error| ToolError::Execution(error.to_string()))?;
        let child_id = child.id();
        let mut process_group_guard = ProcessGroupGuard::new(child_id);
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdout_task = tokio::spawn(read_limited(stdout, output_limit));
        let stderr_task = tokio::spawn(read_limited(stderr, output_limit));
        let status = tokio::select! {
            status = child.wait() => status.map_err(|error| ToolError::Execution(error.to_string()))?,
            _ = tokio::time::sleep(Duration::from_secs(timeout_seconds)) => {
                terminate_process_group(&mut child, child_id).await;
                let _ = child.wait().await;
                process_group_guard.disarm();
                return Ok(ToolResult::error(format!("command timed out after {timeout_seconds} seconds")));
            }
            _ = context.cancel.cancelled() => {
                terminate_process_group(&mut child, child_id).await;
                let _ = child.wait().await;
                process_group_guard.disarm();
                return Ok(ToolResult::error("tool call cancelled"));
            }
        };
        // 子进程已结束并回收：解除守卫，避免误杀被复用的 pgid。
        process_group_guard.disarm();
        let (stdout, stdout_truncated) = stdout_task.await.unwrap_or_default();
        let (stderr, stderr_truncated) = stderr_task.await.unwrap_or_default();
        let truncated = stdout_truncated || stderr_truncated;
        let result = json!({
            "exit_code": status.code().unwrap_or(-1),
            "stdout": String::from_utf8_lossy(&stdout),
            "stderr": String::from_utf8_lossy(&stderr),
            "truncated": truncated,
        });
        let mut result = ToolResult::ok(result.to_string());
        result.structured = Some(result_json_with_success(&result.content));
        if !status.success() {
            result.is_error = true;
        }
        Ok(result)
    }
}


/// BE-045: 子进程只继承白名单环境，服务端密钥类变量不下传；
/// 运营可通过 CSAI_CHILD_ENV_PASSTHROUGH=NAME1,NAME2 显式放行。
fn apply_child_env(command: &mut tokio::process::Command) {
    const ALLOW: &[&str] = &[
        "PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "LC_CTYPE", "TZ",
        "TMPDIR", "TEMP", "TMP", "TERM", "SHELL", "SystemRoot", "WINDIR",
        "COMSPEC", "PATHEXT", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE",
    ];
    command.env_clear();
    for name in ALLOW {
        if let Ok(value) = std::env::var(name) {
            command.env(name, value);
        }
    }
    if let Ok(extra) = std::env::var("CSAI_CHILD_ENV_PASSTHROUGH") {
        for name in extra.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            if let Ok(value) = std::env::var(name) {
                command.env(name, value);
            }
        }
    }
}



/// BE-002: SSRF 防护（与 csai-server evidence::validate_target 同口径）：
/// 私网/回环/链路本地/元数据地址拒绝，DNS 失败 fail-closed，解析地址 pinning。
fn http_fetch_is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let o = ip.octets();
            ip.is_private() || ip.is_loopback() || ip.is_link_local()
                || ip.is_broadcast() || ip.is_unspecified() || o[0] == 0
                || (o[0] == 100 && (64..=127).contains(&o[1]))
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 198 && matches!(o[1], 18 | 19)) || o[0] >= 240
        }
        IpAddr::V6(ip) => {
            ip.is_loopback() || ip.is_unspecified() || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.to_ipv4_mapped()
                    .is_some_and(|m| http_fetch_is_private_ip(IpAddr::V4(m)))
        }
    }
}

async fn http_fetch_validate(url: &reqwest::Url) -> Result<Vec<SocketAddr>, String> {
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("only http and https URLs are supported".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URL credentials are not allowed".into());
    }
    let raw_host = url.host_str().unwrap_or_default();
    let host = raw_host.strip_prefix('[')
        .and_then(|v| v.strip_suffix(']')).unwrap_or(raw_host);
    let domain = host.trim_end_matches('.');
    if domain.eq_ignore_ascii_case("localhost")
        || domain.to_ascii_lowercase().ends_with(".localhost") {
        return Err("private or loopback targets are not allowed".into());
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if http_fetch_is_private_ip(ip) {
            return Err("private or loopback targets are not allowed".into());
        }
        return Ok(Vec::new());
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((domain, port)).await
        .map_err(|_| "target DNS resolution failed; request refused".to_string())?
        .collect();
    if addresses.is_empty() {
        return Err("target has no usable address".into());
    }
    if addresses.iter().any(|a| http_fetch_is_private_ip(a.ip())) {
        return Err("target resolves to a private or loopback address".into());
    }
    Ok(addresses)
}

struct HttpFetchTool;

#[async_trait]
impl ToolExecutor for HttpFetchTool {
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
        if context.cancel.is_cancelled() {
            return Ok(ToolResult::error("tool call cancelled"));
        }
        let result = async {
            let raw_url = required_string(&call.arguments, "url")?;
            let url =
                reqwest::Url::parse(raw_url).map_err(|error| format!("invalid URL: {error}"))?;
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
            // BE-002: 逐跳校验重定向 + IP pinning，最多 5 跳。
            let mut current_url = url;
            let mut hops = 0u32;
            let mut response = loop {
                let pinned = http_fetch_validate(&current_url).await?;
                let mut builder = reqwest::Client::builder()
                    .timeout(Duration::from_secs(timeout))
                    .redirect(reqwest::redirect::Policy::none());
                if !pinned.is_empty()
                    && let Some(host) = current_url.host_str()
                {
                    builder = builder.resolve_to_addrs(host.trim_end_matches('.'), &pinned);
                }
                let client = builder.build().map_err(|error| error.to_string())?;
                let resp = tokio::select! {
                    response = client.get(current_url.clone()).send() =>
                        response.map_err(|error| error.to_string())?,
                    _ = context.cancel.cancelled() => return Err("tool call cancelled".into()),
                };
                if matches!(resp.status().as_u16(), 301 | 302 | 303 | 307 | 308)
                    && let Some(location) = resp.headers()
                        .get(reqwest::header::LOCATION)
                        .and_then(|v| v.to_str().ok())
                {
                    hops += 1;
                    if hops > 5 { return Err("too many redirects".into()); }
                    current_url = current_url.join(location)
                        .map_err(|_| "invalid redirect location".to_string())?;
                    continue;
                }
                break resp;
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
            while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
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
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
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
        description: "Read a text file with 1-based line offset/limit pagination, or load a supported PNG/JPEG/GIF/WebP image for vision analysis.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative path" },
                "offset": { "type": "integer", "minimum": 1 },
                "limit": { "type": "integer", "minimum": 1, "maximum": 2000 },
                "max_bytes": { "type": "integer", "minimum": 1, "maximum": MAX_TEXT_BYTES }
            },
            "required": ["path"],
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

fn edit_file_spec() -> ToolSpec {
    ToolSpec {
        name: "edit_file".into(),
        description: "Replace exact text in a file. Supports one old_text/new_text pair or a batch edits array, preserves CRLF, requires each old_text to match uniquely, and returns a change summary.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "old_text": { "type": "string" },
                "new_text": { "type": "string" },
                "edits": {
                    "type": "array",
                    "minItems": 1,
                    "items": {
                        "type": "object",
                        "properties": {
                            "old_text": { "type": "string" },
                            "new_text": { "type": "string" }
                        },
                        "required": ["old_text", "new_text"],
                        "additionalProperties": false
                    }
                }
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

fn ls_spec() -> ToolSpec {
    ToolSpec {
        name: "ls".into(),
        description: "List the immediate entries of a workspace directory.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "default": "." }
            },
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

fn glob_spec() -> ToolSpec {
    ToolSpec {
        name: "glob".into(),
        description: "Find files recursively using filename or path glob patterns, including * and ** wildcards.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "default": "." },
                "pattern": { "type": "string", "minLength": 1 }
            },
            "required": ["pattern"],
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
                "include": { "type": "string" },
                "case_sensitive": { "type": "boolean", "default": false },
                "limit": { "type": "integer", "minimum": 1, "maximum": 1000 }
            },
            "required": ["pattern"],
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

fn execute_spec() -> ToolSpec {
    ToolSpec {
        name: "execute".into(),
        description: "Execute a shell command in the workspace with bounded output, a timeout, and process-tree cancellation.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "minLength": 1 },
                "cwd": { "type": "string" },
                "timeout": { "type": "integer", "minimum": 1, "maximum": 300 },
                "max_bytes": { "type": "integer", "minimum": 1, "maximum": 2097152 }
            },
            "required": ["command"],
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
            resource_conversation_id: None,
            call_id: "call".into(),
            execution_id: "run:call".into(),
            cancel: CancellationToken::new(),
            session_entry_id: None,
            events: None,
            model: None,
            tools: None,
            orchestration: None,
            orchestration_requires_plan: true,
            specialists: Vec::new(),
            owner_user_id: None,
            project_id: None,
            task_call_budget: None,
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
        let tools = BuiltinToolset::new(temp.path(), false, false, true).unwrap();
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
        assert_eq!(
            read.structured.as_ref().unwrap()["content"],
            "alpha\nbravo\n"
        );
        let search = tools
            .registry
            .execute(call("grep", json!({ "pattern": "^BRAVO$" })), context())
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
        let tools = BuiltinToolset::new(temp.path(), false, false, true).unwrap();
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
        let disabled = BuiltinToolset::new(temp.path(), false, false, true).unwrap();
        assert!(!disabled.registry.contains("shell"));

        let enabled = BuiltinToolset::new(temp.path(), true, false, true).unwrap();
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
    #[tokio::test]
    async fn filesystem_tools_false_registers_no_file_or_shell_tools() {
        let temp = tempfile::tempdir().unwrap();
        // shell_enabled=true 也不能绕过 filesystem_tools:false。
        let disabled = BuiltinToolset::new(temp.path(), true, true, false).unwrap();
        for name in FILESYSTEM_TOOL_NAMES {
            assert!(!disabled.registry.contains(name), "{name} must not register");
            assert!(
                !disabled.specs.iter().any(|spec| spec.name == *name),
                "{name} must not be advertised"
            );
        }
        // network 工具独立控制，不受 filesystem_tools 影响。
        assert!(disabled.registry.contains("http_fetch"));
        assert!(
            builtin_tool_specs(true, true, false)
                .iter()
                .all(|spec| !FILESYSTEM_TOOL_NAMES.contains(&spec.name.as_str()))
        );
        // true 时与原行为一致。
        let enabled = BuiltinToolset::new(temp.path(), true, false, true).unwrap();
        for name in FILESYSTEM_TOOL_NAMES {
            assert!(enabled.registry.contains(name), "{name} must register");
            assert!(enabled.specs.iter().any(|spec| spec.name == *name));
        }
    }

    /// Shell 孙进程回归：execute future 被 drop（runtime 取消路径）后
    /// 后台孙进程整组被杀，marker 不落盘。
    #[cfg(unix)]
    #[tokio::test]
    async fn shell_drop_kills_grandchildren() {
        let temp = tempfile::tempdir().unwrap();
        let tools = BuiltinToolset::new(temp.path(), true, false, true).unwrap();
        let marker = temp.path().join("marker");
        let command = format!("(sleep 1; touch '{}') & sleep 30", marker.display());
        let registry = tools.registry;
        let task = tokio::spawn(async move {
            registry
                .execute(
                    call("shell", json!({ "command": command, "timeout_seconds": 60 })),
                    context(),
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        task.abort();
        let _ = task.await;
        tokio::time::sleep(Duration::from_millis(1400)).await;
        assert!(!marker.exists(), "grandchild survived shell drop");
    }

    #[tokio::test]
    async fn http_fetch_rejects_private_targets() {
        // BE-002 负向回归
        for target in [
            "http://127.0.0.1:8080/",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::1]/",
            "http://localhost/admin",
            "http://10.0.0.1/",
        ] {
            let url = reqwest::Url::parse(target).unwrap();
            assert!(http_fetch_validate(&url).await.is_err(), "{target}");
        }
    }
}
