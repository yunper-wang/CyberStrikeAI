use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, Notify, RwLock, Semaphore, oneshot};
use tokio::task::JoinHandle;

use crate::external_mcp::{
    DEFAULT_MCP_PROTOCOL, ExternalMcpServerConfig, McpTool, configured_servers_from_document,
};
use crate::server::AppState;

const TOOL_CACHE_TTL: Duration = Duration::from_secs(60);
const BACKGROUND_TICK: Duration = Duration::from_secs(2);
pub(crate) const DEFAULT_RECONNECT_MIN: Duration = Duration::from_secs(30);
pub(crate) const DEFAULT_RECONNECT_MAX: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
pub struct ExternalMcpResilienceConfig {
    pub max_concurrent_per_server: i64,
    pub max_concurrent_total: i64,
    pub circuit_failure_threshold: i64,
    pub circuit_cooldown_seconds: i64,
    pub reconnect_min_interval: Duration,
    pub reconnect_max_backoff: Duration,
}

impl Default for ExternalMcpResilienceConfig {
    fn default() -> Self {
        Self {
            max_concurrent_per_server: 2,
            max_concurrent_total: 16,
            circuit_failure_threshold: 3,
            circuit_cooldown_seconds: 60,
            reconnect_min_interval: DEFAULT_RECONNECT_MIN,
            reconnect_max_backoff: DEFAULT_RECONNECT_MAX,
        }
    }
}
impl ExternalMcpResilienceConfig {
    fn normalized(mut self) -> Self {
        let defaults = Self::default();
        if self.max_concurrent_per_server == 0 {
            self.max_concurrent_per_server = defaults.max_concurrent_per_server;
        }
        if self.max_concurrent_total == 0 {
            self.max_concurrent_total = defaults.max_concurrent_total;
        }
        if self.circuit_failure_threshold == 0 {
            self.circuit_failure_threshold = defaults.circuit_failure_threshold;
        }
        if self.circuit_cooldown_seconds <= 0 {
            self.circuit_cooldown_seconds = defaults.circuit_cooldown_seconds;
        }
        if self.reconnect_min_interval.is_zero() {
            self.reconnect_min_interval = defaults.reconnect_min_interval;
        }
        if self.reconnect_max_backoff < self.reconnect_min_interval {
            self.reconnect_max_backoff = self.reconnect_min_interval;
        }
        self
    }
}

fn normalize_limit(value: i64) -> Option<usize> {
    (value > 0).then_some(value as usize)
}

#[derive(Debug, Clone)]
pub struct RuntimeStatus {
    pub status: String,
    pub error: String,
    pub tools: Vec<McpTool>,
    pub tools_updated_at: Option<Instant>,
    pub reconnect_attempts: u32,
    pub next_reconnect_at: Option<Instant>,
    pub circuit_open_until: Option<Instant>,
    pub consecutive_failures: usize,
}

impl Default for RuntimeStatus {
    fn default() -> Self {
        Self {
            status: "disconnected".into(),
            error: String::new(),
            tools: Vec::new(),
            tools_updated_at: None,
            reconnect_attempts: 0,
            next_reconnect_at: None,
            circuit_open_until: None,
            consecutive_failures: 0,
        }
    }
}

#[derive(Clone)]
struct ServerRuntime {
    config: ExternalMcpServerConfig,
    client: Option<Arc<dyn McpClient>>,
    semaphore: Option<Arc<Semaphore>>,
    status: RuntimeStatus,
}

struct ManagerInner {
    servers: RwLock<HashMap<String, ServerRuntime>>,
    resilience: StdRwLock<ExternalMcpResilienceConfig>,
    global_semaphore: Option<Arc<Semaphore>>,
    connecting: Mutex<HashSet<String>>,
    refreshing: Mutex<HashSet<String>>,
}

#[derive(Clone)]
pub struct ExternalMcpManager {
    inner: Arc<ManagerInner>,
}

impl std::fmt::Debug for ExternalMcpManager {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ExternalMcpManager")
            .field("resilience", &self.resilience())
            .finish_non_exhaustive()
    }
}

impl Default for ExternalMcpManager {
    fn default() -> Self {
        Self::new(ExternalMcpResilienceConfig::default())
    }
}

impl ExternalMcpManager {
    pub fn new(resilience: ExternalMcpResilienceConfig) -> Self {
        let resilience = resilience.normalized();
        Self {
            inner: Arc::new(ManagerInner {
                servers: RwLock::new(HashMap::new()),
                global_semaphore: normalize_limit(resilience.max_concurrent_total)
                    .map(|limit| Arc::new(Semaphore::new(limit))),
                resilience: StdRwLock::new(resilience),
                connecting: Mutex::new(HashSet::new()),
                refreshing: Mutex::new(HashSet::new()),
            }),
        }
    }

    fn resilience(&self) -> ExternalMcpResilienceConfig {
        self.inner
            .resilience
            .read()
            .map(|value| value.clone())
            .unwrap_or_default()
    }

    fn reconnect_backoff(&self, attempts: u32) -> Duration {
        let resilience = self.resilience();
        if attempts == 0 {
            return Duration::ZERO;
        }
        let mut delay = resilience.reconnect_min_interval;
        for _ in 1..attempts {
            if delay >= resilience.reconnect_max_backoff {
                break;
            }
            delay = delay.saturating_mul(2);
        }
        delay.min(resilience.reconnect_max_backoff)
    }

    pub(crate) async fn get(&self, name: &str) -> Option<RuntimeStatus> {
        self.inner
            .servers
            .read()
            .await
            .get(name)
            .map(|runtime| runtime.status.clone())
    }

