use serde::{Deserialize, Serialize};

use crate::{Message, ModelSpec, ToolSpec};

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
    #[serde(default)]
    pub system_prompt: String,
    #[serde(default)]
    pub history: Vec<Message>,
    pub user_message: Message,
    pub model: ModelSpec,
    #[serde(default)]
    pub tools: Vec<ToolSpec>,
    #[serde(default)]
    pub tool_search: bool,
    #[serde(default = "default_tool_search_min_tools")]
    pub tool_search_min_tools: usize,
    #[serde(default)]
    pub always_visible_tools: Vec<String>,
    #[serde(default)]
    pub codemode: bool,
    #[serde(default)]
    pub generate_only: bool,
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
            system_prompt: String::new(),
            history: Vec::new(),
            user_message: Message::user(user_message),
            model,
            tools: Vec::new(),
            tool_search: false,
            tool_search_min_tools: default_tool_search_min_tools(),
            always_visible_tools: Vec::new(),
            codemode: false,
            generate_only: false,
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

    pub fn with_tools(mut self, tools: Vec<ToolSpec>) -> Self {
        self.tools = tools;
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

    pub fn with_generate_only(mut self, enabled: bool) -> Self {
        self.generate_only = enabled;
        self
    }

    pub fn with_max_turns(mut self, max_turns: u32) -> Self {
        self.max_turns = max_turns;
        self
    }
}
