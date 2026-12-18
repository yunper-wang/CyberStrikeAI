use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use agent_core::{ToolCall, ToolContext, ToolResult};
use async_trait::async_trait;

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("tool execution failed: {0}")]
    Execution(String),
}

#[async_trait]
pub trait ToolExecutor: Send + Sync {
    async fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> Result<ToolResult, ToolError>;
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
enum StoredExecution {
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

struct FnExecutor<F>(F);

#[async_trait]
impl<F, Fut> ToolExecutor for FnExecutor<F>
where
    F: Fn(ToolCall, ToolContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<ToolResult, ToolError>> + Send + 'static,
{
    async fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        (self.0)(call, context).await
    }
}

#[derive(Default, Clone)]
pub struct ToolRegistry {
    tools: HashMap<String, Arc<dyn ToolExecutor>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        name: impl Into<String>,
        tool: Arc<dyn ToolExecutor>,
    ) -> &mut Self {
        self.tools.insert(name.into(), tool);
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

    pub async fn execute(&self, call: ToolCall, context: ToolContext) -> ToolResult {
        let Some(tool) = self.tools.get(&call.name).cloned() else {
            return ToolResult::error(format!("unknown tool: {}", call.name));
        };

        match tool.execute(call, context).await {
            Ok(result) => result,
            Err(error) => ToolResult::error(error.to_string()),
        }
    }
}
