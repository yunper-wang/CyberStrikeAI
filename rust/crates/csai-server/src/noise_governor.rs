use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use sqlx::Row;
use tokio::sync::Mutex;

use crate::server::AppState;

const MAX_TRACKED_HOSTS: usize = 1_024;
const MAX_BACKOFF_SECONDS: u64 = 120;
const MAX_DEFAULT_BACKOFF_SECONDS: u64 = 30;

#[derive(Debug, Clone, Serialize)]
pub struct HostNoiseStatus {
    pub host: String,
    pub profile: String,
    pub in_flight: usize,
    pub max_concurrent: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backoff_until: Option<String>,
    pub throttled_count: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct NoiseGovernorSnapshot {
    pub active_hosts: usize,
    pub active_backoffs: usize,
    pub total_throttled: u64,
    pub hosts: Vec<HostNoiseStatus>,
}

#[derive(Debug)]
struct HostState {
    profile: String,
    tokens: f64,
    last_refill: Instant,
    in_flight: usize,
    max_concurrent: usize,
    backoff_until: Option<Instant>,
    consecutive_throttle: u32,
    throttled_count: u64,
    last_used: Instant,
}

#[derive(Debug, Clone)]
pub struct NoiseGovernor {
    hosts: Arc<Mutex<HashMap<String, HostState>>>,
}

pub struct NoisePermit {
    hosts: Arc<Mutex<HashMap<String, HostState>>>,
    host: String,
    released: bool,
}

impl Drop for NoisePermit {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let hosts = self.hosts.clone();
        let host = self.host.clone();
        if let Ok(mut guard) = hosts.try_lock() {
            if let Some(state) = guard.get_mut(&host) {
                state.in_flight = state.in_flight.saturating_sub(1);
                state.last_used = Instant::now();
            }
        } else {
            tokio::spawn(async move {
                let mut guard = hosts.lock().await;
                if let Some(state) = guard.get_mut(&host) {
                    state.in_flight = state.in_flight.saturating_sub(1);
                    state.last_used = Instant::now();
                }
            });
        }
        self.released = true;
    }
}

impl Default for NoiseGovernor {
    fn default() -> Self {
        Self::new()
    }
}

