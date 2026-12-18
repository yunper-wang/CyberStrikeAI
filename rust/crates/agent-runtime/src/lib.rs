mod runtime;

use std::sync::Arc;

use agent_core::{Message, RunEvent, RuntimeError, Usage};
use agent_provider::ModelProvider;
use agent_session::SessionStore;
use agent_tools::ToolRegistry;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub use runtime::AgentRuntime;

#[derive(Debug)]
pub(crate) enum RunCommand {
    Steer(Message),
    Cancel,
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
