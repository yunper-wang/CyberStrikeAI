use std::sync::{Arc, OnceLock};

use agent_core::{
    ModelSpec, RunRequest, ToolCall, ToolContext, ToolResult, ToolSpec,
};
use agent_tools::{ToolError, ToolExecutor};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{AgentRuntime, RunHandle, ScopedTaskSpec};

pub const SUBAGENT_TOOL_NAME: &str = "subagent";

pub fn subagent_tool_spec() -> ToolSpec {
    ToolSpec {
        name: SUBAGENT_TOOL_NAME.into(),
        description: "Delegate a focused task to an isolated child agent and return its final answer."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "prompt": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Backward-compatible free-form instructions for the child agent."
                },
                "objective": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Focused outcome the child must achieve."
                },
                "scope": {
                    "oneOf": [
                        { "type": "string" },
                        { "type": "array", "items": { "type": "string" } }
                    ],
                    "description": "Targets, boundaries, and exclusions for the child."
                },
                "inputs": {
                    "description": "Structured inputs required to complete the task."
                },
                "expected_outputs": {
                    "type": "array",
                    "description": "Concrete deliverables the child must return."
                },
                "parent_artifacts": {
                    "type": "array",
                    "description": "Artifact references the child may use as evidence."
                },
                "engagement_id": { "type": "string" },
                "parent_agent": { "type": "string" },
                "constraints": {
                    "type": "array",
                    "items": { "type": "string" }
                }
            },
            "anyOf": [
                { "required": ["prompt"] },
                { "required": ["objective"] }
            ],
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

pub struct SubagentTool {
    runtime: Arc<OnceLock<AgentRuntime>>,
    model: ModelSpec,
    system_prompt: String,
    tools: Vec<ToolSpec>,
    max_turns: u32,
    max_depth: usize,
}

impl SubagentTool {
    pub fn new(runtime: Arc<OnceLock<AgentRuntime>>, model: ModelSpec) -> Self {
        Self {
            runtime,
            model,
            system_prompt: String::new(),
            tools: Vec::new(),
            max_turns: 16,
            max_depth: 3,
        }
    }

    pub fn with_system_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.system_prompt = prompt.into();
        self
    }

    pub fn with_tools(mut self, tools: Vec<ToolSpec>) -> Self {
        self.tools = tools;
        self
    }

    pub fn with_max_turns(mut self, max_turns: u32) -> Self {
        self.max_turns = max_turns.max(1);
        self
    }

    pub fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }
}

#[async_trait]
impl ToolExecutor for SubagentTool {
    async fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        let task_spec = ScopedTaskSpec::from_arguments(&call.arguments)
            .map_err(ToolError::Execution)?;
        let structured_objective = call
            .arguments
            .get("objective")
            .and_then(Value::as_str)
            .is_some_and(|objective| !objective.trim().is_empty());
        let prompt = if structured_objective {
            task_spec
                .as_ref()
                .expect("objective creates a scoped task spec")
                .render()
        } else {
            call.arguments
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|prompt| !prompt.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| {
                    ToolError::Execution(
                        "subagent requires a non-empty prompt or objective".into(),
                    )
                })?
        };
        let current_depth = context.run_id.matches(":sub:").count() + 1;
        if current_depth > self.max_depth {
            return Err(ToolError::Execution(format!(
                "subagent depth limit exceeded (max {})",
                self.max_depth
            )));
        }
        let runtime = self.runtime.get().ok_or_else(|| {
            ToolError::Execution("subagent runtime has not been initialized".into())
        })?;
        let model = context.model.clone().unwrap_or_else(|| self.model.clone());
        let tools = context.tools.clone().unwrap_or_else(|| self.tools.clone());
        let child_run_id = format!("{}:sub:{}", context.run_id, context.call_id);
        let child_conversation_id = format!("{}:sub", context.conversation_id);
        let request = RunRequest::new(
            child_run_id.clone(),
            child_conversation_id,
            model,
            prompt.clone(),
        )
        .with_system_prompt(self.system_prompt.clone())
        .with_tools(tools)
        .with_max_turns(self.max_turns);

        let outcome = run_to_completion(runtime.start(request))
            .await
            .map_err(|error| ToolError::Execution(error.to_string()))?;
        let structured = json!({
            "run_id": child_run_id,
            "response": outcome.response,
            "turns": outcome.turns,
            "stop_reason": outcome.stop_reason,
            "usage": outcome.usage,
            "task_spec": task_spec
        });
        Ok(ToolResult {
            content: outcome.response,
            is_error: false,
            execution_id: None,
            structured: Some(structured),
            terminate: false,
            images: Vec::new(),
        })
    }
}

pub(crate) async fn run_to_completion(
    handle: RunHandle,
) -> Result<crate::RunOutcome, agent_core::RuntimeError> {
    let RunHandle {
        mut events,
        control: _control,
        join,
    } = handle;
    while let Some(event) = events.recv().await {
        if matches!(
            event,
            agent_core::RunEvent::RunFinished { .. } | agent_core::RunEvent::RunFailed { .. }
        ) {
            break;
        }
    }
    join.await
        .map_err(|error| agent_core::RuntimeError::Internal(format!("run task failed: {error}")))?
}
