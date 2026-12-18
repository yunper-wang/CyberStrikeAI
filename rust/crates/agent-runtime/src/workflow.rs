use agent_core::{
    ModelSpec, RunRequest, RuntimeError, StopReason, ToolSpec, Usage,
};
use serde::{Deserialize, Serialize};

use crate::subagent::run_to_completion;
use crate::AgentRuntime;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowStep {
    pub id: String,
    pub prompt_template: String,
    #[serde(default)]
    pub system_prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelSpec>,
}

impl WorkflowStep {
    pub fn new(id: impl Into<String>, prompt_template: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            prompt_template: prompt_template.into(),
            system_prompt: String::new(),
            model: None,
        }
    }

    pub fn with_system_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.system_prompt = prompt.into();
        self
    }

    pub fn with_model(mut self, model: ModelSpec) -> Self {
        self.model = Some(model);
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowStepResult {
    pub step_id: String,
    pub response: String,
    pub usage: Usage,
    pub stop_reason: StopReason,
    pub turns: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowResult {
    pub steps: Vec<WorkflowStepResult>,
}

impl WorkflowResult {
    pub fn final_response(&self) -> Option<&str> {
        self.steps.last().map(|step| step.response.as_str())
    }
}

#[derive(Debug, Clone)]
pub struct Workflow {
    steps: Vec<WorkflowStep>,
    tools: Vec<ToolSpec>,
    max_turns: u32,
}

impl Workflow {
    pub fn new(steps: Vec<WorkflowStep>) -> Self {
        Self {
            steps,
            tools: Vec::new(),
            max_turns: 16,
        }
    }

    pub fn with_tools(mut self, tools: Vec<ToolSpec>) -> Self {
        self.tools = tools;
        self
    }

    pub fn with_max_turns(mut self, max_turns: u32) -> Self {
        self.max_turns = max_turns.max(1);
        self
    }

    pub fn steps(&self) -> &[WorkflowStep] {
        &self.steps
    }

    pub async fn run(
        &self,
        runtime: &AgentRuntime,
        run_id: &str,
        conversation_id: &str,
        default_model: &ModelSpec,
        input: &str,
    ) -> Result<WorkflowResult, RuntimeError> {
        if run_id.trim().is_empty() {
            return Err(RuntimeError::InvalidRequest(
                "workflow run_id must not be empty".into(),
            ));
        }
        if conversation_id.trim().is_empty() {
            return Err(RuntimeError::InvalidRequest(
                "workflow conversation_id must not be empty".into(),
            ));
        }

        let mut previous = String::new();
        let mut results = Vec::with_capacity(self.steps.len());
        for step in &self.steps {
            if step.id.trim().is_empty() {
                return Err(RuntimeError::InvalidRequest(
                    "workflow step id must not be empty".into(),
                ));
            }
            let prompt = step
                .prompt_template
                .replace("{{input}}", input)
                .replace("{{previous}}", &previous);
            let request = RunRequest::new(
                format!("{run_id}:{}", step.id),
                format!("{conversation_id}:{}", step.id),
                step.model
                    .clone()
                    .unwrap_or_else(|| default_model.clone()),
                prompt,
            )
            .with_system_prompt(step.system_prompt.clone())
            .with_tools(self.tools.clone())
            .with_max_turns(self.max_turns);
            let outcome = run_to_completion(runtime.start(request)).await?;
            previous = outcome.response.clone();
            results.push(WorkflowStepResult {
                step_id: step.id.clone(),
                response: outcome.response,
                usage: outcome.usage,
                stop_reason: outcome.stop_reason,
                turns: outcome.turns,
            });
        }
        Ok(WorkflowResult { steps: results })
    }
}