    pub(crate) async fn remove(&self, name: &str) {
        let runtime = self.inner.servers.write().await.remove(name);
        if let Some(runtime) = runtime
            && let Some(client) = runtime.client
        {
            client.close().await;
        }
        self.inner.connecting.lock().await.remove(name);
        self.inner.refreshing.lock().await.remove(name);
    }

    pub(crate) async fn connected_entries(&self) -> Vec<(String, McpTool)> {
        let servers = self.inner.servers.read().await;
        let mut entries = Vec::new();
        for (server, runtime) in servers.iter() {
            if runtime.status.status != "connected" {
                continue;
            }
            for tool in &runtime.status.tools {
                entries.push((server.clone(), tool.clone()));
            }
        }
        entries.sort_by(|left, right| {
            exposed_tool_name(&left.0, &left.1.name)
                .cmp(&exposed_tool_name(&right.0, &right.1.name))
        });
        entries
    }

    pub(crate) async fn connected_specs(&self) -> Vec<agent_core::ToolSpec> {
        self.connected_entries()
            .await
            .into_iter()
            .map(|(server, tool)| connected_tool_spec(&server, &tool))
            .collect()
    }

    pub(crate) async fn find_connected_tool(
        &self,
        exposed_name: &str,
    ) -> Option<(String, McpTool)> {
        self.connected_entries()
            .await
            .into_iter()
            .find(|(server, tool)| exposed_tool_name(server, &tool.name) == exposed_name)
    }

    pub(crate) async fn start(&self, name: &str, mut config: ExternalMcpServerConfig) {
        config.expand_environment(); // BE-036 启动时展开，落盘保持占位符
        if !config.enabled() {
            return;
        }
        {
            let servers = self.inner.servers.read().await;
            if servers.get(name).is_some_and(|runtime| {
                runtime.status.status == "connected" && runtime.client.is_some()
            }) {
                return;
            }
        }
        {
            let mut connecting = self.inner.connecting.lock().await;
            if !connecting.insert(name.to_owned()) {
                return;
            }
        }
        self.set_connecting(name, &config).await;
        let manager = self.clone();
        let name = name.to_owned();
        tokio::spawn(async move {
            manager.connect(name, config).await;
        });
    }

    async fn set_connecting(&self, name: &str, config: &ExternalMcpServerConfig) {
        let resilience = self.resilience();
        let mut servers = self.inner.servers.write().await;
        let runtime = servers
            .entry(name.to_owned())
            .or_insert_with(|| ServerRuntime {
                config: config.clone(),
                client: None,
                semaphore: normalize_limit(resilience.max_concurrent_per_server)
                    .map(|limit| Arc::new(Semaphore::new(limit))),
                status: RuntimeStatus::default(),
            });
        runtime.config = config.clone();
        runtime.status.status = "connecting".into();
        runtime.status.error.clear();
    }

    async fn connect(&self, name: String, config: ExternalMcpServerConfig) {
        let timeout_duration = Duration::from_secs(config.timeout.max(1).clamp(1, 300) as u64);
        let result = tokio::time::timeout(timeout_duration, async {
            let client = create_client(&config).await?;
            let tools = match client.list_tools().await {
                Ok(tools) => tools,
                Err(error) => {
                    client.close().await;
                    return Err(error);
                }
            };
            Ok::<_, String>((client, tools))
        })
        .await;
        self.inner.connecting.lock().await.remove(&name);
        match result {
            Ok(Ok((client, tools))) => {
                let resilience = self.resilience();
                let mut servers = self.inner.servers.write().await;
                let runtime = servers
                    .entry(name.clone())
                    .or_insert_with(|| ServerRuntime {
                        config: config.clone(),
                        client: None,
                        semaphore: normalize_limit(resilience.max_concurrent_per_server)
                            .map(|limit| Arc::new(Semaphore::new(limit))),
                        status: RuntimeStatus::default(),
                    });
                runtime.config = config;
                runtime.client = Some(client);
                runtime.status = RuntimeStatus {
                    status: "connected".into(),
                    tools,
                    tools_updated_at: Some(Instant::now()),
                    ..RuntimeStatus::default()
                };
            }
            Ok(Err(error)) => self.connection_failed(&name, error).await,
            Err(_) => {
                self.connection_failed(
                    &name,
                    format!(
                        "external MCP discovery timed out after {} seconds",
                        timeout_duration.as_secs()
                    ),
                )
                .await;
            }
        }
    }

    async fn connection_failed(&self, name: &str, error: String) {
        let mut servers = self.inner.servers.write().await;
        if let Some(runtime) = servers.get_mut(name) {
            if let Some(client) = runtime.client.take() {
                tokio::spawn(async move { client.close().await });
            }
            runtime.status.status = "error".into();
            runtime.status.error = error;
            runtime.status.tools.clear();
            runtime.status.tools_updated_at = None;
            runtime.status.reconnect_attempts = runtime.status.reconnect_attempts.saturating_add(1);
            let attempts = runtime.status.reconnect_attempts;
            runtime.status.next_reconnect_at =
                Some(Instant::now() + self.reconnect_backoff(attempts));
            runtime.status.circuit_open_until = None;
            runtime.status.consecutive_failures = 0;
        }
    }

