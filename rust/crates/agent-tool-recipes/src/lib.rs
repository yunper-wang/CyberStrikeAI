#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use agent_core::{ToolCall, ToolContext, ToolResult, ToolSpec, validate_tool_name};
use agent_tools::{
    ProcessGroupGuard, ToolError, ToolExecutor, configure_process_group, terminate_process_group,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ToolRecipe {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub short_description: String,
    pub description: String,
    pub enabled: bool,
    pub parameters: Vec<RecipeParameter>,
    pub arg_mapping: String,
    pub allowed_exit_codes: Vec<i32>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct RecipeParameter {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub description: String,
    pub required: bool,
    pub default: Option<Value>,
    pub item_type: Option<String>,
    pub flag: Option<String>,
    pub position: Option<i64>,
    pub format: Option<String>,
    pub template: Option<String>,
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct LoadedRecipes {
    pub recipes: Vec<ToolRecipe>,
    pub warnings: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum RecipeLoadError {
    #[error("failed to read tools directory {path}: {source}")]
    ReadDirectory {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

pub fn load_recipes(
    directory: Option<&Path>,
    inline: &[ToolRecipe],
) -> Result<LoadedRecipes, RecipeLoadError> {
    load_recipes_with_policy(directory, inline, false)
}

pub fn load_recipes_all(
    directory: Option<&Path>,
    inline: &[ToolRecipe],
) -> Result<LoadedRecipes, RecipeLoadError> {
    load_recipes_with_policy(directory, inline, true)
}

fn load_recipes_with_policy(
    directory: Option<&Path>,
    inline: &[ToolRecipe],
    include_disabled: bool,
) -> Result<LoadedRecipes, RecipeLoadError> {
    let mut loaded = LoadedRecipes::default();
    let mut names = BTreeSet::new();

    if let Some(directory) = directory
        && directory.exists()
    {
        let entries =
            std::fs::read_dir(directory).map_err(|source| RecipeLoadError::ReadDirectory {
                path: directory.display().to_string(),
                source,
            })?;
        let mut files = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .map(|entry| entry.path())
            .filter(|path| {
                // Skip hidden files, including macOS AppleDouble sidecars
                // (`._*.yaml`): they are binary metadata, not recipes, and
                // reading them as UTF-8 YAML only produces load warnings.
                let hidden = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with('.'));
                !hidden
                    && path
                        .extension()
                        .and_then(|extension| extension.to_str())
                        .is_some_and(|extension| {
                            extension.eq_ignore_ascii_case("yaml")
                                || extension.eq_ignore_ascii_case("yml")
                        })
            })
            .collect::<Vec<_>>();
        files.sort();

        for path in files {
            match load_recipe_file(&path) {
                Ok(recipe) => {
                    if (include_disabled || recipe.enabled) && names.insert(recipe.name.clone()) {
                        loaded.recipes.push(recipe);
                    }
                }
                Err(error) => loaded.warnings.push(format!(
                    "skipping invalid tool recipe {}: {error}",
                    path.display()
                )),
            }
        }
    }

    for recipe in inline {
        if (include_disabled || recipe.enabled) && names.insert(recipe.name.clone()) {
            loaded.recipes.push(recipe.clone());
        }
    }
    loaded
        .recipes
        .sort_by(|left, right| left.name.cmp(&right.name));
    Ok(loaded)
}

fn load_recipe_file(path: &Path) -> Result<ToolRecipe, String> {
    let content = std::fs::read_to_string(path).map_err(|error| format!("read failed: {error}"))?;
    let recipe: ToolRecipe =
        serde_yaml::from_str(&content).map_err(|error| format!("parse failed: {error}"))?;
    validate_recipe(&recipe)?;
    Ok(recipe)
}

fn validate_recipe(recipe: &ToolRecipe) -> Result<(), String> {
    if recipe.name.trim().is_empty() {
        return Err("tool name must not be empty".into());
    }
    if recipe.command.trim().is_empty() {
        return Err("tool command must not be empty".into());
    }
    if recipe.name != recipe.name.trim() {
        return Err("tool name must not contain surrounding whitespace".into());
    }
    validate_tool_name(&recipe.name)?;
    let mut names = BTreeSet::new();
    for parameter in &recipe.parameters {
        if parameter.name.trim().is_empty() {
            continue;
        }
        if !names.insert(parameter.name.as_str()) {
            return Err(format!("duplicate parameter name {:?}", parameter.name));
        }
    }
    Ok(())
}

pub fn recipe_spec(recipe: &ToolRecipe, description_mode: &str) -> ToolSpec {
    let description = if description_mode.eq_ignore_ascii_case("full")
        || recipe.short_description.trim().is_empty()
    {
        recipe.description.clone()
    } else {
        recipe.short_description.clone()
    };
    ToolSpec {
        name: recipe.name.clone(),
        description,
        parameters: recipe_parameters(recipe),
        output_schema: None,
    }
}
fn recipe_parameters(recipe: &ToolRecipe) -> Value {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for parameter in &recipe.parameters {
        let name = parameter.name.trim();
        if name.is_empty() {
            continue;
        }
        let schema_type = json_schema_type(&parameter.kind);
        let mut property = Map::new();
        property.insert("type".into(), json!(schema_type));
        if !parameter.description.is_empty() {
            property.insert("description".into(), json!(parameter.description));
        }
        if let Some(default) = &parameter.default {
            property.insert("default".into(), default.clone());
        }
        if !parameter.options.is_empty() {
            property.insert("enum".into(), json!(parameter.options));
        }
        if schema_type == "array" {
            let item_type = parameter
                .item_type
                .as_deref()
                .map(json_schema_type)
                .unwrap_or_else(|| "string".into());
            property.insert("items".into(), json!({ "type": item_type }));
        }
        properties.insert(name.to_owned(), Value::Object(property));
        if parameter.required {
            required.push(name.to_owned());
        }
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
    })
}

fn json_schema_type(kind: &str) -> String {
    let normalized = kind.trim();
    match normalized.to_ascii_lowercase().as_str() {
        "" | "string" => "string".into(),
        "bool" | "boolean" => "boolean".into(),
        "int" | "integer" => "integer".into(),
        "float" | "double" | "number" => "number".into(),
        "array" => "array".into(),
        "object" => "object".into(),
        _ => normalized.to_owned(),
    }
}

#[derive(Clone)]
pub struct RecipeExecutor {
    recipes: Arc<BTreeMap<String, Arc<ToolRecipe>>>,
    specs: Arc<Vec<ToolSpec>>,
    timeout: Option<Duration>,
}

impl RecipeExecutor {
    pub fn new(
        mut recipes: Vec<ToolRecipe>,
        description_mode: &str,
        timeout: Option<Duration>,
    ) -> Self {
        recipes.sort_by(|left, right| left.name.cmp(&right.name));
        recipes.dedup_by(|left, right| left.name == right.name);
        let specs = recipes
            .iter()
            .map(|recipe| recipe_spec(recipe, description_mode))
            .collect::<Vec<_>>();
        let recipes = recipes
            .into_iter()
            .map(|recipe| (recipe.name.clone(), Arc::new(recipe)))
            .collect();
        Self {
            recipes: Arc::new(recipes),
            specs: Arc::new(specs),
            timeout,
        }
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.specs.as_ref().clone()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.recipes.contains_key(name)
    }

    pub fn len(&self) -> usize {
        self.recipes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.recipes.is_empty()
    }
}

#[async_trait]
impl ToolExecutor for RecipeExecutor {
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
        let Some(recipe) = self.recipes.get(&call.name).cloned() else {
            return Ok(ToolResult::error(format!(
                "unknown tool recipe: {}",
                call.name
            )));
        };
        if recipe.command.starts_with("internal:") {
            return Ok(ToolResult::error(format!(
                "internal tool {} requires host support",
                recipe.name
            )));
        }
        if context.cancel.is_cancelled() {
            return Ok(ToolResult::error("tool call cancelled"));
        }

        let arguments =
            build_command_args(&recipe, &call.arguments).map_err(ToolError::Execution)?;
        // 独立进程组（Unix process_group(0)，不依赖 setsid 二进制）：
        // 取消/超时整组终止；runtime 取消时直接 drop 本 future，取消分支
        // 不会运行，故另挂 ProcessGroupGuard 在 Drop 时整组 SIGKILL，
        // 孙进程（如后台 `(sleep 3; touch marker) &`）不残留。
        let mut command = Command::new(&recipe.command);
        configure_process_group(&mut command);
        apply_child_env(&mut command);
        command
            .args(&arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                return Ok(ToolResult::error(format!(
                    "failed to start tool {}: {error}",
                    recipe.name
                )));
            }
        };
        let stdout = child
            .stdout
            .take()
            .map(|reader| tokio::spawn(read_bounded(reader)));
        let stderr = child
            .stderr
            .take()
            .map(|reader| tokio::spawn(read_bounded(reader)));
        let timeout = self.timeout;
        let timeout_future = async move {
            match timeout {
                Some(duration) => tokio::time::sleep(duration).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(timeout_future);

        let child_id = child.id();
        let mut process_group_guard = ProcessGroupGuard::new(child_id);
        let waited = tokio::select! {
            _ = context.cancel.cancelled() => {
                terminate_process_group(&mut child, child_id).await;
                let _ = child.wait().await;
                process_group_guard.disarm();
                return Ok(ToolResult::error("tool call cancelled"));
            }
            _ = &mut timeout_future => {
                terminate_process_group(&mut child, child_id).await;
                let _ = child.wait().await;
                process_group_guard.disarm();
                let seconds = self.timeout.unwrap_or_default().as_secs();
                return Ok(ToolResult::error(format!(
                    "tool {} timed out after {} seconds",
                    recipe.name, seconds
                )));
            }
            status = child.wait() => status,
        };
        // 子进程已结束并回收：解除守卫，避免误杀被复用的 pgid。
        // （future 被 drop 时走不到这里，守卫 Drop 整组 SIGKILL。）
        process_group_guard.disarm();
        let (stdout_bytes, stdout_truncated) = match stdout {
            Some(handle) => handle.await.unwrap_or_else(|_| (Vec::new(), false)),
            None => (Vec::new(), false),
        };
        let (stderr_bytes, stderr_truncated) = match stderr {
            Some(handle) => handle.await.unwrap_or_else(|_| (Vec::new(), false)),
            None => (Vec::new(), false),
        };
        let truncated = stdout_truncated || stderr_truncated;
        let stdout_text = String::from_utf8_lossy(&stdout_bytes);
        let stderr_text = String::from_utf8_lossy(&stderr_bytes);
        let mut output = stdout_text.into_owned();
        if !stderr_text.trim().is_empty() {
            if !output.is_empty() && !output.ends_with('\n') {
                output.push('\n');
            }
            output.push_str(&stderr_text);
        }
        if truncated {
            if !output.ends_with('\n') {
                output.push('\n');
            }
            output.push_str(&format!(
                "[output truncated at {MAX_OUTPUT_BYTES} bytes per stream]"
            ));
        }

        let exit_code = match waited {
            Ok(status) => status.code().unwrap_or(-1),
            Err(error) => {
                return Ok(ToolResult::error(format!(
                    "failed while waiting for tool {}: {error}",
                    recipe.name
                )));
            }
        };
        let success = exit_code == 0 || recipe.allowed_exit_codes.contains(&exit_code);
        let mut result = if success {
            ToolResult::ok(output)
        } else {
            ToolResult::error(format!(
                "tool {} exited with status {exit_code}\n{output}",
                recipe.name
            ))
        };
        result.structured = Some(json!({
            "tool": recipe.name,
            "exit_code": exit_code,
            "truncated": truncated,
        }));
        Ok(result)
    }
}

async fn read_bounded<R>(mut reader: R) -> (Vec<u8>, bool)
where
    R: AsyncRead + Unpin,
{
    let mut retained = Vec::new();
    let mut truncated = false;
    let mut buffer = [0_u8; 8192];
    loop {
        let read = match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => read,
            Err(_) => break,
        };
        let remaining = MAX_OUTPUT_BYTES.saturating_sub(retained.len());
        let keep = read.min(remaining);
        retained.extend_from_slice(&buffer[..keep]);
        if keep < read {
            truncated = true;
        }
    }
    (retained, truncated)
}

fn build_command_args(recipe: &ToolRecipe, args: &Value) -> Result<Vec<String>, String> {
    let args = args.as_object().cloned().unwrap_or_default();
    if recipe.parameters.is_empty() {
        // BE-017: 未声明参数的 recipe 不接受任意 --key 注入。
        for key in args.keys() {
            if key != "_tool_name" {
                return Err(format!(
                    "parameter {key} is not declared by recipe {}",
                    recipe.name
                ));
            }
        }
        return Ok(recipe.args.clone());
    }
    // BE-017: 未声明参数一律拒绝（含 additional_args/scan_type 未声明时）。
    for key in args.keys() {
        if key != "_tool_name"
            && !recipe.parameters.iter().any(|parameter| &parameter.name == key)
        {
            return Err(format!(
                "parameter {key} is not declared by recipe {}",
                recipe.name
            ));
        }
    }
    // BE-017: 枚举 options 校验 + 值不得以 - 开头做 flag 注入。
    for parameter in &recipe.parameters {
        if let Some(value) = args.get(&parameter.name).filter(|value| !value.is_null()) {
            let formatted = format_parameter_value(parameter, value);
            if !parameter.options.is_empty()
                && !parameter.options.iter().any(|option| option == &formatted)
            {
                return Err(format!(
                    "parameter {} must be one of: {}",
                    parameter.name,
                    parameter.options.join(", ")
                ));
            }
            if !is_special_parameter(parameter)
                && formatted.starts_with('-')
                && formatted.len() > 1
                && !parameter.options.iter().any(|option| option == &formatted)
            {
                return Err(format!(
                    "parameter {} value must not start with '-'",
                    parameter.name
                ));
            }
        }
    }

    let scan_type = args
        .get("scan_type")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let mut command_args = Vec::new();
    if !(recipe.name == "nmap" && scan_type.is_some()) {
        command_args.extend(recipe.args.iter().cloned());
    }

    let positional = recipe
        .parameters
        .iter()
        .filter(|parameter| parameter.position.is_some())
        .collect::<Vec<_>>();
    let flags = recipe
        .parameters
        .iter()
        .filter(|parameter| parameter.position.is_none())
        .collect::<Vec<_>>();

    if let Some(parameter) = positional
        .iter()
        .find(|parameter| parameter.position == Some(0))
        .filter(|parameter| !is_special_parameter(parameter))
        && let Some(value) = parameter_value(&args, parameter)?
    {
        command_args.push(format_parameter_value(parameter, &value));
    }

    for parameter in flags {
        if is_special_parameter(parameter) {
            continue;
        }
        let Some(value) = parameter_value(&args, parameter)? else {
            continue;
        };
        if parameter.kind.eq_ignore_ascii_case("bool")
            || parameter.kind.eq_ignore_ascii_case("boolean")
        {
            if truthy(&value)
                && let Some(flag) = parameter.flag.as_deref().filter(|flag| !flag.is_empty())
            {
                command_args.push(flag.to_owned());
            }
            continue;
        }
        let formatted = format_parameter_value(parameter, &value);
        if formatted.trim().is_empty() {
            if parameter.required {
                return Err(format!("required parameter {} is empty", parameter.name));
            }
            continue;
        }
        match parameter.format.as_deref().unwrap_or("flag") {
            "combined" => {
                if let Some(flag) = parameter.flag.as_deref().filter(|flag| !flag.is_empty()) {
                    command_args.push(format!("{flag}={formatted}"));
                } else {
                    command_args.push(formatted);
                }
            }
            "template" => {
                if formatted.chars().any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | ';' | '|' | '&' | '$' | '`')) {
                    return Err(format!(
                        "parameter {} value contains unsafe characters",
                        parameter.name
                    ));
                }
                if let Some(template) = parameter.template.as_deref() {
                    let rendered = template
                        .replace("{flag}", parameter.flag.as_deref().unwrap_or(""))
                        .replace("{value}", &formatted)
                        .replace("{name}", &parameter.name);
                    command_args.extend(parse_shell_words(&rendered)?);
                } else if let Some(flag) = parameter.flag.as_deref().filter(|flag| !flag.is_empty())
                {
                    command_args.push(flag.to_owned());
                    command_args.push(formatted);
                } else {
                    command_args.push(formatted);
                }
            }
            "flag" => {
                if let Some(flag) = parameter.flag.as_deref().filter(|flag| !flag.is_empty()) {
                    command_args.push(flag.to_owned());
                }
                command_args.push(formatted);
            }
            _ => command_args.push(formatted),
        }
    }

    let max_position = positional
        .iter()
        .filter_map(|parameter| parameter.position)
        .max()
        .unwrap_or(-1);
    for position in 1..=max_position {
        let Some(parameter) = positional.iter().find(|parameter| {
            parameter.position == Some(position) && !is_special_parameter(parameter)
        }) else {
            continue;
        };
        if let Some(value) = parameter_value(&args, parameter)? {
            command_args.push(format_parameter_value(parameter, &value));
        }
    }

    // BE-017: additional_args 仅 recipe 显式声明时可用（上方未声明已拒绝），
    // 且逐词拒绝危险 flag（脚本执行/写文件/命令执行类）。
    if let Some(additional) = args.get("additional_args").and_then(Value::as_str)
        && !additional.is_empty()
    {
        let words = parse_shell_words(additional)?;
        for word in &words {
            let lower = word.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "--script" | "--os-shell" | "--os-cmd" | "-o" | "-oa" | "-ox" | "-on"
                    | "-og" | "--output" | "-e" | "--exec" | "--command"
            ) || lower.starts_with("--script=")
                || lower.starts_with("--os-")
            {
                return Err(format!("additional_args flag {word} is not allowed"));
            }
        }
        command_args.extend(words);
    }
    if let Some(scan_type) = scan_type {
        // BE-017: scan_type 无枚举声明时只接受单个安全 token，不拼任意 flag。
        let declared = recipe
            .parameters
            .iter()
            .find(|parameter| parameter.name == "scan_type");
        if declared.is_some_and(|parameter| parameter.options.is_empty())
            && !scan_type
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        {
            return Err("scan_type must be a single safe token".into());
        }
        let mut scan_args = parse_shell_words(scan_type)?;
        if !scan_args.is_empty() {
            if recipe.name == "nmap" {
                scan_args.extend(command_args);
                command_args = scan_args;
            } else {
                let insert_at = command_args
                    .iter()
                    .rposition(|argument| !argument.starts_with('-'))
                    .unwrap_or(command_args.len());
                command_args.splice(insert_at..insert_at, scan_args);
            }
        }
    }
    Ok(command_args)
}

