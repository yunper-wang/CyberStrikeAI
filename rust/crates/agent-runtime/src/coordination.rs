use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_core::{ToolCall, ToolContext, ToolResult, ToolSpec};
use agent_tools::{ToolError, ToolExecutor};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::subagent::{
    SUBAGENT_TOOL_NAME, SubagentTool, TASK_TOOL_NAME, subagent_tool_spec, task_tool_spec,
};

pub const WRITE_TODOS_TOOL_NAME: &str = "write_todos";
pub const TASK_CREATE_TOOL_NAME: &str = "TaskCreate";
pub const TASK_GET_TOOL_NAME: &str = "TaskGet";
pub const TASK_UPDATE_TOOL_NAME: &str = "TaskUpdate";
pub const TASK_LIST_TOOL_NAME: &str = "TaskList";
pub const TRANSFER_TOOL_NAME: &str = "transfer";
pub const EXIT_TOOL_NAME: &str = "exit";

pub const PLAN_BOARD_TOOL_NAMES: &[&str] = &[
    WRITE_TODOS_TOOL_NAME,
    TASK_CREATE_TOOL_NAME,
    TASK_GET_TOOL_NAME,
    TASK_UPDATE_TOOL_NAME,
    TASK_LIST_TOOL_NAME,
];

const MAX_TASKS: usize = 64;
const MAX_RUN_RECORDS: usize = 32;
const MAX_EXIT_SUMMARY_CHARS: usize = 32_000;
const MAX_TRANSFER_EXCERPT_CHARS: usize = 4_000;