    async fn refresh(&self, name: &str) {
        if !self.inner.refreshing.lock().await.insert(name.to_owned()) {
            return;
        }
        let (client, config) = {
            let servers = self.inner.servers.read().await;
            let Some(runtime) = servers.get(name) else {
                self.inner.refreshing.lock().await.remove(name);
                return;
            };
            if runtime.status.status != "connected" {
                self.inner.refreshing.lock().await.remove(name);
                return;
            }
            (runtime.client.clone(), runtime.config.clone())
        };
        let Some(client) = client else {
            self.inner.refreshing.lock().await.remove(name);
            return;
        };
        let timeout_duration = Duration::from_secs(config.timeout.max(1).clamp(1, 300) as u64);
        let result = tokio::time::timeout(timeout_duration, client.list_tools()).await;
        self.inner.refreshing.lock().await.remove(name);
        match result {
            Ok(Ok(tools)) => {
                let mut servers = self.inner.servers.write().await;
                if let Some(runtime) = servers.get_mut(name)
                    && runtime.status.status == "connected"
                {
                    runtime.status.tools = tools;
                    runtime.status.tools_updated_at = Some(Instant::now());
                    runtime.status.error.clear();
                    runtime.status.consecutive_failures = 0;
                }
            }
            Ok(Err(error)) => {
                if is_connection_dead(&error) {
                    self.mark_disconnected(name, error).await;
                }
            }
            Err(_) => {}
        }
    }

    async fn mark_disconnected(&self, name: &str, error: String) {
        let mut servers = self.inner.servers.write().await;
        let Some(runtime) = servers.get_mut(name) else {
            return;
        };
        if let Some(client) = runtime.client.take() {
            tokio::spawn(async move { client.close().await });
        }
        runtime.status.status = "error".into();
        runtime.status.error = format!("connection closed: {error}");
        runtime.status.tools.clear();
        runtime.status.tools_updated_at = None;
        runtime.status.reconnect_attempts = runtime.status.reconnect_attempts.saturating_add(1);
        let attempts = runtime.status.reconnect_attempts;
        runtime.status.next_reconnect_at = Some(Instant::now() + self.reconnect_backoff(attempts));
    }

    pub(crate) async fn call_tool(
        &self,
        server: &str,
        tool_name: &str,
        arguments: Value,
    ) -> Result<Value, String> {
        let (client, config, server_semaphore) = {
            let servers = self.inner.servers.read().await;
            let runtime = servers
                .get(server)
                .ok_or_else(|| format!("external MCP server is not connected: {server}"))?;
            if runtime.status.status != "connected" {
                return Err(format!(
                    "external MCP server is not connected: {server} ({})",
                    runtime.status.status
                ));
            }
            let client = runtime
                .client
                .clone()
                .ok_or_else(|| format!("external MCP client is unavailable: {server}"))?;
            (client, runtime.config.clone(), runtime.semaphore.clone())
        };
        self.check_circuit(server).await?;
        let timeout_duration = Duration::from_secs(config.timeout.max(1).clamp(1, 300) as u64);
        let _global_permit = if let Some(global) = &self.inner.global_semaphore {
            Some(
                tokio::time::timeout(timeout_duration, global.clone().acquire_owned())
                    .await
                    .map_err(|_| "timed out waiting for an external MCP execution slot".to_owned())?
                    .map_err(|_| "external MCP execution pool is closed".to_owned())?,
            )
        } else {
            None
        };
        let _server_permit = if let Some(semaphore) = &server_semaphore {
            Some(
                tokio::time::timeout(timeout_duration, semaphore.clone().acquire_owned())
                    .await
                    .map_err(|_| format!("timed out waiting for an execution slot on {server}"))?
                    .map_err(|_| format!("external MCP server pool is closed: {server}"))?,
            )
        } else {
            None
        };
        let result =
            tokio::time::timeout(timeout_duration, client.call_tool(tool_name, arguments)).await;
        match result {
            Ok(Ok(value)) => {
                let failed = value
                    .get("isError")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.record_result(server, failed).await;
                Ok(value)
            }
            Ok(Err(error)) => {
                self.record_result(server, true).await;
                if is_connection_dead(&error) {
                    self.mark_disconnected(server, error.clone()).await;
                }
                Err(error)
            }
            Err(_) => {
                self.record_result(server, true).await;
                Err("external MCP tool call timed out".to_owned())
            }
        }
    }

    async fn check_circuit(&self, server: &str) -> Result<(), String> {
        let resilience = self.resilience();
        if resilience.circuit_failure_threshold < 0 {
            return Ok(());
        }
        let mut servers = self.inner.servers.write().await;
        let Some(runtime) = servers.get_mut(server) else {
            return Ok(());
        };
        let Some(open_until) = runtime.status.circuit_open_until else {
            return Ok(());
        };
        let now = Instant::now();
        if now < open_until {
            let remaining = open_until.duration_since(now).as_secs().max(1);
            return Err(format!(
                "external MCP server {server} is temporarily circuit-open; retry in about {remaining}s"
            ));
        }
        runtime.status.circuit_open_until = None;
        runtime.status.consecutive_failures = 0;
        Ok(())
    }

    async fn record_result(&self, server: &str, failed: bool) {
        let resilience = self.resilience();
        if !failed || resilience.circuit_failure_threshold < 0 {
            let mut servers = self.inner.servers.write().await;
            if let Some(runtime) = servers.get_mut(server) {
                runtime.status.consecutive_failures = 0;
                runtime.status.circuit_open_until = None;
            }
            return;
        }
        let mut servers = self.inner.servers.write().await;
        let Some(runtime) = servers.get_mut(server) else {
            return;
        };
        runtime.status.consecutive_failures = runtime.status.consecutive_failures.saturating_add(1);
        if runtime.status.consecutive_failures >= resilience.circuit_failure_threshold as usize {
            runtime.status.circuit_open_until = Some(
                Instant::now() + Duration::from_secs(resilience.circuit_cooldown_seconds as u64),
            );
        }
    }

