use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, UNIX_EPOCH};

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use chrono::{SecondsFormat, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::process::Command;
use uuid::Uuid;

use crate::server::{ApiError, AppState, Authenticated, require_permission};
use crate::system_update::{
    build_release_binary, install_binary, install_metadata, previous_binary_path,
    read_previous_metadata, restore_previous_binary, update_binary_target, write_previous_metadata,
};

const DEFAULT_UPDATE_REPO: &str = "https://github.com/AIPentest/CyberStrikeAI.git";
const UPDATE_STATE_FILE: &str = ".update-state.json";
const BUILD_PENDING_FILE: &str = ".update-build-pending.json";
const ROLLBACK_PENDING_FILE: &str = ".update-rollback-pending.json";

const PROTECTED_DIRS: &[&str] = &[
    "roles/",
    "skills/",
    "tools/",
    "agents/",
    "bundles/",
    "knowledge_base/",
    "data/",
    "log/",
    "logs/",
    "tmp/",
    "venv/",
    ".venv/",
    "chat_uploads/",
    ".upgrade-backup/",
];
const PROTECTED_FILES: &[&str] = &["config.yaml", "config.yml", "config.local.yaml", ".env"];

#[derive(Debug, Clone)]
struct SourceConfig {
    repo: String,
    branch: String,
    channel: String,
    proxy: String,
}

#[derive(Debug, Clone)]
struct RemoteState {
    target_branch: String,
    target_tag: String,
    remote_commit: String,
    remote_subject: String,
    behind: i64,
    ahead: i64,
    diverged: bool,
    channel_downgrade: bool,
    branch_switch: bool,
    incoming: Vec<Value>,
    incoming_total: i64,
}

#[derive(Debug, Clone)]
struct LocalChange {
    path: String,
    status: String,
    protected: bool,
}

#[derive(Debug, Clone)]
struct UpdateSnapshot {
    value: Value,
    changes: Vec<LocalChange>,
    blocking: Vec<LocalChange>,
    source: SourceConfig,
}

struct UpdateRuntime {
    jobs: VecDeque<Value>,
    boot_id: String,
    binary_baseline: Option<(u64, i64)>,
}

pub struct SystemUpdateRuntimeState {
    runtime: Mutex<UpdateRuntime>,
    lock: tokio::sync::Mutex<()>,
}

impl Default for SystemUpdateRuntimeState {
    fn default() -> Self {
        Self {
            runtime: Mutex::new(UpdateRuntime {
            jobs: VecDeque::new(),
            boot_id: Uuid::new_v4().to_string(),
            binary_baseline: None,
            }),
            lock: tokio::sync::Mutex::new(()),
        }
    }
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn sha256_file(path: &Path) -> String {
    std::fs::read(path)
        .map(|bytes| hex::encode(Sha256::digest(bytes)))
        .unwrap_or_default()
}

fn binary_fingerprint(path: &Path) -> Option<(u64, i64)> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos() as i64;
    Some((metadata.len(), modified))
}

fn build_revision(root: &Path) -> String {
    if let Ok(value) = std::env::var("CYBERSTRIKE_BUILD_REVISION")
        && !value.trim().is_empty()
    {
        return value.trim().to_owned();
    }
    std::process::Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_default()
}

fn latest_job(state: &AppState) -> Option<Value> {
    state
        .system_update_runtime
        .runtime
        .lock()
        .ok()
        .and_then(|runtime| runtime.jobs.front().cloned())
}

fn find_job(state: &AppState, id: &str) -> Option<Value> {
    state
        .system_update_runtime
        .runtime
        .lock()
        .ok()
        .and_then(|runtime| runtime.jobs.iter().find(|job| job["id"] == id).cloned())
}

fn create_job(
    state: &AppState,
    kind: &str,
    restart_requested: bool,
) -> Result<String, ApiError> {
    let mut runtime = state
        .system_update_runtime
        .runtime
        .lock()
        .map_err(|_| ApiError::Internal("update state lock poisoned".into()))?;
    if runtime
        .jobs
        .front()
        .is_some_and(|job| job["state"] == "running")
    {
        return Err(ApiError::Conflict("another update job is running".into()));
    }
    let id = Uuid::new_v4().to_string();
    let job = json!({
        "id": id,
        "kind": kind,
        "state": "running",
        "started": now(),
        "steps": [],
        "restartRequested": restart_requested,
    });
    runtime.jobs.push_front(job);
    while runtime.jobs.len() > 20 {
        runtime.jobs.pop_back();
    }
    Ok(id)
}

fn push_step(state: &AppState, job_id: &str, phase: &str, message: &str) {
    if let Ok(mut runtime) = state.system_update_runtime.runtime.lock()
        && let Some(job) = runtime.jobs.iter_mut().find(|job| job["id"] == job_id)
        && let Some(steps) = job.get_mut("steps").and_then(Value::as_array_mut)
    {
        steps.push(json!({
            "phase": phase,
            "message": message,
            "at": now(),
        }));
    }
}

fn finish_job(
    state: &AppState,
    job_id: &str,
    succeeded: bool,
    result: Option<Value>,
    failure: Option<Value>,
) {
    if let Ok(mut runtime) = state.system_update_runtime.runtime.lock()
        && let Some(job) = runtime.jobs.iter_mut().find(|job| job["id"] == job_id)
    {
        job["state"] = json!(if succeeded { "succeeded" } else { "failed" });
        job["finished"] = json!(now());
        if let Some(result) = result {
            job["result"] = result;
        }
        if let Some(failure) = failure {
            job["failure"] = failure;
        }
    }
}

fn set_job_restart_error(state: &AppState, job_id: &str, error: &str) {
    if let Ok(mut runtime) = state.system_update_runtime.runtime.lock()
        && let Some(job) = runtime.jobs.iter_mut().find(|job| job["id"] == job_id)
    {
        job["restartError"] = json!(error);
    }
}

fn restore_restart_if_requested(state: &AppState, job_id: &str, restart: bool) {
    if !restart {
        return;
    }
    let state = state.clone();
    let job_id = job_id.to_owned();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        state.lifecycle.request_restart();
        set_job_restart_error(&state, &job_id, "");
    });
}

fn control_characters(value: &str) -> bool {
    value
        .chars()
        .any(|character| character < '\u{20}' || character == '\u{7f}')
}

