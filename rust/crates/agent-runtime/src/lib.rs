mod context;
mod evidence;
mod mission;
mod output_policy;
mod robustness;
mod runtime;
mod subagent;
mod task_spec;
mod virtual_tools;
mod workflow;

use std::sync::Arc;

use agent_core::{ApprovalDecision, Message, RunEvent, RuntimeError, Usage};
use agent_provider::ModelProvider;
use agent_session::SessionStore;
use agent_tools::ToolRegistry;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub use runtime::AgentRuntime;
pub use context::{
    CompactionResult, ContextCompactor, ModelSummarizingCompactor, SlidingWindowCompactor,
};
pub use evidence::{
    EvidenceRecord, EvidenceSource, EvidenceStore, EvidenceStoreError, InMemoryEvidenceStore,
    JsonlEvidenceStore,
};
pub use mission::{
    AcceptanceCriterion, CriterionStatus, CriterionVerdict, InMemoryMissionStore,
    JsonlMissionStore, Mission, MissionCheckpoint, MissionContract, MissionIteration,
    MissionResult, MissionReview, MissionSpec, MissionStatus, MissionStore, MissionStoreError,
    MissionWorkerResult,
};
pub use output_policy::ToolOutputPolicy;
pub use subagent::{SUBAGENT_TOOL_NAME, SubagentTool, subagent_tool_spec};
pub use task_spec::ScopedTaskSpec;
pub use virtual_tools::{
    CODEMODE_NAME, CodemodeCall, TOOL_SEARCH_NAME, codemode_spec, parse_codemode_calls,
    search_enabled, search_tools, tool_search_spec, visible_tools,
};
pub use workflow::{Workflow, WorkflowResult, WorkflowStep, WorkflowStepResult};

#[derive(Debug)]
pub(crate) enum RunCommand {
    Steer(Message),
    Cancel,
    Approval {
        execution_id: String,
        decision: ApprovalDecision,
    },
}

#[derive(Debug)]
pub struct RunControl {
    command_tx: mpsc::UnboundedSender<RunCommand>,
    cancel: CancellationToken,
}

impl RunControl {
    pub fn steer(&self, text: impl Into<String>) -> bool {
        self.command_tx
            .send(RunCommand::Steer(Message::user(text)))
            .is_ok()
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
        let _ = self.command_tx.send(RunCommand::Cancel);
    }

    pub fn approve(&self, execution_id: impl Into<String>) -> bool {
        self.resolve_approval(execution_id, ApprovalDecision::approved())
    }

    pub fn deny(
        &self,
        execution_id: impl Into<String>,
        reason: impl Into<String>,
    ) -> bool {
        self.resolve_approval(execution_id, ApprovalDecision::denied(reason))
    }

    pub fn resolve_approval(
        &self,
        execution_id: impl Into<String>,
        decision: ApprovalDecision,
    ) -> bool {
        self.command_tx
            .send(RunCommand::Approval {
                execution_id: execution_id.into(),
                decision,
            })
            .is_ok()
    }
}

pub struct RunHandle {
    pub events: mpsc::Receiver<RunEvent>,
    pub control: RunControl,
    pub join: JoinHandle<Result<RunOutcome, RuntimeError>>,
}

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub response: String,
    pub history: Vec<Message>,
    pub usage: Usage,
    pub stop_reason: agent_core::StopReason,
    pub turns: u32,
}

pub fn runtime_with(
    provider: Arc<dyn ModelProvider>,
    tools: Arc<ToolRegistry>,
    sessions: Arc<dyn SessionStore>,
) -> AgentRuntime {
    AgentRuntime::new(provider, tools, sessions)
}
