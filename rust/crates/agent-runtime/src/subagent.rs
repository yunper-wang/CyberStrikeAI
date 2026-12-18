use std::sync::{Arc, OnceLock};

use agent_core::{
    ModelSpec, RunRequest, ToolCall, ToolContext, ToolResult, ToolSpec,
};
use agent_tools::{ToolError, ToolExecutor};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{AgentRuntime, RunHandle};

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
                    "description": "Complete, self-contained instructions for the child agent."
                }
            },
            "required": ["prompt"],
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
        let prompt = call
            .arguments
            .get("prompt")
            .and_then(Value::as_str)
            .filter(|prompt| !prompt.trim().is_empty())
            .ok_or_else(|| ToolError::Execution("prompt must be a non-empty string".into()))?;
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
        let child_run_id = format!("{}:sub:{}", context.run_id, context.call_id);
        let child_conversation_id = format!("{}:sub", context.conversation_id);
        let request = RunRequest::new(
            child_run_id.clone(),
            child_conversation_id,
            self.model.clone(),
            prompt,
        )
        .with_system_prompt(self.system_prompt.clone())
        .with_tools(self.tools.clone())
        .with_max_turns(self.max_turns);

        let outcome = run_to_completion(runtime.start(request))
            .await
            .map_err(|error| ToolError::Execution(error.to_string()))?;
        let structured = json!({
            "run_id": child_run_id,
            "response": outcome.response,
            "turns": outcome.turns,
            "stop_reason": outcome.stop_reason,
            "usage": outcome.usage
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