fn valid_remote_url(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty()
        || value.len() > 512
        || value.starts_with('-')
        || control_characters(value)
        || value.contains("::")
    {
        return false;
    }
    if value.starts_with('/') || Path::new(value).is_absolute() {
        return true;
    }
    if value.starts_with("git@") && value.contains(':') && !value.contains(char::is_whitespace) {
        return true;
    }
    reqwest::Url::parse(value)
        .is_ok_and(|url| matches!(url.scheme(), "http" | "https" | "ssh" | "git" | "file"))
}

fn valid_branch_name(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty()
        || value.len() > 180
        || value.starts_with('.')
        || value.starts_with('-')
        || value.contains("..")
        || value.contains("//")
        || value.ends_with('/')
        || value.ends_with('.')
        || value.ends_with(".lock")
        || value.chars().any(char::is_whitespace)
    {
        return false;
    }
    value.split('/').all(|part| {
        !part.is_empty()
            && !part.starts_with('.')
            && !part.ends_with(".lock")
            && part
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "._/@-".contains(character))
    })
}

fn valid_proxy(value: &str) -> bool {
    value.is_empty()
        || reqwest::Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h")
                && url.host_str().is_some()
        })
}

fn normalize_channel(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "beta" | "edge" => "beta".into(),
        _ => "stable".into(),
    }
}

fn redact_proxy(value: &str) -> String {
    let Ok(url) = reqwest::Url::parse(value) else {
        return value.to_owned();
    };
    if url.username().is_empty() && url.password().is_none() {
        return value.to_owned();
    }
    let mut redacted = url;
    let _ = redacted.set_username("***");
    let _ = redacted.set_password(Some("***"));
    redacted.to_string()
}

fn source_config(state: &AppState) -> SourceConfig {
    let config = state
        .config_document
        .read()
        .ok()
        .and_then(|document| document.get("update").cloned())
        .and_then(|value| serde_json::to_value(value).ok())
        .unwrap_or_else(|| json!({}));
    SourceConfig {
        repo: config
            .get("repo")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned(),
        branch: config
            .get("branch")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned(),
        channel: normalize_channel(
            config
                .get("channel")
                .and_then(Value::as_str)
                .unwrap_or("stable"),
        ),
        proxy: config
            .get("proxy")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned(),
    }
}

async fn git_command(
    directory: &Path,
    arguments: &[&str],
    proxy: &str,
) -> Result<(bool, String, String), ApiError> {
    let mut command = Command::new("git");
    command.current_dir(directory);
    if !proxy.trim().is_empty() {
        for key in ["http.proxy", "https.proxy"] {
            command.arg("-c").arg(format!("{key}={proxy}"));
        }
    }
    let output = command
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|error| ApiError::Internal(format!("failed to execute git: {error}")))?;
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    ))
}

async fn git_checked(
    directory: &Path,
    arguments: &[&str],
    proxy: &str,
) -> Result<String, ApiError> {
    let (success, stdout, stderr) = git_command(directory, arguments, proxy).await?;
    if success {
        Ok(stdout.trim().to_owned())
    } else {
        Err(ApiError::BadGateway(format!(
            "git {} failed: {stderr}",
            arguments.join(" ")
        )))
    }
}

async fn repository_root() -> Result<PathBuf, ApiError> {
    let directory =
        std::env::current_dir().map_err(|error| ApiError::Internal(error.to_string()))?;
    let output = git_checked(&directory, &["rev-parse", "--show-toplevel"], "").await?;
    if output.is_empty() {
        return Err(ApiError::BadRequest(
            "the running service is not inside a Git worktree".into(),
        ));
    }
    Ok(PathBuf::from(output))
}

fn update_path_protected(path: &str) -> bool {
    let path = path.trim_start_matches("./").replace('\\', "/");
    PROTECTED_FILES.contains(&path.as_str())
        || PROTECTED_DIRS.iter().any(|prefix| path.starts_with(prefix))
}

async fn local_changes(root: &Path) -> Result<Vec<LocalChange>, ApiError> {
    let (success, stdout, stderr) = git_command(
        root,
        &["status", "--porcelain=v1", "--untracked-files=all"],
        "",
    )
    .await?;
    if !success {
        return Err(ApiError::Internal(format!(
            "failed to inspect working tree: {stderr}"
        )));
    }
    let mut changes = Vec::new();
    for line in stdout.lines() {
        if line.len() < 4 {
            continue;
        }
        let code = line[..2].to_owned();
        let raw_path = line[3..].trim();
        let path = raw_path
            .split(" -> ")
            .last()
            .unwrap_or(raw_path)
            .trim_matches('"')
            .replace('\\', "/");
        if path.is_empty() {
            continue;
        }
        let status = match code.trim() {
            "??" => "untracked",
            "D" => "deleted",
            "M" | "MM" => "modified",
            "A" => "added",
            "R" => "renamed",
            _ => "changed",
        };
        changes.push(LocalChange {
            protected: update_path_protected(&path),
            path,
            status: status.into(),
        });
    }
    Ok(changes)
}

fn read_json_file(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_json_atomic(path: &Path, value: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
    }
    let temporary = path.with_extension(format!("tmp-{}", Uuid::new_v4().simple()));
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| format!("failed to serialize update state: {error}"))?;
    std::fs::write(&temporary, bytes)
        .map_err(|error| format!("failed to write {}: {error}", temporary.display()))?;
    std::fs::rename(&temporary, path)
        .map_err(|error| format!("failed to publish {}: {error}", path.display()))
}

fn state_path(root: &Path) -> PathBuf {
    root.join(UPDATE_STATE_FILE)
}

fn build_pending_path(root: &Path) -> PathBuf {
    root.join(BUILD_PENDING_FILE)
}

fn rollback_pending_path(root: &Path) -> PathBuf {
    root.join(ROLLBACK_PENDING_FILE)
}

fn source_view(root: &Path, source: &SourceConfig) -> Value {
    json!({
        "repo": source.repo,
        "channel": source.channel,
        "branch": source.branch,
        "proxy": redact_proxy(&source.proxy),
        "configured": !source.repo.is_empty(),
        "channelConfigured": !source.channel.is_empty(),
        "branchConfigured": !source.branch.is_empty(),
        "proxyConfigured": !source.proxy.is_empty(),
        "defaultRepo": DEFAULT_UPDATE_REPO,
        "defaultChannel": "stable",
        "root": root.to_string_lossy(),
    })
}