fn is_special_parameter(parameter: &RecipeParameter) -> bool {
    matches!(
        parameter.name.as_str(),
        "additional_args" | "scan_type" | "action"
    )
}

fn parameter_value(
    args: &Map<String, Value>,
    parameter: &RecipeParameter,
) -> Result<Option<Value>, String> {
    if let Some(value) = args.get(&parameter.name)
        && !value.is_null()
    {
        return Ok(Some(value.clone()));
    }
    if parameter.required {
        return Err(format!("missing required parameter {}", parameter.name));
    }
    Ok(parameter.default.clone())
}

fn format_parameter_value(parameter: &RecipeParameter, value: &Value) -> String {
    match parameter.kind.to_ascii_lowercase().as_str() {
        "array" => value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(format_argument_value)
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_else(|| format_argument_value(value)),
        "object" => serde_json::to_string(value).unwrap_or_else(|_| format_argument_value(value)),
        _ => {
            let mut formatted = format_argument_value(value);
            if parameter.name == "ports" {
                formatted.retain(|character| character != ' ');
            }
            formatted
        }
    }
}

fn format_argument_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        Value::Bool(boolean) => boolean.to_string(),
        Value::Number(number) => number.to_string(),
        other => serde_json::to_string(other).unwrap_or_else(|_| other.to_string()),
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Bool(boolean) => *boolean,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => matches!(text.as_str(), "true" | "1" | "yes"),
        Value::Null => false,
        _ => true,
    }
}

