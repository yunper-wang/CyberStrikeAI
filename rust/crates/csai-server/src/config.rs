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
    pub vision: VisionConfig,
    pub knowledge: KnowledgeConfig,
    pub memory: LongTermMemoryConfig,
    pub agent_runtime: AgentRuntimeConfig,
    #[serde(skip)]
    pub source_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct LongTermMemoryConfig {
    pub enabled: bool,
    pub team_id: String,
    pub max_atoms_per_run: usize,
    pub recall_top_k: usize,
    pub recall_max_chars: usize,
    pub extraction_timeout_seconds: u64,
}

impl Default for LongTermMemoryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            team_id: "default".into(),
            max_atoms_per_run: 6,
            recall_top_k: 5,
            recall_max_chars: 1200,
            extraction_timeout_seconds: 60,
        }
    }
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
    pub external_mcp_max_concurrent_per_server: i64,
    pub external_mcp_max_concurrent_total: i64,
    pub external_mcp_circuit_failure_threshold: i64,
    pub external_mcp_circuit_cooldown_seconds: i64,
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
            external_mcp_max_concurrent_per_server: 2,
            external_mcp_max_concurrent_total: 16,
            external_mcp_circuit_failure_threshold: 3,
            external_mcp_circuit_cooldown_seconds: 60,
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

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct AgentRuntimeConfig {
    pub engine: String,
    pub session_dir: Option<String>,
}

impl Default for AgentRuntimeConfig {
    fn default() -> Self {
        Self {
            engine: "rust".into(),
            session_dir: None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct VisionConfig {
    pub enabled: bool,
    pub channel_id: String,
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub provider: String,
    pub timeout_seconds: i64,
    pub max_image_bytes: i64,
    pub max_dimension: i64,
    pub jpeg_quality: i64,
    pub max_payload_bytes: i64,
    pub skip_preprocess_below_bytes: i64,
    pub detail: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct KnowledgeConfig {
    pub enabled: bool,
    pub base_path: String,
    pub embedding: KnowledgeEmbeddingConfig,
    pub retrieval: KnowledgeRetrievalConfig,
    pub indexing: KnowledgeIndexingConfig,
}

impl Default for KnowledgeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            base_path: "knowledge".into(),
            embedding: KnowledgeEmbeddingConfig::default(),
            retrieval: KnowledgeRetrievalConfig::default(),
            indexing: KnowledgeIndexingConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct KnowledgeEmbeddingConfig {
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub api_key: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct KnowledgeRetrievalConfig {
    pub top_k: i64,
    pub similarity_threshold: f64,
    pub sub_index_filter: String,
    pub multi_query: KnowledgeMultiQueryConfig,
    pub rerank: KnowledgeRerankConfig,
    pub post_retrieve: KnowledgePostRetrieveConfig,
}

impl Default for KnowledgeRetrievalConfig {
    fn default() -> Self {
        Self {
            top_k: 5,
            similarity_threshold: 0.4,
            sub_index_filter: String::new(),
            multi_query: KnowledgeMultiQueryConfig::default(),
            rerank: KnowledgeRerankConfig::default(),
            post_retrieve: KnowledgePostRetrieveConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct KnowledgeMultiQueryConfig {
    pub max_queries: i64,
}

impl Default for KnowledgeMultiQueryConfig {
    fn default() -> Self {
        Self { max_queries: 4 }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct KnowledgeRerankConfig {
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub api_key: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct KnowledgePostRetrieveConfig {
    pub prefetch_top_k: i64,
    pub max_context_chars: i64,
    pub max_context_tokens: i64,
}

impl Default for KnowledgePostRetrieveConfig {
    fn default() -> Self {
        Self {
            prefetch_top_k: 20,
            max_context_chars: 0,
            max_context_tokens: 0,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct KnowledgeIndexingConfig {
    pub chunk_strategy: String,
    pub chunk_size: i64,
    pub chunk_overlap: i64,
    pub max_chunks_per_item: i64,
    pub batch_size: i64,
    pub request_timeout_seconds: i64,
    pub max_rpm: i64,
    pub rate_limit_delay_ms: i64,
    pub max_retries: i64,
    pub retry_delay_ms: i64,
    pub prefer_source_file: bool,
    pub sub_indexes: Vec<String>,
}

impl Default for KnowledgeIndexingConfig {
    fn default() -> Self {
        Self {
            chunk_strategy: "markdown_then_recursive".into(),
            chunk_size: 512,
            chunk_overlap: 50,
            max_chunks_per_item: 0,
            batch_size: 10,
            request_timeout_seconds: 120,
            max_rpm: 0,
            rate_limit_delay_ms: 300,
            max_retries: 3,
            retry_delay_ms: 1000,
            prefer_source_file: false,
            sub_indexes: Vec::new(),
        }
    }
}

impl VisionConfig {
    pub fn timeout_seconds_effective(&self) -> u64 {
        if self.timeout_seconds <= 0 {
            60
        } else {
            self.timeout_seconds as u64
        }
    }

    pub fn max_image_bytes_effective(&self) -> u64 {
        if self.max_image_bytes <= 0 {
            5 * 1024 * 1024
        } else {
            self.max_image_bytes as u64
        }
    }

    pub fn max_dimension_effective(&self) -> u32 {
        if self.max_dimension <= 0 {
            2048
        } else {
            self.max_dimension as u32
        }
    }

    pub fn jpeg_quality_effective(&self) -> u8 {
        if self.jpeg_quality <= 0 || self.jpeg_quality > 100 {
            82
        } else {
            self.jpeg_quality as u8
        }
    }

    pub fn max_payload_bytes_effective(&self) -> usize {
        if self.max_payload_bytes <= 0 {
            512 * 1024
        } else {
            self.max_payload_bytes as usize
        }
    }

    pub fn skip_preprocess_below_bytes_effective(&self) -> u64 {
        if self.skip_preprocess_below_bytes < 0 {
            0
        } else {
            self.skip_preprocess_below_bytes as u64
        }
    }
}

impl AppConfig {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let content = std::fs::read_to_string(path).map_err(|error| {
            ConfigError::Read(format!("failed to read {}: {error}", path.display()))
        })?;
        let mut config: Self = serde_yaml::from_str(&content)
            .map_err(|error| ConfigError::Parse(error.to_string()))?;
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