fn parse_default_branch(output: &str) -> String {
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("ref:")
            && let Some(branch) = rest.split_whitespace().next()
            && let Some(branch) = branch.strip_prefix("refs/heads/")
        {
            return branch.to_owned();
        }
    }
    String::new()
}

fn parse_semver(tag: &str) -> Option<(u64, u64, u64, u64, bool, String)> {
    let raw = tag.trim();
    let (has_v, value) = match raw.strip_prefix('v') {
        Some(value) => (true, value),
        None => (false, raw),
    };
    let parts = value.split('.').collect::<Vec<_>>();
    if !(3..=4).contains(&parts.len())
        || parts.iter().any(|part| {
            part.is_empty()
                || (part.len() > 1 && part.starts_with('0'))
                || !part.chars().all(|character| character.is_ascii_digit())
        })
    {
        return None;
    }
    let parse = |index: usize| -> Option<u64> {
        parts
            .get(index)
            .and_then(|value| value.parse::<u64>().ok())
            .or(Some(0))
    };
    Some((
        parse(0)?,
        parse(1)?,
        parse(2)?,
        parse(3)?,
        has_v,
        raw.to_owned(),
    ))
}

fn newest_stable_tag(output: &str) -> Option<String> {
    output
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .filter_map(|reference| reference.strip_prefix("refs/tags/"))
        .filter_map(|reference| reference.strip_suffix("^{}").or(Some(reference)))
        .filter_map(parse_semver)
        .max()
        .map(|(_, _, _, _, _, raw)| raw)
}

async fn effective_repo(root: &Path, source: &SourceConfig) -> Result<String, ApiError> {
    if !source.repo.is_empty() {
        return Ok(source.repo.clone());
    }
    let origin = git_checked(root, &["remote", "get-url", "origin"], "").await?;
    if origin.is_empty() {
        Ok(DEFAULT_UPDATE_REPO.into())
    } else {
        Ok(origin)
    }
}

async fn remote_default_branch(root: &Path, repo: &str, proxy: &str) -> Result<String, ApiError> {
    let output = git_checked(
        root,
        &["ls-remote", "--symref", repo, "HEAD", "refs/heads/*"],
        proxy,
    )
    .await?;
    let branch = parse_default_branch(&output);
    if branch.is_empty() {
        Err(ApiError::BadGateway(
            "update source did not advertise a default branch".into(),
        ))
    } else {
        Ok(branch)
    }
}

async fn resolve_remote(root: &Path, source: &SourceConfig) -> Result<RemoteState, ApiError> {
    let repo = effective_repo(root, source).await?;
    if !valid_remote_url(&repo) {
        return Err(ApiError::BadRequest("invalid update repository URL".into()));
    }
    if !valid_proxy(&source.proxy) {
        return Err(ApiError::BadRequest("invalid update proxy URL".into()));
    }
    let target_branch = if source.branch.is_empty() {
        remote_default_branch(root, &repo, &source.proxy).await?
    } else {
        source.branch.clone()
    };
    if !valid_branch_name(&target_branch) {
        return Err(ApiError::BadRequest("invalid update branch name".into()));
    }
    let mut target_tag = String::new();
    let target_ref = "refs/update-source/target";
    if source.channel == "stable" {
        let tags = git_checked(
            root,
            &["ls-remote", "--tags", "--refs", &repo],
            &source.proxy,
        )
        .await?;
        target_tag = newest_stable_tag(&tags)
            .ok_or_else(|| ApiError::Conflict("no stable release tags were found".into()))?;
        git_checked(
            root,
            &[
                "fetch",
                "--force",
                "--no-tags",
                &repo,
                &format!("refs/tags/{target_tag}:{target_ref}"),
            ],
            &source.proxy,
        )
        .await?;
    } else {
        git_checked(
            root,
            &[
                "fetch",
                "--force",
                "--no-tags",
                &repo,
                &format!("refs/heads/{target_branch}:{target_ref}"),
            ],
            &source.proxy,
        )
        .await?;
    }
    let remote_commit = git_checked(
        root,
        &["rev-parse", &format!("{target_ref}^{{commit}}")],
        "",
    )
    .await?;
    let remote_subject =
        git_checked(root, &["show", "-s", "--format=%s", &remote_commit], "").await?;
    let counts = git_checked(
        root,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("HEAD...{remote_commit}"),
        ],
        "",
    )
    .await?;
    let mut split = counts.split_whitespace();
    let ahead = split
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let behind = split
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let incoming_raw = git_checked(
        root,
        &[
            "log",
            "--format=%h%x09%s",
            "-n",
            "50",
            &format!("HEAD..{remote_commit}"),
        ],
        "",
    )
    .await
    .unwrap_or_default();
    let incoming = incoming_raw
        .lines()
        .filter_map(|line| {
            let (commit, subject) = line.split_once('\t').unwrap_or((line, ""));
            (!commit.is_empty()).then(|| json!({"commit": commit, "subject": subject}))
        })
        .collect::<Vec<_>>();
    let incoming_total = git_checked(
        root,
        &["rev-list", "--count", &format!("HEAD..{remote_commit}")],
        "",
    )
    .await
    .ok()
    .and_then(|value| value.parse().ok())
    .unwrap_or(behind);
    let current_branch = git_checked(root, &["rev-parse", "--abbrev-ref", "HEAD"], "")
        .await
        .unwrap_or_default();
    let branch_switch = source.channel == "beta"
        && !source.branch.is_empty()
        && current_branch != "HEAD"
        && current_branch != target_branch;
    let channel_downgrade = source.channel == "stable" && ahead > 0 && behind == 0;
    Ok(RemoteState {
        target_branch,
        target_tag,
        remote_commit,
        remote_subject,
        behind,
        ahead,
        diverged: ahead > 0 && behind > 0,
        channel_downgrade,
        branch_switch,
        incoming,
        incoming_total,
    })
}