    async fn reconcile(&self, document: &StdRwLock<serde_yaml::Value>) {
        let Ok(config) = configured_servers_from_document(document) else {
            return;
        };
        let now = Instant::now();
        let mut remove = Vec::new();
        let mut start = Vec::new();
        let mut refresh = Vec::new();
        let current_names = config.servers.keys().cloned().collect::<HashSet<_>>();
        {
            let servers = self.inner.servers.read().await;
            for name in servers.keys() {
                if !current_names.contains(name) {
                    remove.push(name.clone());
                }
            }
            for (name, cfg) in &config.servers {
                if !cfg.enabled() {
                    if servers.contains_key(name) {
                        remove.push(name.clone());
                    }
                    continue;
                }
                let Some(runtime) = servers.get(name) else {
                    start.push((name.clone(), cfg.clone()));
                    continue;
                };
                match runtime.status.status.as_str() {
                    "connected" => {
                        let normal_due = runtime
                            .status
                            .tools_updated_at
                            .is_none_or(|updated| now.duration_since(updated) >= TOOL_CACHE_TTL);
                        let heartbeat_due = cfg.keep_alive > 0
                            && runtime.status.tools_updated_at.is_none_or(|updated| {
                                now.duration_since(updated)
                                    >= Duration::from_secs(cfg.keep_alive as u64)
                            });
                        if normal_due || heartbeat_due {
                            refresh.push(name.clone());
                        }
                    }
                    "error" | "disconnected"
                        if runtime
                            .status
                            .next_reconnect_at
                            .is_none_or(|scheduled| now >= scheduled) =>
                    {
                        start.push((name.clone(), cfg.clone()))
                    }
                    _ => {}
                }
            }
        }
        for name in remove {
            self.remove(&name).await;
        }
        for (name, config) in start {
            self.start(&name, config).await;
        }
        for name in refresh {
            let manager = self.clone();
            tokio::spawn(async move {
                manager.refresh(&name).await;
            });
        }
    }

    pub async fn run_background(&self, document: Arc<StdRwLock<serde_yaml::Value>>) {
        let mut ticker = tokio::time::interval(BACKGROUND_TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            self.reconcile(&document).await;
        }
    }
}

pub(crate) fn exposed_tool_name(server: &str, tool: &str) -> String {
    let raw = format!("mcp__{server}__{tool}");
    if !server.is_empty()
        && !tool.is_empty()
        && agent_core::is_valid_tool_name(&raw)
    {
        return raw;
    }

    let sanitize = |value: &str| {
        value
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                    character
                } else {
                    '_'
                }
            })
            .collect::<String>()
    };
    let digest = hex::encode(Sha256::digest(format!("{server}\0{tool}").as_bytes()));
    let suffix = format!("__{}", &digest[..12]);
    let max_base_len = agent_core::MAX_TOOL_NAME_LEN.saturating_sub(suffix.len());
    let mut base = format!("mcp__{}__{}", sanitize(server), sanitize(tool));
    if base.len() > max_base_len {
        base.truncate(max_base_len);
    }
    format!("{base}{suffix}")
}

pub(crate) fn connected_tool_spec(server: &str, tool: &McpTool) -> agent_core::ToolSpec {
    agent_core::ToolSpec {
        name: exposed_tool_name(server, &tool.name),
        description: tool.description.clone(),
        parameters: if tool.input_schema.is_object() {
            tool.input_schema.clone()
        } else {
            json!({ "type": "object", "properties": {} })
        },
        output_schema: None,
    }
}

async fn create_client(config: &ExternalMcpServerConfig) -> Result<Arc<dyn McpClient>, String> {
    match config.transport() {
        "stdio" => Ok(Arc::new(StdioClient::connect(config).await?)),
        "http" => Ok(Arc::new(HttpClient::connect(config).await?)),
        "sse" => Ok(Arc::new(SseClient::connect(config).await?)),
        other => Err(format!("unsupported external MCP transport: {other}")),
    }
}

