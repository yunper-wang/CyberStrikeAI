use std::collections::{HashMap, HashSet};

use agent_core::{
    ModelSpec, RunRequest, RuntimeError, StopReason, ToolSpec, Usage,
};
use futures_util::future::join_all;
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<Vec<String>>,
}

impl WorkflowStep {
    pub fn new(id: impl Into<String>, prompt_template: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            prompt_template: prompt_template.into(),
            system_prompt: String::new(),
            model: None,
            depends_on: None,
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

    pub fn with_depends_on(mut self, dependencies: Vec<String>) -> Self {
        self.depends_on = Some(dependencies);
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
    step_wrapup: bool,
}

impl Workflow {
    pub fn new(steps: Vec<WorkflowStep>) -> Self {
        Self {
            steps,
            tools: Vec::new(),
            max_turns: 16,
            step_wrapup: false,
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

    pub fn with_step_wrapup(mut self, enabled: bool) -> Self {
        self.step_wrapup = enabled;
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

        let plan = build_plan(&self.steps)?;
        let mut completed: HashMap<String, WorkflowStepResult> = HashMap::new();
        let mut results = vec![None; self.steps.len()];

        for wave in plan.waves {
            let mut requests = Vec::with_capacity(wave.len());
            for index in wave {
                let step = &self.steps[index];
                let previous = plan.dependencies[index]
                    .first()
                    .and_then(|dependency| completed.get(&self.steps[*dependency].id))
                    .map(|result| result.response.as_str())
                    .unwrap_or_default();
                let mut prompt = step
                    .prompt_template
                    .replace("{{input}}", input)
                    .replace("{{previous}}", previous);
                for dependency in &plan.dependencies[index] {
                    let dependency_step = &self.steps[*dependency];
                    if let Some(result) = completed.get(&dependency_step.id) {
                        prompt = prompt.replace(
                            &format!("{{{{steps.{}}}}}", dependency_step.id),
                            &result.response,
                        );
                    }
                }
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
                .with_max_turns(self.max_turns)
                .with_step_wrapup(self.step_wrapup);
                requests.push((index, request));
            }

            let completed_wave = join_all(requests.into_iter().map(|(index, request)| async move {
                let outcome = run_to_completion(runtime.start(request)).await;
                (index, outcome)
            }))
            .await;
            for (index, outcome) in completed_wave {
                let outcome = outcome?;
                let step = &self.steps[index];
                let result = WorkflowStepResult {
                    step_id: step.id.clone(),
                    response: outcome.response,
                    usage: outcome.usage,
                    stop_reason: outcome.stop_reason,
                    turns: outcome.turns,
                };
                completed.insert(step.id.clone(), result.clone());
                results[index] = Some(result);
            }
        }

        let steps = results
            .into_iter()
            .enumerate()
            .map(|(index, result)| {
                result.ok_or_else(|| {
                    RuntimeError::Internal(format!(
                        "workflow step {} did not produce a result",
                        self.steps[index].id
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(WorkflowResult { steps })
    }
}

struct WorkflowPlan {
    dependencies: Vec<Vec<usize>>,
    waves: Vec<Vec<usize>>,
}

fn build_plan(steps: &[WorkflowStep]) -> Result<WorkflowPlan, RuntimeError> {
    if steps.is_empty() {
        return Err(RuntimeError::InvalidRequest(
            "workflow must contain at least one step".into(),
        ));
    }

    let mut indices = HashMap::with_capacity(steps.len());
    for (index, step) in steps.iter().enumerate() {
        if step.id.trim().is_empty() {
            return Err(RuntimeError::InvalidRequest(
                "workflow step id must not be empty".into(),
            ));
        }
        if indices.insert(step.id.clone(), index).is_some() {
            return Err(RuntimeError::InvalidRequest(format!(
                "duplicate workflow step id: {}",
                step.id
            )));
        }
    }

    let mut dependencies = Vec::with_capacity(steps.len());
    for (index, step) in steps.iter().enumerate() {
        let mut step_dependencies = Vec::new();
        let mut seen = HashSet::new();
        match &step.depends_on {
            Some(explicit) => {
                for dependency in explicit {
                    let Some(&dependency_index) = indices.get(dependency) else {
                        return Err(RuntimeError::InvalidRequest(format!(
                            "workflow step {} depends on missing step {}",
                            step.id, dependency
                        )));
                    };
                    if dependency_index == index {
                        return Err(RuntimeError::InvalidRequest(format!(
                            "workflow step {} cannot depend on itself",
                            step.id
                        )));
                    }
                    if seen.insert(dependency_index) {
                        step_dependencies.push(dependency_index);
                    }
                }
            }
            None if index > 0 => step_dependencies.push(index - 1),
            None => {}
        }
        dependencies.push(step_dependencies);
    }

    let mut indegree = vec![0usize; steps.len()];
    let mut dependents = vec![Vec::new(); steps.len()];
    for (index, step_dependencies) in dependencies.iter().enumerate() {
        indegree[index] = step_dependencies.len();
        for &dependency in step_dependencies {
            dependents[dependency].push(index);
        }
    }

    let mut waves = Vec::new();
    let mut visited = 0usize;
    let mut ready = indegree
        .iter()
        .enumerate()
        .filter_map(|(index, degree)| (*degree == 0).then_some(index))
        .collect::<Vec<_>>();
    ready.sort_unstable();
    while !ready.is_empty() {
        visited += ready.len();
        let wave = std::mem::take(&mut ready);
        let mut next = Vec::new();
        for &index in &wave {
            for &dependent in &dependents[index] {
                indegree[dependent] -= 1;
                if indegree[dependent] == 0 {
                    next.push(dependent);
                }
            }
        }
        next.sort_unstable();
        waves.push(wave);
        ready = next;
    }
    if visited != steps.len() {
        let cyclic = steps
            .iter()
            .enumerate()
            .filter(|(index, _)| indegree[*index] > 0)
            .map(|(_, step)| step.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(RuntimeError::InvalidRequest(format!(
            "workflow dependency cycle detected involving: {cyclic}"
        )));
    }

    Ok(WorkflowPlan {
        dependencies,
        waves,
    })
}