async fn build_snapshot(
    state: &AppState,
    root: &Path,
    remote: Option<RemoteState>,
) -> Result<UpdateSnapshot, ApiError> {
    let source = source_config(state);
    let repo = effective_repo(root, &source).await?;
    let branch = git_checked(root, &["rev-parse", "--abbrev-ref", "HEAD"], "")
        .await
        .unwrap_or_default();
    let full_commit = git_checked(root, &["rev-parse", "HEAD"], "").await?;
    let commit = git_checked(root, &["rev-parse", "--short", "HEAD"], "").await?;
    let subject = git_checked(root, &["show", "-s", "--format=%s", "HEAD"], "").await?;
    let committed_at = git_checked(root, &["show", "-s", "--format=%cI", "HEAD"], "").await?;
    let changes = local_changes(root).await?;
    let blocking = changes
        .iter()
        .filter(|change| !change.protected)
        .cloned()
        .collect::<Vec<_>>();
    let target = update_binary_target().map_err(ApiError::Internal)?;
    let has_binary = target.is_file();
    let can_build = root.join("rust").join("Cargo.toml").is_file();
    let build_pending = build_pending_path(root).is_file();
    let rollback_pending = rollback_pending_path(root).is_file();
    let stored_state = read_json_file(&state_path(root));
    let previous_metadata = read_previous_metadata(&target);
    let rollback_to = stored_state
        .as_ref()
        .and_then(|value| {
            value
                .get("previousCommit")
                .or_else(|| value.get("previous_commit"))
        })
        .and_then(Value::as_str)
        .or_else(|| {
            previous_metadata
                .as_ref()
                .and_then(|value| value.get("previousCommit"))
                .and_then(Value::as_str)
        })
        .unwrap_or_default()
        .to_owned();
    let has_rollback = previous_binary_path(&target).is_file() || !rollback_to.is_empty();
    let remote_fields = remote.as_ref();
    let update_available = remote_fields.is_some_and(|remote| {
        remote.behind > 0 || remote.channel_downgrade || remote.branch_switch || remote.diverged
    });
    let local_changes = changes
        .iter()
        .map(|change| {
            json!({
                "path": change.path,
                "status": change.status,
                "protected": change.protected,
            })
        })
        .collect::<Vec<_>>();
    let blocking_changes = blocking
        .iter()
        .map(|change| {
            json!({
                "path": change.path,
                "status": change.status,
                "protected": false,
            })
        })
        .collect::<Vec<_>>();
    let value = json!({
        "root": root.to_string_lossy(),
        "installed": true,
        "branch": branch,
        "repo": repo,
        "repoConfigured": !source.repo.is_empty(),
        "channel": source.channel,
        "channelConfigured": true,
        "targetTag": remote_fields.map(|remote| remote.target_tag.clone()).unwrap_or_default(),
        "channelDowngrade": remote_fields.is_some_and(|remote| remote.channel_downgrade),
        "targetBranch": remote_fields.map(|remote| remote.target_branch.clone()).unwrap_or_default(),
        "branchConfigured": !source.branch.is_empty(),
        "branchSwitch": remote_fields.is_some_and(|remote| remote.branch_switch),
        "proxy": redact_proxy(&source.proxy),
        "proxyConfigured": !source.proxy.is_empty(),
        "commit": commit,
        "fullCommit": full_commit,
        "subject": subject,
        "committedAt": committed_at,
        "behind": remote_fields.map(|remote| remote.behind).unwrap_or(0),
        "ahead": remote_fields.map(|remote| remote.ahead).unwrap_or(0),
        "diverged": remote_fields.is_some_and(|remote| remote.diverged),
        "updateAvailable": update_available,
        "remoteCommit": remote_fields.map(|remote| remote.remote_commit.clone()).unwrap_or_default(),
        "remoteSubject": remote_fields.map(|remote| remote.remote_subject.clone()).unwrap_or_default(),
        "incoming": remote_fields.map(|remote| remote.incoming.clone()).unwrap_or_default(),
        "incomingTotal": remote_fields.map(|remote| remote.incoming_total).unwrap_or(0),
        "localChanges": local_changes,
        "blockingChanges": blocking_changes,
        "goToolchain": can_build,
        "canBuild": can_build,
        "hasBinary": has_binary,
        "hasRollback": has_rollback,
        "rollbackTo": rollback_to,
        "rollbackVersion": stored_state.as_ref().and_then(|value| value.get("versionBefore")).cloned().unwrap_or(Value::Null),
        "buildPending": build_pending,
        "rollbackPending": rollback_pending,
        "checkError": Value::Null,
    });
    Ok(UpdateSnapshot {
        value,
        changes,
        blocking,
        source,
    })
}

async fn update_status_payload(state: &AppState) -> Result<Value, ApiError> {
    let root = repository_root().await?;
    let snapshot = build_snapshot(state, &root, None).await?;
    let target = update_binary_target().map_err(ApiError::Internal)?;
    let current = binary_fingerprint(&target);
    let mut runtime = state
        .system_update_runtime
        .runtime
        .lock()
        .map_err(|_| ApiError::Internal("update state lock poisoned".into()))?;
    if runtime.binary_baseline.is_none() {
        runtime.binary_baseline = current;
    }
    let needs_restart = current.is_some() && runtime.binary_baseline != current;
    let container_mode = Path::new("/.dockerenv").exists();
    let can_restart = !container_mode;
    let job = runtime.jobs.front().cloned();
    let boot_id = runtime.boot_id.clone();
    drop(runtime);
    let build_rev = build_revision(&root);
    let binary_built_at = target
        .metadata()
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .map(|time| {
            chrono::DateTime::<Utc>::from(time).to_rfc3339_opts(SecondsFormat::Millis, true)
        });
    Ok(json!({
        "status": snapshot.value,
        "job": job,
        "containerMode": container_mode,
        "canRestart": can_restart,
        "autoRestart": can_restart,
        "bootID": boot_id,
        "buildRevision": build_rev,
        "activationTracking": true,
        "needsRestart": needs_restart && !container_mode,
        "binaryBuiltAt": binary_built_at,
        "source": source_view(&root, &snapshot.source),
    }))
}

pub async fn status(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "update:read")?;
    Ok(Json(update_status_payload(&state).await?))
}