fn is_connection_dead(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    [
        "eof",
        "client is closing",
        "connection closed",
        "connection reset",
        "broken pipe",
        "closed stdout",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[async_trait]
trait McpClient: Send + Sync {
    async fn list_tools(&self) -> Result<Vec<McpTool>, String>;
    async fn call_tool(&self, tool_name: &str, arguments: Value) -> Result<Value, String>;
    async fn close(&self);
}

struct StdioConnection {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    next_id: u64,
}

struct StdioClient {
    connection: Mutex<Option<StdioConnection>>,
    terminate_duration: Duration,
}

impl StdioClient {
    async fn connect(config: &ExternalMcpServerConfig) -> Result<Self, String> {
        let mut command = Command::new(config.command.trim());
        apply_child_env(&mut command);
        command
            .args(&config.args)
            .envs(&config.env)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .map_err(|error| format!("failed to start stdio MCP server: {error}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "stdio MCP server stdin is unavailable".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "stdio MCP server stdout is unavailable".to_owned())?;
        let mut connection = StdioConnection {
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            next_id: 1,
        };
        let result = connection
            .request(
                "initialize",
                json!({
                    "protocolVersion": DEFAULT_MCP_PROTOCOL,
                    "capabilities": {},
                    "clientInfo": { "name": "CyberStrikeAI", "version": env!("CARGO_PKG_VERSION") }
                }),
            )
            .await;
        if let Err(error) = result {
            let _ = connection.child.kill().await;
            return Err(error);
        }
        connection
            .notify("notifications/initialized", json!({}))
            .await?;
        Ok(Self {
            connection: Mutex::new(Some(connection)),
            terminate_duration: Duration::from_secs(
                config.terminate_duration.max(1).clamp(1, 60) as u64
            ),
        })
    }
}

impl StdioConnection {
    async fn send(&mut self, message: &Value) -> Result<(), String> {
        let mut encoded = serde_json::to_vec(message)
            .map_err(|error| format!("failed to encode MCP request: {error}"))?;
        encoded.push(b'\n');
        self.stdin
            .write_all(&encoded)
            .await
            .map_err(|error| format!("failed to write MCP request: {error}"))?;
        self.stdin
            .flush()
            .await
            .map_err(|error| format!("failed to flush MCP request: {error}"))
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.send(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
        .await
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let request_id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": method,
            "params": params,
        }))
        .await?;
        read_rpc_result(&mut self.lines, request_id).await
    }
}

#[async_trait]
impl McpClient for StdioClient {
    async fn list_tools(&self) -> Result<Vec<McpTool>, String> {
        let mut connection = self.connection.lock().await;
        let connection = connection
            .as_mut()
            .ok_or_else(|| "stdio MCP connection is closed".to_owned())?;
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..20 {
            let params = cursor
                .as_ref()
                .map_or_else(|| json!({}), |cursor| json!({ "cursor": cursor }));
            let result = connection.request("tools/list", params).await?;
            tools.extend(parse_tools_result(&result)?);
            cursor = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if cursor.is_none() {
                return Ok(tools);
            }
        }
        Err("external MCP tools/list exceeded 20 pages".into())
    }

    async fn call_tool(&self, tool_name: &str, arguments: Value) -> Result<Value, String> {
        let mut connection = self.connection.lock().await;
        let connection = connection
            .as_mut()
            .ok_or_else(|| "stdio MCP connection is closed".to_owned())?;
        connection
            .request(
                "tools/call",
                json!({ "name": tool_name, "arguments": arguments }),
            )
            .await
    }

    async fn close(&self) {
        let Some(mut connection) = self.connection.lock().await.take() else {
            return;
        };
        drop(connection.stdin);
        if tokio::time::timeout(self.terminate_duration, connection.child.wait())
            .await
            .is_err()
        {
            let _ = connection.child.kill().await;
            let _ = connection.child.wait().await;
        }
    }
}

async fn read_rpc_result(
    lines: &mut Lines<BufReader<ChildStdout>>,
    expected_id: u64,
) -> Result<Value, String> {
    loop {
        let Some(line) = lines
            .next_line()
            .await
            .map_err(|error| format!("failed to read MCP response: {error}"))?
        else {
            return Err("MCP server closed stdout before responding".into());
        };
        let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if message.get("id").and_then(Value::as_u64) != Some(expected_id) {
            continue;
        }
        if let Some(error) = message.get("error") {
            return Err(format!("MCP JSON-RPC error: {error}"));
        }
        return message
            .get("result")
            .cloned()
            .ok_or_else(|| "MCP response did not include result".into());
    }
}

struct HttpState {
    session_id: Option<String>,
}

struct HttpClient {
    config: ExternalMcpServerConfig,
    client: reqwest::Client,
    state: Mutex<HttpState>,
}

impl HttpClient {
    async fn connect(config: &ExternalMcpServerConfig) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(
                config.timeout.max(1).clamp(1, 300) as u64
            ))
            .build()
            .map_err(|error| format!("failed to create MCP HTTP client: {error}"))?;
        let this = Self {
            config: config.clone(),
            client,
            state: Mutex::new(HttpState { session_id: None }),
        };
        this.rpc(
            "initialize",
            json!({
                "protocolVersion": DEFAULT_MCP_PROTOCOL,
                "capabilities": {},
                "clientInfo": { "name": "CyberStrikeAI", "version": env!("CARGO_PKG_VERSION") }
            }),
            true,
        )
        .await?;
        this.notify("notifications/initialized", json!({})).await?;
        Ok(this)
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let mut state = self.state.lock().await;
        self.exchange(
            &mut state,
            &json!({
                "jsonrpc": "2.0",
                "method": method,
                "params": params,
            }),
            false,
        )
        .await
        .map(|_| ())
    }

    async fn rpc(&self, method: &str, params: Value, retry_safe: bool) -> Result<Value, String> {
        let mut state = self.state.lock().await;
        for attempt in 0..=self.config.max_retries.clamp(0, 10) {
            let result = self
                .exchange(
                    &mut state,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": method,
                        "params": params.clone(),
                    }),
                    retry_safe,
                )
                .await;
            match result {
                Ok(value) => return Ok(value),
                Err(error) if attempt < self.config.max_retries.clamp(0, 10) && retry_safe => {
                    state.session_id = None;
                    tokio::time::sleep(Duration::from_millis(100 * (1_u64 << attempt.min(6))))
                        .await;
                    let _ = error;
                    let _ = self
                        .exchange(
                            &mut state,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": 1,
                                "method": "initialize",
                                "params": {
                                    "protocolVersion": DEFAULT_MCP_PROTOCOL,
                                    "capabilities": {},
                                    "clientInfo": { "name": "CyberStrikeAI", "version": env!("CARGO_PKG_VERSION") }
                                }
                            }),
                            true,
                        )
                        .await;
                }
                Err(error) => return Err(error),
            }
        }
        Err("external MCP request failed after retries".into())
    }

    async fn exchange(
        &self,
        state: &mut HttpState,
        body: &Value,
        _retry_safe: bool,
    ) -> Result<Value, String> {
        let mut request = self
            .client
            .post(self.config.url.trim())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(
                reqwest::header::ACCEPT,
                "application/json, text/event-stream",
            )
            .json(body);
        for (name, value) in &self.config.headers {
            request = request.header(name, value);
        }
        if let Some(session_id) = state.session_id.as_deref() {
            request = request.header("Mcp-Session-Id", session_id);
        }
        let response = request
            .send()
            .await
            .map_err(|error| format!("external MCP request failed: {error}"))?;
        if let Some(value) = response.headers().get("mcp-session-id") {
            state.session_id = value.to_str().ok().map(str::to_owned);
        }
        let status = response.status();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let text = response
            .text()
            .await
            .map_err(|error| format!("failed to read external MCP response: {error}"))?;
        if !status.is_success() {
            return Err(format!(
                "external MCP HTTP error {status}: {}",
                text.chars().take(500).collect::<String>()
            ));
        }
        if body.get("id").is_none() || text.trim().is_empty() {
            return Ok(Value::Null);
        }
        let expected_id = body.get("id").and_then(Value::as_u64).unwrap_or_default();
        let message = if content_type.contains("text/event-stream") {
            parse_sse_rpc(&text, expected_id)?
        } else {
            serde_json::from_str::<Value>(&text)
                .map_err(|error| format!("invalid external MCP JSON response: {error}"))?
        };
        if let Some(error) = message.get("error") {
            return Err(format!("MCP JSON-RPC error: {error}"));
        }
        Ok(message.get("result").cloned().unwrap_or(Value::Null))
    }
}