fn parse_shell_words(value: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    for character in value.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            continue;
        }
        if character == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(active) = quote {
            if character == active {
                quote = None;
            } else {
                current.push(character);
            }
            continue;
        }
        if character == '"' || character == '\'' {
            quote = Some(character);
            continue;
        }
        if character.is_whitespace() {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push(character);
    }
    if quote.is_some() {
        return Err("unterminated quote in argument template".into());
    }
    if escaped {
        current.push('\\');
    }
    if !current.is_empty() {
        words.push(current);
    }
    Ok(words)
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;
    use tokio_util::sync::CancellationToken;

    fn context(cancel: CancellationToken) -> ToolContext {
        ToolContext {
            run_id: "run".into(),
            conversation_id: "conversation".into(),
            resource_conversation_id: None,
            call_id: "call".into(),
            execution_id: "run:call".into(),
            cancel,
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

    #[test]
    fn loads_repository_tool_recipes() {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tools");
        let loaded = load_recipes(Some(&directory), &[]).expect("load recipes");
        assert!(loaded.recipes.len() >= 78, "{:?}", loaded.warnings);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(loaded.recipes.iter().any(|recipe| recipe.name == "nmap"));
        let nmap = loaded
            .recipes
            .iter()
            .find(|recipe| recipe.name == "nmap")
            .expect("nmap recipe");
        assert_eq!(nmap.description, recipe_spec(nmap, "full").description);
    }

    #[test]
    fn skips_hidden_and_appledouble_recipe_files() {
        let directory = std::env::temp_dir().join(format!(
            "csai-recipe-hidden-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("create temp recipe dir");
        std::fs::write(
            directory.join("demo.yaml"),
            "name: demo\ncommand: echo\nenabled: true\n",
        )
        .expect("write recipe");
        // AppleDouble sidecar: binary, not UTF-8 YAML.
        std::fs::write(directory.join("._demo.yaml"), [0x00, 0x05, 0x16, 0x07])
            .expect("write appledouble");
        std::fs::write(directory.join(".hidden.yaml"), "not: [valid")
            .expect("write hidden");

        let loaded = load_recipes(Some(&directory), &[]).expect("load recipes");
        let _ = std::fs::remove_dir_all(&directory);
        assert_eq!(loaded.recipes.len(), 1, "{:?}", loaded.warnings);
        assert_eq!(loaded.recipes[0].name, "demo");
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    #[test]
    fn rejects_tool_names_that_providers_cannot_accept() {
        let recipe = ToolRecipe {
            name: "bad.tool".into(),
            command: "echo".into(),
            enabled: true,
            ..Default::default()
        };
        let error = validate_recipe(&recipe).expect_err("invalid tool name");
        assert!(error.contains("invalid tool name"), "{error}");

        let too_long = ToolRecipe {
            name: "a".repeat(65),
            command: "echo".into(),
            enabled: true,
            ..Default::default()
        };
        assert!(validate_recipe(&too_long).is_err());
    }

    #[test]
    fn builds_positional_flags_templates_and_additional_args() {
        let recipe = ToolRecipe {
            name: "demo".into(),
            command: "demo".into(),
            args: vec!["--fixed".into()],
            enabled: true,
            parameters: vec![
                RecipeParameter {
                    name: "target".into(),
                    kind: "string".into(),
                    required: true,
                    position: Some(0),
                    ..Default::default()
                },
                RecipeParameter {
                    name: "ports".into(),
                    kind: "string".into(),
                    flag: Some("-p".into()),
                    format: Some("combined".into()),
                    ..Default::default()
                },
                RecipeParameter {
                    name: "verbose".into(),
                    kind: "bool".into(),
                    flag: Some("-v".into()),
                    ..Default::default()
                },
                RecipeParameter {
                    name: "additional_args".into(),
                    kind: "string".into(),
                    ..Default::default()
                },
                RecipeParameter {
                    name: "label".into(),
                    kind: "string".into(),
                    flag: Some("--label".into()),
                    format: Some("template".into()),
                    template: Some("{flag} {value}".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let args = build_command_args(
            &recipe,
            &json!({
                "target": "host",
                "ports": "80, 443",
                "verbose": true,
                "label": "hello",
                "additional_args": "--extra 'two words'"
            }),
        )
        .expect("args");
        assert_eq!(
            args,
            vec![
                "--fixed",
                "host",
                "-p=80,443",
                "-v",
                "--label",
                "hello",
                "--extra",
                "two words"
            ]
        );
    }

    #[test]
    fn rejects_undeclared_and_flag_injection() {
        // BE-017 负向回归
        let recipe = ToolRecipe {
            name: "nmap".into(),
            command: "nmap".into(),
            enabled: true,
            parameters: vec![RecipeParameter {
                name: "target".into(),
                kind: "string".into(),
                required: true,
                position: Some(0),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(build_command_args(&recipe, &json!({"target": "host", "additional_args": "--script vuln"})).is_err());
        assert!(build_command_args(&recipe, &json!({"target": "host", "scan_type": "-sV --script x"})).is_err());
        assert!(build_command_args(&recipe, &json!({"target": "-oX/tmp/x"})).is_err());
        assert!(build_command_args(&recipe, &json!({"target": "host"})).is_ok());
        let bare = ToolRecipe { name: "bare".into(), command: "bare".into(), enabled: true, ..Default::default() };
        assert!(build_command_args(&bare, &json!({"evil": "x"})).is_err());
    }

    #[tokio::test]
    async fn executes_recipe_and_honors_allowed_exit_codes() {
        let recipe = ToolRecipe {
            name: "exit-three".into(),
            command: "sh".into(),
            args: vec!["-c".into(), "printf 'ok'; exit 3".into()],
            enabled: true,
            allowed_exit_codes: vec![3],
            ..Default::default()
        };
        let executor = RecipeExecutor::new(vec![recipe], "full", None);
        let result = executor
            .execute(
                call("exit-three", json!({})),
                context(CancellationToken::new()),
            )
            .await
            .expect("execute");
        assert!(!result.is_error);
        assert_eq!(result.content, "ok");
        assert_eq!(result.structured.expect("structured")["exit_code"], 3);
    }

    #[tokio::test]
    async fn cancels_running_recipe() {
        let recipe = ToolRecipe {
            name: "sleep".into(),
            command: "sh".into(),
            args: vec!["-c".into(), "sleep 30".into()],
            enabled: true,
            ..Default::default()
        };
        let executor = RecipeExecutor::new(vec![recipe], "full", None);
        let cancel = CancellationToken::new();
        let (sender, receiver) = oneshot::channel();
        let task = tokio::spawn({
            let executor = executor.clone();
            let cancel = cancel.clone();
            async move {
                let result = executor
                    .execute(call("sleep", json!({})), context(cancel))
                    .await
                    .expect("execute");
                let _ = sender.send(result);
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
        let result = receiver.await.expect("result");
        task.await.expect("task");
        assert!(result.is_error);
        assert!(result.content.contains("cancelled"));
    }

    /// 孙进程回归：`(sleep 1; touch marker) & sleep 30` 在取消、超时、
    /// 以及 execute future 被直接 drop（runtime 取消批量工具的真实路径）
    /// 三种情况下都必须整组被杀：孙进程不存在、marker 不落盘。
    #[cfg(unix)]
    #[tokio::test]
    async fn cancel_timeout_and_drop_kill_grandchildren() {
        for mode in ["cancel", "timeout", "drop"] {
            let directory = tempfile::tempdir().expect("tempdir");
            let marker = directory.path().join("marker");
            let pid_file = directory.path().join("grandchild.pid");
            let script = format!(
                "(sleep 1; touch '{}') & echo $! > '{}'; sleep 30",
                marker.display(),
                pid_file.display()
            );
            let recipe = ToolRecipe {
                name: "spawn-grandchild".into(),
                command: "sh".into(),
                args: vec!["-c".into(), script],
                enabled: true,
                ..Default::default()
            };
            let timeout = (mode == "timeout").then(|| Duration::from_millis(400));
            let executor = RecipeExecutor::new(vec![recipe], "full", timeout);
            let cancel = CancellationToken::new();
            let task = tokio::spawn({
                let executor = executor.clone();
                let cancel = cancel.clone();
                async move {
                    executor
                        .execute(call("spawn-grandchild", json!({})), context(cancel))
                        .await
                }
            });
            // 等孙进程起来并写下 pid。
            let mut grandchild_pid = None;
            for _ in 0..50 {
                if let Ok(text) = std::fs::read_to_string(&pid_file)
                    && let Ok(pid) = text.trim().parse::<u32>()
                {
                    grandchild_pid = Some(pid);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let grandchild_pid = grandchild_pid.expect("grandchild pid file");
            assert!(
                std::path::Path::new(&format!("/proc/{grandchild_pid}")).exists(),
                "{mode}: grandchild should be running before {mode}"
            );
            match mode {
                "cancel" => {
                    cancel.cancel();
                    let result = task.await.expect("task").expect("execute");
                    assert!(result.is_error, "{mode}: {result:?}");
                }
                "timeout" => {
                    let result = task.await.expect("task").expect("execute");
                    assert!(result.is_error, "{mode}: {result:?}");
                    assert!(result.content.contains("timed out"), "{mode}: {result:?}");
                }
                _ => {
                    // runtime 取消时 drop 批量执行 future，不走取消分支。
                    task.abort();
                    let _ = task.await;
                }
            }
            // 孙进程应在 1s 后 touch marker；等过该窗口再断言。
            tokio::time::sleep(Duration::from_millis(1400)).await;
            assert!(
                !marker.exists(),
                "{mode}: grandchild survived and created marker"
            );
            assert!(
                !std::path::Path::new(&format!("/proc/{grandchild_pid}")).exists(),
                "{mode}: grandchild process {grandchild_pid} still exists"
            );
        }
    }
}