pub async fn branches(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "update:read")?;
    let root = repository_root().await?;
    let configured = source_config(&state);
    let repo = query
        .get("repo")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .or_else(|| (!configured.repo.is_empty()).then(|| configured.repo.clone()))
        .unwrap_or(effective_repo(&root, &configured).await?);
    let proxy = query
        .get("proxy")
        .map(|value| value.trim().to_owned())
        .unwrap_or(configured.proxy.clone());
    if !valid_remote_url(&repo) {
        return Err(ApiError::BadRequest("invalid update repository URL".into()));
    }
    if !valid_proxy(&proxy) {
        return Err(ApiError::BadRequest("invalid update proxy URL".into()));
    }
    let output = git_checked(
        &root,
        &["ls-remote", "--symref", &repo, "HEAD", "refs/heads/*"],
        &proxy,
    )
    .await?;
    let default_branch = parse_default_branch(&output);
    let mut branches = output
        .lines()
        .filter_map(|line| {
            if line.starts_with("ref:") {
                return None;
            }
            line.split_whitespace()
                .nth(1)
                .and_then(|reference| reference.strip_prefix("refs/heads/"))
                .filter(|name| valid_branch_name(name))
                .map(str::to_owned)
        })
        .collect::<Vec<_>>();
    branches.sort();
    branches.dedup();
    branches.sort_by(|left, right| {
        if left == &default_branch {
            std::cmp::Ordering::Less
        } else if right == &default_branch {
            std::cmp::Ordering::Greater
        } else {
            left.cmp(right)
        }
    });
    Ok(Json(json!({
        "repo": repo,
        "defaultBranch": default_branch,
        "branches": branches,
    })))
}

pub async fn check(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "update:read")?;
    let root = repository_root().await?;
    let source = source_config(&state);
    match resolve_remote(&root, &source).await {
        Ok(remote) => {
            let snapshot = build_snapshot(&state, &root, Some(remote)).await?;
            Ok(Json(json!({"status": snapshot.value})))
        }
        Err(error) => {
            let snapshot = build_snapshot(&state, &root, None).await?;
            let mut value = snapshot.value;
            value["checkError"] = json!(error.to_string());
            Ok(Json(json!({"status": value})))
        }
    }
}

fn job_response(state: &AppState, id: &str) -> Value {
    let boot_id = state
        .system_update_runtime
        .runtime
        .lock()
        .ok()
        .map(|runtime| runtime.boot_id.clone())
        .unwrap_or_default();
    json!({
        "job_id": id,
        "jobId": id,
        "state": "running",
        "bootID": boot_id,
        "job": find_job(state, id),
    })
}

pub async fn job(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "update:read")?;
    Ok(Json(json!({"job": latest_job(&state)})))
}

fn copy_file_secure(source: &Path, destination: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(source)
        .map_err(|error| format!("failed to inspect {}: {error}", source.display()))?;
    if !metadata.file_type().is_file() {
        return Err(format!("not a regular file: {}", source.display()));
    }
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
    }
    std::fs::copy(source, destination)
        .map_err(|error| format!("failed to copy {}: {error}", source.display()))?;
    Ok(())
}

fn stash_protected(
    root: &Path,
    changes: &[LocalChange],
    operation: &str,
) -> Result<(String, Vec<String>, Vec<String>), String> {
    let backup_root = root
        .join(".upgrade-backup")
        .join(format!("{operation}-{}", Uuid::new_v4().simple()));
    let mut kept = Vec::new();
    let mut deleted = Vec::new();
    for change in changes.iter().filter(|change| change.protected) {
        let source = root.join(&change.path);
        if change.status == "deleted" || !source.exists() {
            deleted.push(change.path.clone());
            continue;
        }
        let destination = backup_root.join(&change.path);
        copy_file_secure(&source, &destination)?;
        kept.push(change.path.clone());
    }
    if kept.is_empty() && deleted.is_empty() {
        return Ok((String::new(), kept, deleted));
    }
    for path in &kept {
        let target = root.join(path);
        std::fs::remove_file(&target)
            .map_err(|error| format!("failed to move aside {}: {error}", target.display()))?;
    }
    Ok((backup_root.to_string_lossy().into_owned(), kept, deleted))
}

fn restore_stashed(
    root: &Path,
    backup_dir: &str,
    kept: &[String],
    deleted: &[String],
) -> Result<(), String> {
    for path in kept {
        let destination = root.join(path);
        let source = Path::new(backup_dir).join(path);
        copy_file_secure(&source, &destination)?;
    }
    for path in deleted {
        let target = root.join(path);
        if target.is_file() {
            std::fs::remove_file(&target).map_err(|error| {
                format!("failed to reapply deletion {}: {error}", target.display())
            })?;
        }
    }
    Ok(())
}

fn failure(reason: &str, message: &str, items: &[String]) -> Value {
    json!({
        "reason": reason,
        "message": message,
        "items": items,
    })
}

async fn apply_worker(state: AppState, job_id: String, allow_downgrade: bool, restart: bool) {
    let _guard = state.system_update_runtime.lock.lock().await;
    push_step(&state, &job_id, "preflight", "inspecting install tree");
    let outcome = apply_inner(&state, &job_id, allow_downgrade).await;
    match outcome {
        Ok(result) => {
            finish_job(&state, &job_id, true, Some(result), None);
            restore_restart_if_requested(&state, &job_id, restart);
        }
        Err((reason, message, items)) => {
            finish_job(
                &state,
                &job_id,
                false,
                None,
                Some(failure(&reason, &message, &items)),
            );
        }
    }
}

