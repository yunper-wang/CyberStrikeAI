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
    Usage {
        usage: Usage,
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
