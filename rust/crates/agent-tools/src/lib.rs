mod jsonl;
mod process_group;

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use agent_core::{ToolCall, ToolContext, ToolResult, ToolSpec};
use async_trait::async_trait;

pub use jsonl::JsonlToolExecutionStore;
pub use process_group::{ProcessGroupGuard, configure_process_group, terminate_process_group};

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("tool execution failed: {0}")]
    Execution(String),
}

#[async_trait]
pub trait ToolExecutor: Send + Sync {
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError>;
}

pub trait ToolApprovalPolicy: Send + Sync {
    fn requires_approval(&self, call: &ToolCall) -> bool;
}

impl<F> ToolApprovalPolicy for F
where
    F: Fn(&ToolCall) -> bool + Send + Sync,
{
    fn requires_approval(&self, call: &ToolCall) -> bool {
        self(call)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NoApprovalPolicy;

impl ToolApprovalPolicy for NoApprovalPolicy {
    fn requires_approval(&self, _call: &ToolCall) -> bool {
        false
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct RequireAllTools;

impl ToolApprovalPolicy for RequireAllTools {
    fn requires_approval(&self, _call: &ToolCall) -> bool {
        true
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ExecutionStoreError {
    #[error("tool execution store failed: {0}")]
    Backend(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum BeginExecution {
    Execute,
    Reuse(ToolResult),
    Uncertain,
}

#[async_trait]
pub trait ToolExecutionStore: Send + Sync {
    async fn begin(&self, execution_id: &str) -> Result<BeginExecution, ExecutionStoreError>;
    async fn complete(
        &self,
        execution_id: &str,
        result: &ToolResult,
    ) -> Result<(), ExecutionStoreError>;
    async fn mark_uncertain(&self, execution_id: &str) -> Result<(), ExecutionStoreError>;
}

#[derive(Debug, Clone)]
pub(crate) enum StoredExecution {
    InFlight,
    Completed(ToolResult),
    Uncertain,
}

#[derive(Default)]
pub struct InMemoryToolExecutionStore {
    records: Mutex<HashMap<String, StoredExecution>>,
}

impl InMemoryToolExecutionStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.records
            .lock()
            .expect("execution store mutex poisoned")
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[async_trait]
impl ToolExecutionStore for InMemoryToolExecutionStore {
    async fn begin(&self, execution_id: &str) -> Result<BeginExecution, ExecutionStoreError> {
        let mut records = self
            .records
            .lock()
            .map_err(|error| ExecutionStoreError::Backend(error.to_string()))?;

        match records.get(execution_id) {
            None => {
                records.insert(execution_id.to_owned(), StoredExecution::InFlight);
                Ok(BeginExecution::Execute)
            }
            Some(StoredExecution::Completed(result)) => Ok(BeginExecution::Reuse(result.clone())),
            Some(StoredExecution::InFlight | StoredExecution::Uncertain) => {
                Ok(BeginExecution::Uncertain)
            }
        }
    }

    async fn complete(
        &self,
        execution_id: &str,
        result: &ToolResult,
    ) -> Result<(), ExecutionStoreError> {
        let mut records = self
            .records
            .lock()
            .map_err(|error| ExecutionStoreError::Backend(error.to_string()))?;
        records.insert(
            execution_id.to_owned(),
            StoredExecution::Completed(result.clone()),
        );
        Ok(())
    }

    async fn mark_uncertain(&self, execution_id: &str) -> Result<(), ExecutionStoreError> {
        let mut records = self
            .records
            .lock()
            .map_err(|error| ExecutionStoreError::Backend(error.to_string()))?;
        records.insert(execution_id.to_owned(), StoredExecution::Uncertain);
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ToolValidationError {
    #[error("invalid tool schema: {0}")]
    InvalidSchema(String),
    #[error("tool arguments do not match schema: {0}")]
    InvalidArguments(String),
    #[error("tool output does not match schema: {0}")]
    InvalidOutput(String),
}

pub fn validate_arguments(
    spec: &ToolSpec,
    arguments: &serde_json::Value,
) -> Result<(), ToolValidationError> {
    let validator = jsonschema::validator_for(&spec.parameters)
        .map_err(|error| ToolValidationError::InvalidSchema(error.to_string()))?;

    if validator.is_valid(arguments) {
        return Ok(());
    }

    let mut messages = Vec::new();
    for error in validator.iter_errors(arguments).take(5) {
        let message = format!("{} at {}", error, error.instance_path());
        if !messages.contains(&message) {
            messages.push(message);
        }
    }
    if messages.is_empty() {
        messages.push("schema validation failed".to_string());
    }
    Err(ToolValidationError::InvalidArguments(messages.join("; ")))
}

pub fn validate_output(
    schema: &serde_json::Value,
    output: &serde_json::Value,
) -> Result<(), ToolValidationError> {
    let validator = jsonschema::validator_for(schema)
        .map_err(|error| ToolValidationError::InvalidSchema(error.to_string()))?;
    if validator.is_valid(output) {
        return Ok(());
    }

    let mut messages = Vec::new();
    for error in validator.iter_errors(output).take(5) {
        let message = format!("{} at {}", error, error.instance_path());
        if !messages.contains(&message) {
            messages.push(message);
        }
    }
    if messages.is_empty() {
        messages.push("schema validation failed".to_string());
    }
    Err(ToolValidationError::InvalidOutput(messages.join("; ")))
}

struct FnExecutor<F>(F);

#[async_trait]
impl<F, Fut> ToolExecutor for FnExecutor<F>
where
    F: Fn(ToolCall, ToolContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<ToolResult, ToolError>> + Send + 'static,
{
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
        (self.0)(call, context).await
    }
}

#[derive(Default, Clone)]
pub struct ToolRegistry {
    tools: HashMap<String, Arc<dyn ToolExecutor>>,
    fallback: Option<Arc<dyn ToolExecutor>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, name: impl Into<String>, tool: Arc<dyn ToolExecutor>) -> &mut Self {
        self.tools.insert(name.into(), tool);
        self
    }

    pub fn with_fallback(mut self, fallback: Arc<dyn ToolExecutor>) -> Self {
        self.fallback = Some(fallback);
        self
    }

    pub fn register_fn<F, Fut>(&mut self, name: impl Into<String>, f: F) -> &mut Self
    where
        F: Fn(ToolCall, ToolContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ToolResult, ToolError>> + Send + 'static,
    {
        self.register(name, Arc::new(FnExecutor(f)))
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.tools.contains_key(name)
    }

    pub fn can_execute(&self, name: &str) -> bool {
        self.tools.contains_key(name) || self.fallback.is_some()
    }

    pub async fn execute(&self, call: ToolCall, context: ToolContext) -> ToolResult {
        let tool = match self.tools.get(&call.name).cloned() {
            Some(tool) => tool,
            None => match &self.fallback {
                Some(fallback) => {
                    return match fallback.execute(call, context).await {
                        Ok(result) => result,
                        Err(error) => ToolResult::error(error.to_string()),
                    };
                }
                None => return ToolResult::error(format!("unknown tool: {}", call.name)),
            },
        };

        match tool.execute(call, context).await {
            Ok(result) => result,
            Err(error) => ToolResult::error(error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn echo_spec() -> ToolSpec {
        ToolSpec {
            name: "echo".into(),
            description: "Echo text".into(),
            parameters: json!({
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "required": ["text"],
                "additionalProperties": false
            }),
            output_schema: None,
        }
    }

    #[test]
    fn accepts_arguments_matching_schema() {
        let result = validate_arguments(&echo_spec(), &json!({ "text": "hello" }));
        assert!(result.is_ok());
    }

    #[test]
    fn rejects_missing_required_property() {
        let error = validate_arguments(&echo_spec(), &json!({})).expect_err("must reject");
        let message = error.to_string();
        assert!(message.contains("text"));
        assert!(message.contains("required"));
    }

    #[test]
    fn rejects_wrong_type_and_additional_property() {
        let error = validate_arguments(&echo_spec(), &json!({ "text": 1, "extra": true }))
            .expect_err("must reject");
        let message = error.to_string();
        assert!(message.contains("string"));
        let lower = message.to_lowercase();
        assert!(lower.contains("additional") || lower.contains("extra"));
    }

    #[test]
    fn validates_structured_tool_output_against_schema() {
        let schema = json!({
            "type": "object",
            "properties": { "count": { "type": "integer", "minimum": 0 } },
            "required": ["count"],
            "additionalProperties": false
        });
        assert!(validate_output(&schema, &json!({ "count": 2 })).is_ok());
        let error = validate_output(&schema, &json!({ "count": -1 }))
            .expect_err("must reject invalid output");
        assert!(error.to_string().contains("output"));
        assert!(error.to_string().contains("minimum"));
    }
}
