use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{Message, ToolCall, ToolResult, Usage};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    ToolCalls,
    MaxTurns,
    Cancelled,
    MaxTokens,
    StopSequence,
    Yielded,
    Incomplete,
    Other(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunEvent {
    RunStarted {
        run_id: String,
    },
    TurnStarted {
        turn: u32,
    },
    TextDelta {
        turn: u32,
        text: String,
    },
    ThinkingDelta {
        turn: u32,
        text: String,
    },
    /// First tool-call argument delta of a turn: the model has started
    /// generating a tool call, which can take minutes for large arguments.
    /// Emitted once per turn so UIs can show progress instead of silence.
    ToolCallDeltaStarted {
        turn: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    ToolCallRequested {
        call: ToolCall,
    },
    ToolApprovalRequested {
        execution_id: String,
        call: ToolCall,
    },
    ToolApprovalResolved {
        execution_id: String,
        approved: bool,
        reason: Option<String>,
    },
    ToolExecutionStarted {
        call_id: String,
        execution_id: String,
        name: String,
    },
    ToolExecutionReused {
        call_id: String,
        result: ToolResult,
    },
    ToolExecutionFinished {
        call_id: String,
        result: ToolResult,
    },
    ToolProgress {
        call_id: String,
        execution_id: String,
        tool_name: String,
        message: String,
    },
    EvidenceRecorded {
        evidence_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        execution_id: Option<String>,
        tool_name: String,
        is_error: bool,
    },
    Usage {
        usage: Usage,
    },
    ModelRetry {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        error: String,
    },
    ModelFailover {
        from_model: String,
        to_model: String,
        from_index: usize,
        to_index: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_channel_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_channel_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_channel_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_channel_name: Option<String>,
        reason: String,
    },
    SegmentWrapupStart {
        max_turns: u32,
    },
    StepBudgetWarning {
        remaining_turns: u32,
    },
    ContextCompacted {
        original_messages: usize,
        compacted_messages: usize,
        summary: Option<String>,
    },
    TurnFinished {
        turn: u32,
        stop_reason: StopReason,
    },
    RunFinished {
        response: String,
        history: Vec<Message>,
        usage: Usage,
        stop_reason: StopReason,
    },
    RunFailed {
        error: String,
    },
}

#[derive(Clone)]
pub struct RunEventPublisher {
    callback: Arc<dyn Fn(RunEvent) + Send + Sync>,
}

impl RunEventPublisher {
    pub fn new(callback: impl Fn(RunEvent) + Send + Sync + 'static) -> Self {
        Self {
            callback: Arc::new(callback),
        }
    }

    pub fn publish(&self, event: RunEvent) {
        (self.callback)(event);
    }
}

impl fmt::Debug for RunEventPublisher {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RunEventPublisher")
    }
}