async fn apply_inner(
    state: &AppState,
    job_id: &str,
    allow_downgrade: bool,
) -> Result<Value, (String, String, Vec<String>)> {
    let root = repository_root()
        .await
        .map_err(|error| ("not_a_repo".into(), error.to_string(), Vec::new()))?;
    let source = source_config(state);
    push_step(state, job_id, "fetch", "resolving update source");
    let remote = resolve_remote(&root, &source)
        .await
        .map_err(|error| ("check_failed".into(), error.to_string(), Vec::new()))?;
    let snapshot = build_snapshot(state, &root, Some(remote.clone()))
        .await
        .map_err(|error| ("preflight_failed".into(), error.to_string(), Vec::new()))?;
    if !snapshot.blocking.is_empty() {
        let items = snapshot
            .blocking
            .iter()
            .map(|change| format!("{} ({})", change.path, change.status))
            .collect::<Vec<_>>();
        return Err((
            "local_source_edits".into(),
            format!(
                "{} product source files have local edits; commit or restore them before updating",
                items.len()
            ),
            items,
        ));
    }
    if remote.channel_downgrade && !allow_downgrade {
        return Err((
            "downgrade_confirm_required".into(),
            format!(
                "current tree is {} commits ahead of stable release {}",
                remote.ahead, remote.target_tag
            ),
            Vec::new(),
        ));
    }
    if remote.diverged && !remote.channel_downgrade {
        return Err((
            "diverged".into(),
            format!(
                "local branch has {} unique commits and is behind by {}; resolve manually",
                remote.ahead, remote.behind
            ),
            Vec::new(),
        ));
    }
    let mut previous_commit = snapshot.value["fullCommit"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let target_commit = remote.remote_commit.clone();
    let target_ref = "refs/update-source/target";
    let build_pending = build_pending_path(&root);
    let pending_marker = read_json_file(&build_pending);
    let resume_pending = snapshot.value["buildPending"].as_bool().unwrap_or(false)
        && pending_marker
            .as_ref()
            .and_then(|value| value.get("commit"))
            .and_then(Value::as_str)
            == Some(target_commit.as_str())
        && previous_commit == target_commit;
    if !resume_pending && previous_commit == target_commit && !remote.branch_switch {
        push_step(state, job_id, "noop", "installation is already current");
        return Ok(json!({
            "fromCommit": previous_commit,
            "toCommit": target_commit,
            "binaryBuilt": false,
            "needsRestart": false,
        }));
    }
    let target_binary = update_binary_target()
        .map_err(|error| ("binary_resolve_failed".into(), error, Vec::new()))?;
    let (backup_dir, kept, _deleted, _previous_binary_sha) = if resume_pending {
        let marker = pending_marker.unwrap_or_else(|| json!({}));
        previous_commit = marker
            .get("previousCommit")
            .and_then(Value::as_str)
            .unwrap_or(&previous_commit)
            .to_owned();
        (
            marker
                .get("backupDir")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            marker
                .get("keptContent")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            marker
                .get("deletedContent")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            marker
                .get("previousBinarySHA256")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| target_binary.is_file().then(|| sha256_file(&target_binary))),
        )
    } else {
        push_step(state, job_id, "protect", "preserving operator-owned files");
        let (backup_dir, kept, deleted) = stash_protected(&root, &snapshot.changes, "update")
            .map_err(|message| ("backup_failed".into(), message, Vec::new()))?;
        let previous_binary_sha = target_binary.is_file().then(|| sha256_file(&target_binary));
        let pending = json!({
            "commit": target_commit,
            "previousCommit": previous_commit,
            "backupDir": backup_dir,
            "keptContent": kept,
            "deletedContent": deleted,
            "previousBinarySHA256": previous_binary_sha,
            "previousBinaryAbsent": !target_binary.is_file(),
            "createdAt": now(),
        });
        write_json_atomic(&build_pending, &pending)
            .map_err(|error| ("state_unwritable".into(), error, Vec::new()))?;
        push_step(state, job_id, "checkout", "moving source tree to selected release");
        let move_result = if remote.channel_downgrade || remote.branch_switch {
            let branch = if remote.branch_switch {
                remote.target_branch.clone()
            } else {
                snapshot.value["branch"]
                    .as_str()
                    .filter(|branch| !branch.is_empty() && *branch != "HEAD")
                    .unwrap_or("main")
                    .to_owned()
            };
            git_command(
                &root,
                &["checkout", "-B", &branch, target_ref],
                &source.proxy,
            )
            .await
        } else if snapshot.value["branch"].as_str() == Some("HEAD") {
            git_command(&root, &["checkout", "--detach", target_ref], &source.proxy).await
        } else {
            git_command(
                &root,
                &["merge", "--ff-only", "--no-verify", target_ref],
                &source.proxy,
            )
            .await
        };
        if let Err(error) = move_result {
            let _ = restore_stashed(&root, &backup_dir, &kept, &deleted);
            let _ = std::fs::remove_file(&build_pending);
            return Err(("merge_failed".into(), error.to_string(), Vec::new()));
        }
        restore_stashed(&root, &backup_dir, &kept, &deleted)
            .map_err(|message| ("restore_failed".into(), message, Vec::new()))?;
        let state_value = json!({
            "previousCommit": previous_commit,
            "updatedCommit": target_commit,
            "backupDir": backup_dir,
            "keptContent": kept,
            "deletedContent": deleted,
            "previousBinarySHA256": previous_binary_sha,
            "previousBinaryAbsent": !target_binary.is_file(),
            "updatedAt": now(),
            "targetTag": remote.target_tag,
        });
        write_json_atomic(&state_path(&root), &state_value)
            .map_err(|error| ("state_unwritable".into(), error, Vec::new()))?;
        (backup_dir, kept, deleted, previous_binary_sha)
    };
    push_step(state, job_id, "build", "building Rust release binary");
    let (candidate, build_summary) = build_release_binary(&root)
        .await
        .map_err(|error| ("build_failed".into(), error, Vec::new()))?;
    push_step(state, job_id, "install", "installing release binary");
    let receipt = install_binary(&candidate, &target_binary)
        .map_err(|error| ("install_failed".into(), error, Vec::new()))?;
    let metadata = install_metadata(&previous_commit, &target_commit, &candidate);
    write_previous_metadata(&target_binary, &metadata)
        .map_err(|error| ("state_unwritable".into(), error, Vec::new()))?;
    let _ = std::fs::remove_file(&build_pending);
    Ok(json!({
        "fromCommit": previous_commit,
        "toCommit": target_commit,
        "targetTag": remote.target_tag,
        "commits": remote.behind,
        "keptContent": kept,
        "binaryPath": target_binary.to_string_lossy(),
        "binaryBuilt": true,
        "binarySHA256": sha256_file(&target_binary),
        "prevBinary": receipt.previous.as_ref().map(|path| path.to_string_lossy()),
        "backupDir": backup_dir,
        "needsRestart": true,
        "buildOutput": build_summary,
    }))
}