impl NoiseGovernor {
    pub fn new() -> Self {
        Self {
            hosts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn acquire(&self, host: &str, profile: &str) -> NoisePermit {
        let host = normalize_host(host);
        if host.is_empty() {
            return NoisePermit {
                hosts: self.hosts.clone(),
                host,
                released: true,
            };
        }
        let profile = profile.trim().to_ascii_lowercase();
        let limits = noise_limits(&profile);
        let mut waited = false;
        loop {
            let mut guard = self.hosts.lock().await;
            let now = Instant::now();
            if !guard.contains_key(&host) && guard.len() >= MAX_TRACKED_HOSTS {
                evict_oldest(&mut guard);
            }
            let state = guard.entry(host.clone()).or_insert_with(|| HostState {
                profile: profile.clone(),
                tokens: limits.map(|(rps, _)| rps.max(1) as f64).unwrap_or(1.0),
                last_refill: now,
                in_flight: 0,
                max_concurrent: limits.map(|(_, concurrent)| concurrent).unwrap_or(0),
                backoff_until: None,
                consecutive_throttle: 0,
                throttled_count: 0,
                last_used: now,
            });
            if let Some((rps, concurrent)) = limits
                && (state.profile != profile || state.max_concurrent != concurrent)
            {
                state.profile = profile.clone();
                state.max_concurrent = concurrent;
                state.tokens = rps.max(1) as f64;
                state.last_refill = now;
            }
            state.last_used = now;
            if let Some(until) = state.backoff_until {
                if until > now {
                    let wait = until - now;
                    state.throttled_count = state.throttled_count.saturating_add(1);
                    waited = true;
                    drop(guard);
                    tokio::time::sleep(wait).await;
                    continue;
                }
                state.backoff_until = None;
            }
            let Some((rps, concurrent)) = limits else {
                drop(guard);
                return NoisePermit {
                    hosts: self.hosts.clone(),
                    host,
                    released: false,
                };
            };
            let elapsed = now.duration_since(state.last_refill).as_secs_f64();
            state.tokens =
                (state.tokens + elapsed * rps.max(1) as f64).min(concurrent.max(1) as f64);
            state.last_refill = now;
            if state.in_flight >= concurrent || state.tokens < 1.0 {
                state.throttled_count = state.throttled_count.saturating_add(1);
                waited = true;
                let wait = if state.in_flight >= concurrent {
                    Duration::from_millis(50)
                } else {
                    let missing = 1.0 - state.tokens;
                    Duration::from_secs_f64(missing / rps.max(1) as f64)
                        .max(Duration::from_millis(10))
                };
                drop(guard);
                tokio::time::sleep(wait).await;
                continue;
            }
            state.tokens -= 1.0;
            state.in_flight += 1;
            drop(guard);
            let _ = waited;
            return NoisePermit {
                hosts: self.hosts.clone(),
                host,
                released: false,
            };
        }
    }

    pub async fn observe_response(&self, host: &str, status: u16, retry_after: &str) {
        let host = normalize_host(host);
        if host.is_empty() {
            return;
        }
        let mut guard = self.hosts.lock().await;
        let now = Instant::now();
        if matches!(status, 429 | 503) {
            if !guard.contains_key(&host) && guard.len() >= MAX_TRACKED_HOSTS {
                evict_oldest(&mut guard);
            }
            let state = guard.entry(host).or_insert_with(|| HostState {
                profile: String::new(),
                tokens: 1.0,
                last_refill: now,
                in_flight: 0,
                max_concurrent: 0,
                backoff_until: None,
                consecutive_throttle: 0,
                throttled_count: 0,
                last_used: now,
            });
            state.consecutive_throttle = state.consecutive_throttle.saturating_add(1);
            let wait = parse_retry_after(retry_after).unwrap_or_else(|| {
                let exponent = state.consecutive_throttle.min(5);
                Duration::from_secs((1_u64 << exponent).min(MAX_DEFAULT_BACKOFF_SECONDS))
            });
            let until = now + wait;
            if state.backoff_until.is_none_or(|current| until > current) {
                state.backoff_until = Some(until);
            }
            state.last_used = now;
        } else if (200..400).contains(&status)
            && let Some(state) = guard.get_mut(&host)
        {
            state.consecutive_throttle = 0;
            state.last_used = now;
        }
    }

    pub async fn snapshot(&self) -> NoiseGovernorSnapshot {
        let guard = self.hosts.lock().await;
        let now = Instant::now();
        let mut hosts = guard
            .iter()
            .map(|(host, state)| {
                let active_backoff = state.backoff_until.filter(|until| *until > now);
                HostNoiseStatus {
                    host: host.clone(),
                    profile: state.profile.clone(),
                    in_flight: state.in_flight,
                    max_concurrent: state.max_concurrent,
                    backoff_until: active_backoff.map(|until| {
                        chrono::Utc::now()
                            .checked_add_signed(
                                chrono::Duration::from_std(until - now)
                                    .unwrap_or_else(|_| chrono::Duration::zero()),
                            )
                            .unwrap_or_else(chrono::Utc::now)
                            .to_rfc3339()
                    }),
                    throttled_count: state.throttled_count,
                }
            })
            .collect::<Vec<_>>();
        hosts.sort_by(|left, right| left.host.cmp(&right.host));
        NoiseGovernorSnapshot {
            active_hosts: hosts.len(),
            active_backoffs: hosts
                .iter()
                .filter(|host| host.backoff_until.is_some())
                .count(),
            total_throttled: hosts.iter().map(|host| host.throttled_count).sum(),
            hosts,
        }
    }
}

pub async fn resolve_profile(state: &AppState, conversation_id: &str, project_id: &str) -> String {
    let mut project = project_id.trim().to_owned();
    if !conversation_id.trim().is_empty() {
        if let Ok(Some(row)) = sqlx::query(
            "SELECT d.payload FROM deep_assessment_sessions s JOIN deep_assessments d ON d.id = s.task_id WHERE s.conversation_id = ? LIMIT 1",
        )
        .bind(conversation_id.trim())
        .fetch_optional(state.db.pool())
        .await
        && let Ok(payload) = serde_json::from_str::<Value>(&row.get::<String, _>("payload"))
        {
            if let Some(profile) = valid_profile(payload.get("noise_profile").and_then(Value::as_str)) {
                return profile;
            }
            if project.is_empty() {
                project = payload
                    .get("project_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
            }
        }
        if project.is_empty()
            && let Ok(Some(owner_project)) = sqlx::query_scalar::<_, String>(
                "SELECT COALESCE(project_id, '') FROM conversations WHERE id = ?",
            )
            .bind(conversation_id.trim())
            .fetch_optional(state.db.pool())
            .await
        {
            project = owner_project.trim().to_owned();
        }
    }
    if project.is_empty() {
        return String::new();
    }
    let Ok(Some(scope_json)) = sqlx::query_scalar::<_, String>(
        "SELECT COALESCE(scope_json, '') FROM projects WHERE id = ?",
    )
    .bind(&project)
    .fetch_optional(state.db.pool())
    .await
    else {
        return String::new();
    };
    serde_json::from_str::<Value>(&scope_json)
        .ok()
        .and_then(|value| {
            value
                .get("noise_profile")
                .and_then(Value::as_str)
                .and_then(|value| valid_profile(Some(value)))
        })
        .unwrap_or_default()
}

fn valid_profile(raw: Option<&str>) -> Option<String> {
    let profile = raw?.trim().to_ascii_lowercase();
    matches!(profile.as_str(), "quiet" | "balanced" | "aggressive").then_some(profile)
}

fn noise_limits(profile: &str) -> Option<(u32, usize)> {
    match profile {
        "quiet" => Some((2, 1)),
        "balanced" => Some((5, 2)),
        "aggressive" => Some((20, 5)),
        _ => None,
    }
}

fn normalize_host(host: &str) -> String {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let host = host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(&host);
    host.parse::<IpAddr>()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|_| host.to_owned())
}

fn evict_oldest(hosts: &mut HashMap<String, HostState>) {
    let candidate = hosts
        .iter()
        .filter(|(_, state)| state.in_flight == 0)
        .min_by_key(|(_, state)| state.last_used)
        .map(|(host, _)| host.clone());
    if let Some(host) = candidate {
        hosts.remove(&host);
    }
}

fn parse_retry_after(raw: &str) -> Option<Duration> {
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(seconds) = value.parse::<u64>() {
        return (seconds > 0).then(|| Duration::from_secs(seconds.min(MAX_BACKOFF_SECONDS)));
    }
    let date = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    let delta = date.with_timezone(&chrono::Utc) - chrono::Utc::now();
    let duration = delta.to_std().ok()?;
    (duration > Duration::ZERO).then(|| duration.min(Duration::from_secs(MAX_BACKOFF_SECONDS)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_hosts_and_maps_profiles() {
        assert_eq!(normalize_host(" Example.COM. "), "example.com");
        assert_eq!(normalize_host("[2001:db8::1]"), "2001:db8::1");
        assert_eq!(noise_limits("quiet"), Some((2, 1)));
        assert_eq!(noise_limits("balanced"), Some((5, 2)));
        assert_eq!(noise_limits("aggressive"), Some((20, 5)));
        assert_eq!(noise_limits("off"), None);
    }

    #[tokio::test]
    async fn records_retry_after_backoff_and_resets_on_success() {
        let governor = NoiseGovernor::new();
        governor.observe_response("example.test", 429, "2").await;
        let throttled = governor.snapshot().await;
        assert_eq!(throttled.active_hosts, 1);
        assert_eq!(throttled.active_backoffs, 1);
        assert_eq!(throttled.hosts[0].host, "example.test");
        assert!(throttled.hosts[0].backoff_until.is_some());

        let permit = governor.acquire("example.test", "off").await;
        drop(permit);
        let after = governor.snapshot().await;
        assert_eq!(after.active_hosts, 1);
        assert!(after.total_throttled > 0);
    }
}
