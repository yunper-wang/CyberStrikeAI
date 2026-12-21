use std::sync::{Arc, Mutex};

use agent_core::{
    ModelSpec, Role, RunEvent, RunRequest, StopReason, ToolCall, ToolContext, ToolResult, ToolSpec,
};
use agent_provider::testing::RecordingScriptedProvider;
use agent_provider::{
    ModelProvider, ModelRequest, ModelStream, ModelStreamEvent, ProviderError, ToolCallDelta,
};
use agent_runtime::{
    AcceptanceCriterion, AgentRuntime, EvidenceStore, InMemoryEvidenceStore, InMemoryMissionStore,
    JsonlEvidenceStore, JsonlMissionStore, Mission, MissionSpec, MissionStatus, MissionStore,
};
use agent_session::InMemorySessionStore;
use agent_tools::{InMemoryToolExecutionStore, ToolError, ToolRegistry};
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

struct FailAfterCalls {
    inner: RecordingScriptedProvider,
    remaining: Mutex<usize>,
}

#[async_trait]
impl ModelProvider for FailAfterCalls {
    async fn stream(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ModelStream, ProviderError> {
        {
            let mut remaining = self.remaining.lock().unwrap();
            if *remaining == 0 {
                return Err(ProviderError::Unsupported(
                    "simulated interruption before reviewer".into(),
                ));
            }
            *remaining -= 1;
        }
        self.inner.stream(request, cancel).await
    }
}

fn model() -> ModelSpec {
    ModelSpec::new("scripted", "test")
}

fn final_answer(text: &str) -> Vec<ModelStreamEvent> {
    vec![
        ModelStreamEvent::TextDelta(text.into()),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::EndTurn,
            usage: None,
        },
    ]
}

fn tool_call(id: &str, name: &str, arguments: Value) -> Vec<ModelStreamEvent> {
    vec![
        ModelStreamEvent::ToolCallDelta(ToolCallDelta {
            index: 0,
            id: Some(id.into()),
            name: Some(name.into()),
            arguments_delta: arguments.to_string(),
        }),
        ModelStreamEvent::Finished {
            stop_reason: StopReason::ToolCalls,
            usage: None,
        },
    ]
}

fn echo_spec() -> ToolSpec {
    ToolSpec {
        name: "echo".into(),
        description: "Return the supplied text as direct evidence.".into(),
        parameters: json!({
            "type": "object",
            "properties": { "text": { "type": "string" } },
            "required": ["text"]
        }),
        output_schema: None,
    }
}

fn echo_registry() -> ToolRegistry {
    let mut tools = ToolRegistry::new();
    tools.register_fn("echo", |call: ToolCall, _context: ToolContext| async move {
        let text = call
            .arguments
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Ok::<ToolResult, ToolError>(ToolResult::ok(text))
    });
    tools
}

async fn collect_terminal_events(
    mut events: tokio::sync::mpsc::Receiver<RunEvent>,
) -> Vec<RunEvent> {
    let mut collected = Vec::new();
    while let Some(event) = events.recv().await {
        let terminal = matches!(
            event,
            RunEvent::RunFinished { .. } | RunEvent::RunFailed { .. }
        );
        collected.push(event);
        if terminal {
            break;
        }
    }
    collected
}

#[tokio::test]
async fn evidence_store_records_tool_results_once_across_idempotent_reuse() {
    let provider = Arc::new(RecordingScriptedProvider::new(vec![
        tool_call("call-1", "echo", json!({ "text": "direct observation" })),
        final_answer("first"),
        tool_call("call-1", "echo", json!({ "text": "direct observation" })),
        final_answer("second"),
    ]));
    let evidence = Arc::new(InMemoryEvidenceStore::new());
    let execution_store = Arc::new(InMemoryToolExecutionStore::new());
    let runtime = AgentRuntime::new(
        provider,
        Arc::new(echo_registry()),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_tool_output_policy(agent_runtime::ToolOutputPolicy::new())
    .with_execution_store(execution_store)
    .with_evidence_store(evidence.clone());

    for (index, conversation) in ["conv-1", "conv-2"].into_iter().enumerate() {
        let request = RunRequest::new("run-evidence", conversation, model(), "probe")
            .with_tools(vec![echo_spec()]);
        let handle = runtime.start(request);
        let _control = handle.control;
        let events = collect_terminal_events(handle.events).await;
        handle.join.await.unwrap().unwrap();
        let recorded = events.iter().any(|event| {
            matches!(
                event,
                RunEvent::EvidenceRecorded { evidence_id, .. }
                    if evidence_id == "run-evidence:call-1"
            )
        });
        assert_eq!(recorded, index == 0);
    }

    let records = evidence.list().await.unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, "run-evidence:call-1");
    assert_eq!(records[0].content, "direct observation");
    assert_eq!(records[0].tool_name, "echo");
}

