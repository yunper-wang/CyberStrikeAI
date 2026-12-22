use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{ModelSpec, RunEventPublisher, SpecialistSpec};

fn default_parameters() -> Value {
    serde_json::json!({
        "type": "object",
        "properties": {}
    })
}

pub const MAX_TOOL_NAME_LEN: usize = 64;

pub fn is_valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_TOOL_NAME_LEN
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub fn validate_tool_name(name: &str) -> Result<(), String> {
    if is_valid_tool_name(name) {
        return Ok(());
    }
    Err(format!(
        "invalid tool name {name:?}: expected 1-{MAX_TOOL_NAME_LEN} ASCII letters, digits, '_' or '-'"
    ))
}

pub fn deduplicate_tool_specs(tools: Vec<ToolSpec>) -> Vec<ToolSpec> {
    let mut seen = HashSet::new();
    tools
        .into_iter()
        .filter(|tool| seen.insert(tool.name.clone()))
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    #[serde(default = "default_parameters")]
    pub parameters: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolResult {
    pub content: String,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured: Option<Value>,
    #[serde(default)]
    pub terminate: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageData>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImageData {
    pub mime_type: String,
    pub data: String,
}

impl ToolResult {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            execution_id: None,
            structured: None,
            terminate: false,
            images: Vec::new(),
        }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            execution_id: None,
            structured: None,
            terminate: false,
            images: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolContext {
    pub run_id: String,
    pub conversation_id: String,
    #[doc(hidden)]
    pub resource_conversation_id: Option<String>,
    pub call_id: String,
    pub execution_id: String,
    pub cancel: CancellationToken,
    pub session_entry_id: Option<String>,
    #[doc(hidden)]
    pub events: Option<RunEventPublisher>,
    #[doc(hidden)]
    pub model: Option<ModelSpec>,
    #[doc(hidden)]
    pub tools: Option<Vec<ToolSpec>>,
    #[doc(hidden)]
    pub orchestration: Option<String>,
    #[doc(hidden)]
    pub orchestration_requires_plan: bool,
    #[doc(hidden)]
    pub specialists: Vec<SpecialistSpec>,
    #[doc(hidden)]
    pub owner_user_id: Option<String>,
    #[doc(hidden)]
    pub project_id: Option<String>,
    #[doc(hidden)]
    pub task_call_budget: Option<Arc<AtomicU32>>,
}

impl ToolContext {
    pub fn resource_conversation_id(&self) -> &str {
        self.resource_conversation_id
            .as_deref()
            .unwrap_or(&self.conversation_id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApprovalDecision {
    pub approved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Value>,
}

impl ApprovalDecision {
    pub fn approved() -> Self {
        Self {
            approved: true,
            reason: None,
            arguments: None,
        }
    }

    pub fn denied(reason: impl Into<String>) -> Self {
        Self {
            approved: false,
            reason: Some(reason.into()),
            arguments: None,
        }
    }

    pub fn approved_with_arguments(arguments: Value) -> Self {
        Self {
            approved: true,
            reason: None,
            arguments: Some(arguments),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: String::new(),
            parameters: serde_json::json!({ "type": "object" }),
            output_schema: None,
        }
    }

    #[test]
    fn validates_provider_safe_tool_names() {
        let too_long = "a".repeat(MAX_TOOL_NAME_LEN + 1);
        for name in ["read_file", "TaskCreate", "mcp__server__tool-1", "a"] {
            assert!(validate_tool_name(name).is_ok(), "{name} must be valid");
        }
        for name in ["", "bad.name", "bad name", "工具", too_long.as_str()] {
            assert!(
                validate_tool_name(name).is_err(),
                "{name:?} must be rejected"
            );
        }
    }

    #[test]
    fn deduplicates_non_adjacent_tool_specs_by_name() {
        let tools = deduplicate_tool_specs(vec![spec("alpha"), spec("beta"), spec("alpha")]);
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["alpha", "beta"]
        );
    }
}
