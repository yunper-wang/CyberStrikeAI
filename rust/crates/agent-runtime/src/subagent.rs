use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

use agent_core::{
    ModelSpec, RunEvent, RunRequest, SpecialistSpec, ToolCall, ToolContext, ToolResult, ToolSpec,
};
use agent_tools::{ToolError, ToolExecutor};
use async_trait::async_trait;
use serde_json::{Value, json};

use crate::{AgentRuntime, RunHandle, ScopedTaskSpec};

pub const SUBAGENT_TOOL_NAME: &str = "subagent";
pub const TASK_TOOL_NAME: &str = "task";

pub fn subagent_tool_spec() -> ToolSpec {
    ToolSpec {
        name: SUBAGENT_TOOL_NAME.into(),
        description:
            "Delegate a focused task to an isolated child agent and return its final answer.".into(),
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

pub fn task_tool_spec() -> ToolSpec {
    ToolSpec {
        name: TASK_TOOL_NAME.into(),
        description:
            "Delegate a concrete task to a named specialist and return its evidence-backed result."
                .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "subagent_type": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Specialist identifier from the available specialist catalog."
                },
                "description": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Self-contained objective and handoff details for the specialist."
                },
                "scope": {
                    "oneOf": [
                        { "type": "string" },
                        { "type": "array", "items": { "type": "string" } }
                    ]
                },
                "inputs": {},
                "expected_outputs": {
                    "type": "array",
                    "items": { "type": "string" }
                },
                "parent_artifacts": {
                    "type": "array",
                    "items": { "type": "string" }
                },
                "constraints": {
                    "type": "array",
                    "items": { "type": "string" }
                }
            },
            "required": ["subagent_type", "description"],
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
    specialists: Vec<SpecialistSpec>,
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
            specialists: Vec::new(),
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

    pub fn with_specialists(mut self, specialists: Vec<SpecialistSpec>) -> Self {
        self.specialists = specialists;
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
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
        let requested_specialist = call
            .arguments
            .get("subagent_type")
            .or_else(|| call.arguments.get("agent_name"))
            .or_else(|| call.arguments.get("specialist"))
            .or_else(|| call.arguments.get("agent"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let selected_specialist = if let Some(id) = requested_specialist.as_deref() {
            context
                .specialists
                .iter()
                .find(|specialist| specialist.id == id)
                .or_else(|| {
                    self.specialists
                        .iter()
                        .find(|specialist| specialist.id == id)
                })
                .cloned()
                .ok_or_else(|| {
                    let available = context
                        .specialists
                        .iter()
                        .map(|specialist| specialist.id.as_str())
                        .collect::<Vec<_>>();
                    if available.is_empty() {
                        ToolError::Execution(format!("unknown specialist: {id}"))
                    } else {
                        ToolError::Execution(format!(
                            "unknown specialist: {id}; available: {}",
                            available.join(", ")
                        ))
                    }
                })
                .map(Some)?
        } else {
            None
        };
        if context.orchestration.as_deref() == Some("plan_execute")
            && (call.name == TASK_TOOL_NAME || selected_specialist.is_some())
            && let Some(budget) = context.task_call_budget.as_ref()
        {
            // Manual CAS loop instead of the deprecated `fetch_update`
            // (renamed to `try_update` in newer toolchains): identical
            // semantics on every supported Rust version. Returns the
            // budget before decrementing, or 0 when already exhausted.
            let previous = {
                let mut current = budget.load(Ordering::SeqCst);
                loop {
                    let Some(next) = current.checked_sub(1) else {
                        break 0;
                    };
                    match budget.compare_exchange_weak(
                        current,
                        next,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    ) {
                        Ok(previous) => break previous,
                        Err(actual) => current = actual,
                    }
                }
            };
            if previous == 0 {
                return Err(ToolError::Execution(
                    "Planning step budget reached. Stop delegating further task steps and summarize verified findings and remaining plan items via exit."
                        .into(),
                ));
            }
        }
        let task_spec =
            ScopedTaskSpec::from_arguments(&call.arguments).map_err(ToolError::Execution)?;
        let structured_objective = call
            .arguments
            .get("objective")
            .and_then(Value::as_str)
            .is_some_and(|objective| !objective.trim().is_empty());
        let prompt = if selected_specialist.is_some() {
            if let Some(description) = call
                .arguments
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|description| !description.is_empty())
            {
                if structured_objective {
                    task_spec
                        .as_ref()
                        .map(ScopedTaskSpec::render)
                        .unwrap_or_else(|| description.to_owned())
                } else {
                    description.to_owned()
                }
            } else if let Some(spec) = task_spec.as_ref() {
                spec.render()
            } else if let Some(prompt) = call
                .arguments
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|prompt| !prompt.is_empty())
            {
                prompt.to_owned()
            } else {
                return Err(ToolError::Execution(
                    "specialist tasks require a non-empty description".into(),
                ));
            }
        } else if structured_objective {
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
                    ToolError::Execution("subagent requires a non-empty prompt or objective".into())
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
        let parent_tools = context.tools.clone().unwrap_or_else(|| self.tools.clone());
        let mut tools: Vec<ToolSpec> = parent_tools
            .into_iter()
            .filter(|spec| !crate::coordination::is_orchestration_control_tool(&spec.name))
            .collect();
        if let Some(specialist) = selected_specialist.as_ref()
            && let Some(allowed) = specialist.tools.as_ref()
            && !allowed.is_empty()
        {
            tools.retain(|spec| allowed.iter().any(|name| name == &spec.name));
        }
        let system_prompt = selected_specialist
            .as_ref()
            .map(|specialist| specialist.instruction.trim())
            .filter(|instruction| !instruction.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.system_prompt.clone());
        let max_turns = selected_specialist
            .as_ref()
            .and_then(|specialist| specialist.max_turns)
            .filter(|turns| *turns > 0)
            .unwrap_or(self.max_turns)
            .max(1);
        let child_run_id = format!("{}:sub:{}", context.run_id, context.call_id);
        let child_conversation_id =
            format!("{}:sub:{}", context.conversation_id, context.call_id);
        let resource_conversation_id = context.resource_conversation_id().to_owned();
        let publisher = context.events.clone();
        let publish = |message: String| {
            if let Some(publisher) = publisher.as_ref() {
                publisher.publish(RunEvent::ToolProgress {
                    call_id: context.call_id.clone(),
                    execution_id: context.execution_id.clone(),
                    tool_name: call.name.clone(),
                    message,
                });
            }
        };
        let specialist_label = selected_specialist
            .as_ref()
            .map(|specialist| specialist.id.as_str())
            .unwrap_or("general");
        publish(format!("subagent {specialist_label} started"));
        let request = RunRequest::new(
            child_run_id.clone(),
            child_conversation_id,
            model,
            prompt.clone(),
        )
        .with_system_prompt(system_prompt)
        .with_tools(tools)
        .with_max_turns(max_turns)
        .with_resource_conversation_id(resource_conversation_id)
        .with_identity(context.owner_user_id.clone(), context.project_id.clone());

        let outcome = run_to_completion_with_observer(runtime.start(request), |event| {
            if let Some(message) = subagent_progress_message(event) {
                publish(message);
            }
        })
            .await
            .map_err(|error| ToolError::Execution(error.to_string()))?;
        publish("subagent completed".into());
        let structured = json!({
            "run_id": child_run_id,
            "response": outcome.response,
            "turns": outcome.turns,
            "stop_reason": outcome.stop_reason,
            "usage": outcome.usage,
            "task_spec": task_spec,
            "specialist": selected_specialist.as_ref().map(|specialist| specialist.id.clone()),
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
    run_to_completion_with_observer(handle, |_| {}).await
}

pub(crate) async fn run_to_completion_with_observer<F>(
    handle: RunHandle,
    mut observer: F,
) -> Result<crate::RunOutcome, agent_core::RuntimeError>
where
    F: FnMut(&RunEvent),
{
    let RunHandle {
        mut events,
        control: _control,
        join,
    } = handle;
    while let Some(event) = events.recv().await {
        observer(&event);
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

fn subagent_progress_message(event: &RunEvent) -> Option<String> {
    match event {
        RunEvent::TurnStarted { turn } => Some(format!("subagent turn {turn}")),
        RunEvent::ToolCallDeltaStarted { name, .. } => Some(match name {
            Some(name) => format!("subagent generating tool call {name}"),
            None => "subagent generating tool call".into(),
        }),
        RunEvent::ToolCallRequested { call } => Some(format!("subagent requested {}", call.name)),
        RunEvent::ToolExecutionStarted { name, .. } => {
            Some(format!("subagent running {name}"))
        }
        RunEvent::ToolExecutionFinished { result, .. } => Some(if result.is_error {
            let first_line = result
                .content
                .lines()
                .next()
                .unwrap_or("unknown child tool error");
            let excerpt = first_line.chars().take(160).collect::<String>();
            format!("subagent tool failed: {excerpt}")
        } else {
            "subagent tool completed".into()
        }),
        RunEvent::ToolProgress { message, .. } => Some(format!("subagent: {message}")),
        RunEvent::ModelRetry {
            attempt,
            max_attempts,
            ..
        } => Some(format!(
            "subagent model retry {attempt}/{max_attempts}"
        )),
        RunEvent::ModelFailover { to_model, .. } => {
            Some(format!("subagent switched model to {to_model}"))
        }
        RunEvent::RunFailed { error } => Some(format!("subagent failed: {error}")),
        _ => None,
    }
}
