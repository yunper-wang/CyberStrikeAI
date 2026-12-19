use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agent_tool_recipes::ToolRecipe;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AppConfig {
    pub version: String,
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    pub auth: AuthConfig,
    pub ai: AiConfig,
    pub openai: OpenAiConfig,
    pub agent: AgentConfig,
    pub security: SecurityConfig,
    pub agent_runtime: AgentRuntimeConfig,
    #[serde(skip)]
    pub source_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub cors_allowed_origins: Vec<String>,
    pub static_dir: String,
    pub tls_enabled: bool,
    pub tls_cert_path: String,
    pub tls_key_path: String,
    pub tls_auto_self_sign: bool,
    pub tls_http_redirect: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".into(),
            port: 8080,
            cors_allowed_origins: Vec::new(),
            static_dir: "web/static".into(),
            tls_enabled: false,
            tls_cert_path: String::new(),
            tls_key_path: String::new(),
            tls_auto_self_sign: false,
            tls_http_redirect: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct DatabaseConfig {
    pub path: String,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            path: "data/conversations.db".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct AuthConfig {
    pub session_duration_hours: u64,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            session_duration_hours: 24,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AiConfig {
    pub default_channel: String,
    pub channels: BTreeMap<String, AiChannelConfig>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AiChannelConfig {
    pub name: String,
    pub provider: String,
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub context_window: Option<usize>,
    pub max_total_tokens: Option<usize>,
    pub max_completion_tokens: Option<u32>,
    pub headers: BTreeMap<String, String>,
    pub context_profile: String,
    pub image_input: String,
    pub reasoning: AiReasoningConfig,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct AiReasoningConfig {
    pub mode: String,
    pub effort: String,
    pub allow_client_reasoning: bool,
    pub profile: String,
    pub extra_request_fields: BTreeMap<String, serde_json::Value>,
}

impl Default for AiReasoningConfig {
    fn default() -> Self {
        Self {
            mode: "auto".into(),
            effort: String::new(),
            allow_client_reasoning: true,
            profile: String::new(),
            extra_request_fields: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct OpenAiConfig {
    pub provider: String,
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub context_window: Option<usize>,
    pub max_completion_tokens: Option<u32>,
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct AgentConfig {
    pub max_iterations: u32,
    pub task_timeout_minutes: Option<u64>,
    pub tool_timeout_minutes: Option<u64>,
    pub workspace_root_dir: String,
    pub enable_shell: bool,
    pub enable_network_tools: bool,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_iterations: 32,
            task_timeout_minutes: Some(10),
            tool_timeout_minutes: Some(60),
            workspace_root_dir: "tmp/rust-agent-workspace".into(),
            enable_shell: false,
            enable_network_tools: false,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct SecurityConfig {
    pub tools_dir: String,
    pub tool_description_mode: String,
    pub tools: Vec<ToolRecipe>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AgentRuntimeConfig {
    pub engine: String,
    pub session_dir: Option<String>,
}

impl AppConfig {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let content = std::fs::read_to_string(path).map_err(|error| {
            ConfigError::Read(format!("failed to read {}: {error}", path.display()))
        })?;
        let mut config: Self =
            serde_yaml::from_str(&content).map_err(|error| ConfigError::Parse(error.to_string()))?;
        config.source_path = Some(path.to_path_buf());
        Ok(config)
    }

    pub fn load_or_default(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        if path.exists() {
            Self::load(path)
        } else {
            Ok(Self {
                source_path: Some(path.to_path_buf()),
                ..Self::default()
            })
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{0}")]
    Read(String),
    #[error("failed to parse configuration: {0}")]
    Parse(String),
}
