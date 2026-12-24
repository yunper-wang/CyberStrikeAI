use serde::{Deserialize, Serialize};

use crate::{Message, ModelSpec, ToolSpec};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NativeReceipt {
    pub session_entry_id: String,
    pub provider_id: String,
    pub name: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    #[serde(default)]
    pub is_error: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NativeWorkflow {
    #[serde(default)]
    pub receipts: Vec<NativeReceipt>,
    #[serde(default)]
    pub resume_required: bool,
    #[serde(default)]
    pub context: String,
    pub completion_tool: String,
    #[serde(default)]
    pub checkpoint_tool: Option<String>,
    #[serde(default)]
    pub segment_seconds: u64,
    #[serde(default)]
    pub wrapup_prompt: Option<String>,
    #[serde(default)]
    pub wrapup_turns: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SpecialistSpec {
    pub id: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub instruction: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: u32,
    #[serde(default)]
    pub output_tokens: u32,
    #[serde(default)]
    pub cache_read_tokens: u32,
    #[serde(default)]
    pub cache_write_tokens: u32,
}

impl Usage {
    pub fn add(&mut self, other: &Self) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(other.cache_write_tokens);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRequest {
    pub run_id: String,
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_conversation_id: Option<String>,
    #[serde(default)]
    pub system_prompt: String,
    #[serde(default)]
    pub history: Vec<Message>,
    pub user_message: Message,
    pub model: ModelSpec,
    #[serde(default)]
    pub tools: Vec<ToolSpec>,
    #[serde(default)]
    pub enforce_tool_allowlist: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestration_mode: Option<String>,
    #[serde(default)]
    pub orchestration_requires_plan: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub specialists: Vec<SpecialistSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default)]
    pub tool_search: bool,
    #[serde(default = "default_tool_search_min_tools")]
    pub tool_search_min_tools: usize,
    #[serde(default)]
    pub always_visible_tools: Vec<String>,
    #[serde(default)]
    pub codemode: bool,
    #[serde(default)]
    pub step_wrapup: bool,
    #[serde(default)]
    pub approval_all_tools: bool,
    #[serde(default)]
    pub approval_required_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_timeout_ms: Option<u64>,
    #[serde(default)]
    pub generate_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_guard_tool_results: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_workflow: Option<NativeWorkflow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_call_limit: Option<u32>,
    #[serde(default)]
    pub fallback_models: Vec<ModelSpec>,
    #[serde(default)]
    pub retry_max: u32,
    #[serde(default)]
    pub retry_max_delay_ms: u64,
    /// Total wall-clock budget (ms) for one model turn's attempts across
    /// retries and failover channels, measured until first output.
    /// 0 = runtime default. Without a total budget, a per-attempt
    /// response timeout multiplies by (retries + 1) x channels.
    #[serde(default)]
    pub model_attempt_budget_ms: u64,
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
}

fn default_max_turns() -> u32 {
    32
}

fn default_tool_search_min_tools() -> usize {
    20
}

impl RunRequest {
    pub fn new(
        run_id: impl Into<String>,
        conversation_id: impl Into<String>,
        model: ModelSpec,
        user_message: impl Into<String>,
    ) -> Self {
        Self {
            run_id: run_id.into(),
            conversation_id: conversation_id.into(),
            resource_conversation_id: None,
            system_prompt: String::new(),
            history: Vec::new(),
            user_message: Message::user(user_message),
            model,
            tools: Vec::new(),
            enforce_tool_allowlist: false,
            orchestration_mode: None,
            orchestration_requires_plan: true,
            specialists: Vec::new(),
            owner_user_id: None,
            project_id: None,
            tool_search: false,
            tool_search_min_tools: default_tool_search_min_tools(),
            always_visible_tools: Vec::new(),
            codemode: false,
            step_wrapup: false,
            approval_all_tools: false,
            approval_required_tools: Vec::new(),
            approval_timeout_ms: None,
            generate_only: false,
            prompt_guard_tool_results: None,
            session_dir: None,
            native_workflow: None,
            task_call_limit: None,
            fallback_models: Vec::new(),
            retry_max: 0,
            retry_max_delay_ms: 0,
            model_attempt_budget_ms: 0,
            max_turns: default_max_turns(),
        }
    }

    pub fn with_system_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.system_prompt = prompt.into();
        self
    }

    pub fn with_history(mut self, history: Vec<Message>) -> Self {
        self.history = history;
        self
    }

    pub fn with_resource_conversation_id(mut self, conversation_id: impl Into<String>) -> Self {
        self.resource_conversation_id = Some(conversation_id.into());
        self
    }

    pub fn with_tools(mut self, tools: Vec<ToolSpec>) -> Self {
        self.tools = tools;
        self.enforce_tool_allowlist = true;
        self
    }

    pub fn with_orchestration_mode(mut self, mode: impl Into<String>) -> Self {
        self.orchestration_mode = Some(mode.into());
        self
    }

    pub fn with_orchestration_plan_required(mut self, required: bool) -> Self {
        self.orchestration_requires_plan = required;
        self
    }

    pub fn with_specialists(mut self, specialists: Vec<SpecialistSpec>) -> Self {
        self.specialists = specialists;
        self
    }

    pub fn with_identity(
        mut self,
        owner_user_id: Option<String>,
        project_id: Option<String>,
    ) -> Self {
        self.owner_user_id = owner_user_id;
        self.project_id = project_id;
        self
    }

    pub fn with_tool_search(mut self, min_tools: usize) -> Self {
        self.tool_search = true;
        self.tool_search_min_tools = min_tools.max(1);
        self
    }

    pub fn with_always_visible_tools(mut self, names: Vec<String>) -> Self {
        self.always_visible_tools = names;
        self
    }

    pub fn with_codemode(mut self, enabled: bool) -> Self {
        self.codemode = enabled;
        self
    }

    pub fn with_step_wrapup(mut self, enabled: bool) -> Self {
        self.step_wrapup = enabled;
        self
    }

    pub fn with_approval_requirement(
        mut self,
        all_tools: bool,
        required_tools: Vec<String>,
    ) -> Self {
        self.approval_all_tools = all_tools;
        self.approval_required_tools = required_tools;
        self
    }

    pub fn with_approval_timeout_ms(mut self, timeout_ms: Option<u64>) -> Self {
        self.approval_timeout_ms = timeout_ms;
        self
    }

    pub fn with_generate_only(mut self, enabled: bool) -> Self {
        self.generate_only = enabled;
        self
    }

    pub fn with_prompt_guard_tool_results(mut self, enabled: bool) -> Self {
        self.prompt_guard_tool_results = Some(enabled);
        self
    }

    pub fn with_session_dir(mut self, directory: impl Into<String>) -> Self {
        self.session_dir = Some(directory.into());
        self
    }

    pub fn with_native_workflow(mut self, workflow: NativeWorkflow) -> Self {
        self.native_workflow = Some(workflow);
        self
    }

    pub fn with_task_call_limit(mut self, limit: u32) -> Self {
        self.task_call_limit = (limit > 0).then_some(limit);
        self
    }

    pub fn with_fallback_models(mut self, models: Vec<ModelSpec>) -> Self {
        self.fallback_models = models;
        self
    }

    pub fn with_retry_policy(mut self, max_retries: u32, max_delay_ms: u64) -> Self {
        self.retry_max = max_retries;
        self.retry_max_delay_ms = max_delay_ms;
        self
    }

    pub fn with_model_attempt_budget_ms(mut self, budget_ms: u64) -> Self {
        self.model_attempt_budget_ms = budget_ms;
        self
    }

    pub fn with_max_turns(mut self, max_turns: u32) -> Self {
        self.max_turns = max_turns;
        self
    }
}