#[tokio::test]
async fn mission_repairs_failed_criterion_and_verifies_with_real_evidence() {
    let evidence_id = "mission-demo:worker:1:tool-1";
    let reviewer_one = json!({
        "verdicts": [{
            "criterion_id": "c1",
            "verdict": "unmet",
            "evidence_ids": [],
            "reason": "The first answer did not connect the observation to the criterion."
        }]
    });
    let reviewer_two = json!({
        "verdicts": [{
            "criterion_id": "c1",
            "verdict": "met",
            "evidence_ids": [evidence_id],
            "reason": "The cited tool observation directly supports the criterion."
        }]
    });
    let provider = Arc::new(RecordingScriptedProvider::new(vec![
        tool_call(
            "tool-1",
            "echo",
            json!({ "text": "observed condition is true" }),
        ),
        final_answer("Initial claim without a clear citation."),
        final_answer(&reviewer_one.to_string()),
        final_answer("Repaired claim citing tool-1."),
        final_answer(&reviewer_two.to_string()),
    ]));
    let evidence = Arc::new(InMemoryEvidenceStore::new());
    let runtime = AgentRuntime::new(
        provider.clone(),
        Arc::new(echo_registry()),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_evidence_store(evidence);
    let spec = MissionSpec::new("mission-demo", "Verify the condition", model())
        .with_criteria(vec![AcceptanceCriterion::new(
            "c1",
            "The real tool observation proves the required condition",
        )])
        .with_tools(vec![echo_spec()])
        .with_max_repair_rounds(1);

    let result = Mission::new(spec).run(&runtime).await.unwrap();

    assert_eq!(result.status, MissionStatus::Verified);
    assert!(result.verified());
    assert_eq!(result.iterations.len(), 2);
    assert_eq!(result.evidence_ids, vec![evidence_id.to_owned()]);
    assert_eq!(
        result.iterations[1].review.verdicts[0].evidence_ids,
        vec![evidence_id.to_owned()]
    );
    let requests = provider.requests();
    assert_eq!(requests.len(), 5);
    let reviewer_request = &requests[2];
    assert!(
        reviewer_request
            .system_prompt
            .contains("independent verification agent")
    );
    assert!(reviewer_request.tools.is_empty());
    assert!(
        reviewer_request
            .messages
            .last()
            .is_some_and(|message| message.text().contains(evidence_id))
    );
    assert!(
        requests[3]
            .messages
            .last()
            .is_some_and(|message| message.text().contains("Repair round"))
    );
}

#[tokio::test]
async fn mission_repairs_a_reviewer_that_cites_invented_evidence() {
    let invalid = json!({
        "verdicts": [{
            "criterion_id": "c1",
            "verdict": "met",
            "evidence_ids": ["invented"],
            "reason": "The worker said so."
        }]
    });
    let repaired = json!({
        "verdicts": [{
            "criterion_id": "c1",
            "verdict": "unresolved",
            "evidence_ids": [],
            "reason": "No tool evidence exists for this claim."
        }]
    });
    let provider = Arc::new(RecordingScriptedProvider::new(vec![
        final_answer("Unsupported claim"),
        final_answer(&invalid.to_string()),
        final_answer(&repaired.to_string()),
    ]));
    let runtime = AgentRuntime::new(
        provider.clone(),
        Arc::new(ToolRegistry::new()),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_evidence_store(Arc::new(InMemoryEvidenceStore::new()));
    let spec = MissionSpec::new("mission-invalid-review", "Check a claim", model())
        .with_criteria(vec![AcceptanceCriterion::new(
            "c1",
            "Direct evidence exists",
        )])
        .with_max_repair_rounds(0)
        .with_max_review_attempts(2);

    let result = Mission::new(spec).run(&runtime).await.unwrap();

    assert_eq!(result.status, MissionStatus::NeedsAttention);
    assert!(!result.verified());
    assert_eq!(result.iterations[0].review.attempts, 2);
    assert_eq!(
        result.iterations[0].review.verdicts[0].status,
        agent_runtime::CriterionStatus::Unresolved
    );
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        requests[2]
            .messages
            .iter()
            .any(|message| message.role == Role::User
                && message.text().contains("unknown evidence id `invented`"))
    );
}

#[tokio::test]
async fn mission_resumes_from_checkpoint_without_rerunning_the_worker() {
    let directory = tempfile::tempdir().expect("tempdir");
    let evidence_path = directory.path().join("evidence.jsonl");
    let mission_path = directory.path().join("missions.jsonl");
    let evidence_one = Arc::new(JsonlEvidenceStore::open(&evidence_path).await.unwrap());
    let mission_store_one = JsonlMissionStore::open(&mission_path).await.unwrap();
    let provider_one = Arc::new(FailAfterCalls {
        inner: RecordingScriptedProvider::new(vec![
            tool_call("tool-1", "echo", json!({ "text": "persisted observation" })),
            final_answer("worker completed"),
        ]),
        remaining: Mutex::new(2),
    });
    let runtime_one = AgentRuntime::new(
        provider_one,
        Arc::new(echo_registry()),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_evidence_store(evidence_one);
    let spec = MissionSpec::new("mission-resume", "Resume safely", model())
        .with_criteria(vec![AcceptanceCriterion::new(
            "c1",
            "Evidence is persisted",
        )])
        .with_tools(vec![echo_spec()]);

    let failed = Mission::new(spec.clone())
        .run_with_store(&runtime_one, &mission_store_one)
        .await;
    assert!(failed.is_err());
    let checkpoint = mission_store_one
        .load("mission-resume")
        .await
        .unwrap()
        .expect("checkpoint");
    assert_eq!(checkpoint.status, MissionStatus::Running);
    assert!(checkpoint.pending_worker.is_some());

    let evidence_two = Arc::new(JsonlEvidenceStore::open(&evidence_path).await.unwrap());
    let mission_store_two = JsonlMissionStore::open(&mission_path).await.unwrap();
    let worker_evidence_id = "mission-resume:worker:1:tool-1";
    let reviewer = json!({
        "verdicts": [{
            "criterion_id": "c1",
            "verdict": "met",
            "evidence_ids": [worker_evidence_id],
            "reason": "Persistent evidence supports the criterion."
        }]
    });
    let provider_two = Arc::new(RecordingScriptedProvider::new(vec![final_answer(
        &reviewer.to_string(),
    )]));
    let runtime_two = AgentRuntime::new(
        provider_two.clone(),
        Arc::new(ToolRegistry::new()),
        Arc::new(InMemorySessionStore::new()),
    )
    .with_evidence_store(evidence_two.clone());

    let result = Mission::new(spec)
        .run_with_store(&runtime_two, &mission_store_two)
        .await
        .unwrap();

    assert!(result.verified());
    assert_eq!(provider_two.calls(), 1);
    assert_eq!(result.evidence_ids, vec![worker_evidence_id.to_owned()]);
    assert_eq!(evidence_two.list().await.unwrap().len(), 1);
    assert_eq!(
        mission_store_two
            .load("mission-resume")
            .await
            .unwrap()
            .unwrap()
            .status,
        MissionStatus::Verified
    );
}

#[tokio::test]
async fn in_memory_mission_store_keeps_the_latest_checkpoint() {
    let store = InMemoryMissionStore::new();
    let spec = MissionSpec::new("m", "objective", model())
        .with_criteria(vec![AcceptanceCriterion::new("c1", "done")]);
    let mut checkpoint = agent_runtime::MissionCheckpoint {
        version: 1,
        contract: agent_runtime::MissionContract {
            mission_id: spec.mission_id.clone(),
            objective: spec.objective.clone(),
            criteria: spec.criteria.clone(),
            tools: Vec::new(),
            worker_system_prompt: spec.worker_system_prompt.clone(),
            reviewer_system_prompt: spec.reviewer_system_prompt.clone(),
            max_turns: spec.max_turns,
            max_repair_rounds: spec.max_repair_rounds,
            max_review_attempts: spec.max_review_attempts,
        },
        status: MissionStatus::Running,
        updated_at_ms: 1,
        iterations: Vec::new(),
        pending_worker: None,
        final_review: None,
        total_usage: Default::default(),
    };
    store.save(&checkpoint).await.unwrap();
    checkpoint.status = MissionStatus::NeedsAttention;
    store.save(&checkpoint).await.unwrap();
    assert_eq!(
        store.load("m").await.unwrap().unwrap().status,
        MissionStatus::NeedsAttention
    );
}