#[async_trait]
impl McpClient for HttpClient {
    async fn list_tools(&self) -> Result<Vec<McpTool>, String> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..20 {
            let params = cursor
                .as_ref()
                .map_or_else(|| json!({}), |cursor| json!({ "cursor": cursor }));
            let result = self.rpc("tools/list", params, true).await?;
            tools.extend(parse_tools_result(&result)?);
            cursor = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if cursor.is_none() {
                return Ok(tools);
            }
        }
        Err("external MCP tools/list exceeded 20 pages".into())
    }

    async fn call_tool(&self, tool_name: &str, arguments: Value) -> Result<Value, String> {
        self.rpc(
            "tools/call",
            json!({ "name": tool_name, "arguments": arguments }),
            false,
        )
        .await
    }

    async fn close(&self) {
        let session_id = self.state.lock().await.session_id.clone();
        let Some(session_id) = session_id else {
            return;
        };
        let mut request = self.client.delete(self.config.url.trim());
        for (name, value) in &self.config.headers {
            request = request.header(name, value);
        }
        let _ = request.header("Mcp-Session-Id", session_id).send().await;
    }
}

fn parse_sse_rpc(body: &str, expected_id: u64) -> Result<Value, String> {
    for frame in body.replace("\r\n", "\n").split("\n\n") {
        let data = frame
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(str::trim_start)
            .collect::<Vec<_>>()
            .join("\n");
        if data.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&data) else {
            continue;
        };
        if message.get("id").and_then(Value::as_u64) == Some(expected_id) {
            return Ok(message);
        }
    }
    Err("external MCP SSE response did not contain the expected JSON-RPC reply".into())
}

fn parse_tools_result(result: &Value) -> Result<Vec<McpTool>, String> {
    let entries = result
        .get("tools")
        .and_then(Value::as_array)
        .ok_or_else(|| "MCP tools/list result did not include tools".to_owned())?;
    entries
        .iter()
        .map(|entry| {
            serde_json::from_value(entry.clone())
                .map_err(|error| format!("invalid MCP tool descriptor: {error}"))
        })
        .collect()
}

struct SseShared {
    endpoint: Mutex<Option<reqwest::Url>>,
    endpoint_ready: Notify,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
    next_id: AtomicU64,
}

struct SseClient {
    config: ExternalMcpServerConfig,
    client: reqwest::Client,
    shared: Arc<SseShared>,
    reader: Mutex<Option<JoinHandle<()>>>,
}

impl SseClient {
    async fn connect(config: &ExternalMcpServerConfig) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(
                config.timeout.max(1).clamp(1, 300) as u64
            ))
            .build()
            .map_err(|error| format!("failed to create MCP SSE client: {error}"))?;
        let base = reqwest::Url::parse(config.url.trim())
            .map_err(|error| format!("invalid external MCP SSE url: {error}"))?;
        let shared = Arc::new(SseShared {
            endpoint: Mutex::new(None),
            endpoint_ready: Notify::new(),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        });
        let mut request = client
            .get(base.clone())
            .header(reqwest::header::ACCEPT, "text/event-stream");
        for (name, value) in &config.headers {
            request = request.header(name, value);
        }
        let response = request
            .send()
            .await
            .map_err(|error| format!("failed to open MCP SSE stream: {error}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "MCP SSE stream returned HTTP {}",
                response.status()
            ));
        }
        let reader_shared = shared.clone();
        let reader_handle = tokio::spawn(async move {
            let mut stream = response.bytes_stream();
            let mut buffer = String::new();
            while let Some(chunk) = stream.next().await {
                let Ok(chunk) = chunk else {
                    break;
                };
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(position) = buffer.find("\n\n") {
                    let frame = buffer[..position].replace("\r\n", "\n");
                    buffer.drain(..position + 2);
                    process_sse_frame(&frame, &base, &reader_shared).await;
                }
            }
            let mut pending = reader_shared.pending.lock().await;
            for (_, sender) in pending.drain() {
                let _ = sender.send(Err("MCP SSE stream closed".into()));
            }
        });
        let this = Self {
            config: config.clone(),
            client,
            shared,
            reader: Mutex::new(Some(reader_handle)),
        };
        tokio::time::timeout(
            Duration::from_secs(config.timeout.max(1).clamp(1, 300) as u64),
            this.wait_for_endpoint(),
        )
        .await
        .map_err(|_| "timed out waiting for MCP SSE endpoint event".to_owned())??;
        this.request(
            "initialize",
            json!({
                "protocolVersion": DEFAULT_MCP_PROTOCOL,
                "capabilities": {},
                "clientInfo": { "name": "CyberStrikeAI", "version": env!("CARGO_PKG_VERSION") }
            }),
        )
        .await?;
        this.notify("notifications/initialized", json!({})).await?;
        Ok(this)
    }

    async fn wait_for_endpoint(&self) -> Result<(), String> {
        loop {
            if self.shared.endpoint.lock().await.is_some() {
                return Ok(());
            }
            self.shared.endpoint_ready.notified().await;
        }
    }

    async fn post(&self, message: &Value) -> Result<(), String> {
        let endpoint = self
            .shared
            .endpoint
            .lock()
            .await
            .clone()
            .ok_or_else(|| "MCP SSE endpoint is unavailable".to_owned())?;
        let mut request = self
            .client
            .post(endpoint)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .json(message);
        for (name, value) in &self.config.headers {
            request = request.header(name, value);
        }
        let response = request
            .send()
            .await
            .map_err(|error| format!("failed to send MCP SSE request: {error}"))?;
        if !response.status().is_success() {
            return Err(format!("MCP SSE POST returned HTTP {}", response.status()));
        }
        Ok(())
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.post(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
        .await
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let request_id = self.shared.next_id.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = oneshot::channel();
        self.shared.pending.lock().await.insert(request_id, sender);
        if let Err(error) = self
            .post(&json!({
                "jsonrpc": "2.0",
                "id": request_id,
                "method": method,
                "params": params,
            }))
            .await
        {
            self.shared.pending.lock().await.remove(&request_id);
            return Err(error);
        }
        match tokio::time::timeout(
            Duration::from_secs(self.config.timeout.max(1).clamp(1, 300) as u64),
            receiver,
        )
        .await
        {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("MCP SSE response channel closed".into()),
            Err(_) => {
                self.shared.pending.lock().await.remove(&request_id);
                Err("MCP SSE response timed out".into())
            }
        }
    }
}