pub async fn apply(
    State(state): State<AppState>,
    authenticated: Authenticated,
    payload: Option<Json<Value>>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require_permission(&authenticated, "update:apply")?;
    let payload = payload.map(|value| value.0).unwrap_or_else(|| json!({}));
    let restart = payload
        .get("restart")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let allow_downgrade = payload
        .get("allowDowngrade")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let job_id = create_job(&state, "apply", restart)?;
    let worker_state = state.clone();
    let worker_job = job_id.clone();
    tokio::spawn(async move {
        apply_worker(worker_state, worker_job, allow_downgrade, restart).await;
    });
    Ok((StatusCode::ACCEPTED, Json(job_response(&state, &job_id))))
}

async fn rollback_worker(state: AppState, job_id: String, restart: bool) {
    let _guard = state.system_update_runtime.lock.lock().await;
    push_step(&state, &job_id, "preflight", "inspecting rollback state");
    match rollback_inner(&state, &job_id).await {
        Ok(result) => {
            finish_job(&state, &job_id, true, Some(result), None);
            restore_restart_if_requested(&state, &job_id, restart);
        }
        Err((reason, message, items)) => {
            finish_job(
                &state,
                &job_id,
                false,
                None,
                Some(failure(&reason, &message, &items)),
            );
        }
    }
}

async fn rollback_inner(
    state: &AppState,
    job_id: &str,
) -> Result<Value, (String, String, Vec<String>)> {
    let root = repository_root()
        .await
        .map_err(|error| ("not_a_repo".into(), error.to_string(), Vec::new()))?;
    let changes = local_changes(&root)
        .await
        .map_err(|error| ("preflight_failed".into(), error.to_string(), Vec::new()))?;
    let blocking = changes
        .iter()
        .filter(|change| !change.protected)
        .collect::<Vec<_>>();
    if !blocking.is_empty() {
        return Err((
            "local_source_edits".into(),
            "rollback requires clean product source files".into(),
            blocking.iter().map(|change| change.path.clone()).collect(),
        ));
    }
    let stored = read_json_file(&state_path(&root));
    let previous_commit = stored
        .as_ref()
        .and_then(|value| value.get("previousCommit"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    if stored.is_none()
        && !previous_binary_path(&update_binary_target().unwrap_or_default()).is_file()
    {
        return Err((
            "no_rollback".into(),
            "no recorded update is available to roll back".into(),
            Vec::new(),
        ));
    }
    push_step(state, job_id, "protect", "preserving operator-owned files");
    let (rollback_backup, kept, deleted) = stash_protected(&root, &changes, "rollback")
        .map_err(|message| ("backup_failed".into(), message, Vec::new()))?;
    let rollback_marker = rollback_pending_path(&root);
    write_json_atomic(
        &rollback_marker,
        &json!({
            "previousCommit": previous_commit,
            "backupDir": rollback_backup,
            "keptContent": kept,
            "deletedContent": deleted,
            "createdAt": now(),
        }),
    )
    .map_err(|error| ("state_unwritable".into(), error, Vec::new()))?;
    let target = update_binary_target()
        .map_err(|error| ("binary_resolve_failed".into(), error, Vec::new()))?;
    restore_previous_binary(&target)
        .map_err(|error| ("restore_failed".into(), error, Vec::new()))?;
    if let Some(previous_commit) = previous_commit.as_deref() {
        git_checked(&root, &["reset", "--hard", previous_commit], "")
            .await
            .map_err(|error| {
                (
                    "source_rollback_failed".into(),
                    error.to_string(),
                    Vec::new(),
                )
            })?;
    } else {
        git_checked(&root, &["revert", "--no-edit", "HEAD"], "")
            .await
            .map_err(|error| {
                (
                    "source_rollback_failed".into(),
                    error.to_string(),
                    Vec::new(),
                )
            })?;
    }
    restore_stashed(&root, &rollback_backup, &kept, &deleted)
        .map_err(|message| ("restore_failed".into(), message, Vec::new()))?;
    let _ = std::fs::remove_file(state_path(&root));
    let _ = std::fs::remove_file(build_pending_path(&root));
    let _ = std::fs::remove_file(&rollback_marker);
    Ok(json!({
        "toCommit": previous_commit,
        "binaryBuilt": true,
        "needsRestart": true,
        "keptContent": kept,
        "backupDir": rollback_backup,
    }))
}

pub async fn rollback(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "update:apply")?;
    let job_id = create_job(&state, "rollback", false)?;
    let worker_state = state.clone();
    let worker_job = job_id.clone();
    tokio::spawn(async move {
        rollback_worker(worker_state, worker_job, false).await;
    });
    Ok(Json(job_response(&state, &job_id)))
}

pub async fn rollback_job(
    State(state): State<AppState>,
    authenticated: Authenticated,
    payload: Option<Json<Value>>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require_permission(&authenticated, "update:apply")?;
    let payload = payload.map(|value| value.0).unwrap_or_else(|| json!({}));
    let restart = payload
        .get("restart")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let job_id = create_job(&state, "rollback", restart)?;
    let worker_state = state.clone();
    let worker_job = job_id.clone();
    tokio::spawn(async move {
        rollback_worker(worker_state, worker_job, restart).await;
    });
    Ok((StatusCode::ACCEPTED, Json(job_response(&state, &job_id))))
}

pub async fn restart(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require_permission(&authenticated, "update:apply")?;
    state.lifecycle.request_restart();
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "accepted": true,
            "restartRequired": true,
            "restartSupported": true,
            "message": "Rust service is restarting.",
        })),
    ))
}

pub async fn adopt(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "update:apply")?;
    let root = repository_root().await?;
    let revision = git_checked(&root, &["rev-parse", "HEAD"], "").await?;
    let mut document = state
        .config_document
        .write()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    let mapping = document
        .as_mapping_mut()
        .ok_or_else(|| ApiError::Internal("configuration root must be a mapping".into()))?;
    let update = mapping
        .entry(serde_yaml::Value::String("update".into()))
        .or_insert_with(|| serde_yaml::Value::Mapping(Default::default()));
    let update_mapping = update
        .as_mapping_mut()
        .ok_or_else(|| ApiError::Internal("update configuration must be a mapping".into()))?;
    update_mapping.insert(
        serde_yaml::Value::String("adopted_revision".into()),
        serde_yaml::Value::String(revision.clone()),
    );
    crate::server::config::persist_config_document(&state, &document)?;
    Ok(Json(json!({
        "status": "adopted",
        "revision": revision,
    })))
}