static COORDINATION_TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, thiserror::Error)]
pub enum CoordinationError {
    #[error("{0}")]
    Invalid(String),
    #[error("coordination storage error: {0}")]
    Storage(String),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlanTaskStatus {
    Pending,
    InProgress,
    Completed,
}

impl PlanTaskStatus {
    fn parse(value: &str) -> Result<Self, CoordinationError> {
        match value.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "pending" => Ok(Self::Pending),
            "in_progress" | "running" => Ok(Self::InProgress),
            "completed" | "complete" | "done" => Ok(Self::Completed),
            other => Err(CoordinationError::Invalid(format!(
                "invalid task status '{other}'; expected pending, in_progress, or completed"
            ))),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlanTask {
    id: String,
    subject: String,
    #[serde(default)]
    description: String,
    status: PlanTaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_form: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    blocked_by: Vec<String>,
    #[serde(default)]
    metadata: Value,
    created_at: u64,
    updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completed_at: Option<u64>,
}

impl PlanTask {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn subject(&self) -> &str {
        &self.subject
    }

    pub fn status(&self) -> PlanTaskStatus {
        self.status
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlanBoard {
    #[serde(default = "coordination_version")]
    version: u32,
    conversation_id: String,
    run_id: String,
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    updated_at: u64,
    #[serde(default)]
    tasks: Vec<PlanTask>,
}

impl PlanBoard {
    fn new(conversation_id: &str, run_id: &str) -> Self {
        Self {
            version: coordination_version(),
            conversation_id: conversation_id.to_owned(),
            run_id: run_id.to_owned(),
            revision: 0,
            updated_at: now_millis(),
            tasks: Vec::new(),
        }
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn tasks(&self) -> &[PlanTask] {
        &self.tasks
    }

    pub fn all_completed(&self) -> bool {
        !self.tasks.is_empty()
            && self
                .tasks
                .iter()
                .all(|task| task.status == PlanTaskStatus::Completed)
    }

    pub fn summary(&self) -> Value {
        let completed = self
            .tasks
            .iter()
            .filter(|task| task.status == PlanTaskStatus::Completed)
            .count();
        let in_progress = self
            .tasks
            .iter()
            .filter(|task| task.status == PlanTaskStatus::InProgress)
            .count();
        let pending = self
            .tasks
            .iter()
            .filter(|task| task.status == PlanTaskStatus::Pending)
            .count();
        let active_step = self
            .tasks
            .iter()
            .position(|task| task.status == PlanTaskStatus::InProgress)
            .map(|index| index + 1)
            .or_else(|| {
                self.tasks
                    .iter()
                    .position(|task| task.status != PlanTaskStatus::Completed)
                    .map(|index| index + 1)
            })
            .unwrap_or_default();
        json!({
            "runId": self.run_id,
            "revision": self.revision,
            "updatedAt": self.updated_at,
            "tasks": self.tasks,
            "total": self.tasks.len(),
            "completed": completed,
            "inProgress": in_progress,
            "pending": pending,
            "activeStep": active_step,
            "allCompleted": self.all_completed(),
        })
    }
}

fn coordination_version() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransferStatus {
    Running,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TransferRecord {
    id: String,
    call_id: String,
    specialist: String,
    objective: String,
    status: TransferStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    child_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    response_excerpt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    finished_at: Option<u64>,
}

impl TransferRecord {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn status(&self) -> TransferStatus {
        self.status
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExitStatus {
    Completed,
    Blocked,
    NeedsInput,
}

impl ExitStatus {
    fn parse(value: &str) -> Result<Self, CoordinationError> {
        match value.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "completed" | "complete" => Ok(Self::Completed),
            "blocked" => Ok(Self::Blocked),
            "needs_input" | "needs_input_required" => Ok(Self::NeedsInput),
            other => Err(CoordinationError::Invalid(format!(
                "invalid exit status '{other}'; expected completed, blocked, or needs_input"
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExitRecord {
    status: ExitStatus,
    summary: String,
    #[serde(default)]
    evidence: Vec<Value>,
    #[serde(default)]
    remaining_gaps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plan_revision: Option<u64>,
    #[serde(default)]
    transfer_count: usize,
    completed_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RunCoordinationState {
    #[serde(default)]
    transfers: Vec<TransferRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exit: Option<ExitRecord>,
    #[serde(default)]
    updated_at: u64,
}

impl RunCoordinationState {
    pub fn transfers(&self) -> &[TransferRecord] {
        &self.transfers
    }

    pub fn exit(&self) -> Option<&ExitRecord> {
        self.exit.as_ref()
    }
}

impl Default for RunCoordinationState {
    fn default() -> Self {
        Self {
            transfers: Vec::new(),
            exit: None,
            updated_at: now_millis(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunCoordinationFile {
    #[serde(default = "coordination_version")]
    version: u32,
    conversation_id: String,
    #[serde(default)]
    runs: BTreeMap<String, RunCoordinationState>,
}

impl RunCoordinationFile {
    fn new(conversation_id: &str) -> Self {
        Self {
            version: coordination_version(),
            conversation_id: conversation_id.to_owned(),
            runs: BTreeMap::new(),
        }
    }
}

struct CoordinationInner {
    root: Option<PathBuf>,
    boards: Mutex<HashMap<String, PlanBoard>>,
    runs: Mutex<HashMap<String, RunCoordinationFile>>,
}

#[derive(Clone)]
pub struct CoordinationService {
    inner: Arc<CoordinationInner>,
}

impl CoordinationService {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            inner: Arc::new(CoordinationInner {
                root: Some(root.into()),
                boards: Mutex::new(HashMap::new()),
                runs: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(CoordinationInner {
                root: None,
                boards: Mutex::new(HashMap::new()),
                runs: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn plan_board(
        &self,
        conversation_id: &str,
    ) -> Result<Option<PlanBoard>, CoordinationError> {
        let mut boards = self
            .inner
            .boards
            .lock()
            .map_err(|_| CoordinationError::Storage("plan board lock poisoned".into()))?;
        if let Some(board) = boards.get(conversation_id) {
            return Ok(Some(board.clone()));
        }
        let Some(board) = self.load_board(conversation_id)? else {
            return Ok(None);
        };
        boards.insert(conversation_id.to_owned(), board.clone());
        Ok(Some(board))
    }

    pub fn plan_board_for_run(
        &self,
        conversation_id: &str,
        run_id: &str,
    ) -> Result<Option<PlanBoard>, CoordinationError> {
        Ok(self
            .plan_board(conversation_id)?
            .filter(|board| board.run_id == run_id))
    }

    pub fn run_state(
        &self,
        conversation_id: &str,
        run_id: &str,
    ) -> Result<RunCoordinationState, CoordinationError> {
        let mut runs =
            self.inner.runs.lock().map_err(|_| {
                CoordinationError::Storage("coordination state lock poisoned".into())
            })?;
        let file = self.load_or_insert_run_file(&mut runs, conversation_id)?;
        Ok(file.runs.get(run_id).cloned().unwrap_or_default())
    }

    fn mutate_board<T>(
        &self,
        conversation_id: &str,
        run_id: &str,
        allow_new_run: bool,
        mutate: impl FnOnce(&mut PlanBoard) -> Result<T, CoordinationError>,
    ) -> Result<T, CoordinationError> {
        let mut boards = self
            .inner
            .boards
            .lock()
            .map_err(|_| CoordinationError::Storage("plan board lock poisoned".into()))?;
        let existing = match boards.get(conversation_id) {
            Some(board) => Some(board.clone()),
            None => self.load_board(conversation_id)?,
        };
        let mut board = match existing {
            Some(board) if board.run_id == run_id => board,
            Some(_) if allow_new_run => PlanBoard::new(conversation_id, run_id),
            Some(board) => {
                return Err(CoordinationError::Invalid(format!(
                    "the current Plan Board belongs to run '{}'; start a new plan with {WRITE_TODOS_TOOL_NAME} or {TASK_CREATE_TOOL_NAME}",
                    board.run_id
                )));
            }
            None if allow_new_run => PlanBoard::new(conversation_id, run_id),
            None => {
                return Err(CoordinationError::Invalid(format!(
                    "no Plan Board exists for this run; create one with {WRITE_TODOS_TOOL_NAME} or {TASK_CREATE_TOOL_NAME}"
                )));
            }
        };
        board.revision = board.revision.saturating_add(1);
        board.updated_at = now_millis();
        let output = mutate(&mut board)?;
        validate_plan_board(&board)?;
        self.persist_board(conversation_id, &board)?;
        boards.insert(conversation_id.to_owned(), board);
        Ok(output)
    }

    fn board_path(&self, conversation_id: &str) -> Result<Option<PathBuf>, CoordinationError> {
        let Some(root) = &self.inner.root else {
            return Ok(None);
        };
        let component = safe_component(conversation_id)?;
        Ok(Some(root.join(component).join("plan-board.json")))
    }

    fn run_state_path(&self, conversation_id: &str) -> Result<Option<PathBuf>, CoordinationError> {
        let Some(root) = &self.inner.root else {
            return Ok(None);
        };
        let component = safe_component(conversation_id)?;
        Ok(Some(root.join(component).join("coordination-runs.json")))
    }

    fn load_board(&self, conversation_id: &str) -> Result<Option<PlanBoard>, CoordinationError> {
        let Some(path) = self.board_path(conversation_id)? else {
            return Ok(None);
        };
        let data = match fs::read(&path) {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(CoordinationError::Storage(format!(
                    "failed to read {}: {error}",
                    path.display()
                )));
            }
        };
        let board: PlanBoard = serde_json::from_slice(&data).map_err(|error| {
            CoordinationError::Storage(format!("failed to decode {}: {error}", path.display()))
        })?;
        if board.conversation_id != conversation_id {
            return Err(CoordinationError::Storage(format!(
                "plan board {} belongs to a different conversation",
                path.display()
            )));
        }
        validate_plan_board(&board)?;
        Ok(Some(board))
    }

    fn persist_board(
        &self,
        conversation_id: &str,
        board: &PlanBoard,
    ) -> Result<(), CoordinationError> {
        let Some(path) = self.board_path(conversation_id)? else {
            return Ok(());
        };
        atomic_write_json(&path, board)
    }

    fn load_or_insert_run_file<'a>(
        &self,
        runs: &'a mut HashMap<String, RunCoordinationFile>,
        conversation_id: &str,
    ) -> Result<&'a mut RunCoordinationFile, CoordinationError> {
        if !runs.contains_key(conversation_id) {
            let file = self.load_run_file(conversation_id)?;
            runs.insert(conversation_id.to_owned(), file);
        }
        runs.get_mut(conversation_id)
            .ok_or_else(|| CoordinationError::Storage("coordination cache missing".into()))
    }

    fn load_run_file(
        &self,
        conversation_id: &str,
    ) -> Result<RunCoordinationFile, CoordinationError> {
        let Some(path) = self.run_state_path(conversation_id)? else {
            return Ok(RunCoordinationFile::new(conversation_id));
        };
        let data = match fs::read(&path) {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(RunCoordinationFile::new(conversation_id));
            }
            Err(error) => {
                return Err(CoordinationError::Storage(format!(
                    "failed to read {}: {error}",
                    path.display()
                )));
            }
        };
        let file: RunCoordinationFile = serde_json::from_slice(&data).map_err(|error| {
            CoordinationError::Storage(format!("failed to decode {}: {error}", path.display()))
        })?;
        if file.conversation_id != conversation_id {
            return Err(CoordinationError::Storage(format!(
                "coordination state {} belongs to a different conversation",
                path.display()
            )));
        }
        Ok(file)
    }

    fn persist_run_file(
        &self,
        conversation_id: &str,
        file: &RunCoordinationFile,
    ) -> Result<(), CoordinationError> {
        let Some(path) = self.run_state_path(conversation_id)? else {
            return Ok(());
        };
        atomic_write_json(&path, file)
    }

    fn mutate_run<T>(
        &self,
        conversation_id: &str,
        run_id: &str,
        mutate: impl FnOnce(&mut RunCoordinationState) -> Result<T, CoordinationError>,
    ) -> Result<T, CoordinationError> {
        let mut runs =
            self.inner.runs.lock().map_err(|_| {
                CoordinationError::Storage("coordination state lock poisoned".into())
            })?;
        let file = self.load_or_insert_run_file(&mut runs, conversation_id)?;
        let cloned_file = file.clone();
        let state = file.runs.entry(run_id.to_owned()).or_default();
        let output = match mutate(state) {
            Ok(output) => output,
            Err(error) => {
                *file = cloned_file;
                return Err(error);
            }
        };
        state.updated_at = now_millis();
        prune_run_records(&mut file.runs);
        if let Err(error) = self.persist_run_file(conversation_id, file) {
            *file = cloned_file;
            return Err(error);
        }
        Ok(output)
    }

    fn begin_transfer(
        &self,
        conversation_id: &str,
        run_id: &str,
        call_id: &str,
        specialist: &str,
        objective: &str,
    ) -> Result<TransferRecord, CoordinationError> {
        self.mutate_run(conversation_id, run_id, |state| {
            if state.exit.is_some() {
                return Err(CoordinationError::Invalid(
                    "cannot start a transfer after exit has been recorded".into(),
                ));
            }
            if state
                .transfers
                .iter()
                .any(|record| record.call_id == call_id)
            {
                return Err(CoordinationError::Invalid(format!(
                    "transfer for call '{call_id}' already exists"
                )));
            }
            let record = TransferRecord {
                id: format!("transfer-{}", state.transfers.len() + 1),
                call_id: call_id.to_owned(),
                specialist: specialist.to_owned(),
                objective: truncate_chars(objective, 1_000),
                status: TransferStatus::Running,
                child_run_id: None,
                response_excerpt: None,
                error: None,
                started_at: now_millis(),
                finished_at: None,
            };
            state.transfers.push(record.clone());
            Ok(record)
        })
    }

    fn complete_transfer(
        &self,
        conversation_id: &str,
        run_id: &str,
        call_id: &str,
        child_run_id: Option<String>,
        response: &str,
    ) -> Result<TransferRecord, CoordinationError> {
        self.mutate_run(conversation_id, run_id, |state| {
            let record = state
                .transfers
                .iter_mut()
                .find(|record| record.call_id == call_id)
                .ok_or_else(|| {
                    CoordinationError::Invalid(format!(
                        "transfer for call '{call_id}' was not started"
                    ))
                })?;
            if record.status != TransferStatus::Running {
                return Err(CoordinationError::Invalid(format!(
                    "transfer for call '{call_id}' is already {:?}",
                    record.status
                )));
            }
            record.status = TransferStatus::Completed;
            record.child_run_id = child_run_id;
            record.response_excerpt = Some(truncate_chars(response, MAX_TRANSFER_EXCERPT_CHARS));
            record.finished_at = Some(now_millis());
            Ok(record.clone())
        })
    }

    fn fail_transfer(
        &self,
        conversation_id: &str,
        run_id: &str,
        call_id: &str,
        error: &str,
    ) -> Result<TransferRecord, CoordinationError> {
        self.mutate_run(conversation_id, run_id, |state| {
            let record = state
                .transfers
                .iter_mut()
                .find(|record| record.call_id == call_id)
                .ok_or_else(|| {
                    CoordinationError::Invalid(format!(
                        "transfer for call '{call_id}' was not started"
                    ))
                })?;
            if record.status != TransferStatus::Running {
                return Err(CoordinationError::Invalid(format!(
                    "transfer for call '{call_id}' is already {:?}",
                    record.status
                )));
            }
            record.status = TransferStatus::Failed;
            record.error = Some(truncate_chars(error, MAX_TRANSFER_EXCERPT_CHARS));
            record.finished_at = Some(now_millis());
            Ok(record.clone())
        })
    }

    fn record_exit(
        &self,
        conversation_id: &str,
        run_id: &str,
        exit: ExitRecord,
    ) -> Result<ExitRecord, CoordinationError> {
        self.mutate_run(conversation_id, run_id, |state| {
            if state.exit.is_some() {
                return Err(CoordinationError::Invalid(
                    "exit has already been recorded for this run".into(),
                ));
            }
            if state
                .transfers
                .iter()
                .any(|record| record.status == TransferStatus::Running)
            {
                return Err(CoordinationError::Invalid(
                    "cannot exit while a transfer is still running".into(),
                ));
            }
            let exit = ExitRecord {
                transfer_count: state.transfers.len(),
                ..exit
            };
            state.exit = Some(exit.clone());
            Ok(exit)
        })
    }
}

fn prune_run_records(runs: &mut BTreeMap<String, RunCoordinationState>) {
    while runs.len() > MAX_RUN_RECORDS {
        let Some(oldest) = runs
            .iter()
            .min_by_key(|(run_id, state)| (state.updated_at, *run_id))
            .map(|(run_id, _)| run_id.clone())
        else {
            break;
        };
        runs.remove(&oldest);
    }
}

fn safe_component(value: &str) -> Result<String, CoordinationError> {
    let value = value.trim();
    if value.is_empty() || value.len() > 256 {
        return Err(CoordinationError::Invalid(
            "conversation id must contain 1-256 bytes".into(),
        ));
    }
    let mut output = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.') {
            output.push(char::from(byte));
        } else {
            output.push_str(&format!("_{byte:02x}"));
        }
    }
    if output == "." || output == ".." {
        return Err(CoordinationError::Invalid(
            "conversation id cannot be a path traversal component".into(),
        ));
    }
    Ok(output)
}

fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), CoordinationError> {
    let parent = path.parent().ok_or_else(|| {
        CoordinationError::Storage(format!("{} has no parent directory", path.display()))
    })?;
    fs::create_dir_all(parent).map_err(|error| {
        CoordinationError::Storage(format!("failed to create {}: {error}", parent.display()))
    })?;
    let data = serde_json::to_vec_pretty(value).map_err(|error| {
        CoordinationError::Storage(format!("failed to serialize coordination state: {error}"))
    })?;
    let temporary = parent.join(format!(
        ".coordination.{}.{}.tmp",
        std::process::id(),
        COORDINATION_TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::File::create(&temporary).map_err(|error| {
        CoordinationError::Storage(format!("failed to create {}: {error}", temporary.display()))
    })?;
    use std::io::Write;
    file.write_all(&data)
        .and_then(|()| file.sync_all())
        .map_err(|error| {
            let _ = fs::remove_file(&temporary);
            CoordinationError::Storage(format!("failed to write {}: {error}", temporary.display()))
        })?;
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(CoordinationError::Storage(format!(
            "failed to replace {}: {error}",
            path.display()
        )));
    }
    Ok(())
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    let mut output = value.chars().take(max_chars).collect::<String>();
    output.push_str("...");
    output
}

fn validate_plan_board(board: &PlanBoard) -> Result<(), CoordinationError> {
    if board.tasks.len() > MAX_TASKS {
        return Err(CoordinationError::Invalid(format!(
            "Plan Board supports at most {MAX_TASKS} tasks"
        )));
    }
    let mut ids = HashSet::new();
    for task in &board.tasks {
        validate_task_id(&task.id)?;
        if !ids.insert(task.id.as_str()) {
            return Err(CoordinationError::Invalid(format!(
                "duplicate task id '{}'",
                task.id
            )));
        }
        if task.subject.is_empty() || task.subject.chars().count() > 512 {
            return Err(CoordinationError::Invalid(format!(
                "task '{}' subject must contain 1-512 characters",
                task.id
            )));
        }
        if task.description.chars().count() > 16_000 {
            return Err(CoordinationError::Invalid(format!(
                "task '{}' description is too long",
                task.id
            )));
        }
        if task
            .active_form
            .as_deref()
            .is_some_and(|value| value.chars().count() > 512)
        {
            return Err(CoordinationError::Invalid(format!(
                "task '{}' activeForm is too long",
                task.id
            )));
        }
        if task
            .owner
            .as_deref()
            .is_some_and(|value| value.chars().count() > 128)
        {
            return Err(CoordinationError::Invalid(format!(
                "task '{}' owner is too long",
                task.id
            )));
        }
        if !task.metadata.is_object() {
            return Err(CoordinationError::Invalid(format!(
                "task '{}' metadata must be an object",
                task.id
            )));
        }
    }
    let tasks = board
        .tasks
        .iter()
        .map(|task| (task.id.as_str(), task))
        .collect::<HashMap<_, _>>();
    for task in &board.tasks {
        let mut blockers = HashSet::new();
        for blocker in &task.blocked_by {
            if blocker == &task.id {
                return Err(CoordinationError::Invalid(format!(
                    "task '{}' cannot block itself",
                    task.id
                )));
            }
            if !blockers.insert(blocker.as_str()) {
                return Err(CoordinationError::Invalid(format!(
                    "task '{}' lists blocker '{}' more than once",
                    task.id, blocker
                )));
            }
            if !tasks.contains_key(blocker.as_str()) {
                return Err(CoordinationError::Invalid(format!(
                    "task '{}' depends on missing task '{}'",
                    task.id, blocker
                )));
            }
        }
    }
    let in_progress = board
        .tasks
        .iter()
        .filter(|task| task.status == PlanTaskStatus::InProgress)
        .count();
    if in_progress > 1 {
        return Err(CoordinationError::Invalid(
            "Plan Board may have at most one in_progress task".into(),
        ));
    }
    let mut indegree = board
        .tasks
        .iter()
        .map(|task| (task.id.as_str(), task.blocked_by.len()))
        .collect::<HashMap<_, _>>();
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
    for task in &board.tasks {
        for blocker in &task.blocked_by {
            dependents
                .entry(blocker.as_str())
                .or_default()
                .push(task.id.as_str());
        }
    }
    let mut ready = indegree
        .iter()
        .filter_map(|(id, degree)| (*degree == 0).then_some(*id))
        .collect::<Vec<_>>();
    let mut visited = 0usize;
    while let Some(id) = ready.pop() {
        visited += 1;
        if let Some(items) = dependents.get(id) {
            for dependent in items {
                if let Some(degree) = indegree.get_mut(dependent) {
                    *degree = degree.saturating_sub(1);
                    if *degree == 0 {
                        ready.push(dependent);
                    }
                }
            }
        }
    }
    if visited != board.tasks.len() {
        return Err(CoordinationError::Invalid(
            "Plan Board dependencies contain a cycle".into(),
        ));
    }
    for task in &board.tasks {
        if task.status == PlanTaskStatus::Pending {
            continue;
        }
        for blocker in &task.blocked_by {
            let blocking_task = tasks
                .get(blocker.as_str())
                .expect("blocker references were validated");
            if blocking_task.status != PlanTaskStatus::Completed {
                return Err(CoordinationError::Invalid(format!(
                    "task '{}' cannot be {} until blocker '{}' is completed",
                    task.id,
                    task.status.as_str(),
                    blocker
                )));
            }
        }
    }
    Ok(())
}

fn validate_task_id(value: &str) -> Result<(), CoordinationError> {
    if value.is_empty()
        || value.len() > 64
        || value
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(CoordinationError::Invalid(format!(
            "invalid task id '{value}'"
        )));
    }
    Ok(())
}

fn next_numeric_task_id(used: &HashSet<String>) -> String {
    let mut index = 1usize;
    loop {
        let candidate = index.to_string();
        if !used.contains(&candidate) {
            return candidate;
        }
        index += 1;
    }
}

fn argument_string(
    arguments: &Value,
    keys: &[&str],
    field: &str,
    required: bool,
) -> Result<Option<String>, CoordinationError> {
    let value = keys.iter().find_map(|key| arguments.get(*key));
    match value {
        None | Some(Value::Null) if !required => Ok(None),
        None | Some(Value::Null) => Err(CoordinationError::Invalid(format!("{field} is required"))),
        Some(Value::String(value)) => {
            let value = value.trim();
            if value.is_empty() {
                if required {
                    return Err(CoordinationError::Invalid(format!(
                        "{field} must not be empty"
                    )));
                }
                Ok(None)
            } else {
                Ok(Some(value.to_owned()))
            }
        }
        Some(_) => Err(CoordinationError::Invalid(format!(
            "{field} must be a string"
        ))),
    }
}

fn parse_string_list(
    arguments: &Value,
    keys: &[&str],
    field: &str,
) -> Result<Vec<String>, CoordinationError> {
    let Some(value) = keys.iter().find_map(|key| arguments.get(*key)) else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let items = value
        .as_array()
        .ok_or_else(|| CoordinationError::Invalid(format!("{field} must be an array")))?;
    if items.len() > MAX_TASKS {
        return Err(CoordinationError::Invalid(format!(
            "{field} contains too many items"
        )));
    }
    let mut output = Vec::new();
    let mut seen = HashSet::new();
    for item in items {
        let item = item
            .as_str()
            .ok_or_else(|| CoordinationError::Invalid(format!("{field} items must be strings")))?
            .trim();
        if item.is_empty() {
            continue;
        }
        if item.chars().count() > 4_000 {
            return Err(CoordinationError::Invalid(format!(
                "{field} item is too long"
            )));
        }
        if seen.insert(item.to_owned()) {
            output.push(item.to_owned());
        }
    }
    Ok(output)
}

fn parse_value_list(
    arguments: &Value,
    keys: &[&str],
    field: &str,
) -> Result<Vec<Value>, CoordinationError> {
    let Some(value) = keys.iter().find_map(|key| arguments.get(*key)) else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let items = value
        .as_array()
        .ok_or_else(|| CoordinationError::Invalid(format!("{field} must be an array")))?;
    if items.len() > MAX_TASKS {
        return Err(CoordinationError::Invalid(format!(
            "{field} contains too many items"
        )));
    }
    Ok(items.clone())
}

fn parse_metadata(arguments: &Value) -> Result<Option<Value>, CoordinationError> {
    match arguments.get("metadata") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(object)) => Ok(Some(Value::Object(object.clone()))),
        Some(_) => Err(CoordinationError::Invalid(
            "metadata must be an object".into(),
        )),
    }
}

fn merge_metadata(current: &mut Value, updates: Value) {
    let Some(current) = current.as_object_mut() else {
        *current = Value::Object(Map::new());
        return merge_metadata(current, updates);
    };
    let Some(updates) = updates.as_object() else {
        return;
    };
    for (key, value) in updates {
        if value.is_null() {
            current.remove(key);
        } else {
            current.insert(key.clone(), value.clone());
        }
    }
}

struct TodoDraft {
    id: Option<String>,
    subject: String,
    description: String,
    status: PlanTaskStatus,
    active_form: Option<String>,
    owner: Option<String>,
    blocked_by: Vec<String>,
    metadata: Value,
}

fn parse_todo_drafts(arguments: &Value) -> Result<Vec<TodoDraft>, CoordinationError> {
    let todos = arguments
        .get("todos")
        .and_then(Value::as_array)
        .ok_or_else(|| CoordinationError::Invalid("todos must be an array".into()))?;
    if todos.len() > MAX_TASKS {
        return Err(CoordinationError::Invalid(format!(
            "todos supports at most {MAX_TASKS} tasks"
        )));
    }
    let mut drafts = Vec::with_capacity(todos.len());
    for (index, todo) in todos.iter().enumerate() {
        let object = todo.as_object().ok_or_else(|| {
            CoordinationError::Invalid(format!("todos[{index}] must be an object"))
        })?;
        let value = Value::Object(object.clone());
        let id = argument_string(&value, &["id"], "todos[].id", false)?;
        let subject = argument_string(&value, &["subject", "content"], "todos[].subject", true)?
            .expect("required helper returns a value");
        let description = argument_string(&value, &["description"], "todos[].description", false)?
            .unwrap_or_default();
        let status = match argument_string(&value, &["status"], "todos[].status", false)? {
            Some(status) => PlanTaskStatus::parse(&status)?,
            None => PlanTaskStatus::Pending,
        };
        let active_form =
            argument_string(&value, &["activeForm", "active_form"], "activeForm", false)?;
        let owner = argument_string(&value, &["owner"], "todos[].owner", false)?;
        let blocked_by = parse_string_list(&value, &["blockedBy", "blocked_by"], "blockedBy")?;
        let metadata = parse_metadata(&value)?.unwrap_or_else(|| json!({}));
        drafts.push(TodoDraft {
            id,
            subject,
            description,
            status,
            active_form,
            owner,
            blocked_by,
            metadata,
        });
    }
    Ok(drafts)
}

fn replace_todos(board: &mut PlanBoard, drafts: Vec<TodoDraft>) -> Result<(), CoordinationError> {
    let now = now_millis();
    let existing = board
        .tasks
        .iter()
        .map(|task| (task.id.clone(), task.clone()))
        .collect::<HashMap<_, _>>();
    let mut used = HashSet::new();
    for draft in &drafts {
        if let Some(id) = draft.id.as_deref() {
            validate_task_id(id)?;
            if !used.insert(id.to_owned()) {
                return Err(CoordinationError::Invalid(format!(
                    "duplicate task id '{id}'"
                )));
            }
        }
    }
    let mut tasks = Vec::with_capacity(drafts.len());
    for draft in drafts {
        let id = match draft.id {
            Some(id) => id,
            None => {
                let id = next_numeric_task_id(&used);
                used.insert(id.clone());
                id
            }
        };
        let previous = existing.get(&id);
        let created_at = previous.map_or(now, |task| task.created_at);
        let completed_at = if draft.status == PlanTaskStatus::Completed {
            previous.and_then(|task| task.completed_at).or(Some(now))
        } else {
            None
        };
        tasks.push(PlanTask {
            id,
            subject: draft.subject,
            description: draft.description,
            status: draft.status,
            active_form: draft.active_form,
            owner: draft.owner,
            blocked_by: draft.blocked_by,
            metadata: draft.metadata,
            created_at,
            updated_at: now,
            completed_at,
        });
    }
    board.tasks = tasks;
    Ok(())
}

fn create_task(board: &mut PlanBoard, arguments: &Value) -> Result<PlanTask, CoordinationError> {
    if board.tasks.len() >= MAX_TASKS {
        return Err(CoordinationError::Invalid(format!(
            "Plan Board supports at most {MAX_TASKS} tasks"
        )));
    }
    let subject = argument_string(arguments, &["subject"], "subject", true)?
        .expect("required helper returns a value");
    let description =
        argument_string(arguments, &["description"], "description", false)?.unwrap_or_default();
    let active_form = argument_string(
        arguments,
        &["activeForm", "active_form"],
        "activeForm",
        false,
    )?;
    let owner = argument_string(arguments, &["owner"], "owner", false)?;
    let blocked_by = parse_string_list(arguments, &["blockedBy", "blocked_by"], "blockedBy")?;
    let metadata = parse_metadata(arguments)?.unwrap_or_else(|| json!({}));
    let used = board
        .tasks
        .iter()
        .map(|task| task.id.clone())
        .collect::<HashSet<_>>();
    let now = now_millis();
    let task = PlanTask {
        id: next_numeric_task_id(&used),
        subject,
        description,
        status: PlanTaskStatus::Pending,
        active_form,
        owner,
        blocked_by,
        metadata,
        created_at: now,
        updated_at: now,
        completed_at: None,
    };
    board.tasks.push(task.clone());
    validate_plan_board(board)?;
    Ok(task)
}

fn update_task(board: &mut PlanBoard, arguments: &Value) -> Result<Value, CoordinationError> {
    let mut candidate = board.clone();
    let output = update_task_in_place(&mut candidate, arguments)?;
    validate_plan_board(&candidate)?;
    *board = candidate;
    Ok(output)
}

fn update_task_in_place(
    board: &mut PlanBoard,
    arguments: &Value,
) -> Result<Value, CoordinationError> {
    let task_id = argument_string(arguments, &["taskId", "task_id", "id"], "taskId", true)?
        .expect("required helper returns a value");
    let delete = arguments
        .get("delete")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Some(value) = arguments.get("delete")
        && !value.is_boolean()
    {
        return Err(CoordinationError::Invalid(
            "delete must be a boolean".into(),
        ));
    }
    let subject_present = arguments.get("subject").is_some();
    let description_present = arguments.get("description").is_some();
    let active_form_present =
        arguments.get("activeForm").is_some() || arguments.get("active_form").is_some();
    let owner_present = arguments.get("owner").is_some();
    let status_present = arguments.get("status").is_some();
    let add_blockers_present =
        arguments.get("addBlockedBy").is_some() || arguments.get("add_blocked_by").is_some();
    let remove_blockers_present =
        arguments.get("removeBlockedBy").is_some() || arguments.get("remove_blocked_by").is_some();
    let metadata_present = arguments.get("metadata").is_some();
    if !delete
        && !subject_present
        && !description_present
        && !active_form_present
        && !owner_present
        && !status_present
        && !add_blockers_present
        && !remove_blockers_present
        && !metadata_present
    {
        return Err(CoordinationError::Invalid(
            "TaskUpdate requires at least one changed field or delete=true".into(),
        ));
    }
    let index = board
        .tasks
        .iter()
        .position(|task| task.id == task_id)
        .ok_or_else(|| CoordinationError::Invalid(format!("task '{task_id}' was not found")))?;
    if delete {
        if let Some(dependent) = board
            .tasks
            .iter()
            .find(|task| task.id != task_id && task.blocked_by.contains(&task_id))
        {
            return Err(CoordinationError::Invalid(format!(
                "cannot delete task '{task_id}' while '{}' depends on it",
                dependent.id
            )));
        }
        board.tasks.remove(index);
        return Ok(json!({ "deletedTaskId": task_id }));
    }

    let subject_update = if subject_present {
        Some(argument_string(arguments, &["subject"], "subject", true)?.expect("required"))
    } else {
        None
    };
    let description_update = if description_present {
        Some(argument_string(
            arguments,
            &["description"],
            "description",
            false,
        )?)
    } else {
        None
    };
    let active_form_update = if active_form_present {
        Some(argument_string(
            arguments,
            &["activeForm", "active_form"],
            "activeForm",
            false,
        )?)
    } else {
        None
    };
    let owner_update = if owner_present {
        Some(argument_string(arguments, &["owner"], "owner", false)?)
    } else {
        None
    };
    let status_update = if status_present {
        let raw = argument_string(arguments, &["status"], "status", true)?.expect("required");
        Some(PlanTaskStatus::parse(&raw)?)
    } else {
        None
    };
    if status_update == Some(PlanTaskStatus::InProgress)
        && board.tasks.iter().enumerate().any(|(other_index, other)| {
            other_index != index && other.status == PlanTaskStatus::InProgress
        })
    {
        return Err(CoordinationError::Invalid(
            "Plan Board may have at most one in_progress task".into(),
        ));
    }
    let blocker_additions = if add_blockers_present {
        parse_string_list(
            arguments,
            &["addBlockedBy", "add_blocked_by"],
            "addBlockedBy",
        )?
    } else {
        Vec::new()
    };
    let blocker_removals = if remove_blockers_present {
        parse_string_list(
            arguments,
            &["removeBlockedBy", "remove_blocked_by"],
            "removeBlockedBy",
        )?
    } else {
        Vec::new()
    };
    let metadata_update = if metadata_present {
        Some(
            parse_metadata(arguments)?
                .ok_or_else(|| CoordinationError::Invalid("metadata must be an object".into()))?,
        )
    } else {
        None
    };

    let now = now_millis();
    let task = &mut board.tasks[index];
    if let Some(subject) = subject_update {
        task.subject = subject;
    }
    if let Some(description) = description_update {
        task.description = description.unwrap_or_default();
    }
    if let Some(active_form) = active_form_update {
        task.active_form = active_form;
    }
    if let Some(owner) = owner_update {
        task.owner = owner;
    }
    if let Some(status) = status_update {
        task.status = status;
        task.completed_at =
            (status == PlanTaskStatus::Completed).then_some(task.completed_at.unwrap_or(now));
    }
    for blocker in blocker_additions {
        if !task.blocked_by.contains(&blocker) {
            task.blocked_by.push(blocker);
        }
    }
    if remove_blockers_present {
        task.blocked_by
            .retain(|blocker| !blocker_removals.contains(blocker));
    }
    if let Some(metadata) = metadata_update {
        merge_metadata(&mut task.metadata, metadata);
    }
    task.updated_at = now;
    Ok(json!({ "task": task.clone() }))
}

fn filtered_task_list(
    board: &PlanBoard,
    arguments: &Value,
) -> Result<Vec<PlanTask>, CoordinationError> {
    let status = argument_string(arguments, &["status"], "status", false)?
        .map(|value| PlanTaskStatus::parse(&value))
        .transpose()?;
    let owner = argument_string(arguments, &["owner"], "owner", false)?;
    Ok(board
        .tasks
        .iter()
        .filter(|task| status.is_none_or(|status| task.status == status))
        .filter(|task| {
            owner
                .as_deref()
                .is_none_or(|owner| task.owner.as_deref() == Some(owner))
        })
        .cloned()
        .collect())
}

pub struct PlanBoardTool {
    coordination: CoordinationService,
}

impl PlanBoardTool {
    pub fn new(coordination: CoordinationService) -> Self {
        Self { coordination }
    }
}

#[async_trait]
impl ToolExecutor for PlanBoardTool {
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
        if context.run_id.contains(":sub:") {
            return Err(ToolError::Execution(
                "plan control tools are only available to the orchestration root run".into(),
            ));
        }
        let conversation_id = context.conversation_id.as_str();
        let run_id = context.run_id.as_str();
        let structured = match call.name.as_str() {
            WRITE_TODOS_TOOL_NAME => {
                let drafts = parse_todo_drafts(&call.arguments)
                    .map_err(|error| ToolError::Execution(error.to_string()))?;
                let board = self
                    .coordination
                    .mutate_board(conversation_id, run_id, true, |board| {
                        replace_todos(board, drafts)?;
                        Ok(board.clone())
                    })
                    .map_err(|error| ToolError::Execution(error.to_string()))?;
                json!({ "plan": board.summary() })
            }
            TASK_CREATE_TOOL_NAME => {
                let (task, board) = self
                    .coordination
                    .mutate_board(conversation_id, run_id, true, |board| {
                        let task = create_task(board, &call.arguments)?;
                        Ok((task, board.clone()))
                    })
                    .map_err(|error| ToolError::Execution(error.to_string()))?;
                json!({ "task": task, "plan": board.summary() })
            }
            TASK_UPDATE_TOOL_NAME => {
                let (update, board) = self
                    .coordination
                    .mutate_board(conversation_id, run_id, false, |board| {
                        let update = update_task(board, &call.arguments)?;
                        Ok((update, board.clone()))
                    })
                    .map_err(|error| ToolError::Execution(error.to_string()))?;
                json!({ "update": update, "plan": board.summary() })
            }
            TASK_GET_TOOL_NAME => {
                let task_id = argument_string(
                    &call.arguments,
                    &["taskId", "task_id", "id"],
                    "taskId",
                    true,
                )
                .map_err(|error| ToolError::Execution(error.to_string()))?
                .expect("required helper returns a value");
                let board = self
                    .coordination
                    .plan_board_for_run(conversation_id, run_id)
                    .map_err(|error| ToolError::Execution(error.to_string()))?;
                let task = board
                    .as_ref()
                    .and_then(|board| board.tasks.iter().find(|task| task.id == task_id))
                    .cloned()
                    .ok_or_else(|| {
                        ToolError::Execution(format!("task '{task_id}' was not found"))
                    })?;
                json!({
                    "task": task,
                    "plan": board.expect("task belongs to a board").summary(),
                })
            }
            TASK_LIST_TOOL_NAME => {
                let board = self
                    .coordination
                    .plan_board_for_run(conversation_id, run_id)
                    .map_err(|error| ToolError::Execution(error.to_string()))?
                    .unwrap_or_else(|| PlanBoard::new(conversation_id, run_id));
                let tasks = filtered_task_list(&board, &call.arguments)
                    .map_err(|error| ToolError::Execution(error.to_string()))?;
                json!({
                    "tasks": tasks,
                    "plan": board.summary(),
                })
            }
            other => {
                return Err(ToolError::Execution(format!(
                    "unsupported plan board tool: {other}"
                )));
            }
        };
        Ok(ToolResult {
            content: structured.to_string(),
            is_error: false,
            execution_id: None,
            structured: Some(structured),
            terminate: false,
            images: Vec::new(),
        })
    }
}

pub struct TransferTool {
    subagent: Arc<SubagentTool>,
    coordination: CoordinationService,
}

impl TransferTool {
    pub fn new(subagent: Arc<SubagentTool>, coordination: CoordinationService) -> Self {
        Self {
            subagent,
            coordination,
        }
    }
}

#[async_trait]
impl ToolExecutor for TransferTool {
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
        if context.orchestration.as_deref() != Some("supervisor") {
            return Err(ToolError::Execution(
                "transfer is only available in supervisor mode".into(),
            ));
        }
        if context.run_id.contains(":sub:") {
            return Err(ToolError::Execution(
                "transfer is only available to the supervisor root run".into(),
            ));
        }
        let specialist = argument_string(
            &call.arguments,
            &["specialist", "agent", "agent_name", "subagent_type"],
            "specialist",
            true,
        )
        .map_err(|error| ToolError::Execution(error.to_string()))?
        .expect("required helper returns a value");
        if specialist.chars().count() > 128 || specialist.chars().any(char::is_control) {
            return Err(ToolError::Execution(
                "specialist must contain at most 128 printable characters".into(),
            ));
        }
        let objective = argument_string(
            &call.arguments,
            &["objective", "description", "prompt"],
            "objective",
            true,
        )
        .map_err(|error| ToolError::Execution(error.to_string()))?
        .expect("required helper returns a value");
        let _ = self
            .coordination
            .begin_transfer(
                &context.conversation_id,
                &context.run_id,
                &context.call_id,
                &specialist,
                &objective,
            )
            .map_err(|error| ToolError::Execution(error.to_string()))?;

        let mut mapped = Map::new();
        mapped.insert("objective".into(), Value::String(objective));
        mapped.insert("specialist".into(), Value::String(specialist.clone()));
        mapped.insert("parent_agent".into(), Value::String(specialist.clone()));
        for key in [
            "scope",
            "inputs",
            "expected_outputs",
            "parent_artifacts",
            "engagement_id",
            "constraints",
        ] {
            if let Some(value) = call.arguments.get(key) {
                mapped.insert(key.to_owned(), value.clone());
            }
        }
        let mapped_call = ToolCall {
            id: call.id.clone(),
            name: SUBAGENT_TOOL_NAME.into(),
            arguments: Value::Object(mapped),
            provider_id: call.provider_id.clone(),
        };
        let result = match self.subagent.execute(mapped_call, context.clone()).await {
            Ok(result) if !result.is_error => result,
            Ok(result) => {
                let _ = self.coordination.fail_transfer(
                    &context.conversation_id,
                    &context.run_id,
                    &context.call_id,
                    &result.content,
                );
                return Ok(result);
            }
            Err(error) => {
                let message = error.to_string();
                let _ = self.coordination.fail_transfer(
                    &context.conversation_id,
                    &context.run_id,
                    &context.call_id,
                    &message,
                );
                return Err(error);
            }
        };
        let child_run_id = result
            .structured
            .as_ref()
            .and_then(|value| value.get("run_id"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let transfer = self
            .coordination
            .complete_transfer(
                &context.conversation_id,
                &context.run_id,
                &context.call_id,
                child_run_id,
                &result.content,
            )
            .map_err(|error| ToolError::Execution(error.to_string()))?;
        let nested = result.structured.clone();
        Ok(ToolResult {
            content: result.content,
            is_error: false,
            execution_id: result.execution_id,
            structured: Some(json!({
                "transfer": transfer,
                "result": nested,
            })),
            terminate: false,
            images: result.images,
        })
    }
}

pub struct ExitTool {
    coordination: CoordinationService,
}

impl ExitTool {
    pub fn new(coordination: CoordinationService) -> Self {
        Self { coordination }
    }
}

#[async_trait]
impl ToolExecutor for ExitTool {
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
        if context.run_id.contains(":sub:") {
            return Err(ToolError::Execution(
                "exit is only available to the orchestration root run".into(),
            ));
        }
        if !matches!(
            context.orchestration.as_deref(),
            Some("plan_execute" | "supervisor")
        ) {
            return Err(ToolError::Execution(
                "exit is only available in plan_execute or supervisor orchestration mode".into(),
            ));
        }
        let status_raw = argument_string(&call.arguments, &["status"], "status", false)
            .map_err(|error| ToolError::Execution(error.to_string()))?
            .unwrap_or_else(|| "completed".into());
        let status = ExitStatus::parse(&status_raw)
            .map_err(|error| ToolError::Execution(error.to_string()))?;
        let summary = argument_string(
            &call.arguments,
            &["summary", "final_result"],
            "summary",
            true,
        )
        .map_err(|error| ToolError::Execution(error.to_string()))?
        .expect("required helper returns a value");
        if summary.chars().count() > MAX_EXIT_SUMMARY_CHARS {
            return Err(ToolError::Execution(format!(
                "summary must contain at most {MAX_EXIT_SUMMARY_CHARS} characters"
            )));
        }
        let evidence = parse_value_list(&call.arguments, &["evidence"], "evidence")
            .map_err(|error| ToolError::Execution(error.to_string()))?;
        let remaining_gaps = parse_string_list(
            &call.arguments,
            &["remainingGaps", "remaining_gaps"],
            "remainingGaps",
        )
        .map_err(|error| ToolError::Execution(error.to_string()))?;
        let plan_revision = match call
            .arguments
            .get("planRevision")
            .or_else(|| call.arguments.get("plan_revision"))
        {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_u64().ok_or_else(|| {
                ToolError::Execution("planRevision must be a non-negative integer".into())
            })?),
        };
        if status == ExitStatus::Completed && !remaining_gaps.is_empty() {
            return Err(ToolError::Execution(
                "completed exit must not contain remainingGaps".into(),
            ));
        }
        if status != ExitStatus::Completed && remaining_gaps.is_empty() {
            return Err(ToolError::Execution(
                "blocked or needs_input exit requires at least one remainingGaps item".into(),
            ));
        }
        let mode = context.orchestration.as_deref();
        let board = self
            .coordination
            .plan_board_for_run(&context.conversation_id, &context.run_id)
            .map_err(|error| ToolError::Execution(error.to_string()))?;
        if mode == Some("plan_execute") && context.orchestration_requires_plan && board.is_none() {
            return Err(ToolError::Execution(
                "plan_execute exit requires a Plan Board created in this run".into(),
            ));
        }
        if let Some(board) = board.as_ref() {
            if let Some(expected) = plan_revision
                && expected != board.revision
            {
                return Err(ToolError::Execution(format!(
                    "stale planRevision {expected}; current revision is {}",
                    board.revision
                )));
            }
            if context.orchestration_requires_plan
                && status == ExitStatus::Completed
                && !board.all_completed()
            {
                if board.tasks.is_empty() {
                    return Err(ToolError::Execution(
                        "unfinished_plan: Plan Board must contain at least one completed task before exit"
                            .into(),
                    ));
                }
                let incomplete = board
                    .tasks
                    .iter()
                    .filter(|task| task.status != PlanTaskStatus::Completed)
                    .map(|task| format!("{}:{}", task.id, task.status.as_str()))
                    .collect::<Vec<_>>();
                return Err(ToolError::Execution(format!(
                    "unfinished_plan: complete or remove unfinished tasks before exit ({})",
                    incomplete.join(", ")
                )));
            }
        } else if plan_revision.is_some() {
            return Err(ToolError::Execution(
                "planRevision was supplied but this run has no Plan Board".into(),
            ));
        }
        if self
            .coordination
            .run_state(&context.conversation_id, &context.run_id)
            .map_err(|error| ToolError::Execution(error.to_string()))?
            .transfers()
            .iter()
            .any(|record| record.status == TransferStatus::Running)
        {
            return Err(ToolError::Execution(
                "cannot exit while a transfer is still running".into(),
            ));
        }
        let exit = self
            .coordination
            .record_exit(
                &context.conversation_id,
                &context.run_id,
                ExitRecord {
                    status,
                    summary: summary.clone(),
                    evidence,
                    remaining_gaps,
                    plan_revision: board.as_ref().map(PlanBoard::revision).or(plan_revision),
                    transfer_count: 0,
                    completed_at: now_millis(),
                },
            )
            .map_err(|error| ToolError::Execution(error.to_string()))?;
        let state = self
            .coordination
            .run_state(&context.conversation_id, &context.run_id)
            .map_err(|error| ToolError::Execution(error.to_string()))?;
        let structured = json!({
            "exit": exit,
            "plan": board.as_ref().map(PlanBoard::summary),
            "transfers": state.transfers(),
        });
        Ok(ToolResult {
            content: summary,
            is_error: false,
            execution_id: None,
            structured: Some(structured),
            terminate: true,
            images: Vec::new(),
        })
    }
}

fn object_schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn task_status_schema() -> Value {
    json!({
        "type": "string",
        "enum": ["pending", "in_progress", "completed"],
    })
}

pub fn write_todos_tool_spec() -> ToolSpec {
    ToolSpec {
        name: WRITE_TODOS_TOOL_NAME.into(),
        description: "Create or replace the current run's durable Plan Board. At most one task may be in_progress; blockedBy must reference existing task ids and form an acyclic graph.".into(),
        parameters: object_schema(
            json!({
                "todos": {
                    "type": "array",
                    "maxItems": MAX_TASKS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string", "minLength": 1, "maxLength": 64 },
                            "subject": { "type": "string", "minLength": 1, "maxLength": 512 },
                            "content": { "type": "string", "minLength": 1, "maxLength": 512 },
                            "description": { "type": "string", "maxLength": 16000 },
                            "status": task_status_schema(),
                            "activeForm": { "type": "string", "maxLength": 512 },
                            "owner": { "type": "string", "maxLength": 128 },
                            "blockedBy": {
                                "type": "array",
                                "items": { "type": "string" },
                                "maxItems": MAX_TASKS
                            },
                            "metadata": { "type": "object" }
                        },
                        "anyOf": [
                            { "required": ["subject"] },
                            { "required": ["content"] }
                        ],
                        "additionalProperties": false
                    }
                }
            }),
            &["todos"],
        ),
        output_schema: None,
    }
}

pub fn task_create_tool_spec() -> ToolSpec {
    ToolSpec {
        name: TASK_CREATE_TOOL_NAME.into(),
        description: "Append one pending task to the current run's durable Plan Board.".into(),
        parameters: object_schema(
            json!({
                "subject": { "type": "string", "minLength": 1, "maxLength": 512 },
                "description": { "type": "string", "maxLength": 16000 },
                "activeForm": { "type": "string", "maxLength": 512 },
                "owner": { "type": "string", "maxLength": 128 },
                "blockedBy": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": MAX_TASKS
                },
                "metadata": { "type": "object" }
            }),
            &["subject"],
        ),
        output_schema: None,
    }
}

pub fn task_get_tool_spec() -> ToolSpec {
    ToolSpec {
        name: TASK_GET_TOOL_NAME.into(),
        description: "Read one task from the current run's Plan Board.".into(),
        parameters: object_schema(
            json!({
                "taskId": { "type": "string", "minLength": 1, "maxLength": 64 }
            }),
            &["taskId"],
        ),
        output_schema: None,
    }
}

pub fn task_update_tool_spec() -> ToolSpec {
    ToolSpec {
        name: TASK_UPDATE_TOOL_NAME.into(),
        description: "Update, reprioritize, block, or remove a task in the current run's Plan Board. Completing or starting a task requires all blockedBy tasks to be completed.".into(),
        parameters: object_schema(
            json!({
                "taskId": { "type": "string", "minLength": 1, "maxLength": 64 },
                "subject": { "type": "string", "minLength": 1, "maxLength": 512 },
                "description": { "type": "string", "maxLength": 16000 },
                "activeForm": { "type": "string", "maxLength": 512 },
                "owner": { "type": "string", "maxLength": 128 },
                "status": task_status_schema(),
                "addBlockedBy": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": MAX_TASKS
                },
                "removeBlockedBy": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": MAX_TASKS
                },
                "metadata": { "type": "object" },
                "delete": { "type": "boolean" }
            }),
            &["taskId"],
        ),
        output_schema: None,
    }
}

pub fn task_list_tool_spec() -> ToolSpec {
    ToolSpec {
        name: TASK_LIST_TOOL_NAME.into(),
        description:
            "List tasks from the current run's Plan Board, optionally filtered by status or owner."
                .into(),
        parameters: object_schema(
            json!({
                "status": task_status_schema(),
                "owner": { "type": "string", "maxLength": 128 }
            }),
            &[],
        ),
        output_schema: None,
    }
}

pub fn transfer_tool_spec() -> ToolSpec {
    ToolSpec {
        name: TRANSFER_TOOL_NAME.into(),
        description: "Transfer one self-contained specialist objective to an isolated child agent. The child cannot see parent history, so include scope, inputs, expected outputs, artifacts, and constraints. Accepts either `specialist` or the original `agent_name` field.".into(),
        parameters: object_schema(
            json!({
                "specialist": { "type": "string", "minLength": 1, "maxLength": 128 },
                "agent_name": { "type": "string", "minLength": 1, "maxLength": 128 },
                "objective": { "type": "string", "minLength": 1 },
                "description": { "type": "string", "minLength": 1 },
                "scope": {
                    "oneOf": [
                        { "type": "string" },
                        { "type": "array", "items": { "type": "string" } }
                    ]
                },
                "inputs": {},
                "expected_outputs": { "type": "array" },
                "parent_artifacts": { "type": "array" },
                "engagement_id": { "type": "string" },
                "constraints": {
                    "type": "array",
                    "items": { "type": "string" }
                }
            }),
            &[],
        )
        .as_object_mut()
        .map(|schema| {
            schema.insert(
                "anyOf".into(),
                json!([
                    {
                        "required": ["specialist"],
                        "anyOf": [
                            { "required": ["objective"] },
                            { "required": ["description"] }
                        ]
                    },
                    {
                        "required": ["agent_name"],
                        "anyOf": [
                            { "required": ["objective"] },
                            { "required": ["description"] }
                        ]
                    }
                ]),
            );
            Value::Object(schema.clone())
        })
        .expect("object schema"),
        output_schema: None,
    }
}

pub fn exit_tool_spec() -> ToolSpec {
    let mut parameters = object_schema(
        json!({
            "status": {
                "type": "string",
                "enum": ["completed", "blocked", "needs_input"]
            },
            "summary": { "type": "string", "minLength": 1, "maxLength": MAX_EXIT_SUMMARY_CHARS },
            "final_result": { "type": "string", "minLength": 1, "maxLength": MAX_EXIT_SUMMARY_CHARS },
            "evidence": { "type": "array", "maxItems": MAX_TASKS },
            "remainingGaps": {
                "type": "array",
                "items": { "type": "string" },
                "maxItems": MAX_TASKS
            },
            "planRevision": { "type": "integer", "minimum": 0 }
        }),
        &[],
    );
    if let Some(schema) = parameters.as_object_mut() {
        schema.insert(
            "anyOf".into(),
            json!([
                { "required": ["status", "summary"] },
                { "required": ["final_result"] }
            ]),
        );
    }
    ToolSpec {
        name: EXIT_TOOL_NAME.into(),
        description: "Finalize the current orchestration run. In plan_execute mode the current run's Plan Board must be non-empty and every task must be completed. The summary is used as the final user-visible answer.".into(),
        parameters,
        output_schema: None,
    }
}

pub fn plan_board_tool_specs() -> Vec<ToolSpec> {
    vec![
        write_todos_tool_spec(),
        task_create_tool_spec(),
        task_get_tool_spec(),
        task_update_tool_spec(),
        task_list_tool_spec(),
    ]
}

pub fn orchestration_tool_specs(mode: &str) -> Vec<ToolSpec> {
    match mode {
        "deep" => {
            let mut tools = plan_board_tool_specs();
            tools.push(subagent_tool_spec());
            tools.push(task_tool_spec());
            tools
        }
        "plan_execute" => {
            let mut tools = plan_board_tool_specs();
            tools.push(subagent_tool_spec());
            tools.push(task_tool_spec());
            tools.push(exit_tool_spec());
            tools
        }
        "supervisor" => {
            vec![transfer_tool_spec(), exit_tool_spec()]
        }
        _ => Vec::new(),
    }
}

pub fn validate_orchestration_tool_allowlist(
    mode: &str,
    allowed: &HashSet<String>,
) -> Result<(), String> {
    let permits = |name: &str| allowed.contains(name);
    match mode {
        "deep" | "plan_execute" => {
            if !permits(SUBAGENT_TOOL_NAME) && !permits(TASK_TOOL_NAME) {
                return Err(format!(
                    "orchestration mode '{mode}' requires role tools to allow '{SUBAGENT_TOOL_NAME}' or '{TASK_TOOL_NAME}'"
                ));
            }
            if !permits(WRITE_TODOS_TOOL_NAME)
                && !(permits(TASK_CREATE_TOOL_NAME) && permits(TASK_UPDATE_TOOL_NAME))
            {
                return Err(format!(
                    "orchestration mode '{mode}' requires role tools to allow '{WRITE_TODOS_TOOL_NAME}' or both '{TASK_CREATE_TOOL_NAME}' and '{TASK_UPDATE_TOOL_NAME}'"
                ));
            }
            if mode == "plan_execute" && !permits(EXIT_TOOL_NAME) {
                return Err(format!(
                    "orchestration mode '{mode}' requires role tools to allow '{EXIT_TOOL_NAME}'"
                ));
            }
        }
        "supervisor" => {
            if !permits(TRANSFER_TOOL_NAME) {
                return Err(format!(
                    "orchestration mode '{mode}' requires role tools to allow '{TRANSFER_TOOL_NAME}'"
                ));
            }
            if !permits(EXIT_TOOL_NAME) {
                return Err(format!(
                    "orchestration mode '{mode}' requires role tools to allow '{EXIT_TOOL_NAME}'"
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn is_orchestration_control_tool(name: &str) -> bool {
    PLAN_BOARD_TOOL_NAMES.contains(&name)
        || matches!(name, TRANSFER_TOOL_NAME | EXIT_TOOL_NAME)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, OnceLock};

    use agent_core::{ModelSpec, RunRequest, SpecialistSpec, StopReason};
    use agent_provider::ModelStreamEvent;
    use agent_provider::testing::ScriptedProvider;
    use agent_session::InMemorySessionStore;
    use agent_tools::ToolRegistry;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::subagent::run_to_completion;
    use crate::{AgentRuntime, SubagentTool};

    fn context(run_id: &str, conversation_id: &str, orchestration: Option<&str>) -> ToolContext {
        ToolContext {
            run_id: run_id.into(),
            conversation_id: conversation_id.into(),
            resource_conversation_id: None,
            call_id: "call-1".into(),
            execution_id: format!("{run_id}:call-1"),
            cancel: CancellationToken::new(),
            session_entry_id: Some("call-1".into()),
            events: None,
            model: Some(ModelSpec::new("scripted", "test")),
            tools: None,
            orchestration: orchestration.map(str::to_owned),
            orchestration_requires_plan: true,
            specialists: Vec::new(),
            owner_user_id: None,
            project_id: None,
            task_call_budget: None,
        }
    }

    fn call(name: &str, arguments: Value) -> ToolCall {
        ToolCall {
            id: "call-1".into(),
            name: name.into(),
            arguments,
            provider_id: None,
        }
    }

    async fn execute(
        tool: &dyn ToolExecutor,
        name: &str,
        arguments: Value,
        context: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        tool.execute(call(name, arguments), context).await
    }

    fn structured(result: &ToolResult) -> &Value {
        result.structured.as_ref().expect("structured payload")
    }

    #[test]
    fn storage_components_cannot_collide_with_escaped_conversation_ids() {
        let slash = safe_component("conversation/with/slashes").expect("slash component");
        let escaped = safe_component("conversation_2fwith_2fslashes").expect("escaped component");
        assert_ne!(slash, escaped);
        assert!(!slash.contains('/'));
        assert!(!escaped.contains('/'));
        assert_eq!(safe_component("a_b").expect("underscore"), "a_5fb");
    }

    #[tokio::test]
    async fn plan_board_enforces_dependencies_and_single_active_task() {
        let service = CoordinationService::in_memory();
        let tool = PlanBoardTool::new(service.clone());
        let ctx = context("run-1", "conversation-1", Some("plan_execute"));

        let created = execute(
            &tool,
            WRITE_TODOS_TOOL_NAME,
            json!({
                "todos": [
                    { "id": "1", "subject": "Enumerate", "status": "completed" },
                    { "id": "2", "subject": "Verify", "status": "in_progress", "blockedBy": ["1"] },
                    { "id": "3", "subject": "Report", "status": "pending", "blockedBy": ["2"] }
                ]
            }),
            ctx.clone(),
        )
        .await
        .expect("write todos");
        assert_eq!(structured(&created)["plan"]["total"], 3);
        assert_eq!(structured(&created)["plan"]["completed"], 1);

        let second_active = execute(
            &tool,
            TASK_UPDATE_TOOL_NAME,
            json!({ "taskId": "3", "status": "in_progress" }),
            ctx.clone(),
        )
        .await
        .expect_err("second in-progress task must fail");
        assert!(
            second_active
                .to_string()
                .contains("at most one in_progress")
        );

        let blocked_complete = execute(
            &tool,
            TASK_UPDATE_TOOL_NAME,
            json!({ "taskId": "3", "status": "completed" }),
            ctx.clone(),
        )
        .await
        .expect_err("blocked task must not complete");
        assert!(blocked_complete.to_string().contains("cannot be completed"));

        let cycle = execute(
            &tool,
            TASK_UPDATE_TOOL_NAME,
            json!({ "taskId": "1", "addBlockedBy": ["3"] }),
            ctx.clone(),
        )
        .await
        .expect_err("cycle must be rejected");
        assert!(cycle.to_string().contains("cycle"));

        execute(
            &tool,
            TASK_UPDATE_TOOL_NAME,
            json!({ "taskId": "2", "status": "completed" }),
            ctx.clone(),
        )
        .await
        .expect("complete task 2");
        let completed = execute(
            &tool,
            TASK_UPDATE_TOOL_NAME,
            json!({ "taskId": "3", "status": "completed" }),
            ctx,
        )
        .await
        .expect("complete task 3");
        assert_eq!(structured(&completed)["plan"]["allCompleted"], true);
    }

    #[tokio::test]
    async fn plan_board_persists_and_starts_fresh_for_each_run() {
        let directory = tempfile::tempdir().expect("tempdir");
        let service = CoordinationService::new(directory.path());
        let tool = PlanBoardTool::new(service.clone());
        let first = context("run-1", "conversation-1", Some("plan_execute"));

        execute(
            &tool,
            TASK_CREATE_TOOL_NAME,
            json!({ "subject": "First task", "activeForm": "Doing first task" }),
            first,
        )
        .await
        .expect("create task");
        let path = directory
            .path()
            .join("conversation-1")
            .join("plan-board.json");
        assert!(path.exists());
        let persisted: PlanBoard =
            serde_json::from_slice(&std::fs::read(&path).expect("read board"))
                .expect("decode board");
        assert_eq!(persisted.tasks().len(), 1);
        assert_eq!(persisted.tasks()[0].subject(), "First task");

        let reloaded = CoordinationService::new(directory.path())
            .plan_board("conversation-1")
            .expect("reload")
            .expect("board");
        assert_eq!(reloaded.run_id(), "run-1");

        let second = context("run-2", "conversation-1", Some("plan_execute"));
        let stale_update = execute(
            &tool,
            TASK_UPDATE_TOOL_NAME,
            json!({ "taskId": "1", "status": "completed" }),
            second.clone(),
        )
        .await
        .expect_err("old-run board must not be mutable by a new run");
        assert!(stale_update.to_string().contains("belongs to run"));

        let replacement = execute(
            &tool,
            WRITE_TODOS_TOOL_NAME,
            json!({ "todos": [{ "subject": "Second run task", "status": "completed" }] }),
            second,
        )
        .await
        .expect("replace");
        assert_eq!(structured(&replacement)["plan"]["runId"], "run-2");
        assert_eq!(structured(&replacement)["plan"]["total"], 1);
    }

    #[tokio::test]
    async fn exit_requires_a_complete_plan_and_can_only_record_once() {
        let service = CoordinationService::in_memory();
        let plan = PlanBoardTool::new(service.clone());
        let exit = ExitTool::new(service.clone());
        let ctx = context("run-1", "conversation-1", Some("plan_execute"));

        let no_plan = execute(
            &exit,
            EXIT_TOOL_NAME,
            json!({ "status": "completed", "summary": "done" }),
            ctx.clone(),
        )
        .await
        .expect_err("plan is required");
        assert!(no_plan.to_string().contains("requires a Plan Board"));

        execute(
            &plan,
            WRITE_TODOS_TOOL_NAME,
            json!({ "todos": [{ "id": "1", "subject": "Verify" }] }),
            ctx.clone(),
        )
        .await
        .expect("write");
        let unfinished = execute(
            &exit,
            EXIT_TOOL_NAME,
            json!({ "status": "completed", "summary": "done" }),
            ctx.clone(),
        )
        .await
        .expect_err("unfinished plan must fail");
        assert!(unfinished.to_string().contains("unfinished_plan"));

        let completed = execute(
            &plan,
            TASK_UPDATE_TOOL_NAME,
            json!({ "taskId": "1", "status": "completed" }),
            ctx.clone(),
        )
        .await
        .expect("complete");
        let revision = structured(&completed)["plan"]["revision"]
            .as_u64()
            .expect("revision");
        let stale = execute(
            &exit,
            EXIT_TOOL_NAME,
            json!({
                "status": "completed",
                "summary": "stale",
                "planRevision": 0
            }),
            ctx.clone(),
        )
        .await
        .expect_err("stale plan revision must fail");
        assert!(stale.to_string().contains("stale planRevision"));
        let exited = execute(
            &exit,
            EXIT_TOOL_NAME,
            json!({
                "status": "completed",
                "summary": "verified",
                "evidence": [{ "path": "evidence.txt" }],
                "planRevision": revision
            }),
            ctx.clone(),
        )
        .await
        .expect("exit");
        assert!(exited.terminate);
        assert_eq!(exited.content, "verified");
        assert_eq!(structured(&exited)["exit"]["status"], "completed");

        let duplicate = execute(
            &exit,
            EXIT_TOOL_NAME,
            json!({ "status": "completed", "summary": "again" }),
            ctx,
        )
        .await
        .expect_err("duplicate exit must fail");
        assert!(duplicate.to_string().contains("already been recorded"));
    }

    #[tokio::test]
    async fn blocked_exit_preserves_an_unfinished_plan_with_gaps() {
        let service = CoordinationService::in_memory();
        let plan = PlanBoardTool::new(service.clone());
        let exit = ExitTool::new(service);
        let ctx = context("run-blocked", "conversation-blocked", Some("plan_execute"));

        execute(
            &plan,
            WRITE_TODOS_TOOL_NAME,
            json!({ "todos": [{ "id": "1", "subject": "Verify", "status": "in_progress" }] }),
            ctx.clone(),
        )
        .await
        .expect("write");
        let missing_gaps = execute(
            &exit,
            EXIT_TOOL_NAME,
            json!({ "status": "blocked", "summary": "blocked" }),
            ctx.clone(),
        )
        .await
        .expect_err("blocked exit requires gaps");
        assert!(missing_gaps.to_string().contains("remainingGaps"));

        let exited = execute(
            &exit,
            EXIT_TOOL_NAME,
            json!({
                "status": "blocked",
                "summary": "blocked on missing credentials",
                "remainingGaps": ["credential was not supplied"]
            }),
            ctx,
        )
        .await
        .expect("blocked exit");
        assert!(exited.terminate);
        assert_eq!(exited.content, "blocked on missing credentials");
        assert_eq!(structured(&exited)["exit"]["status"], "blocked");
        assert_eq!(structured(&exited)["plan"]["total"], 1);
        assert_eq!(structured(&exited)["plan"]["inProgress"], 1);
    }

    #[tokio::test]
    async fn exit_is_rejected_outside_terminal_orchestration_modes() {
        let service = CoordinationService::in_memory();
        let exit = ExitTool::new(service);
        let ctx = context("run-single", "conversation-single", None);
        let error = execute(
            &exit,
            EXIT_TOOL_NAME,
            json!({ "status": "completed", "summary": "done" }),
            ctx,
        )
        .await
        .expect_err("single mode must not use exit");
        assert!(error.to_string().contains("plan_execute or supervisor"));
    }

    #[tokio::test]
    async fn transfer_uses_real_subagent_and_records_lifecycle() {
        let provider = Arc::new(ScriptedProvider::new(vec![vec![
            ModelStreamEvent::TextDelta("specialist result".into()),
            ModelStreamEvent::Finished {
                stop_reason: StopReason::EndTurn,
                usage: None,
            },
        ]]));
        let runtime = AgentRuntime::new(
            provider,
            Arc::new(ToolRegistry::new()),
            Arc::new(InMemorySessionStore::new()),
        );
        let slot = Arc::new(OnceLock::new());
        assert!(slot.set(runtime).is_ok(), "runtime slot should be empty");
        let subagent = Arc::new(
            SubagentTool::new(slot, ModelSpec::new("scripted", "test"))
                .with_specialists(vec![SpecialistSpec {
                    id: "recon".into(),
                    description: "Inspect supplied artifacts".into(),
                    instruction: "Inspect the supplied artifact and report verified findings."
                        .into(),
                    tools: None,
                    max_turns: None,
                }])
                .with_max_turns(2),
        );
        let service = CoordinationService::in_memory();
        let transfer = TransferTool::new(subagent, service.clone());
        let ctx = context(
            "run-supervisor",
            "conversation-supervisor",
            Some("supervisor"),
        );

        let result = execute(
            &transfer,
            TRANSFER_TOOL_NAME,
            json!({
                "specialist": "recon",
                "objective": "Inspect the supplied artifact",
                "scope": ["artifact"],
                "expected_outputs": ["findings"]
            }),
            ctx,
        )
        .await
        .expect("transfer");
        assert_eq!(result.content, "specialist result");
        assert_eq!(structured(&result)["transfer"]["status"], "completed");

        let state = service
            .run_state("conversation-supervisor", "run-supervisor")
            .expect("state");
        assert_eq!(state.transfers().len(), 1);
        assert_eq!(state.transfers()[0].status(), TransferStatus::Completed);
        assert_eq!(state.transfers()[0].id(), "transfer-1");
    }

    #[tokio::test]
    async fn transfer_failure_persists_failed_state() {
        let slot = Arc::new(OnceLock::new());
        let subagent = Arc::new(
            SubagentTool::new(slot, ModelSpec::new("scripted", "test"))
                .with_specialists(vec![SpecialistSpec {
                    id: "recon".into(),
                    description: "Inspect supplied artifacts".into(),
                    instruction: "Inspect the supplied artifact and report verified findings."
                        .into(),
                    tools: None,
                    max_turns: None,
                }])
                .with_max_turns(2),
        );
        let service = CoordinationService::in_memory();
        let transfer = TransferTool::new(subagent, service.clone());
        let ctx = context(
            "run-failed-transfer",
            "conversation-failed",
            Some("supervisor"),
        );

        let error = execute(
            &transfer,
            TRANSFER_TOOL_NAME,
            json!({
                "specialist": "recon",
                "objective": "Inspect the supplied artifact"
            }),
            ctx,
        )
        .await
        .expect_err("uninitialized child runtime must fail");
        assert!(error.to_string().contains("not been initialized"));

        let state = service
            .run_state("conversation-failed", "run-failed-transfer")
            .expect("state");
        assert_eq!(state.transfers().len(), 1);
        assert_eq!(state.transfers()[0].status(), TransferStatus::Failed);
    }

    #[tokio::test]
    async fn exit_waits_for_running_transfer_and_records_failed_transfers() {
        let service = CoordinationService::in_memory();
        let exit = ExitTool::new(service.clone());
        let ctx = context("run-waiting", "conversation-waiting", Some("supervisor"));
        service
            .begin_transfer(
                "conversation-waiting",
                "run-waiting",
                "call-1",
                "recon",
                "Inspect",
            )
            .expect("begin transfer");

        let blocked = execute(
            &exit,
            EXIT_TOOL_NAME,
            json!({ "status": "completed", "summary": "done" }),
            ctx.clone(),
        )
        .await
        .expect_err("running transfer must block exit");
        assert!(blocked.to_string().contains("transfer is still running"));

        service
            .fail_transfer(
                "conversation-waiting",
                "run-waiting",
                "call-1",
                "child failed",
            )
            .expect("fail transfer");
        let exited = execute(
            &exit,
            EXIT_TOOL_NAME,
            json!({ "status": "completed", "summary": "done" }),
            ctx,
        )
        .await
        .expect("failed transfer no longer blocks exit");
        assert_eq!(structured(&exited)["exit"]["transferCount"], 1);
        assert_eq!(structured(&exited)["transfers"][0]["status"], "failed");
    }

    #[tokio::test]
    async fn native_workflow_can_complete_only_through_exit() {
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                ModelStreamEvent::ToolCallDelta(agent_provider::ToolCallDelta {
                    index: 0,
                    id: Some("write-1".into()),
                    name: Some(WRITE_TODOS_TOOL_NAME.into()),
                    arguments_delta: json!({
                        "todos": [{ "id": "1", "subject": "Execute", "status": "completed" }]
                    })
                    .to_string(),
                }),
                ModelStreamEvent::Finished {
                    stop_reason: StopReason::ToolCalls,
                    usage: None,
                },
            ],
            vec![
                ModelStreamEvent::ToolCallDelta(agent_provider::ToolCallDelta {
                    index: 0,
                    id: Some("exit-1".into()),
                    name: Some(EXIT_TOOL_NAME.into()),
                    arguments_delta: json!({
                        "status": "completed",
                        "summary": "finished by exit"
                    })
                    .to_string(),
                }),
                ModelStreamEvent::Finished {
                    stop_reason: StopReason::ToolCalls,
                    usage: None,
                },
            ],
        ]));
        let coordination = CoordinationService::in_memory();
        let mut registry = ToolRegistry::new();
        let plan_tool: Arc<dyn ToolExecutor> = Arc::new(PlanBoardTool::new(coordination.clone()));
        for name in PLAN_BOARD_TOOL_NAMES {
            registry.register(*name, plan_tool.clone());
        }
        registry.register(
            EXIT_TOOL_NAME,
            Arc::new(ExitTool::new(coordination.clone())),
        );
        let runtime = AgentRuntime::new(
            provider,
            Arc::new(registry),
            Arc::new(InMemorySessionStore::new()),
        );
        let request = RunRequest::new(
            "run-workflow",
            "conversation-workflow",
            ModelSpec::new("scripted", "test"),
            "execute",
        )
        .with_orchestration_mode("plan_execute")
        .with_tools(orchestration_tool_specs("plan_execute"))
        .with_native_workflow(agent_core::NativeWorkflow {
            receipts: Vec::new(),
            resume_required: false,
            context: String::new(),
            completion_tool: EXIT_TOOL_NAME.into(),
            checkpoint_tool: Some(WRITE_TODOS_TOOL_NAME.into()),
            segment_seconds: 0,
            wrapup_prompt: Some("Call exit now.".into()),
            wrapup_turns: 2,
        });

        let outcome = run_to_completion(runtime.start(request))
            .await
            .expect("run");
        assert_eq!(outcome.stop_reason, StopReason::EndTurn);
        assert_eq!(outcome.response, "finished by exit");
        let exit = coordination
            .run_state("conversation-workflow", "run-workflow")
            .expect("state")
            .exit()
            .cloned()
            .expect("exit record");
        assert_eq!(exit.status, ExitStatus::Completed);
    }
}