async fn process_sse_frame(frame: &str, base: &reqwest::Url, shared: &SseShared) {
    let mut event = "message";
    let mut data = Vec::new();
    for line in frame.lines() {
        if let Some(value) = line.strip_prefix("event:") {
            event = value.trim();
        } else if let Some(value) = line.strip_prefix("data:") {
            data.push(value.trim_start());
        }
    }
    let data = data.join("\n");
    if event == "endpoint" {
        if let Ok(url) = base.join(data.trim()) {
            *shared.endpoint.lock().await = Some(url);
            shared.endpoint_ready.notify_waiters();
        }
        return;
    }
    let Ok(message) = serde_json::from_str::<Value>(&data) else {
        return;
    };
    let Some(request_id) = message.get("id").and_then(Value::as_u64) else {
        return;
    };
    let Some(sender) = shared.pending.lock().await.remove(&request_id) else {
        return;
    };
    let result = if let Some(error) = message.get("error") {
        Err(format!("MCP JSON-RPC error: {error}"))
    } else {
        Ok(message.get("result").cloned().unwrap_or(Value::Null))
    };
    let _ = sender.send(result);
}

#[async_trait]
impl McpClient for SseClient {
    async fn list_tools(&self) -> Result<Vec<McpTool>, String> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..20 {
            let params = cursor
                .as_ref()
                .map_or_else(|| json!({}), |cursor| json!({ "cursor": cursor }));
            let result = self.request("tools/list", params).await?;
            tools.extend(parse_tools_result(&result)?);
            cursor = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if cursor.is_none() {
                return Ok(tools);
            }
        }
        Err("external MCP tools/list exceeded 20 pages".into())
    }

    async fn call_tool(&self, tool_name: &str, arguments: Value) -> Result<Value, String> {
        self.request(
            "tools/call",
            json!({ "name": tool_name, "arguments": arguments }),
        )
        .await
    }

    async fn close(&self) {
        if let Some(reader) = self.reader.lock().await.take() {
            reader.abort();
        }
    }
}

pub fn start_background_tasks(state: &AppState) {
    let manager = state.external_mcp.clone();
    let document = state.config_document.clone();
    tokio::spawn(async move {
        manager.run_background(document).await;
    });
}