pub async fn save_source(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "update:apply")?;
    let root = repository_root().await?;
    let current = source_config(&state);
    let repo = payload
        .get("repo")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let branch = payload
        .get("branch")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let channel = payload
        .get("channel")
        .and_then(Value::as_str)
        .map(normalize_channel)
        .unwrap_or(current.channel);
    let proxy = payload
        .get("proxy")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or(&current.proxy)
        .to_owned();
    if !repo.is_empty() && !valid_remote_url(&repo) {
        return Err(ApiError::BadRequest("invalid update repository URL".into()));
    }
    if !branch.is_empty() && !valid_branch_name(&branch) {
        return Err(ApiError::BadRequest("invalid update branch name".into()));
    }
    if !matches!(channel.as_str(), "stable" | "beta") {
        return Err(ApiError::BadRequest(
            "channel must be stable or beta".into(),
        ));
    }
    if !valid_proxy(&proxy) {
        return Err(ApiError::BadRequest("invalid update proxy URL".into()));
    }
    let mut document = state
        .config_document
        .write()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    let mapping = document
        .as_mapping_mut()
        .ok_or_else(|| ApiError::Internal("configuration root must be a mapping".into()))?;
    let update = mapping
        .entry(serde_yaml::Value::String("update".into()))
        .or_insert_with(|| serde_yaml::Value::Mapping(Default::default()));
    let update_mapping = update
        .as_mapping_mut()
        .ok_or_else(|| ApiError::Internal("update configuration must be a mapping".into()))?;
    for (key, value) in [
        ("repo", repo),
        ("branch", branch),
        ("channel", channel),
        ("proxy", proxy),
    ] {
        update_mapping.insert(
            serde_yaml::Value::String(key.into()),
            serde_yaml::Value::String(value),
        );
    }
    crate::server::config::persist_config_document(&state, &document)?;
    drop(document);
    let updated = source_config(&state);
    Ok(Json(json!({
        "source": source_view(&root, &updated),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(directory: &Path, arguments: &[&str]) {
        let status = std::process::Command::new("git")
            .current_dir(directory)
            .args(arguments)
            .status()
            .expect("run git");
        assert!(status.success(), "git {arguments:?} failed");
    }

    #[test]
    fn update_source_validation_rejects_argument_injection() {
        assert!(valid_remote_url("https://github.com/example/repo.git"));
        assert!(valid_remote_url("/tmp/local-repository"));
        assert!(!valid_remote_url("--upload-pack=evil"));
        assert!(!valid_remote_url("ext::sh -c id"));
        assert!(valid_branch_name("release/2026.12"));
        assert!(!valid_branch_name("../main"));
        assert!(!valid_branch_name("feature//bad"));
        assert!(!valid_branch_name("--output=/tmp/x"));
        assert!(valid_proxy("socks5h://127.0.0.1:1080"));
        assert!(!valid_proxy("ftp://127.0.0.1:21"));
    }

    #[test]
    fn stable_tag_resolution_uses_semver_order() {
        let tags = "aaa\trefs/tags/v1.9.0\nbbb\trefs/tags/v1.10.0\nccc\trefs/tags/v2.0.0-rc1\nddd\trefs/tags/v1.10.0^{}\n";
        assert_eq!(newest_stable_tag(tags).as_deref(), Some("v1.10.0"));
        assert_eq!(
            parse_default_branch("ref: refs/heads/main\tHEAD\nabc\tHEAD"),
            "main"
        );
        assert!(update_path_protected("roles/security.md"));
        assert!(update_path_protected("config.yaml"));
        assert!(!update_path_protected("rust/crates/csai-server/src/lib.rs"));
    }

    #[tokio::test]
    async fn remote_resolution_fetches_stable_tag_and_beta_branch() {
        let directory = tempfile::tempdir().expect("temp directory");
        let source_repo = directory.path().join("source");
        let worktree = directory.path().join("worktree");
        std::fs::create_dir_all(&source_repo).expect("source repository directory");
        git(&source_repo, &["init", "-b", "main"]);
        git(
            &source_repo,
            &["config", "user.email", "update@example.invalid"],
        );
        git(&source_repo, &["config", "user.name", "Update Test"]);
        std::fs::write(source_repo.join("version.txt"), "v1\n").expect("write version");
        git(&source_repo, &["add", "version.txt"]);
        git(&source_repo, &["commit", "-m", "release 1.0.0"]);
        git(&source_repo, &["tag", "v1.0.0"]);
        std::fs::write(source_repo.join("version.txt"), "v1.2\n").expect("write version");
        git(&source_repo, &["commit", "-am", "release 1.2.0"]);
        git(&source_repo, &["tag", "v1.2.0"]);
        git(
            directory.path(),
            &[
                "clone",
                source_repo.to_str().expect("utf-8 source path"),
                worktree.to_str().expect("utf-8 worktree path"),
            ],
        );
        git(&worktree, &["reset", "--hard", "v1.0.0"]);
        git(
            &worktree,
            &["config", "user.email", "update@example.invalid"],
        );
        git(&worktree, &["config", "user.name", "Update Test"]);

        let stable = resolve_remote(
            &worktree,
            &SourceConfig {
                repo: source_repo.to_string_lossy().into_owned(),
                branch: String::new(),
                channel: "stable".into(),
                proxy: String::new(),
            },
        )
        .await
        .expect("resolve stable release");
        assert_eq!(stable.target_tag, "v1.2.0");
        assert_eq!(stable.behind, 1);
        assert_eq!(stable.ahead, 0);
        assert!(!stable.diverged);

        let beta = resolve_remote(
            &worktree,
            &SourceConfig {
                repo: source_repo.to_string_lossy().into_owned(),
                branch: String::new(),
                channel: "beta".into(),
                proxy: String::new(),
            },
        )
        .await
        .expect("resolve beta branch");
        assert_eq!(beta.target_branch, "main");
        assert_eq!(beta.behind, 1);
        assert_eq!(beta.incoming.len(), 1);
    }
}