/// BE-045: 子进程只继承白名单环境，服务端密钥类变量不下传；
/// 运营可通过 CSAI_CHILD_ENV_PASSTHROUGH=NAME1,NAME2 显式放行。
fn apply_child_env(command: &mut tokio::process::Command) {
    const ALLOW: &[&str] = &[
        "PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "LC_CTYPE", "TZ",
        "TMPDIR", "TEMP", "TMP", "TERM", "SHELL", "SystemRoot", "WINDIR",
        "COMSPEC", "PATHEXT", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE",
    ];
    command.env_clear();
    for name in ALLOW {
        if let Ok(value) = std::env::var(name) {
            command.env(name, value);
        }
    }
    if let Ok(extra) = std::env::var("CSAI_CHILD_ENV_PASSTHROUGH") {
        for name in extra.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            if let Ok(value) = std::env::var(name) {
                command.env(name, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct SlowClient {
        active: Arc<AtomicUsize>,
        maximum: Arc<AtomicUsize>,
        delay: Duration,
    }

    #[async_trait]
    impl McpClient for SlowClient {
        async fn list_tools(&self) -> Result<Vec<McpTool>, String> {
            Ok(Vec::new())
        }

        async fn call_tool(&self, _tool_name: &str, _arguments: Value) -> Result<Value, String> {
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.maximum.fetch_max(active, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(json!({ "content": [] }))
        }

        async fn close(&self) {}
    }

    fn insert_runtime(manager: &ExternalMcpManager, name: &str, client: Arc<dyn McpClient>) {
        let resilience = manager.resilience();
        let runtime = ServerRuntime {
            config: ExternalMcpServerConfig {
                external_mcp_enable: true,
                timeout: 5,
                ..ExternalMcpServerConfig::default()
            },
            client: Some(client),
            semaphore: normalize_limit(resilience.max_concurrent_per_server)
                .map(|limit| Arc::new(Semaphore::new(limit))),
            status: RuntimeStatus {
                status: "connected".into(),
                ..RuntimeStatus::default()
            },
        };
        manager
            .inner
            .servers
            .try_write()
            .expect("runtime state is unlocked")
            .insert(name.to_owned(), runtime);
    }

    #[test]
    fn reconnect_backoff_is_exponential_and_bounded() {
        let manager = ExternalMcpManager::new(ExternalMcpResilienceConfig {
            reconnect_min_interval: Duration::from_millis(10),
            reconnect_max_backoff: Duration::from_millis(40),
            ..Default::default()
        });
        assert_eq!(manager.reconnect_backoff(0), Duration::ZERO);
        assert_eq!(manager.reconnect_backoff(1), Duration::from_millis(10));
        assert_eq!(manager.reconnect_backoff(2), Duration::from_millis(20));
        assert_eq!(manager.reconnect_backoff(3), Duration::from_millis(40));
        assert_eq!(manager.reconnect_backoff(12), Duration::from_millis(40));
    }

    #[tokio::test]
    async fn circuit_breaker_opens_and_recovers_after_cooldown() {
        let manager = ExternalMcpManager::new(ExternalMcpResilienceConfig {
            circuit_failure_threshold: 2,
            circuit_cooldown_seconds: 1,
            ..Default::default()
        });
        let counters = Arc::new(AtomicUsize::new(0));
        let client = Arc::new(SlowClient {
            active: counters.clone(),
            maximum: counters.clone(),
            delay: Duration::from_millis(1),
        });
        insert_runtime(&manager, "mock", client);
        manager.record_result("mock", true).await;
        assert!(manager.check_circuit("mock").await.is_ok());
        manager.record_result("mock", true).await;
        assert!(manager.check_circuit("mock").await.is_err());
        {
            let mut servers = manager.inner.servers.write().await;
            let runtime = servers.get_mut("mock").expect("mock runtime");
            runtime.status.circuit_open_until = Some(Instant::now() - Duration::from_millis(1));
        }
        assert!(manager.check_circuit("mock").await.is_ok());
        let servers = manager.inner.servers.read().await;
        let runtime = servers.get("mock").expect("mock runtime");
        assert_eq!(runtime.status.consecutive_failures, 0);
        assert!(runtime.status.circuit_open_until.is_none());
    }

    #[tokio::test]
    async fn concurrency_limits_serialize_tool_calls() {
        let manager = ExternalMcpManager::new(ExternalMcpResilienceConfig {
            max_concurrent_per_server: 1,
            max_concurrent_total: 1,
            ..Default::default()
        });
        let active = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let client = Arc::new(SlowClient {
            active: active.clone(),
            maximum: maximum.clone(),
            delay: Duration::from_millis(30),
        });
        insert_runtime(&manager, "mock", client);
        let (left, right) = tokio::join!(
            manager.call_tool("mock", "echo", json!({})),
            manager.call_tool("mock", "echo", json!({})),
        );
        assert!(left.is_ok());
        assert!(right.is_ok());
        assert_eq!(maximum.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn stdio_client_reuses_one_process_across_calls() {
        if Command::new("python3")
            .arg("--version")
            .output()
            .await
            .is_err()
        {
            return;
        }
        let script = r#"
import json, os, sys
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message:
        continue
    method = message.get("method")
    if method == "initialize":
        result = {"protocolVersion": "2025-11-25", "capabilities": {}, "serverInfo": {"name": "mock", "version": "1"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "pid", "description": "Return process id", "inputSchema": {"type": "object"}}]}
    elif method == "tools/call":
        result = {"content": [{"type": "text", "text": str(os.getpid())}], "isError": False}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"#;
        let file = tempfile::NamedTempFile::new().expect("temporary stdio MCP script");
        std::fs::write(file.path(), script).expect("write stdio MCP script");
        let config = ExternalMcpServerConfig {
            r#type: "stdio".into(),
            command: "python3".into(),
            args: vec![file.path().to_string_lossy().into_owned()],
            external_mcp_enable: true,
            timeout: 5,
            terminate_duration: 1,
            ..ExternalMcpServerConfig::default()
        };
        let client = StdioClient::connect(&config).await.expect("stdio client");
        let tools = client.list_tools().await.expect("stdio tools");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "pid");
        let first = client
            .call_tool("pid", json!({}))
            .await
            .expect("first stdio call");
        let second = client
            .call_tool("pid", json!({}))
            .await
            .expect("second stdio call");
        assert_eq!(first["content"][0]["text"], second["content"][0]["text"]);
        client.close().await;
    }

    #[test]
    fn exposed_mcp_tool_names_are_valid_stable_and_collision_resistant() {
        assert_eq!(
            exposed_tool_name("mock", "pid"),
            "mcp__mock__pid"
        );

        let dotted = exposed_tool_name("mock", "a.b");
        let slashed = exposed_tool_name("mock", "a/b");
        let plain = exposed_tool_name("mock", "a_b");
        assert!(agent_core::is_valid_tool_name(&dotted), "{dotted}");
        assert!(agent_core::is_valid_tool_name(&slashed), "{slashed}");
        assert!(agent_core::is_valid_tool_name(&plain), "{plain}");
        assert_ne!(dotted, plain);
        assert_ne!(dotted, slashed);
        assert_eq!(dotted, exposed_tool_name("mock", "a.b"));

        let long = exposed_tool_name(
            "server-with-a-long-name",
            &format!("tool-{}", "x".repeat(120)),
        );
        assert!(agent_core::is_valid_tool_name(&long), "{long}");
        assert_eq!(long.len(), agent_core::MAX_TOOL_NAME_LEN);

        let unicode_one = exposed_tool_name("服务", "工具");
        let unicode_two = exposed_tool_name("服/务", "工/具");
        assert!(agent_core::is_valid_tool_name(&unicode_one), "{unicode_one}");
        assert!(agent_core::is_valid_tool_name(&unicode_two), "{unicode_two}");
        assert_ne!(unicode_one, unicode_two);
    }
}
