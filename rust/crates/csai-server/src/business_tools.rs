use std::sync::Arc;

use agent_core::{ToolContext, ToolResult, ToolSpec};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;

use crate::assets::{Asset, AssetFilter};
use crate::auth::Session;
use crate::projects::{
    ProjectFact, ProjectFactEdge, normalize_fact_edge_confidence, normalize_fact_edge_type,
};
use crate::server::{ApiError, AppState, SharedState};
use crate::vulnerabilities::{Vulnerability, VulnerabilityFilter, VulnerabilityUpdate};

const BUSINESS_TOOL_NAMES: &[&str] = &[
    "record_vulnerability",
    "list_vulnerabilities",
    "get_vulnerability",
    "update_vulnerability_status",
    "create_asset",
    "get_asset",
    "query_assets",
    "update_asset",
    "delete_asset",
    "complete_asset_scan",
    "get_project_scope",
    "upsert_project_fact",
    "get_project_fact",
    "list_project_facts",
    "search_project_facts",
    "deprecate_project_fact",
    "restore_project_fact",
    "project_credentials",
    "web_search",
    "web_fetch",
    "http_request",
    "read_http_evidence",
    "bind_http_evidence",
    "list_knowledge_risk_types",
    "search_knowledge_base",
    "lookup_security_taxonomy",
    "analyze_image",
    "get_tool_execution",
    "wait_tool_execution",
    "cancel_tool_execution",
    "webshell_exec",
    "webshell_file_list",
    "webshell_file_read",
    "webshell_file_write",
    "manage_webshell_list",
    "manage_webshell_add",
    "manage_webshell_update",
    "manage_webshell_delete",
    "manage_webshell_test",
    "batch_task_list",
    "batch_task_get",
    "batch_task_create",
    "batch_task_start",
    "batch_task_rerun",
    "batch_task_pause",
    "batch_task_delete",
    "batch_task_update_metadata",
    "batch_task_update_schedule",
    "batch_task_schedule_enabled",
    "batch_task_add_task",
    "batch_task_update_task",
    "batch_task_remove_task",
    "deep_assessment_list",
    "deep_assessment_review",
    "deep_assessment_create",
    "deep_assessment_steer",
    "assessment_intents",
    "assessment_assets",
    "assessment_facts",
    "assessment_findings",
    "assessment_coverage_ledger",
    "assessment_hypotheses",
    "assessment_capabilities",
    "assessment_credentials",
    "assessment_acceptance",
    "assessment_plan_notes",
    "assessment_upsert_hypothesis",
    "assessment_record_capability",
    "assessment_anchor_assets",
    "assessment_fact",
    "assessment_endpoint",
    "record_coverage",
    "assessment_record_discovery",
    "assessment_review_finding",
    "asm_list_resources",
    "asm_test_connection",
    "asm_get_task_profile",
    "asm_list_task_options",
    "asm_create_template",
    "asm_create_task",
    "asm_list_tasks",
    "asm_get_task",
    "asm_list_assets",
    "asm_stop_task",
    "asm_manage_task",
    "asm_import_assets",
    "asm_import_vulnerabilities",
    "c2_listener",
    "c2_session",
    "c2_task",
    "c2_task_manage",
    "c2_payload",
    "c2_event",
    "c2_profile",
    "c2_file",
];

pub(crate) fn names() -> &'static [&'static str] {
    BUSINESS_TOOL_NAMES
}

pub fn is_business_tool(name: &str) -> bool {
    BUSINESS_TOOL_NAMES.contains(&name)
}

pub fn specs() -> Vec<ToolSpec> {
    let object = |properties: Value, required: &[&str]| -> Value {
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
        })
    };
    let string = || json!({ "type": "string" });
    let integer = || json!({ "type": "integer" });
    let boolean = || json!({ "type": "boolean" });
    let strings = || json!({ "type": "array", "items": { "type": "string" } });

    let mut output = vec![
        business_spec(
            "record_vulnerability",
            "Record a reproducible vulnerability in the vulnerability database. All required fields must contain verified evidence.",
            object(
                json!({
                    "title": string(),
                    "description": string(),
                    "severity": { "type": "string", "enum": ["critical", "high", "medium", "low", "info"] },
                    "vulnerability_type": string(),
                    "target": string(),
                    "preconditions": string(),
                    "reproduction_steps": string(),
                    "evidence": string(),
                    "impact": string(),
                    "recommendation": string(),
                    "retest_notes": string(),
                    "asset_ids": strings(),
                    "evidence_receipt_ids": strings(),
                    "force_distinct_reason": string(),
                    "conversation_id": string()
                }),
                &[
                    "title",
                    "description",
                    "severity",
                    "vulnerability_type",
                    "target",
                    "reproduction_steps",
                    "evidence",
                    "impact",
                    "recommendation",
                ],
            ),
        ),
        business_spec(
            "list_vulnerabilities",
            "List vulnerabilities visible in the current conversation or bound project.",
            object(
                json!({
                    "scope": { "type": "string", "enum": ["project", "conversation"] },
                    "q": string(),
                    "search": string(),
                    "severity": { "type": "string", "enum": ["critical", "high", "medium", "low", "info"] },
                    "status": string(),
                    "limit": integer(),
                    "offset": integer()
                }),
                &[],
            ),
        ),
        business_spec(
            "get_vulnerability",
            "Get a vulnerability by its full ID.",
            object(json!({ "id": string() }), &["id"]),
        ),
        business_spec(
            "update_vulnerability_status",
            "Update vulnerability status with reproduction evidence. Closing or refuting requires all five adversarial review dimensions and positive control/mechanism-invalid checks.",
            object(
                json!({
                    "id": string(),
                    "status": { "type": "string", "enum": ["open", "confirmed", "fixed", "false_positive", "ignored"] },
                    "retest_notes": string(),
                    "reachability": string(),
                    "preconditions": string(),
                    "reproducibility": string(),
                    "scope": string(),
                    "impact": string(),
                    "control_reachable": boolean(),
                    "mechanism_invalid": boolean(),
                    "blocked_by": { "type": "string", "enum": ["waf", "missing_login", "single_failure"] }
                }),
                &["id", "status", "retest_notes"],
            ),
        ),
        business_spec(
            "create_asset",
            "Create or update an asset using deduplication. At least host, ip or domain is required.",
            object(asset_properties(), &[]),
        ),
        business_spec(
            "get_asset",
            "Get full asset details by ID.",
            object(json!({ "id": string() }), &["id"]),
        ),
        business_spec(
            "query_assets",
            "Query assets with filters and pagination.",
            object(asset_query_properties(), &[]),
        ),
        business_spec("update_asset", "Partially update an asset by ID.", {
            let mut properties = asset_properties();
            properties["id"] = string();
            object(properties, &["id"])
        }),
        business_spec(
            "delete_asset",
            "Permanently delete an asset by ID.",
            object(json!({ "id": string() }), &["id"]),
        ),
        business_spec(
            "complete_asset_scan",
            "Mark an asset scan complete and associate it with the current conversation.",
            object(json!({ "id": string() }), &["id"]),
        ),
        business_spec(
            "get_project_scope",
            "Read the bound project's authorized scope, or list accessible projects when no project is bound.",
            object(
                json!({
                    "project_id": string(),
                    "search": string(),
                    "status": { "type": "string", "enum": ["active", "archived", "all"] },
                    "limit": integer()
                }),
                &[],
            ),
        ),
        business_spec(
            "upsert_project_fact",
            "Create or update a fact on the bound project's shared blackboard.",
            object(
                json!({
                    "fact_key": string(),
                    "category": string(),
                    "summary": string(),
                    "body": string(),
                    "confidence": { "type": "string", "enum": ["confirmed", "tentative", "deprecated"] },
                    "confirmation_note": string(),
                    "pinned": boolean(),
                    "related_vulnerability_id": string(),
                    "asset_ids": strings(),
                    "execution_ids": strings(),
                    "links": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "from": string(),
                                "type": string(),
                                "confidence": string()
                            },
                            "required": ["from", "type"]
                        }
                    }
                }),
                &["fact_key", "summary"],
            ),
        ),
        business_spec(
            "get_project_fact",
            "Get a project fact including its full body.",
            object(
                json!({
                    "fact_key": string(),
                    "include_history": boolean()
                }),
                &["fact_key"],
            ),
        ),
        business_spec(
            "list_project_facts",
            "List project facts with optional category and confidence filters.",
            object(
                json!({
                    "category": string(),
                    "confidence": string(),
                    "source_conversation_id": string(),
                    "include_history": boolean(),
                    "limit": integer(),
                    "offset": integer()
                }),
                &[],
            ),
        ),
        business_spec(
            "search_project_facts",
            "Search project facts by keyword.",
            object(
                json!({
                    "query": string(),
                    "source_conversation_id": string(),
                    "include_history": boolean(),
                    "limit": integer(),
                    "offset": integer()
                }),
                &["query"],
            ),
        ),
        business_spec(
            "deprecate_project_fact",
            "Mark a project fact as deprecated.",
            object(json!({ "fact_key": string() }), &["fact_key"]),
        ),
        business_spec(
            "restore_project_fact",
            "Restore a deprecated project fact to tentative or confirmed.",
            object(
                json!({
                    "fact_key": string(),
                    "confidence": { "type": "string", "enum": ["tentative", "confirmed"] }
                }),
                &["fact_key"],
            ),
        ),
        business_spec(
            "project_credentials",
            "List project credential summaries or reveal a credential after scope and purpose validation.",
            object(
                json!({
                    "action": { "type": "string", "enum": ["list", "reveal"] },
                    "credential_id": string(),
                    "target_url": string(),
                    "purpose": string()
                }),
                &["action"],
            ),
        ),
        business_spec(
            "web_fetch",
            "Fetch a public HTTP(S) page and return traceable evidence.",
            object(
                json!({
                    "url": string(),
                    "timeout_seconds": integer()
                }),
                &["url"],
            ),
        ),
        business_spec(
            "http_request",
            "Send one HTTP request to an authorized target and store raw response evidence.",
            object(
                json!({
                    "url": string(),
                    "method": { "type": "string", "enum": ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"] },
                    "headers": { "type": "object", "additionalProperties": { "type": "string" } },
                    "body": string(),
                    "timeout_seconds": integer(),
                    "insecure": boolean()
                }),
                &["url"],
            ),
        ),
        business_spec(
            "read_http_evidence",
            "Read a stored HTTP evidence record with request and response bodies.",
            object(json!({ "evidence_id": string() }), &["evidence_id"]),
        ),
        business_spec(
            "bind_http_evidence",
            "Bind existing HTTP evidence to a vulnerability.",
            object(
                json!({
                    "evidence_id": string(),
                    "vulnerability_id": string(),
                    "role": { "type": "string", "enum": ["baseline", "proof", "verification", "supporting"] },
                    "note": string()
                }),
                &["evidence_id", "vulnerability_id"],
            ),
        ),
        business_spec(
            "list_knowledge_risk_types",
            "List all available knowledge-base risk types.",
            object(json!({}), &[]),
        ),
        business_spec(
            "search_knowledge_base",
            "Search the security knowledge base using semantic retrieval with keyword fallback.",
            object(
                json!({
                    "query": string(),
                    "risk_type": string(),
                    "limit": integer()
                }),
                &["query"],
            ),
        ),
        business_spec(
            "lookup_security_taxonomy",
            "Look up offline WSTG, CWE or MITRE ATT&CK identifiers and summaries.",
            object(
                json!({
                    "source": { "type": "string", "enum": ["wstg", "cwe", "attack"] },
                    "query": string(),
                    "limit": integer()
                }),
                &["source", "query"],
            ),
        ),
        business_spec(
            "analyze_image",
            "Analyze a local image with the configured vision model.",
            object(
                json!({
                    "path": string(),
                    "prompt": string(),
                    "detail": { "type": "string", "enum": ["low", "high", "auto"] }
                }),
                &["path"],
            ),
        ),
        business_spec(
            "get_tool_execution",
            "Get the current status and output of a tool execution.",
            object(
                json!({
                    "execution_id": string(),
                    "include_partial_output": boolean(),
                    "partial_output_max_bytes": integer()
                }),
                &["execution_id"],
            ),
        ),
        business_spec(
            "wait_tool_execution",
            "Wait with a bounded timeout for a tool execution to finish.",
            object(
                json!({
                    "execution_id": string(),
                    "timeout_seconds": integer(),
                    "include_partial_output": boolean(),
                    "partial_output_max_bytes": integer()
                }),
                &["execution_id"],
            ),
        ),
        business_spec(
            "cancel_tool_execution",
            "Request cancellation of a running tool execution.",
            object(
                json!({
                    "execution_id": string(),
                    "reason": string()
                }),
                &["execution_id"],
            ),
        ),
        business_spec(
            "webshell_exec",
            "Execute a command on a WebShell connection.",
            object(
                json!({ "connection_id": string(), "command": string() }),
                &["connection_id", "command"],
            ),
        ),
        business_spec(
            "webshell_file_list",
            "List files on a WebShell connection.",
            object(
                json!({ "connection_id": string(), "path": string() }),
                &["connection_id"],
            ),
        ),
        business_spec(
            "webshell_file_read",
            "Read a file on a WebShell connection.",
            object(
                json!({ "connection_id": string(), "path": string() }),
                &["connection_id", "path"],
            ),
        ),
        business_spec(
            "webshell_file_write",
            "Write a file on a WebShell connection.",
            object(
                json!({
                    "connection_id": string(),
                    "path": string(),
                    "content": string(),
                    "encoding": string()
                }),
                &["connection_id", "path", "content"],
            ),
        ),
        business_spec(
            "manage_webshell_list",
            "List WebShell connections accessible to the current user.",
            object(json!({ "project_id": string() }), &[]),
        ),
        business_spec(
            "manage_webshell_add",
            "Create a WebShell connection.",
            object(webshell_connection_properties(), &["url"]),
        ),
        business_spec("manage_webshell_update", "Update a WebShell connection.", {
            let mut properties = webshell_connection_properties();
            properties["connection_id"] = string();
            object(properties, &["connection_id", "url"])
        }),
        business_spec(
            "manage_webshell_delete",
            "Delete a WebShell connection.",
            object(json!({ "connection_id": string() }), &["connection_id"]),
        ),
        business_spec(
            "manage_webshell_test",
            "Test a WebShell connection by executing a harmless command.",
            object(json!({ "connection_id": string() }), &["connection_id"]),
        ),
        business_spec(
            "batch_task_list",
            "List batch task queues.",
            object(
                json!({
                    "status": string(),
                    "keyword": string(),
                    "page": integer(),
                    "page_size": integer()
                }),
                &[],
            ),
        ),
        business_spec(
            "batch_task_get",
            "Get a batch task queue by ID.",
            object(json!({ "queue_id": string() }), &["queue_id"]),
        ),
        business_spec(
            "batch_task_create",
            "Create a batch task queue, optionally starting it immediately. Starting requires confirmed authorization scope: authorized_targets, authorizer, authorization_confirmed=true and acceptance_items; without confirmation the queue is created unconfirmed and cannot start.",
            object(
                json!({
                    "title": string(),
                    "role": string(),
                    "tasks": strings(),
                    "tasks_text": string(),
                    "agent_mode": string(),
                    "hitl_policy": string(),
                    "schedule_mode": string(),
                    "cron_expr": string(),
                    "execute_now": boolean(),
                    "project_id": string(),
                    "collection_id": string(),
                    "concurrency": integer(),
                    "authorized_targets": strings(),
                    "authorizer": string(),
                    "authorization_confirmed": boolean(),
                    "acceptance_items": strings(),
                    "time_budget_minutes": integer(),
                    "cost_budget_cents": integer()
                }),
                &[],
            ),
        ),
        business_spec(
            "batch_task_start",
            "Start a pending or paused batch task queue.",
            object(json!({ "queue_id": string() }), &["queue_id"]),
        ),
        business_spec(
            "batch_task_rerun",
            "Reset and rerun a completed or cancelled batch task queue.",
            object(json!({ "queue_id": string() }), &["queue_id"]),
        ),
        business_spec(
            "batch_task_pause",
            "Pause a running batch task queue.",
            object(json!({ "queue_id": string() }), &["queue_id"]),
        ),
        business_spec(
            "batch_task_delete",
            "Delete a batch task queue.",
            object(json!({ "queue_id": string() }), &["queue_id"]),
        ),
        business_spec(
            "batch_task_update_metadata",
            "Update batch queue metadata.",
            object(
                json!({
                    "queue_id": string(),
                    "title": string(),
                    "role": string(),
                    "agent_mode": string(),
                    "hitl_policy": string(),
                    "concurrency": integer()
                }),
                &["queue_id"],
            ),
        ),
        business_spec(
            "batch_task_update_schedule",
            "Update batch queue scheduling.",
            object(
                json!({
                    "queue_id": string(),
                    "schedule_mode": string(),
                    "cron_expr": string(),
                    "schedule_enabled": boolean()
                }),
                &["queue_id"],
            ),
        ),
        business_spec(
            "batch_task_schedule_enabled",
            "Enable or disable a batch queue schedule.",
            object(
                json!({ "queue_id": string(), "schedule_enabled": boolean() }),
                &["queue_id", "schedule_enabled"],
            ),
        ),
        business_spec(
            "batch_task_add_task",
            "Add a task to a batch queue.",
            object(
                json!({ "queue_id": string(), "message": string() }),
                &["queue_id", "message"],
            ),
        ),
        business_spec(
            "batch_task_update_task",
            "Update a pending batch task message.",
            object(
                json!({
                    "queue_id": string(),
                    "task_id": string(),
                    "message": string()
                }),
                &["queue_id", "task_id", "message"],
            ),
        ),
        business_spec(
            "batch_task_remove_task",
            "Remove a pending task from a batch queue.",
            object(
                json!({ "queue_id": string(), "task_id": string() }),
                &["queue_id", "task_id"],
            ),
        ),
        business_spec(
            "deep_assessment_list",
            "List deep assessments accessible to the current user.",
            object(
                json!({
                    "status": string(),
                    "keyword": string(),
                    "archived": boolean(),
                    "limit": integer(),
                    "offset": integer()
                }),
                &[],
            ),
        ),
        business_spec(
            "deep_assessment_review",
            "Read a deep assessment and its progress summary.",
            object(
                json!({ "assessment_id": string(), "step_offset": integer() }),
                &["assessment_id"],
            ),
        ),
        business_spec(
            "deep_assessment_create",
            "Create a deep assessment task.",
            object(
                json!({
                    "name": string(),
                    "objective": string(),
                    "scope": string(),
                    "criteria": string(),
                    "project_id": string(),
                    "language": string(),
                    "concurrency": integer(),
                    "capability_policy": string(),
                    "no_yield_minutes": integer(),
                    "proxy_mode": string(),
                    "proxy_url": string(),
                    "auto_start": boolean()
                }),
                &["objective"],
            ),
        ),
        business_spec(
            "deep_assessment_steer",
            "Apply a supported control action to a deep assessment.",
            object(
                json!({
                    "assessment_id": string(),
                    "action": string(),
                    "revision": integer(),
                    "message": string()
                }),
                &["assessment_id", "action", "revision"],
            ),
        ),
        business_spec(
            "assessment_intents",
            "Read the durable deep-assessment intent queue and state counts.",
            object(
                json!({
                    "assessment_id": string(),
                    "status": string(),
                    "offset": integer()
                }),
                &["assessment_id"],
            ),
        ),
        business_spec(
            "assessment_assets",
            "Read assets anchored to the assessment and their observed endpoints.",
            object(
                json!({
                    "assessment_id": string(),
                    "scope": string(),
                    "q": string(),
                    "ids": { "type": "array", "items": { "type": "string" } },
                    "asset_id": string(),
                    "offset": integer()
                }),
                &["assessment_id"],
            ),
        ),
        business_spec(
            "assessment_facts",
            "Read immutable observed or inferred facts for the assessment.",
            object(
                json!({
                    "assessment_id": string(),
                    "confidence": string(),
                    "offset": integer()
                }),
                &["assessment_id"],
            ),
        ),
        business_spec(
            "assessment_findings",
            "Read assessment findings for verification.",
            object(
                json!({
                    "assessment_id": string(),
                    "finding_id": string(),
                    "offset": integer()
                }),
                &["assessment_id"],
            ),
        ),
        business_spec(
            "assessment_coverage_ledger",
            "Read the coverage ledger, gaps, goals and constraints.",
            object(
                json!({
                    "assessment_id": string(),
                    "outcome": string(),
                    "offset": integer()
                }),
                &["assessment_id"],
            ),
        ),
        business_spec(
            "assessment_hypotheses",
            "Read open or closed planner hypotheses.",
            object(
                json!({
                    "assessment_id": string(),
                    "status": string()
                }),
                &["assessment_id"],
            ),
        ),
        business_spec(
            "assessment_capabilities",
            "Read the exploitation capability ledger.",
            object(
                json!({
                    "assessment_id": string(),
                    "status": string()
                }),
                &["assessment_id"],
            ),
        ),
        business_spec(
            "assessment_credentials",
            "List masked assessment credentials or read one secret for worker testing.",
            object(
                json!({
                    "assessment_id": string(),
                    "credential_id": string()
                }),
                &["assessment_id"],
            ),
        ),
        business_spec(
            "assessment_acceptance",
            "Read acceptance evidence bindings or bind verified facts and receipts.",
            object(
                json!({
                    "assessment_id": string(),
                    "criterion": integer(),
                    "fact_ids": { "type": "array", "items": { "type": "string" } },
                    "receipt_ids": { "type": "array", "items": { "type": "string" } },
                    "needs_review": boolean(),
                    "review_note": string(),
                    "revision": integer()
                }),
                &["assessment_id"],
            ),
        ),
        business_spec(
            "assessment_plan_notes",
            "Read or update durable cross-round assessment plan notes.",
            object(
                json!({
                    "assessment_id": string(),
                    "body": string(),
                    "revision": integer()
                }),
                &["assessment_id"],
            ),
        ),
        business_spec(
            "assessment_upsert_hypothesis",
            "Create, update, close or reopen a planner hypothesis.",
            object(
                json!({
                    "assessment_id": string(),
                    "id": string(),
                    "hypothesis": string(),
                    "direction": string(),
                    "status": string(),
                    "close_reason": string(),
                    "new_evidence": string(),
                    "reopen_reason": string()
                }),
                &["assessment_id"],
            ),
        ),
        business_spec(
            "assessment_record_capability",
            "Record an exploitation capability and verify its proving evidence.",
            object(
                json!({
                    "assessment_id": string(),
                    "id": string(),
                    "status": string(),
                    "holder": string(),
                    "verb": string(),
                    "object": string(),
                    "precondition": string(),
                    "evidence_note": string(),
                    "confidence": string(),
                    "proving_ids": { "type": "array", "items": { "type": "string" } },
                    "asset_ids": { "type": "array", "items": { "type": "string" } },
                    "close_reason": string()
                }),
                &[
                    "assessment_id",
                    "holder",
                    "verb",
                    "object",
                    "evidence_note",
                    "confidence",
                ],
            ),
        ),
        business_spec(
            "assessment_anchor_assets",
            "Link existing shared assets to this assessment.",
            object(
                json!({
                    "assessment_id": string(),
                    "asset_ids": { "type": "array", "items": { "type": "string" } }
                }),
                &["assessment_id", "asset_ids"],
            ),
        ),
        business_spec(
            "assessment_fact",
            "Persist an immutable observed or inferred fact and optionally link acceptance criteria.",
            object(
                json!({
                    "assessment_id": string(),
                    "confidence": string(),
                    "summary": string(),
                    "body": string(),
                    "evidence": { "type": "array", "items": { "type": "string" } },
                    "asset_ids": { "type": "array", "items": { "type": "string" } },
                    "source_ids": { "type": "array", "items": { "type": "string" } },
                    "criteria": { "type": "array", "items": { "type": "integer" } }
                }),
                &["assessment_id", "confidence", "summary", "body"],
            ),
        ),
        business_spec(
            "assessment_endpoint",
            "Register an observed endpoint under an anchored asset.",
            object(
                json!({
                    "assessment_id": string(),
                    "asset_id": string(),
                    "method": string(),
                    "path": string(),
                    "title": string(),
                    "evidence": { "type": "array", "items": { "type": "string" } }
                }),
                &["assessment_id", "asset_id", "method", "path"],
            ),
        ),
        business_spec(
            "record_coverage",
            "Record tested coverage and negative outcomes for a surface and risk area.",
            object(
                json!({
                    "assessment_id": string(),
                    "surface": string(),
                    "risk_area": string(),
                    "outcome": string(),
                    "evidence": string(),
                    "reason": string(),
                    "step_id": string()
                }),
                &["assessment_id", "surface", "risk_area", "outcome"],
            ),
        ),
        business_spec(
            "assessment_record_discovery",
            "Record five-part discovery-gate evidence for a target surface.",
            object(
                json!({
                    "assessment_id": string(),
                    "surface": string(),
                    "wordlist": string(),
                    "entries_tested": integer(),
                    "nested_paths": { "type": "array", "items": { "type": "string" } },
                    "parameters_tested": { "type": "array", "items": { "type": "string" } },
                    "method_matrix": { "type": "array", "items": { "type": "string" } },
                    "static_docs_js": { "type": "array", "items": { "type": "string" } },
                    "evidence_receipt_id": string()
                }),
                &["assessment_id", "surface"],
            ),
        ),
        business_spec(
            "assessment_review_finding",
            "Record an independent reproduction verdict for an assessment finding.",
            object(
                json!({
                    "assessment_id": string(),
                    "finding_id": string(),
                    "verdict": string(),
                    "reason": string(),
                    "evidence": { "type": "array", "items": { "type": "string" } },
                    "reachability": string(),
                    "preconditions": string(),
                    "reproducibility": string(),
                    "scope": string(),
                    "impact": string(),
                    "control_reachable": boolean(),
                    "mechanism_invalid": boolean(),
                    "blocked_by": string()
                }),
                &[
                    "assessment_id",
                    "finding_id",
                    "verdict",
                    "reason",
                    "evidence",
                ],
            ),
        ),
        business_spec(
            "asm_list_resources",
            "列出已启用的 ASM 资源、类型、连接状态、能力和 Agent 联动设置。下发 ASM 任务前先调用本工具选择 resource_id。每个资源的 agent_continuation 是当前生效策略：任务创建后系统会在后台跟踪扫描，并在结果与截图本地化完成后按该策略恢复来源对话。若用户主动停止来源对话，尚未触发的 ASM 联动会永久取消，禁止重新启动 Agent。",
            object(json!({}), &[]),
        ),
        business_spec(
            "asm_test_connection",
            "验证指定 ASM 资源的地址与凭据是否可用，并更新资源连接状态。不会创建扫描任务。",
            object(
                json!({
                    "resource_id": { "type": "string", "description": "由 asm_list_resources 返回的 ASM 资源 ID" }
                }),
                &["resource_id"],
            ),
        ),
        business_spec(
            "asm_get_task_profile",
            "读取指定 ASM 的固定版本、任务模式、可用字段、枚举、默认值、依赖关系和动态选项类别。创建任务前应先调用本工具，避免向错误的平台传入无效字段。",
            object(
                json!({
                    "resource_id": { "type": "string", "description": "由 asm_list_resources 返回的 ASM 资源 ID" }
                }),
                &["resource_id"],
            ),
        ),
        business_spec(
            "asm_list_task_options",
            "按类别查询平台实时的策略、引擎、字典、端口字典、节点、模板、插件、POC 或弱口令插件；ARL 使用 pocs 与 brute_plugins 区分两类插件。kind=template_presets 返回内置的快速探测、信息收集、漏洞巡检和全量扫描预设；每项 provider_config 是当前资源平台的精确配置，mcp_usage 给出创建及下发参数，应据此比较后再选择 preset_id。kind=all 按 page/page_size 批量查询全部列表型类别；ARL policy_detail 与 ScopeSentry template_detail 需传 option_id 单独查询。ScopeSentry 详情返回的 capability_summary 是实际端口/能力依据，verification_token 必须传给 asm_create_task。禁止仅根据模板名称推断全功能或全端口。",
            object(
                json!({
                    "resource_id": string(),
                    "kind": string(),
                    "option_id": string(),
                    "query": string(),
                    "page": integer(),
                    "page_size": integer()
                }),
                &["resource_id"],
            ),
        ),
        business_spec(
            "asm_create_template",
            "在 ARL 上游创建扫描策略，或在 ScopeSentry 上游创建扫描模板。自定义创建前必须调用 asm_get_task_profile，并严格使用当前 provider 返回的 template_create_options；ARL 不得使用 ScopeSentry 的 ports、concurrency、enabled_capabilities 或 poc_ids，应分别使用 port_scan_type/port_custom、port_parallelism、原生能力开关和 poc_selection/brute_selection。推荐先用 asm_list_task_options(kind=template_presets) 获取四级内置预设，再只传 preset_id；内置预设是固定、可审计且可重复校准的，不允许同时覆盖 options。ARL 漏洞巡检会实时选择全部已安装 POC；全量扫描还会选择全部已安装弱口令插件，重复调用会修复同名旧策略的配置漂移。ScopeSentry 自定义模板只使用 available_template_capabilities；已安装但基模板未启用的插件会自动补齐，仍不接受任意插件命令行。若上游拒绝字段，必须重新读取 profile 并修正字段，禁止通过删除用户要求的选项来静默降级。成功后统一返回 template_id；ARL 返回 effective_policy 和 template_verified，ScopeSentry 返回 capability_summary 和 verification_token。XingRin 暂无原生模板创建能力。",
            object(
                json!({
                    "resource_id": string(),
                    "preset_id": {
                        "type": "string",
                        "enum": ["quick_discovery", "information_collection", "vulnerability_assessment", "full_scan"],
                        "description": "内置扫描预设；使用时 name 可省略，且不得同时传 options/base_template_id"
                    },
                    "name": {
                        "type": "string", "minLength": 1, "maxLength": 150,
                        "description": "自定义 ARL 策略或 ScopeSentry 模板必填；使用 preset_id 时必须省略"
                    },
                    "base_template_id": {
                        "type": "string",
                        "description": "仅 ScopeSentry：由 templates 返回的基模板 ID；留空克隆 default。ARL 不得传入"
                    },
                    "options": {
                        "type": "object", "additionalProperties": false,
                        "description": "平台原生模板字段的受控并集；必须依据 asm_get_task_profile.template_create_options 只传当前 ASM 支持的字段",
                        "properties": {
                            "enabled_capabilities": {
                                "type": "array", "uniqueItems": true,
                                "items": { "type": "string", "enum": [
                                    "subdomain_discovery", "subdomain_takeover", "port_scan", "service_fingerprint", "site_identify",
                                    "site_capture", "tls_probe", "url_scan", "web_crawler", "sensitive_scan", "directory_scan",
                                    "vulnerability_scan", "passive_scan", "asset_handle"
                                ] }
                            },
                            "ports": { "type": "string" },
                            "concurrency": { "type": "integer", "minimum": 1, "maximum": 200 },
                            "site_capture": { "type": "boolean" },
                            "tls_probe": { "type": "boolean" },
                            "poc_ids": { "type": "array", "maxItems": 500, "items": { "type": "string", "maxLength": 200 } },
                            "domain_brute": { "type": "boolean" },
                            "domain_brute_type": { "type": "string", "enum": ["test", "big"] },
                            "alt_dns": { "type": "boolean" },
                            "arl_search": { "type": "boolean" },
                            "dns_query_plugin": { "type": "boolean" },
                            "port_scan": { "type": "boolean" },
                            "port_scan_type": { "type": "string", "enum": ["test", "top100", "top1000", "all", "custom"] },
                            "port_custom": { "type": "string", "maxLength": 500 },
                            "exclude_ports": { "type": "string", "maxLength": 500 },
                            "host_timeout_type": { "type": "string", "enum": ["default", "custom"] },
                            "host_timeout": { "type": "integer", "minimum": 60, "maximum": 7200 },
                            "port_parallelism": { "type": "integer", "minimum": 1, "maximum": 512 },
                            "port_min_rate": { "type": "integer", "minimum": 1, "maximum": 10000 },
                            "service_detection": { "type": "boolean" },
                            "os_detection": { "type": "boolean" },
                            "ssl_cert": { "type": "boolean" },
                            "skip_scan_cdn_ip": { "type": "boolean" },
                            "site_identify": { "type": "boolean" },
                            "search_engines": { "type": "boolean" },
                            "site_spider": { "type": "boolean" },
                            "nuclei_scan": { "type": "boolean" },
                            "web_info_hunter": { "type": "boolean" },
                            "file_leak": { "type": "boolean" },
                            "npoc_service_detection": { "type": "boolean" },
                            "scope_id": { "type": "string" },
                            "poc_selection": { "type": "string", "enum": ["none", "all"] },
                            "brute_selection": { "type": "string", "enum": ["none", "all"] }
                        }
                    }
                }),
                &["resource_id"],
            ),
        ),
        business_spec(
            "asm_create_task",
            "向指定 ASM 创建资产发现任务。仅当用户明确授权目标并要求扫描时调用；若当前对话绑定项目，目标必须满足项目测试范围与排除边界。先调用 asm_get_task_profile，再查询所需实时选项。任务创建成功后不要调用 sleep 等待，也不要为了等待完成而循环轮询任务状态；只有用户明确要求立即查看当前进度时，才进行一次有界状态查询。成功响应的 agent_continuation 会说明本次任务是否已绑定、当前策略以及后续等待方式。ARL 支持 task_mode=direct 直接自定义扫描，或 task_mode=policy 配合从 policies 实时取得的 policy_id 使用策略模板；两种模式不可混传配置。XingRin 多目标会返回多个远程子任务，成功响应的 history_records、local_task_ids 和 remote_task_ids 是完整落库清单，local_task_id 仅保留为旧调用兼容字段。ScopeSentry 使用 template_id 时，必须先单独查询 template_detail 并传回 template_verification_token；用户要求全端口时传 required_port_scope=all，要求的功能逐项写入 required_capabilities；成功响应中的 effective_template 才是最终配置依据，不得仅根据任务名或模板名宣称全功能。",
            object(
                json!({
                    "resource_id": string(),
                    "name": { "type": "string", "description": "任务名称" },
                    "target": { "type": "string", "description": "已获授权的域名、IP 或 CIDR；多个目标按 ASM 支持的空格/换行格式传递" },
                    "project_id": string(),
                    "auto_ingest": boolean(),
                    "options": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "domain_brute": { "type": "boolean" },
                            "port_scan": { "type": "boolean" },
                            "service_detection": { "type": "boolean" },
                            "service_brute": { "type": "boolean" },
                            "os_detection": { "type": "boolean" },
                            "site_identify": { "type": "boolean" },
                            "site_capture": { "type": "boolean" },
                            "file_leak": { "type": "boolean" },
                            "search_engines": { "type": "boolean" },
                            "site_spider": { "type": "boolean" },
                            "arl_search": { "type": "boolean" },
                            "alt_dns": { "type": "boolean" },
                            "ssl_cert": { "type": "boolean" },
                            "dns_query_plugin": { "type": "boolean" },
                            "skip_scan_cdn_ip": { "type": "boolean" },
                            "nuclei_scan": { "type": "boolean" },
                            "findvhost": { "type": "boolean" },
                            "web_info_hunter": { "type": "boolean" },
                            "subdomain_discovery": { "type": "boolean" },
                            "subdomain_bruteforce": { "type": "boolean" },
                            "subdomain_permutation": { "type": "boolean" },
                            "subdomain_resolve": { "type": "boolean" },
                            "port_scan_passive": { "type": "boolean" },
                            "directory_scan": { "type": "boolean" },
                            "url_fetch": { "type": "boolean" },
                            "dalfox_scan": { "type": "boolean" },
                            "all_nodes": { "type": "boolean" },
                            "scheduled": { "type": "boolean" },
                            "tls_probe": { "type": "boolean" },
                            "task_mode": { "type": "string", "enum": ["direct", "policy"], "description": "ARL 下发方式：direct=直接自定义扫描，policy=使用已有 ARL 策略模板" },
                            "policy_id": { "type": "string", "description": "ARL policy 模式必填；由 asm_list_task_options(kind=policies) 返回的策略模板 ID" },
                            "task_tag": { "type": "string", "enum": ["task", "risk_cruising"] },
                            "result_set_id": { "type": "string" },
                            "domain_brute_type": { "type": "string", "enum": ["test", "big"] },
                            "port_scan_type": { "type": "string", "enum": ["test", "top100", "top1000", "all"] },
                            "engine_ids": { "type": "array", "items": { "type": "integer" }, "maxItems": 20 },
                            "subdomain_wordlist": { "type": "string" },
                            "directory_wordlist": { "type": "string" },
                            "nuclei_severity": { "type": "string" },
                            "nuclei_tags": { "type": "string" },
                            "template_id": { "type": "string" },
                            "ignore": { "type": "string" },
                            "duplicates": { "type": "string", "enum": ["None", "subdomain"] },
                            "target_source": { "type": "string", "enum": ["general", "project", "asset", "RootDomain", "subdomain"] },
                            "cycle_type": { "type": "string", "enum": ["daily", "ndays", "nhours", "weekly", "monthly"] },
                            "source_search": { "type": "string" },
                            "fingerprint_libraries": { "type": "array", "items": { "type": "string" } },
                            "screenshot_sources": { "type": "array", "items": { "type": "string" } },
                            "nuclei_template_repos": { "type": "array", "items": { "type": "string" } },
                            "node_names": { "type": "array", "items": { "type": "string" } },
                            "project_ids": { "type": "array", "items": { "type": "string" } },
                            "template_verification_token": { "type": "string", "description": "ScopeSentry template_detail 返回的 verification_token；使用 template_id 时必填" },
                            "required_port_scope": { "type": "string", "enum": ["all", "top1000", "top100", "custom"], "description": "ScopeSentry 模板端口范围断言；用户要求全端口时必须传 all" },
                            "required_capabilities": {
                                "type": "array",
                                "items": { "type": "string", "enum": [
                                    "subdomain_discovery", "subdomain_takeover", "port_scan", "service_fingerprint", "site_identify",
                                    "site_capture", "tls_probe", "url_scan", "web_crawler", "sensitive_scan", "directory_scan",
                                    "vulnerability_scan", "passive_scan", "asset_handle"
                                ] }
                            },
                            "ports": { "type": "string" },
                            "top_ports": { "type": "integer" },
                            "directory_concurrency": { "type": "integer" },
                            "request_timeout": { "type": "integer" },
                            "crawl_depth": { "type": "integer" },
                            "hour": { "type": "integer", "minimum": 0, "maximum": 23 },
                            "minute": { "type": "integer", "minimum": 0, "maximum": 59 },
                            "day": { "type": "integer", "minimum": 1, "maximum": 31 },
                            "week": { "type": "integer", "minimum": 0, "maximum": 6 },
                            "source_limit": { "type": "integer", "minimum": 1, "maximum": 100000 },
                            "source_filter": { "type": "object", "additionalProperties": { "type": "array" } },
                            "rate_limit": { "type": "integer", "minimum": 1, "maximum": 1000 },
                            "concurrency": { "type": "integer", "minimum": 1, "maximum": 200 }
                        }
                    }
                }),
                &["resource_id", "target"],
            ),
        ),
        business_spec(
            "asm_list_tasks",
            "分页查询 ASM 任务，可按任务 ID、名称、目标和状态筛选。用于用户主动查询或恢复对话后的结果定位；任务刚创建时不要循环轮询，也不要配合 sleep 等待。",
            object(
                json!({
                    "resource_id": string(),
                    "task_id": string(),
                    "name": string(),
                    "target": string(),
                    "query": string(),
                    "status": string(),
                    "provider": string(),
                    "project_id": string(),
                    "page": integer(),
                    "page_size": integer()
                }),
                &[],
            ),
        ),
        business_spec(
            "asm_get_task",
            "按本地任务 ID（asmtask_...）或 provider 远程任务 ID 读取扫描状态、统计、选项与结果同步/截图缓存状态。用于用户明确要求的即时进度查询；任务刚创建时不要循环调用或配合 sleep 等待。",
            object(
                json!({ "resource_id": string(), "task_id": string() }),
                &["task_id"],
            ),
        ),
        business_spec(
            "asm_list_assets",
            "按结果类型分页读取本地数据库中的 ASM 发现结果，task_id 可使用本地任务 ID（asmtask_...）或 provider 远程任务 ID。任务完成后会自动从上游全量同步；本地缺少所请类型时会先同步该类型。必须传 task_id；先调用 asm_get_task_profile 读取 provider-specific result_types。",
            object(
                json!({
                    "resource_id": string(),
                    "task_id": string(),
                    "asset_type": {
                        "type": "string",
                        "enum": [
                            "site", "domain", "ip", "cert", "service", "fileleak", "url",
                            "vulnerability", "npoc_service", "cip", "nuclei_result",
                            "stat_finger", "wih", "directory", "screenshot", "crawler",
                            "sensitive", "takeover"
                        ]
                    },
                    "query": string(),
                    "page": { "type": "integer", "minimum": 1 },
                    "page_size": { "type": "integer", "minimum": 1, "maximum": 100 }
                }),
                &["task_id"],
            ),
        ),
        business_spec(
            "asm_stop_task",
            "停止指定 ASM 扫描任务。该操作会改变远端任务状态，仅在用户明确要求停止时调用。",
            object(
                json!({ "resource_id": string(), "task_id": string() }),
                &["task_id"],
            ),
        ),
        business_spec(
            "asm_manage_task",
            "执行平台支持的重跑、恢复、删除或结果同步动作。restart/resume 会按资源级 Agent 联动设置绑定当前 MCP 对话，系统在后台等待结果本地化完成；成功后不要调用 sleep 或循环轮询。sync_results 会从上游全量拉取所有支持的结果类型并替换本地快照；其他动作会改变远端任务状态。",
            object(
                json!({
                    "resource_id": string(),
                    "task_id": string(),
                    "action": { "type": "string", "enum": ["restart", "resume", "delete", "sync_results"] },
                    "options": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "delete_results": boolean(),
                            "scope_id": string()
                        }
                    }
                }),
                &["task_id", "action"],
            ),
        ),
        business_spec(
            "asm_import_assets",
            "将已完成或已本地化的 ASM 任务结果（site/service/ip/domain）去重导入统一资产库，并可选生成项目资产集合供深度测评或批量任务复用。若当前对话绑定项目，自动归入该项目。",
            object(
                json!({
                    "resource_id": string(),
                    "task_id": string(),
                    "project_id": { "type": "string", "description": "可选：归属项目 ID；绑定项目的对话会自动采用当前项目" },
                    "collection_name": { "type": "string", "description": "可选：同时在项目中创建的资产集合名称" },
                    "create_collection": { "type": "boolean", "description": "是否在目标项目中自动创建资产集合" },
                    "asset_types": {
                        "type": "array",
                        "items": { "type": "string", "enum": ["site", "service", "ip", "domain", "npoc_service"] }
                    }
                }),
                &["task_id"],
            ),
        ),
        business_spec(
            "asm_import_vulnerabilities",
            "将 ASM 任务检出的风险/漏洞去重导入漏洞管理，支持按类型、最小严重级别和条目白名单筛选，并执行项目范围隔离与跨任务指纹去重。",
            object(
                json!({
                    "resource_id": string(),
                    "task_id": string(),
                    "project_id": string(),
                    "min_severity": { "type": "string", "enum": ["info", "low", "medium", "high", "critical"] },
                    "include_exposures": boolean(),
                    "result_types": {
                        "type": "array",
                        "items": { "type": "string", "enum": ["vulnerability", "nuclei_result", "takeover", "fileleak", "sensitive"] }
                    },
                    "item_keys": strings()
                }),
                &["task_id"],
            ),
        ),
        business_spec(
            "c2_listener",
            "Manage C2 listeners with list/get/create/update/start/stop/delete actions.",
            object(
                json!({
                    "action": { "type": "string", "enum": ["list", "get", "create", "update", "start", "stop", "delete"] },
                    "listener_id": string(),
                    "name": string(),
                    "type": string(),
                    "bind_host": string(),
                    "callback_host": string(),
                    "bind_port": integer(),
                    "project_id": string(),
                    "profile_id": string(),
                    "remark": string(),
                    "config": { "type": "object" }
                }),
                &["action"],
            ),
        ),
        business_spec(
            "c2_session",
            "Manage C2 sessions with list/get/set_sleep/kill/delete/delete_batch actions.",
            object(
                json!({
                    "action": string(),
                    "session_id": string(),
                    "session_ids": strings(),
                    "listener_id": string(),
                    "status": string(),
                    "os": string(),
                    "search": string(),
                    "suspicious": boolean(),
                    "limit": integer(),
                    "sleep_seconds": integer(),
                    "jitter_percent": integer()
                }),
                &["action"],
            ),
        ),
        business_spec(
            "c2_task",
            "Create or list C2 tasks for a session.",
            object(
                json!({
                    "action": string(),
                    "session_id": string(),
                    "task_type": string(),
                    "command": string(),
                    "payload": { "type": "object" },
                    "file_id": string(),
                    "arguments": { "type": "object" }
                }),
                &["action"],
            ),
        ),
        business_spec(
            "c2_task_manage",
            "Query, wait for, list or cancel C2 tasks.",
            object(
                json!({
                    "action": string(),
                    "task_id": string(),
                    "session_id": string(),
                    "status": string(),
                    "limit": integer(),
                    "timeout_seconds": integer()
                }),
                &["action"],
            ),
        ),
        business_spec(
            "c2_payload",
            "Generate a C2 oneliner or build a payload.",
            object(
                json!({
                    "action": string(),
                    "listener_id": string(),
                    "payload_type": string(),
                    "format": string(),
                    "os": string(),
                    "arch": string(),
                    "options": { "type": "object" }
                }),
                &["action"],
            ),
        ),
        business_spec(
            "c2_event",
            "Query or delete C2 events.",
            object(
                json!({
                    "action": string(),
                    "session_id": string(),
                    "task_id": string(),
                    "listener_id": string(),
                    "kind": string(),
                    "limit": integer(),
                    "offset": integer()
                }),
                &["action"],
            ),
        ),
        business_spec(
            "c2_profile",
            "Manage C2 Malleable profiles.",
            object(
                json!({
                    "action": string(),
                    "profile_id": string(),
                    "name": string(),
                    "payload": { "type": "object" }
                }),
                &["action"],
            ),
        ),
        business_spec(
            "c2_file",
            "List or read files associated with C2 tasks.",
            object(
                json!({
                    "action": string(),
                    "session_id": string(),
                    "task_id": string(),
                    "file_id": string(),
                    "limit": integer()
                }),
                &["action"],
            ),
        ),
    ];
    output.sort_by(|left, right| left.name.cmp(&right.name));
    output
}

fn business_spec(name: &str, description: &str, parameters: Value) -> ToolSpec {
    ToolSpec {
        name: name.to_owned(),
        description: description.to_owned(),
        parameters,
        output_schema: None,
    }
}

fn asset_properties() -> Value {
    json!({
        "project_id": { "type": "string" },
        "host": { "type": "string" },
        "ip": { "type": "string" },
        "port": { "type": "integer", "minimum": 0, "maximum": 65535 },
        "domain": { "type": "string" },
        "protocol": { "type": "string" },
        "title": { "type": "string" },
        "server": { "type": "string" },
        "country": { "type": "string" },
        "province": { "type": "string" },
        "city": { "type": "string" },
        "responsible_person": { "type": "string" },
        "department": { "type": "string" },
        "business_system": { "type": "string" },
        "environment": { "type": "string" },
        "criticality": { "type": "string" },
        "source": { "type": "string" },
        "source_query": { "type": "string" },
        "status": { "type": "string" },
        "tags": { "type": "array", "items": { "type": "string" } }
    })
}

fn asset_query_properties() -> Value {
    let mut properties = asset_properties();
    if let Some(map) = properties.as_object_mut() {
        map.remove("tags");
        map.insert("q".into(), json!({ "type": "string" }));
        map.insert("tag".into(), json!({ "type": "string" }));
        map.insert("risk_level".into(), json!({ "type": "string" }));
        map.insert("sort_by".into(), json!({ "type": "string" }));
        map.insert("sort_order".into(), json!({ "type": "string" }));
        map.insert("page".into(), json!({ "type": "integer", "minimum": 1 }));
        map.insert(
            "page_size".into(),
            json!({ "type": "integer", "minimum": 1, "maximum": 50 }),
        );
    }
    properties
}

fn webshell_connection_properties() -> Value {
    json!({
        "project_id": { "type": "string" },
        "url": { "type": "string" },
        "password": { "type": "string" },
        "type": { "type": "string" },
        "method": { "type": "string", "enum": ["get", "post"] },
        "cmd_param": { "type": "string" },
        "remark": { "type": "string" },
        "encoding": { "type": "string" },
        "os": { "type": "string" }
    })
}

fn string_arg(arguments: &Value, key: &str) -> String {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn optional_string_arg(arguments: &Value, key: &str) -> Option<String> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(|value| value.trim().to_owned())
}

fn string_list_arg(arguments: &Value, key: &str) -> Option<Vec<String>> {
    arguments.get(key).map(|value| {
        value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    })
}

fn integer_arg(arguments: &Value, key: &str, default: i64) -> i64 {
    arguments
        .get(key)
        .and_then(Value::as_i64)
        .unwrap_or(default)
}

fn bool_arg(arguments: &Value, key: &str, default: bool) -> bool {
    arguments
        .get(key)
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn require_permission(session: &Session, permission: &str) -> Result<(), String> {
    if session.has_permission(permission) {
        Ok(())
    } else {
        Err(format!("missing permission: {permission}"))
    }
}

fn json_tool_result(value: Value) -> ToolResult {
    let content = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
    let mut result = ToolResult::ok(content);
    result.structured = Some(value);
    result
}

fn error_result(error: impl std::fmt::Display) -> ToolResult {
    ToolResult::error(error.to_string())
}

async fn runtime_context(
    shared: Option<&Arc<SharedState>>,
    context: &ToolContext,
) -> Result<(AppState, Session, String), String> {
    let shared = shared.ok_or_else(|| "business tools require the server runtime".to_owned())?;
    let runtime = shared
        .runtime
        .get()
        .cloned()
        .ok_or_else(|| "runtime service is not initialized".to_owned())?;
    let owner_user_id = context
        .owner_user_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "missing authenticated owner for tool execution".to_owned())?;
    let row = shared
        .db
        .find_user_for_auth_by_id(owner_user_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "authenticated user no longer exists".to_owned())?;
    if !row.enabled {
        return Err("authenticated user is disabled".into());
    }
    let session = crate::auth::session_from_user(String::new(), row, u64::MAX);
    let conversation_id = context.resource_conversation_id().trim().to_owned();
    if !conversation_id.is_empty() && conversation_id != "workflow" {
        let accessible = shared
            .db
            .user_can_access(
                &session.user.id,
                &session.scope,
                "conversation",
                &conversation_id,
            )
            .await
            .map_err(|error| error.to_string())?;
        if !accessible {
            return Err("authenticated user cannot access this conversation".into());
        }
    }
    let app = AppState {
        shared: shared.clone(),
        runtime,
    };
    Ok((app, session, conversation_id))
}

fn bound_project(context: &ToolContext, requested: &str) -> Result<String, String> {
    let bound = context
        .project_id
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    if !bound.is_empty() && !requested.is_empty() && requested != bound {
        return Err("requested project is outside the current conversation project".into());
    }
    Ok(if !bound.is_empty() {
        bound.to_owned()
    } else {
        requested.to_owned()
    })
}

async fn ensure_project_access(
    app: &AppState,
    session: &Session,
    project_id: &str,
) -> Result<(), String> {
    crate::access::ensure_project_access(
        app,
        session,
        project_id,
        None,
        crate::access::MissingResource::RejectIfPresent,
    )
    .await
    .map_err(|error| error.to_string())
}

async fn require_conversation_project(
    app: &AppState,
    context: &ToolContext,
    conversation_id: &str,
) -> Result<String, String> {
    let project = app
        .db
        .get_conversation(conversation_id, false)
        .await
        .map_err(|error| error.to_string())?
        .and_then(|conversation| conversation.project_id)
        .unwrap_or_default();
    let bound = context
        .project_id
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_owned();
    if !bound.is_empty() && !project.is_empty() && bound != project {
        return Err("conversation project changed during tool execution".into());
    }
    Ok(if !project.is_empty() { project } else { bound })
}

pub async fn execute(
    shared: Option<&Arc<SharedState>>,
    name: &str,
    arguments: &Value,
    context: &ToolContext,
) -> ToolResult {
    if !is_business_tool(name) {
        return error_result(format!("unknown business tool: {name}"));
    }
    if name == "web_search" {
        return error_result("web_search is handled by the runtime toolset");
    }
    let (app, session, conversation_id) = match runtime_context(shared, context).await {
        Ok(value) => value,
        Err(error) => return error_result(error),
    };
    let outcome = match name {
        "record_vulnerability" => {
            execute_record_vulnerability(&app, &session, context, &conversation_id, arguments).await
        }
        "list_vulnerabilities" => {
            execute_list_vulnerabilities(&app, &session, context, &conversation_id, arguments).await
        }
        "get_vulnerability" => {
            execute_get_vulnerability(&app, &session, context, &conversation_id, arguments).await
        }
        "update_vulnerability_status" => {
            execute_update_vulnerability(&app, &session, context, &conversation_id, arguments).await
        }
        "create_asset" => execute_create_asset(&app, &session, context, arguments).await,
        "get_asset" => execute_get_asset(&app, &session, context, arguments).await,
        "query_assets" => execute_query_assets(&app, &session, context, arguments).await,
        "update_asset" => execute_update_asset(&app, &session, context, arguments).await,
        "delete_asset" => execute_delete_asset(&app, &session, arguments).await,
        "complete_asset_scan" => {
            execute_complete_asset_scan(&app, &session, context, &conversation_id, arguments).await
        }
        "get_project_scope" => execute_get_project_scope(&app, &session, context, arguments).await,
        "upsert_project_fact" => {
            execute_upsert_project_fact(&app, &session, context, &conversation_id, arguments).await
        }
        "get_project_fact" => {
            execute_get_project_fact(&app, &session, context, &conversation_id, arguments).await
        }
        "list_project_facts" | "search_project_facts" => {
            execute_list_project_facts(&app, &session, context, &conversation_id, name, arguments)
                .await
        }
        "deprecate_project_fact" => {
            execute_project_fact_confidence(
                &app,
                &session,
                context,
                &conversation_id,
                arguments,
                true,
            )
            .await
        }
        "restore_project_fact" => {
            execute_project_fact_confidence(
                &app,
                &session,
                context,
                &conversation_id,
                arguments,
                false,
            )
            .await
        }
        "project_credentials" => {
            execute_project_credentials(&app, &session, context, arguments).await
        }
        "web_fetch" | "http_request" | "read_http_evidence" | "bind_http_evidence" => {
            let mut arguments = arguments.clone();
            if let Some(object) = arguments.as_object_mut() {
                object
                    .entry("conversation_id".to_owned())
                    .or_insert_with(|| json!(context.resource_conversation_id()));
                if let Some(project_id) = context.project_id.as_ref() {
                    object
                        .entry("project_id".to_owned())
                        .or_insert_with(|| json!(project_id));
                }
            }
            crate::evidence::execute_http_tool(&app, session.clone(), name, &arguments).await
        }
        "list_knowledge_risk_types" | "search_knowledge_base" | "lookup_security_taxonomy" => {
            if let Err(error) = require_permission(&session, "knowledge:read") {
                Err(ApiError::Forbidden(error))
            } else {
                let settings = app
                    .config_document
                    .read()
                    .map(|document| crate::knowledge::knowledge_settings(&document))
                    .unwrap_or_default();
                if !settings.enabled {
                    Err(ApiError::ServiceUnavailable(
                        "knowledge is disabled; enable knowledge in settings".into(),
                    ))
                } else {
                    crate::knowledge::execute_tool_with_config(
                        &app.db,
                        &conversation_id,
                        name,
                        arguments,
                        &settings,
                    )
                    .await
                }
            }
        }
        "get_tool_execution" | "wait_tool_execution" | "cancel_tool_execution" => {
            execute_tool_control(&app, &session, name, arguments).await
        }
        "webshell_exec"
        | "webshell_file_list"
        | "webshell_file_read"
        | "webshell_file_write"
        | "manage_webshell_list"
        | "manage_webshell_add"
        | "manage_webshell_update"
        | "manage_webshell_delete"
        | "manage_webshell_test" => {
            crate::webshell::execute_tool(&app, session.clone(), name, arguments).await
        }
        "batch_task_list"
        | "batch_task_get"
        | "batch_task_create"
        | "batch_task_start"
        | "batch_task_rerun"
        | "batch_task_pause"
        | "batch_task_delete"
        | "batch_task_update_metadata"
        | "batch_task_update_schedule"
        | "batch_task_schedule_enabled"
        | "batch_task_add_task"
        | "batch_task_update_task"
        | "batch_task_remove_task" => {
            crate::server::batch::execute_batch_tool(
                &app,
                session.clone(),
                name,
                arguments,
                context.project_id.as_deref(),
            )
            .await
        }
        "deep_assessment_list"
        | "deep_assessment_review"
        | "deep_assessment_create"
        | "deep_assessment_steer"
        | "assessment_intents"
        | "assessment_assets"
        | "assessment_facts"
        | "assessment_findings"
        | "assessment_coverage_ledger"
        | "assessment_hypotheses"
        | "assessment_capabilities"
        | "assessment_credentials"
        | "assessment_acceptance"
        | "assessment_plan_notes"
        | "assessment_upsert_hypothesis"
        | "assessment_record_capability"
        | "assessment_anchor_assets"
        | "assessment_fact"
        | "assessment_endpoint"
        | "record_coverage"
        | "assessment_record_discovery"
        | "assessment_review_finding" => {
            crate::deep_assessment::execute_tool(
                &app,
                session.clone(),
                name,
                arguments,
                &conversation_id,
            )
            .await
        }
        "asm_list_resources"
        | "asm_test_connection"
        | "asm_get_task_profile"
        | "asm_list_task_options"
        | "asm_create_template"
        | "asm_create_task"
        | "asm_list_tasks"
        | "asm_get_task"
        | "asm_list_assets"
        | "asm_stop_task"
        | "asm_manage_task"
        | "asm_import_assets"
        | "asm_import_vulnerabilities" => {
            crate::asm::execute_tool(
                &app,
                session.clone(),
                name,
                arguments,
                context.project_id.as_deref(),
                &conversation_id,
                Some("agent_mcp"),
            )
            .await
        }
        "c2_listener" | "c2_session" | "c2_task" | "c2_task_manage" | "c2_payload" | "c2_event"
        | "c2_profile" | "c2_file" => {
            crate::c2::execute_tool(&app, session.clone(), name, arguments, &conversation_id).await
        }
        "analyze_image" => crate::vision::execute_tool(&app, session.clone(), arguments).await,
        _ => Err(ApiError::BadRequest(format!(
            "tool not implemented: {name}"
        ))),
    };
    match outcome {
        Ok(value) => json_tool_result(value),
        Err(error) => error_result(error),
    }
}

async fn execute_record_vulnerability(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    conversation_id: &str,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require_permission(session, "vulnerability:write").map_err(ApiError::Forbidden)?;
    if conversation_id.is_empty() {
        return Err(ApiError::BadRequest(
            "the tool must run inside a conversation".into(),
        ));
    }
    let project_id = require_conversation_project(app, context, conversation_id)
        .await
        .map_err(ApiError::BadRequest)?;
    if !project_id.is_empty() {
        let project = app
            .db
            .get_project(&project_id)
            .await?
            .ok_or_else(|| ApiError::NotFound("bound project not found".into()))?;
        if project.status == "archived" {
            return Err(ApiError::Conflict(
                "bound project is archived and cannot accept new vulnerabilities".into(),
            ));
        }
    }
    let required = [
        ("title", "title"),
        ("description", "description"),
        ("severity", "severity"),
        ("vulnerability_type", "vulnerability_type"),
        ("target", "target"),
        ("reproduction_steps", "reproduction_steps"),
        ("evidence", "evidence"),
        ("impact", "impact"),
        ("recommendation", "recommendation"),
    ];
    let missing = required
        .iter()
        .filter(|(key, _)| string_arg(arguments, key).is_empty())
        .map(|(_, label)| *label)
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(ApiError::BadRequest(format!(
            "missing required vulnerability fields: {}",
            missing.join(", ")
        )));
    }
    let severity = string_arg(arguments, "severity").to_ascii_lowercase();
    if !matches!(
        severity.as_str(),
        "critical" | "high" | "medium" | "low" | "info"
    ) {
        return Err(ApiError::BadRequest(
            "severity must be critical, high, medium, low or info".into(),
        ));
    }
    let title = string_arg(arguments, "title");
    let description = string_arg(arguments, "description");
    let vulnerability_type = string_arg(arguments, "vulnerability_type");
    let target = string_arg(arguments, "target");
    let evidence = string_arg(arguments, "evidence");
    let distinct_reason = string_arg(arguments, "force_distinct_reason");
    if distinct_reason.chars().count() > 500 {
        return Err(ApiError::BadRequest(
            "force_distinct_reason cannot exceed 500 characters".into(),
        ));
    }
    let asset_ids = string_list_arg(arguments, "asset_ids").unwrap_or_default();
    let evidence_receipts = string_list_arg(arguments, "evidence_receipt_ids").unwrap_or_default();
    let assessment = assessment_context_for_conversation(app, conversation_id).await?;
    let canonical_receipts = if let Some((task_id, step_id)) = assessment.as_ref() {
        validate_assessment_receipts(app, task_id, step_id, &evidence_receipts).await?
    } else {
        evidence_receipts.clone()
    };
    let corpus = format!("{title}\n{description}\n{evidence}");
    let fingerprint =
        csai_vulnerability_fingerprint(&vulnerability_type, &target, &corpus, &asset_ids);
    if distinct_reason.is_empty() {
        let existing_id = if fingerprint.is_empty() {
            None
        } else if !project_id.is_empty() {
            sqlx::query_scalar::<_, String>(
                "SELECT id FROM vulnerabilities WHERE fingerprint = ? AND project_id = ? AND status NOT IN ('false_positive', 'ignored') AND COALESCE(manually_archived, 0) = 0 ORDER BY created_at, id LIMIT 1",
            )
            .bind(&fingerprint)
            .bind(&project_id)
            .fetch_optional(app.db.pool())
            .await?
        } else if let Some((task_id, _)) = assessment.as_ref() {
            sqlx::query_scalar::<_, String>(
                "SELECT v.id FROM vulnerabilities v JOIN vulnerability_assessment_sources s ON s.vulnerability_id = v.id WHERE v.fingerprint = ? AND s.assessment_id = ? AND COALESCE(v.project_id, '') = '' AND v.status NOT IN ('false_positive', 'ignored') AND COALESCE(v.manually_archived, 0) = 0 ORDER BY v.created_at, v.id LIMIT 1",
            )
            .bind(&fingerprint)
            .bind(task_id)
            .fetch_optional(app.db.pool())
            .await?
        } else {
            sqlx::query_scalar::<_, String>(
                "SELECT id FROM vulnerabilities WHERE fingerprint = ? AND conversation_id = ? AND COALESCE(project_id, '') = '' AND status NOT IN ('false_positive', 'ignored') AND COALESCE(manually_archived, 0) = 0 ORDER BY created_at, id LIMIT 1",
            )
            .bind(&fingerprint)
            .bind(conversation_id)
            .fetch_optional(app.db.pool())
            .await?
        };
        if let Some(existing_id) = existing_id {
            if !app
                .db
                .user_can_access_vulnerability(&session.user.id, &session.scope, &existing_id)
                .await?
            {
                return Err(ApiError::Conflict(
                    "a finding with the same fingerprint exists in this scope but is not readable by the current identity; supply force_distinct_reason when the root cause differs".into(),
                ));
            }
            let updated = app
                .db
                .update_vulnerability(
                    &existing_id,
                    VulnerabilityUpdate {
                        title: Some(title),
                        description: Some(description),
                        severity: Some(severity),
                        r#type: Some(vulnerability_type),
                        target: Some(target),
                        preconditions: optional_string_arg(arguments, "preconditions"),
                        reproduction_steps: optional_string_arg(arguments, "reproduction_steps"),
                        evidence: Some(evidence),
                        impact: optional_string_arg(arguments, "impact"),
                        recommendation: optional_string_arg(arguments, "recommendation"),
                        retest_notes: optional_string_arg(arguments, "retest_notes"),
                        ..Default::default()
                    },
                )
                .await?
                .ok_or_else(|| ApiError::NotFound("existing vulnerability disappeared".into()))?;
            app.db
                .replace_vulnerability_links(&updated.id, &asset_ids, &canonical_receipts)
                .await?;
            return Ok(json!({
                "action": "updated",
                "deduplicated": true,
                "vulnerability": updated_with_quality(app, updated).await?,
            }));
        }
    }
    let vulnerability = app
        .db
        .create_vulnerability(
            &session.user.id,
            Vulnerability {
                conversation_id: conversation_id.to_owned(),
                project_id,
                title,
                description,
                severity,
                status: "open".into(),
                r#type: vulnerability_type,
                target,
                preconditions: string_arg(arguments, "preconditions"),
                reproduction_steps: string_arg(arguments, "reproduction_steps"),
                evidence,
                impact: string_arg(arguments, "impact"),
                recommendation: string_arg(arguments, "recommendation"),
                retest_notes: string_arg(arguments, "retest_notes"),
                fingerprint,
                ..Default::default()
            },
        )
        .await?;
    app.db
        .replace_vulnerability_links(&vulnerability.id, &asset_ids, &canonical_receipts)
        .await?;
    if let Some((task_id, step_id)) = assessment.as_ref() {
        link_assessment_finding(
            app,
            task_id,
            step_id,
            conversation_id,
            &vulnerability,
            &canonical_receipts,
        )
        .await?;
    }
    Ok(json!({
        "action": "created",
        "deduplicated": false,
        "vulnerability": updated_with_quality(app, vulnerability).await?,
    }))
}

async fn execute_list_vulnerabilities(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    conversation_id: &str,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require_permission(session, "vulnerability:read").map_err(ApiError::Forbidden)?;
    if conversation_id.is_empty() {
        return Err(ApiError::BadRequest(
            "the tool must run inside a conversation".into(),
        ));
    }
    let project_id = require_conversation_project(app, context, conversation_id)
        .await
        .map_err(ApiError::BadRequest)?;
    let mut scope = string_arg(arguments, "scope");
    if scope.is_empty() {
        scope = if project_id.is_empty() {
            "conversation".into()
        } else {
            "project".into()
        };
    }
    let mut filter = VulnerabilityFilter {
        q: {
            let q = string_arg(arguments, "q");
            if q.is_empty() {
                string_arg(arguments, "search")
            } else {
                q
            }
        },
        severity: string_arg(arguments, "severity").to_ascii_lowercase(),
        status: string_arg(arguments, "status").to_ascii_lowercase(),
        archived: Some(false),
        ..Default::default()
    };
    match scope.as_str() {
        "project" => {
            if project_id.is_empty() {
                return Err(ApiError::BadRequest(
                    "scope=project requires a bound project".into(),
                ));
            }
            filter.project_id = project_id;
        }
        "conversation" => filter.conversation_id = conversation_id.to_owned(),
        other => {
            return Err(ApiError::BadRequest(format!(
                "unsupported vulnerability scope: {other}"
            )));
        }
    }
    let limit = integer_arg(arguments, "limit", 50).clamp(1, 200);
    let offset = integer_arg(arguments, "offset", 0).max(0);
    let (items, total) = app
        .db
        .list_vulnerabilities(&session.user.id, &session.scope, limit, offset, &filter)
        .await?;
    Ok(json!({
        "scope": scope,
        "items": items,
        "total": total,
        "limit": limit,
        "offset": offset,
    }))
}

async fn load_accessible_vulnerability(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    id: &str,
) -> Result<Vulnerability, ApiError> {
    let allowed = app
        .db
        .user_can_access_vulnerability(&session.user.id, &session.scope, id)
        .await?;
    if !allowed {
        return Err(ApiError::NotFound(
            "vulnerability not found or not accessible".into(),
        ));
    }
    let vulnerability = app
        .db
        .get_vulnerability(id)
        .await?
        .ok_or_else(|| ApiError::NotFound("vulnerability not found".into()))?;
    let bound = context
        .project_id
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    if !bound.is_empty() && vulnerability.project_id != bound {
        return Err(ApiError::NotFound(
            "vulnerability is outside the current conversation project".into(),
        ));
    }
    Ok(vulnerability)
}

async fn execute_get_vulnerability(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    _conversation_id: &str,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require_permission(session, "vulnerability:read").map_err(ApiError::Forbidden)?;
    let id = string_arg(arguments, "id");
    if id.is_empty() {
        return Err(ApiError::BadRequest("id is required".into()));
    }
    let vulnerability = load_accessible_vulnerability(app, session, context, &id).await?;
    Ok(json!({ "vulnerability": updated_with_quality(app, vulnerability).await? }))
}

async fn execute_update_vulnerability(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    conversation_id: &str,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require_permission(session, "vulnerability:write").map_err(ApiError::Forbidden)?;
    let id = string_arg(arguments, "id");
    let status = string_arg(arguments, "status").to_ascii_lowercase();
    if id.is_empty() || status.is_empty() {
        return Err(ApiError::BadRequest("id and status are required".into()));
    }
    if !matches!(
        status.as_str(),
        "open" | "confirmed" | "fixed" | "false_positive" | "ignored"
    ) {
        return Err(ApiError::BadRequest("invalid vulnerability status".into()));
    }
    let note = string_arg(arguments, "retest_notes");
    if note.is_empty() {
        return Err(ApiError::BadRequest(
            "retest_notes with the reproduction method, observed response and conclusion is required".into(),
        ));
    }
    let review = AdversarialReviewInput::from_arguments(arguments);
    let present = review.is_present();
    if present || matches!(status.as_str(), "fixed" | "false_positive") {
        review.validate(&status)?;
    }
    load_accessible_vulnerability(app, session, context, &id).await?;
    app.db
        .apply_vulnerability_retest(&id, &status, &note, conversation_id)
        .await?;
    if present {
        app.db
            .save_vulnerability_quality(
                &id,
                &review.reachability,
                &review.preconditions,
                &review.reproducibility,
                &review.scope,
                &review.impact,
                review.control_reachable,
                review.mechanism_invalid,
                &review.blocked_by,
            )
            .await?;
    }
    let updated = app
        .db
        .get_vulnerability(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound("vulnerability not found".into()))?;
    Ok(json!({
        "action": "updated",
        "status": status,
        "vulnerability": updated_with_quality(app, updated).await?,
    }))
}

fn apply_asset_patch(asset: &mut Asset, arguments: &Value) -> Result<(), ApiError> {
    let string_fields = [
        ("project_id", 0),
        ("host", 1),
        ("ip", 2),
        ("domain", 3),
        ("protocol", 4),
        ("title", 5),
        ("server", 6),
        ("country", 7),
        ("province", 8),
        ("city", 9),
        ("responsible_person", 10),
        ("department", 11),
        ("business_system", 12),
        ("environment", 13),
        ("criticality", 14),
        ("source", 15),
        ("source_query", 16),
        ("status", 17),
    ];
    for (key, slot) in string_fields {
        if arguments.get(key).is_some() {
            let value = string_arg(arguments, key);
            match slot {
                0 => asset.project_id = value,
                1 => asset.host = value,
                2 => asset.ip = value,
                3 => asset.domain = value,
                4 => asset.protocol = value,
                5 => asset.title = value,
                6 => asset.server = value,
                7 => asset.country = value,
                8 => asset.province = value,
                9 => asset.city = value,
                10 => asset.responsible_person = value,
                11 => asset.department = value,
                12 => asset.business_system = value,
                13 => asset.environment = value,
                14 => asset.criticality = value,
                15 => asset.source = value,
                16 => asset.source_query = value,
                17 => asset.status = value,
                _ => {}
            }
        }
    }
    if arguments.get("port").is_some() {
        let port = integer_arg(arguments, "port", -1);
        if !(0..=65535).contains(&port) {
            return Err(ApiError::BadRequest(
                "port must be between 0 and 65535".into(),
            ));
        }
        asset.port = port;
    }
    if arguments.get("tags").is_some() {
        asset.tags = string_list_arg(arguments, "tags").unwrap_or_default();
    }
    Ok(())
}

async fn execute_create_asset(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require_permission(session, "asset:write").map_err(ApiError::Forbidden)?;
    let mut asset = Asset::default();
    apply_asset_patch(&mut asset, arguments)?;
    if asset.host.is_empty() && asset.ip.is_empty() && asset.domain.is_empty() {
        return Err(ApiError::BadRequest(
            "at least one of host, ip or domain is required".into(),
        ));
    }
    let requested = asset.project_id.clone();
    let project_id = bound_project(context, &requested).map_err(ApiError::Forbidden)?;
    ensure_project_access(app, session, &project_id)
        .await
        .map_err(ApiError::Forbidden)?;
    asset.project_id = project_id;
    crate::assets::normalize_asset(&mut asset);
    let dedup_key = crate::assets::asset_dedup_key(&asset);
    if let Some(existing_id) = app.db.asset_id_by_dedup_key(&dedup_key).await? {
        let accessible = app
            .db
            .get_asset(&existing_id, &session.user.id, &session.scope)
            .await?;
        if accessible.is_none() {
            return Err(ApiError::Forbidden(
                "an existing asset matches this deduplication key but is not accessible".into(),
            ));
        }
    }
    let result = app
        .db
        .upsert_assets(&session.user.id, vec![asset], "agent", "")
        .await?;
    let id = app
        .db
        .asset_id_by_dedup_key(&dedup_key)
        .await?
        .ok_or_else(|| ApiError::Internal("created asset could not be reloaded".into()))?;
    let saved = app
        .db
        .get_asset(&id, &session.user.id, &session.scope)
        .await?
        .ok_or_else(|| ApiError::Internal("created asset is not readable".into()))?;
    Ok(json!({
        "action": if result.updated > 0 { "updated" } else { "created" },
        "result": result,
        "asset": saved,
    }))
}

async fn execute_get_asset(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require_permission(session, "asset:read").map_err(ApiError::Forbidden)?;
    let id = string_arg(arguments, "id");
    if id.is_empty() {
        return Err(ApiError::BadRequest("id is required".into()));
    }
    let asset = app
        .db
        .get_asset(&id, &session.user.id, &session.scope)
        .await?
        .ok_or_else(|| ApiError::NotFound("asset not found or not accessible".into()))?;
    let bound = context
        .project_id
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    if !bound.is_empty() && asset.project_id != bound {
        return Err(ApiError::NotFound(
            "asset is outside the current conversation project".into(),
        ));
    }
    Ok(json!({ "asset": asset }))
}

async fn execute_query_assets(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require_permission(session, "asset:read").map_err(ApiError::Forbidden)?;
    let requested_project = string_arg(arguments, "project_id");
    let project_id = bound_project(context, &requested_project).map_err(ApiError::Forbidden)?;
    ensure_project_access(app, session, &project_id)
        .await
        .map_err(ApiError::Forbidden)?;
    let port = arguments
        .get("port")
        .and_then(Value::as_i64)
        .map(|value| {
            if (0..=65535).contains(&value) {
                Ok(value)
            } else {
                Err(ApiError::BadRequest(
                    "port must be between 0 and 65535".into(),
                ))
            }
        })
        .transpose()?;
    let filter = AssetFilter {
        q: string_arg(arguments, "q"),
        status: string_arg(arguments, "status").to_ascii_lowercase(),
        protocol: string_arg(arguments, "protocol").to_ascii_lowercase(),
        project_id,
        source: string_arg(arguments, "source"),
        tag: string_arg(arguments, "tag"),
        risk_level: string_arg(arguments, "risk_level"),
        host: string_arg(arguments, "host"),
        ip: string_arg(arguments, "ip"),
        domain: string_arg(arguments, "domain"),
        port,
        sort_by: string_arg(arguments, "sort_by").to_ascii_lowercase(),
        sort_order: string_arg(arguments, "sort_order").to_ascii_lowercase(),
        ..Default::default()
    };
    let page = integer_arg(arguments, "page", 1).max(1);
    let page_size = integer_arg(arguments, "page_size", 20).clamp(1, 50);
    let (items, total) = app
        .db
        .list_assets(
            &session.user.id,
            &session.scope,
            page_size,
            (page - 1) * page_size,
            &filter,
        )
        .await?;
    Ok(json!({
        "items": items,
        "total": total,
        "page": page,
        "page_size": page_size,
        "total_pages": ((total + page_size - 1) / page_size).max(1),
    }))
}

async fn execute_update_asset(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require_permission(session, "asset:write").map_err(ApiError::Forbidden)?;
    let id = string_arg(arguments, "id");
    if id.is_empty() {
        return Err(ApiError::BadRequest("id is required".into()));
    }
    let mut asset = app
        .db
        .get_asset(&id, &session.user.id, &session.scope)
        .await?
        .ok_or_else(|| ApiError::NotFound("asset not found or not accessible".into()))?;
    let bound = context
        .project_id
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    if !bound.is_empty() && asset.project_id != bound {
        return Err(ApiError::Forbidden(
            "asset is outside the current conversation project".into(),
        ));
    }
    apply_asset_patch(&mut asset, arguments)?;
    let project_id = bound_project(context, &asset.project_id).map_err(ApiError::Forbidden)?;
    ensure_project_access(app, session, &project_id)
        .await
        .map_err(ApiError::Forbidden)?;
    asset.project_id = project_id;
    let updated = app
        .db
        .update_asset(&id, asset, &session.user.id, &session.scope)
        .await?
        .ok_or_else(|| ApiError::NotFound("asset not found".into()))?;
    Ok(json!({ "action": "updated", "asset": updated }))
}

async fn execute_delete_asset(
    app: &AppState,
    session: &Session,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require_permission(session, "asset:delete").map_err(ApiError::Forbidden)?;
    let id = string_arg(arguments, "id");
    if id.is_empty() {
        return Err(ApiError::BadRequest("id is required".into()));
    }
    let deleted = app
        .db
        .delete_assets(std::slice::from_ref(&id), &session.user.id, &session.scope)
        .await?;
    if deleted == 0 {
        return Err(ApiError::NotFound(
            "asset not found or not accessible".into(),
        ));
    }
    Ok(json!({ "deleted": true, "id": id }))
}

async fn execute_complete_asset_scan(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    conversation_id: &str,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require_permission(session, "asset:write").map_err(ApiError::Forbidden)?;
    let id = string_arg(arguments, "id");
    if id.is_empty() || conversation_id.is_empty() {
        return Err(ApiError::BadRequest(
            "id and a conversation context are required".into(),
        ));
    }
    let asset = app
        .db
        .get_asset(&id, &session.user.id, &session.scope)
        .await?
        .ok_or_else(|| ApiError::NotFound("asset not found or not accessible".into()))?;
    let bound = context
        .project_id
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    if !bound.is_empty() && asset.project_id != bound {
        return Err(ApiError::Forbidden(
            "asset is outside the current conversation project".into(),
        ));
    }
    if !app
        .db
        .complete_asset_scan(&id, conversation_id, &session.user.id, &session.scope)
        .await?
    {
        return Err(ApiError::NotFound("asset not found".into()));
    }
    let updated = app
        .db
        .get_asset(&id, &session.user.id, &session.scope)
        .await?
        .ok_or_else(|| ApiError::NotFound("asset not found".into()))?;
    Ok(json!({ "action": "scan_completed", "asset": updated }))
}

async fn resolve_project_for_tool(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    requested: &str,
    require_project: bool,
) -> Result<Option<crate::projects::Project>, ApiError> {
    let bound = context
        .project_id
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    let mut target = requested.trim().to_owned();
    if !bound.is_empty() {
        if !target.is_empty() && target != bound {
            return Err(ApiError::Forbidden(
                "cannot access a different project from this conversation".into(),
            ));
        }
        target = bound.to_owned();
    }
    if target.is_empty() {
        if require_project {
            return Err(ApiError::BadRequest(
                "the current conversation is not bound to a project".into(),
            ));
        }
        return Ok(None);
    }
    let direct = app.db.get_project(&target).await?;
    let project = if let Some(project) = direct {
        project
    } else {
        let (projects, _) = app
            .db
            .list_projects_for_access(&session.user.id, &session.scope, "", &target, 50, 0)
            .await?;
        projects
            .into_iter()
            .find(|project| project.name.eq_ignore_ascii_case(&target))
            .ok_or_else(|| ApiError::NotFound("project not found".into()))?
    };
    ensure_project_access(app, session, &project.id)
        .await
        .map_err(ApiError::Forbidden)?;
    Ok(Some(project))
}

async fn execute_get_project_scope(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require_permission(session, "project:read").map_err(ApiError::Forbidden)?;
    let requested = string_arg(arguments, "project_id");
    if let Some(project) =
        resolve_project_for_tool(app, session, context, &requested, false).await?
    {
        let parsed =
            serde_json::from_str::<Value>(&project.scope_json).unwrap_or_else(|_| json!({}));
        let (_, asset_count) = app
            .db
            .list_assets(
                &session.user.id,
                &session.scope,
                1,
                0,
                &AssetFilter {
                    project_id: project.id.clone(),
                    ..Default::default()
                },
            )
            .await?;
        let facts = app
            .db
            .list_project_facts(&project.id, "", "", "", false, 1, 0)
            .await
            .unwrap_or_default();
        return Ok(json!({
            "project": {
                "id": project.id,
                "name": project.name,
                "description": project.description,
                "status": project.status,
                "scope": parsed,
                "raw_scope_json": project.scope_json,
                "asset_count": asset_count,
                "fact_count": facts.len(),
            }
        }));
    }
    let search = string_arg(arguments, "search");
    let status = {
        let value = string_arg(arguments, "status");
        if value.is_empty() || value == "all" {
            String::new()
        } else {
            value
        }
    };
    let limit = integer_arg(arguments, "limit", 20).clamp(1, 50);
    let (projects, total) = app
        .db
        .list_projects_for_access(&session.user.id, &session.scope, &status, &search, limit, 0)
        .await?;
    Ok(json!({
        "projects": projects,
        "total": total,
    }))
}

fn checkpoint_visible(fact: &ProjectFact, conversation_id: &str, include_history: bool) -> bool {
    !fact_key_is_checkpoint(&fact.fact_key)
        || include_history
        || (!conversation_id.trim().is_empty() && fact.source_conversation_id == conversation_id)
}

fn checkpoint_reference_label(fact: &ProjectFact, conversation_id: &str) -> Option<String> {
    if !fact_key_is_checkpoint(&fact.fact_key) {
        return None;
    }
    let label =
        if !conversation_id.trim().is_empty() && fact.source_conversation_id == conversation_id {
            "当前会话工作记录"
        } else {
            "历史参考，非当前任务；核对当前授权、目标及凭据有效性"
        };
    Some(format!(
        "{label}；来源会话={}；更新时间={}",
        if fact.source_conversation_id.is_empty() {
            "未知来源"
        } else {
            &fact.source_conversation_id
        },
        fact.updated_at
    ))
}

#[allow(clippy::type_complexity)]
fn resolve_project_fact_links(
    arguments: &Value,
    body: &str,
) -> Result<Option<Vec<(String, String, String)>>, ApiError> {
    if let Some(raw) = arguments.get("links") {
        let items = raw
            .as_array()
            .ok_or_else(|| ApiError::BadRequest("links must be an array".into()))?;
        let mut links = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let object = item
                .as_object()
                .ok_or_else(|| ApiError::BadRequest(format!("links[{index}] must be an object")))?;
            let source = object
                .get("from")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| ApiError::BadRequest(format!("links[{index}].from is required")))?;
            crate::projects::validate_fact_key(source).map_err(|error| {
                ApiError::BadRequest(format!("links[{index}].from is invalid: {error}"))
            })?;
            let edge_type = object
                .get("type")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| ApiError::BadRequest(format!("links[{index}].type is required")))?;
            let edge_type = normalize_fact_edge_type(edge_type).map_err(|error| {
                ApiError::BadRequest(format!("links[{index}].type is invalid: {error}"))
            })?;
            let confidence = normalize_fact_edge_confidence(
                object
                    .get("confidence")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            );
            links.push((source.to_owned(), edge_type, confidence));
        }
        return Ok(Some(links));
    }
    let parsed = parse_project_fact_links_from_body(body)?;
    Ok((!parsed.is_empty()).then_some(parsed))
}

pub(crate) fn parse_project_fact_links_from_body(
    body: &str,
) -> Result<Vec<(String, String, String)>, ApiError> {
    let mut links = Vec::new();
    let mut in_associations = false;
    let mut in_sync_block = false;
    for raw_line in body.lines() {
        let line = raw_line.trim().trim_start_matches(['-', '*']).trim();
        if line == "## 关联" {
            in_associations = true;
            in_sync_block = false;
            continue;
        }
        if in_associations && line.starts_with("## ") {
            in_associations = false;
            in_sync_block = false;
            continue;
        }
        let mut edge_type = None;
        let mut source = None;
        for prefix in ["依赖事实:", "依赖事实："] {
            if let Some(value) = line.strip_prefix(prefix) {
                edge_type = Some("depends_on");
                source = Some(value.trim());
                break;
            }
        }
        if edge_type.is_none() {
            for prefix in ["相关 fact_key:", "相关 fact_key："] {
                if let Some(value) = line.strip_prefix(prefix) {
                    edge_type = Some("supports");
                    source = Some(value.trim());
                    break;
                }
            }
        }
        if let Some((candidate_type, candidate_source)) = edge_type.zip(source) {
            let candidate_type = normalize_fact_edge_type(candidate_type)
                .map_err(|error| ApiError::BadRequest(error.to_string()))?;
            crate::projects::validate_fact_key(candidate_source)
                .map_err(|error| ApiError::BadRequest(error.to_string()))?;
            links.push((
                candidate_source.to_owned(),
                candidate_type,
                "tentative".into(),
            ));
            continue;
        }
        if in_associations && line.contains("结构化关系边（自动同步）") {
            in_sync_block = true;
            continue;
        }
        if in_sync_block {
            if line.is_empty() || line.starts_with("（") {
                continue;
            }
            let Some((candidate_type, candidate_source)) = line.split_once(':') else {
                continue;
            };
            if let Ok(candidate_type) = normalize_fact_edge_type(candidate_type)
                && crate::projects::validate_fact_key(candidate_source.trim()).is_ok()
            {
                links.push((
                    candidate_source.trim().to_owned(),
                    candidate_type,
                    "tentative".into(),
                ));
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    links.retain(|(source, edge_type, _)| seen.insert((source.clone(), edge_type.clone())));
    Ok(links)
}

async fn visible_fact_edges(
    app: &AppState,
    project_id: &str,
    fact_key: &str,
    conversation_id: &str,
    include_history: bool,
) -> Result<Vec<ProjectFactEdge>, ApiError> {
    let mut edges = app
        .db
        .list_incoming_project_fact_edges(project_id, fact_key)
        .await?;
    edges.extend(
        app.db
            .list_outgoing_project_fact_edges(project_id, fact_key)
            .await?,
    );
    let mut seen = std::collections::HashSet::new();
    edges.retain(|edge| seen.insert(edge.id.clone()));
    let mut visible = Vec::with_capacity(edges.len());
    for edge in edges {
        if visible_fact_key_checkpoint(
            app,
            project_id,
            &edge.source_fact_key,
            conversation_id,
            include_history,
        )
        .await?
            && visible_fact_key_checkpoint(
                app,
                project_id,
                &edge.target_fact_key,
                conversation_id,
                include_history,
            )
            .await?
        {
            visible.push(edge);
        }
    }
    Ok(visible)
}

async fn updated_with_quality(
    app: &AppState,
    vulnerability: Vulnerability,
) -> Result<Value, ApiError> {
    let id = vulnerability.id.clone();
    let mut value = serde_json::to_value(&vulnerability)
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    if let Some(quality) = app.db.vulnerability_quality(&id).await? {
        value["quality"] = quality;
    }
    let asset_ids = app.db.vulnerability_asset_ids(&id).await?;
    value["asset_ids"] = json!(asset_ids);
    let receipts = sqlx::query_scalar::<_, String>(
        "SELECT receipt_id FROM vulnerability_evidence_receipts WHERE vulnerability_id = ? ORDER BY receipt_id",
    )
    .bind(&id)
    .fetch_all(app.db.pool())
    .await?;
    value["evidence_receipt_ids"] = json!(receipts);
    Ok(value)
}

struct AdversarialReviewInput {
    reachability: String,
    preconditions: String,
    reproducibility: String,
    scope: String,
    impact: String,
    control_reachable: bool,
    mechanism_invalid: bool,
    blocked_by: String,
}

impl AdversarialReviewInput {
    fn from_arguments(arguments: &Value) -> Self {
        Self {
            reachability: string_arg(arguments, "reachability"),
            preconditions: string_arg(arguments, "preconditions"),
            reproducibility: string_arg(arguments, "reproducibility"),
            scope: string_arg(arguments, "scope"),
            impact: string_arg(arguments, "impact"),
            control_reachable: bool_arg(arguments, "control_reachable", false),
            mechanism_invalid: bool_arg(arguments, "mechanism_invalid", false),
            blocked_by: string_arg(arguments, "blocked_by").to_ascii_lowercase(),
        }
    }

    fn is_present(&self) -> bool {
        !self.reachability.is_empty()
            || !self.preconditions.is_empty()
            || !self.reproducibility.is_empty()
            || !self.scope.is_empty()
            || !self.impact.is_empty()
            || !self.blocked_by.is_empty()
            || self.control_reachable
            || self.mechanism_invalid
    }

    fn validate(&self, status: &str) -> Result<(), ApiError> {
        if !matches!(
            self.blocked_by.as_str(),
            "" | "waf" | "missing_login" | "single_failure"
        ) {
            return Err(ApiError::BadRequest(
                "blocked_by must be waf, missing_login or single_failure".into(),
            ));
        }
        if !self.blocked_by.is_empty() && status != "open" {
            return Err(ApiError::BadRequest(
                "waf, missing_login and single_failure can only keep the finding open".into(),
            ));
        }
        let five_dimensions = [
            &self.reachability,
            &self.preconditions,
            &self.reproducibility,
            &self.scope,
            &self.impact,
        ]
        .iter()
        .all(|value| !value.trim().is_empty());
        if matches!(status, "fixed" | "false_positive") {
            if !five_dimensions {
                return Err(ApiError::BadRequest(
                    "fixed and false_positive require reachability, preconditions, reproducibility, scope and impact".into(),
                ));
            }
            if !self.control_reachable || !self.mechanism_invalid {
                return Err(ApiError::BadRequest(
                    "fixed and false_positive require control_reachable=true and mechanism_invalid=true".into(),
                ));
            }
        } else if status == "confirmed" && !five_dimensions {
            return Err(ApiError::BadRequest(
                "confirmed review requires reachability, preconditions, reproducibility, scope and impact".into(),
            ));
        }
        Ok(())
    }
}

async fn assessment_context_for_conversation(
    app: &AppState,
    conversation_id: &str,
) -> Result<Option<(String, String)>, ApiError> {
    let count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM deep_assessment_sessions WHERE conversation_id = ?",
    )
    .bind(conversation_id)
    .fetch_one(app.db.pool())
    .await?;
    if count != 1 {
        return Ok(None);
    }
    let batch_count =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM batch_tasks WHERE conversation_id = ?")
            .bind(conversation_id)
            .fetch_one(app.db.pool())
            .await?;
    if batch_count > 0 {
        return Ok(None);
    }
    let row = sqlx::query(
        "SELECT task_id, step_id FROM deep_assessment_sessions WHERE conversation_id = ? LIMIT 1",
    )
    .bind(conversation_id)
    .fetch_optional(app.db.pool())
    .await?;
    Ok(row.map(|row| {
        (
            row.get::<String, _>("task_id"),
            row.get::<String, _>("step_id"),
        )
    }))
}

async fn validate_assessment_receipts(
    app: &AppState,
    task_id: &str,
    step_id: &str,
    refs: &[String],
) -> Result<Vec<String>, ApiError> {
    if refs.is_empty() || refs.len() > 32 {
        return Err(ApiError::BadRequest(
            "assessment findings must cite 1-32 completed original execution receipts from this intent; record inferred leads as facts instead".into(),
        ));
    }
    let mut canonical = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for reference in refs {
        let reference = reference.trim();
        let id = sqlx::query_scalar::<_, String>(
            "SELECT id FROM deep_assessment_calls WHERE task_id = ? AND step_id = ? AND (id = ? OR execution_id = ?) AND status = 'completed' AND tool NOT LIKE 'assessment_%' AND tool NOT IN ('record_vulnerability', 'list_vulnerabilities', 'get_vulnerability', 'web_search', 'web_fetch', 'read_http_evidence', 'bind_http_evidence') LIMIT 1",
        )
        .bind(task_id)
        .bind(step_id)
        .bind(reference)
        .bind(reference)
        .fetch_optional(app.db.pool())
        .await?
        .ok_or_else(|| {
            ApiError::BadRequest(format!(
                "evidence {reference} is not a completed original execution receipt belonging to this assessment intent"
            ))
        })?;
        if seen.insert(id.clone()) {
            canonical.push(id);
        }
    }
    Ok(canonical)
}

async fn link_assessment_finding(
    app: &AppState,
    task_id: &str,
    step_id: &str,
    conversation_id: &str,
    vulnerability: &Vulnerability,
    receipts: &[String],
) -> Result<(), ApiError> {
    let task_row = sqlx::query("SELECT title, payload FROM deep_assessments WHERE id = ?")
        .bind(task_id)
        .fetch_optional(app.db.pool())
        .await?
        .ok_or_else(|| ApiError::NotFound("assessment task not found".into()))?;
    let task_name = task_row.get::<String, _>("title");
    let payload: Value =
        serde_json::from_str(&task_row.get::<String, _>("payload")).unwrap_or_else(|_| json!({}));
    let step_title = payload["steps"]
        .as_array()
        .and_then(|steps| {
            steps
                .iter()
                .find(|step| step["id"].as_str() == Some(step_id))
        })
        .and_then(|step| step["title"].as_str())
        .unwrap_or(step_id)
        .to_owned();
    let now = crate::db::sqlite_time_now();
    sqlx::query(
        "INSERT INTO vulnerability_assessment_sources (vulnerability_id, assessment_id, assessment_name, step_id, step_title, conversation_id) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(vulnerability_id) DO UPDATE SET assessment_id = excluded.assessment_id, assessment_name = excluded.assessment_name, step_id = excluded.step_id, step_title = excluded.step_title, conversation_id = excluded.conversation_id",
    )
    .bind(&vulnerability.id)
    .bind(task_id)
    .bind(&task_name)
    .bind(step_id)
    .bind(&step_title)
    .bind(conversation_id)
    .execute(app.db.pool())
    .await?;
    let state = if receipts.is_empty() {
        "unreviewed"
    } else {
        sqlx::query(
            "INSERT INTO deep_assessment_finding_reviews (id, vulnerability_id, task_id, step_id, verdict, reason, evidence_json, created_at) VALUES (?, ?, ?, ?, 'reported', ?, ?, ?)",
        )
        .bind(format!("review-{}", uuid::Uuid::new_v4().simple()))
        .bind(&vulnerability.id)
        .bind(task_id)
        .bind(step_id)
        .bind("original reproduction receipts are linked and await an independent review")
        .bind(json!(receipts).to_string())
        .bind(&now)
        .execute(app.db.pool())
        .await?;
        "reported"
    };
    sqlx::query(
        "INSERT INTO deep_assessment_nodes (task_id, id, step_id, kind, state, title, body, source, updated_round, updated_at) VALUES (?, ?, ?, 'finding', ?, ?, ?, ?, 0, ?) ON CONFLICT(task_id, id) DO UPDATE SET state = excluded.state, title = excluded.title, body = excluded.body, source = excluded.source, updated_at = excluded.updated_at",
    )
    .bind(task_id)
    .bind(format!("finding:{}", vulnerability.id))
    .bind(step_id)
    .bind(state)
    .bind(&vulnerability.title)
    .bind("See the linked vulnerability for reproduction steps, evidence and independent review results.")
    .bind(json!({"vulnerability_id": vulnerability.id, "evidence": receipts}).to_string())
    .bind(&now)
    .execute(app.db.pool())
    .await?;
    sqlx::query(
        "INSERT OR IGNORE INTO deep_assessment_edges (task_id, source_id, target_id, relation) VALUES (?, ?, ?, 'produces')",
    )
    .bind(task_id)
    .bind(format!("step:{step_id}"))
    .bind(format!("finding:{}", vulnerability.id))
    .execute(app.db.pool())
    .await?;
    for receipt in receipts {
        sqlx::query(
            "INSERT OR IGNORE INTO deep_assessment_edges (task_id, source_id, target_id, relation) VALUES (?, ?, ?, 'supports')",
        )
        .bind(task_id)
        .bind(format!("receipt:{receipt}"))
        .bind(format!("finding:{}", vulnerability.id))
        .execute(app.db.pool())
        .await?;
    }
    sqlx::query(
        "INSERT INTO deep_assessment_changes (task_id, version) VALUES (?, 1) ON CONFLICT(task_id) DO UPDATE SET version = version + 1",
    )
    .bind(task_id)
    .execute(app.db.pool())
    .await?;
    Ok(())
}

pub(crate) fn csai_vulnerability_fingerprint(
    vulnerability_type: &str,
    target: &str,
    corpus: &str,
    asset_ids: &[String],
) -> String {
    let class = fingerprint_class(vulnerability_type, corpus);
    let asset = fingerprint_asset(asset_ids, target, corpus);
    let endpoint = fingerprint_endpoint(target, corpus);
    if class.is_empty() || asset.is_empty() || endpoint.is_empty() {
        return String::new();
    }
    let digest = Sha256::digest(format!("{class}\0{asset}\0{endpoint}").as_bytes());
    format!("fp:{}", &hex::encode(digest)[..32])
}

fn fingerprint_class(vulnerability_type: &str, corpus: &str) -> String {
    let cwe = regex::Regex::new(r"(?i)\bcwe-?\s*(\d+)\b").expect("valid cwe regex");
    let haystack = format!("{vulnerability_type}\n{corpus}");
    if let Some(captures) = cwe.captures(&haystack) {
        let digits = captures.get(1).map_or("", |value| value.as_str());
        let id = digits.trim_start_matches('0');
        return format!("cwe-{}", if id.is_empty() { "0" } else { id });
    }
    regex::Regex::new(r"[^\p{L}\p{N}]+")
        .expect("valid class regex")
        .replace_all(vulnerability_type.trim(), "_")
        .trim_matches('_')
        .to_lowercase()
}

fn fingerprint_asset(asset_ids: &[String], target: &str, corpus: &str) -> String {
    let mut ids = asset_ids
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    ids.sort();
    ids.dedup();
    if !ids.is_empty() {
        return format!("ids:{}", ids.join(","));
    }
    let pattern = regex::Regex::new(r#"(?i)\bhttps?://[^\s"'<>\]]+"#).expect("valid url regex");
    for raw in [target, corpus] {
        if let Some(candidate) = pattern.find(raw) {
            let trimmed = candidate
                .as_str()
                .trim_end_matches(['.', ',', ';', ':', '!', ')']);
            if let Ok(parsed) = url::Url::parse(trimmed)
                && let Some(host) = parsed.host_str()
            {
                let host = host.trim_end_matches('.').to_ascii_lowercase();
                let port = parsed.port_or_known_default();
                return match port {
                    Some(port) => format!("host:{host}:{port}"),
                    None => format!("host:{host}"),
                };
            }
        }
    }
    let host = target
        .split(['/', '?', '#', ' ', '\t'])
        .next()
        .unwrap_or("");
    if host.is_empty() {
        String::new()
    } else {
        format!("host:{}", host.to_ascii_lowercase())
    }
}

fn fingerprint_endpoint(target: &str, corpus: &str) -> String {
    let pattern = regex::Regex::new(r#"(?i)\bhttps?://[^\s"'<>\]]+"#).expect("valid url regex");
    let mut path = String::new();
    let mut params = Vec::new();
    for raw in [target, corpus] {
        if !path.is_empty() {
            break;
        }
        for candidate in pattern.find_iter(raw).take(4) {
            let trimmed = candidate
                .as_str()
                .trim_end_matches(['.', ',', ';', ':', '!', ')']);
            if let Ok(parsed) = url::Url::parse(trimmed) {
                let normalized = normalize_fingerprint_path(parsed.path());
                if !normalized.is_empty() {
                    path = normalized;
                    params.extend(
                        parsed
                            .query_pairs()
                            .map(|(name, _)| name.to_ascii_lowercase())
                            .filter(|name| !name.is_empty()),
                    );
                    break;
                }
            }
        }
    }
    let param_regex = regex::Regex::new(
        r#"(?i)\b(?:param(?:eter)?|field)\s*(?:=|:|\s+)\s*["']?([a-zA-Z_][a-zA-Z0-9_.-]{0,63})"#,
    )
    .expect("valid parameter regex");
    for captures in param_regex.captures_iter(corpus) {
        if let Some(name) = captures.get(1) {
            params.push(name.as_str().to_ascii_lowercase());
        }
    }
    params.sort();
    params.dedup();
    if path.is_empty() && params.is_empty() {
        return String::new();
    }
    if params.is_empty() {
        format!("path:{path}")
    } else {
        format!("path:{path}|params:{}", params.join(","))
    }
}

fn normalize_fingerprint_path(path: &str) -> String {
    let mut path = path.trim().to_ascii_lowercase();
    if path.is_empty() || path == "/" {
        return String::new();
    }
    let uuid =
        regex::Regex::new(r"(?i)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
            .expect("valid uuid regex");
    path = uuid.replace_all(&path, "{id}").into_owned();
    let mut parts = path
        .split('/')
        .map(|part| {
            if !part.is_empty()
                && part != "{id}"
                && part.chars().all(|character| character.is_ascii_digit())
            {
                "{id}"
            } else {
                part
            }
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    while parts.len() > 1 && parts.last().is_some_and(String::is_empty) {
        parts.pop();
    }
    parts.join("/").trim_end_matches('/').to_owned()
}

async fn visible_fact_key_checkpoint(
    app: &AppState,
    project_id: &str,
    fact_key: &str,
    conversation_id: &str,
    include_history: bool,
) -> Result<bool, ApiError> {
    if !fact_key_is_checkpoint(fact_key) || include_history {
        return Ok(true);
    }
    let Some(fact) = app.db.get_project_fact_by_key(project_id, fact_key).await? else {
        return Ok(true);
    };
    Ok(checkpoint_visible(&fact, conversation_id, false))
}

async fn execute_upsert_project_fact(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    conversation_id: &str,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require_permission(session, "project:write").map_err(ApiError::Forbidden)?;
    let project = resolve_project_for_tool(app, session, context, "", true)
        .await?
        .ok_or_else(|| ApiError::BadRequest("no bound project".into()))?;
    if project.status == "archived" {
        return Err(ApiError::Conflict(
            "project is archived; restore it before changing facts".into(),
        ));
    }
    let fact_key = string_arg(arguments, "fact_key");
    let summary = string_arg(arguments, "summary");
    if fact_key.is_empty() || summary.is_empty() {
        return Err(ApiError::BadRequest(
            "fact_key and summary are required".into(),
        ));
    }
    if fact_key.starts_with("note/context-") {
        return Err(ApiError::Forbidden(
            "note/context-* records are system-managed and cannot be overwritten".into(),
        ));
    }
    crate::projects::validate_fact_key(&fact_key)?;
    let existing = app
        .db
        .get_project_fact_by_key(&project.id, &fact_key)
        .await?;
    let category = {
        let value = string_arg(arguments, "category");
        if value.is_empty() {
            existing
                .as_ref()
                .map(|fact| fact.category.clone())
                .unwrap_or_else(|| "note".into())
        } else {
            value
        }
    };
    let confidence = {
        let value = string_arg(arguments, "confidence").to_ascii_lowercase();
        if value.is_empty() {
            existing
                .as_ref()
                .map(|fact| fact.confidence.clone())
                .unwrap_or_else(|| "tentative".into())
        } else {
            value
        }
    };
    if !matches!(
        confidence.as_str(),
        "confirmed" | "tentative" | "deprecated"
    ) {
        return Err(ApiError::BadRequest(
            "confidence must be confirmed, tentative or deprecated".into(),
        ));
    }
    let confirmation_note = {
        let value = string_arg(arguments, "confirmation_note");
        if value.is_empty() {
            existing
                .as_ref()
                .map(|fact| fact.confirmation_note.clone())
                .unwrap_or_default()
        } else {
            value
        }
    };
    if confidence == "confirmed" && confirmation_note.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "confirmed facts require confirmation_note".into(),
        ));
    }
    let body = {
        let value = arguments
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if value.trim().is_empty() {
            existing
                .as_ref()
                .map(|fact| fact.body.clone())
                .unwrap_or_default()
        } else {
            value.to_owned()
        }
    };
    let pinned = arguments
        .get("pinned")
        .and_then(Value::as_bool)
        .or_else(|| existing.as_ref().map(|fact| fact.pinned))
        .unwrap_or(false);
    let related_vulnerability_id = optional_string_arg(arguments, "related_vulnerability_id")
        .unwrap_or_else(|| {
            existing
                .as_ref()
                .map(|fact| fact.related_vulnerability_id.clone())
                .unwrap_or_default()
        });
    let asset_ids = string_list_arg(arguments, "asset_ids");
    let execution_ids = string_list_arg(arguments, "execution_ids");
    let resolved_links = resolve_project_fact_links(arguments, &body)?;
    let fact = app
        .db
        .save_project_fact(
            &project.id,
            &fact_key,
            &category,
            &summary,
            &body,
            &confidence,
            pinned,
            &related_vulnerability_id,
            &confirmation_note,
            asset_ids.as_deref(),
            execution_ids.as_deref(),
            Some(conversation_id),
        )
        .await?;
    if let Some(links) = resolved_links {
        app.db
            .replace_incoming_project_fact_edges(&project.id, &fact_key, &links)
            .await?;
    }
    let edges = visible_fact_edges(app, &project.id, &fact_key, conversation_id, false).await?;
    Ok(json!({ "fact": fact, "edges": edges }))
}

async fn execute_get_project_fact(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    conversation_id: &str,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require_permission(session, "project:read").map_err(ApiError::Forbidden)?;
    let project = resolve_project_for_tool(app, session, context, "", true)
        .await?
        .ok_or_else(|| ApiError::BadRequest("no bound project".into()))?;
    let key = string_arg(arguments, "fact_key");
    if key.is_empty() {
        return Err(ApiError::BadRequest("fact_key is required".into()));
    }
    let include_history = bool_arg(arguments, "include_history", false);
    let fact = app
        .db
        .get_project_fact_by_key(&project.id, &key)
        .await?
        .ok_or_else(|| ApiError::NotFound("project fact not found".into()))?;
    if !checkpoint_visible(&fact, conversation_id, include_history) {
        return Err(ApiError::Forbidden(
            "this checkpoint belongs to another conversation; set include_history=true to read it as historical reference".into(),
        ));
    }
    let edges =
        visible_fact_edges(app, &project.id, &key, conversation_id, include_history).await?;
    Ok(json!({
        "fact": fact,
        "edges": edges,
        "checkpoint_reference": checkpoint_reference_label(&fact, conversation_id),
    }))
}

async fn execute_list_project_facts(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    conversation_id: &str,
    name: &str,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require_permission(session, "project:read").map_err(ApiError::Forbidden)?;
    let project = resolve_project_for_tool(app, session, context, "", true)
        .await?
        .ok_or_else(|| ApiError::BadRequest("no bound project".into()))?;
    let search = if name == "search_project_facts" {
        let query = string_arg(arguments, "query");
        if query.is_empty() {
            return Err(ApiError::BadRequest("query is required".into()));
        }
        query
    } else {
        string_arg(arguments, "query")
    };
    let limit = integer_arg(arguments, "limit", 50).clamp(1, 200);
    let offset = integer_arg(arguments, "offset", 0).max(0);
    let items = app
        .db
        .list_project_facts_scoped(
            &project.id,
            &string_arg(arguments, "category"),
            &string_arg(arguments, "confidence"),
            &search,
            &string_arg(arguments, "source_conversation_id"),
            bool_arg(arguments, "include_history", false),
            conversation_id,
            false,
            limit,
            offset,
        )
        .await?;
    Ok(json!({
        "items": items.iter().map(|fact| {
            json!({
                "fact": fact,
                "checkpoint_reference": checkpoint_reference_label(fact, conversation_id),
            })
        }).collect::<Vec<_>>(),
        "count": items.len(),
        "limit": limit,
        "offset": offset,
    }))
}

async fn execute_project_fact_confidence(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    conversation_id: &str,
    arguments: &Value,
    deprecate: bool,
) -> Result<Value, ApiError> {
    require_permission(session, "project:write").map_err(ApiError::Forbidden)?;
    let project = resolve_project_for_tool(app, session, context, "", true)
        .await?
        .ok_or_else(|| ApiError::BadRequest("no bound project".into()))?;
    let key = string_arg(arguments, "fact_key");
    if key.is_empty() {
        return Err(ApiError::BadRequest("fact_key is required".into()));
    }
    if fact_key_is_checkpoint(&key) {
        let fact = app
            .db
            .get_project_fact_by_key(&project.id, &key)
            .await?
            .ok_or_else(|| ApiError::NotFound("project fact not found".into()))?;
        if !checkpoint_visible(&fact, conversation_id, false) {
            return Err(ApiError::Forbidden(
                "cannot modify another conversation's automatic checkpoint".into(),
            ));
        }
    }
    if deprecate {
        if !app.db.deprecate_project_fact(&project.id, &key).await? {
            return Err(ApiError::NotFound("project fact not found".into()));
        }
        Ok(json!({ "fact_key": key, "confidence": "deprecated" }))
    } else {
        let confidence = {
            let value = string_arg(arguments, "confidence");
            if value == "confirmed" {
                "confirmed"
            } else {
                "tentative"
            }
        };
        if !app
            .db
            .restore_project_fact(&project.id, &key, confidence)
            .await?
        {
            return Err(ApiError::NotFound("project fact not found".into()));
        }
        Ok(json!({ "fact_key": key, "confidence": confidence }))
    }
}

fn fact_key_is_checkpoint(key: &str) -> bool {
    key.starts_with("note/context-")
}

async fn execute_project_credentials(
    app: &AppState,
    session: &Session,
    context: &ToolContext,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require_permission(session, "project:read").map_err(ApiError::Forbidden)?;
    let project = resolve_project_for_tool(app, session, context, "", true)
        .await?
        .ok_or_else(|| ApiError::BadRequest("no bound project".into()))?;
    let action = string_arg(arguments, "action").to_ascii_lowercase();
    match action.as_str() {
        "" | "list" => {
            let rows = sqlx::query(
                "SELECT id, project_id, label, role_tag, auth_kind, username, target_scope, allowed_purposes, secret_enc, secret_hint, notes, expires_at, revoked_at, revoked_reason, revision, created_at, updated_at FROM project_credentials WHERE project_id = ? ORDER BY updated_at DESC, id",
            )
            .bind(&project.id)
            .fetch_all(app.db.pool())
            .await?;
            let credentials = rows
                .iter()
                .map(|row| {
                    let secret_set = !row.get::<String, _>("secret_enc").is_empty();
                    json!({
                        "id": row.get::<String, _>("id"),
                        "project_id": row.get::<String, _>("project_id"),
                        "label": row.get::<String, _>("label"),
                        "role_tag": row.get::<String, _>("role_tag"),
                        "auth_kind": row.get::<String, _>("auth_kind"),
                        "username": row.get::<String, _>("username"),
                        "target_scope": row.get::<String, _>("target_scope"),
                        "allowed_purposes": serde_json::from_str::<Value>(&row.get::<String, _>("allowed_purposes")).unwrap_or_else(|_| json!([])),
                        "secret_set": secret_set,
                        "secret_hint": row.get::<String, _>("secret_hint"),
                        "notes": row.get::<String, _>("notes"),
                        "expires_at": row.try_get::<Option<String>, _>("expires_at").ok().flatten(),
                        "revoked_at": row.try_get::<Option<String>, _>("revoked_at").ok().flatten(),
                        "revoked_reason": row.get::<String, _>("revoked_reason"),
                        "revision": row.get::<i64, _>("revision"),
                        "created_at": row.get::<String, _>("created_at"),
                        "updated_at": row.get::<String, _>("updated_at"),
                    })
                })
                .collect::<Vec<_>>();
            Ok(json!({ "credentials": credentials }))
        }
        "reveal" => {
            let credential_id = string_arg(arguments, "credential_id");
            if credential_id.is_empty() {
                return Err(ApiError::BadRequest(
                    "credential_id is required for reveal".into(),
                ));
            }
            let row = sqlx::query(
                "SELECT id, project_id, label, role_tag, auth_kind, username, target_scope, allowed_purposes, secret_enc, secret_hint, notes, expires_at, revoked_at, revoked_reason, revision, created_at, updated_at FROM project_credentials WHERE project_id = ? AND id = ?",
            )
            .bind(&project.id)
            .bind(&credential_id)
            .fetch_optional(app.db.pool())
            .await?
            .ok_or_else(|| ApiError::NotFound("credential not found".into()))?;
            if row
                .try_get::<Option<String>, _>("revoked_at")
                .ok()
                .flatten()
                .is_some()
            {
                return Err(ApiError::Forbidden("credential has been revoked".into()));
            }
            if let Some(expires_at) = row
                .try_get::<Option<String>, _>("expires_at")
                .ok()
                .flatten()
                && expires_at.trim() <= crate::db::sqlite_time_now().as_str()
            {
                return Err(ApiError::Forbidden("credential has expired".into()));
            }
            let target_url = string_arg(arguments, "target_url");
            let target_scope = row.get::<String, _>("target_scope");
            if !target_scope.trim().is_empty()
                && (target_url.is_empty()
                    || !target_url
                        .to_ascii_lowercase()
                        .contains(&target_scope.trim().to_ascii_lowercase()))
            {
                return Err(ApiError::Forbidden(
                    "target_url does not match the credential target scope".into(),
                ));
            }
            let allowed_purposes: Vec<String> =
                serde_json::from_str(&row.get::<String, _>("allowed_purposes")).unwrap_or_default();
            let purpose = string_arg(arguments, "purpose");
            if !allowed_purposes.is_empty()
                && !allowed_purposes
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(&purpose))
            {
                return Err(ApiError::Forbidden(
                    "purpose is not allowed for this credential".into(),
                ));
            }
            let encrypted = row.get::<String, _>("secret_enc");
            let secret = crate::secrets::decrypt_for_state(app, &encrypted)?;
            Ok(json!({
                "credential": {
                    "id": row.get::<String, _>("id"),
                    "project_id": row.get::<String, _>("project_id"),
                    "label": row.get::<String, _>("label"),
                    "auth_kind": row.get::<String, _>("auth_kind"),
                    "username": row.get::<String, _>("username"),
                    "target_scope": row.get::<String, _>("target_scope"),
                    "purpose": purpose,
                    "secret": secret,
                }
            }))
        }
        _ => Err(ApiError::BadRequest("action must be list or reveal".into())),
    }
}

async fn execute_tool_control(
    app: &AppState,
    session: &Session,
    name: &str,
    arguments: &Value,
) -> Result<Value, ApiError> {
    let permission = if name == "cancel_tool_execution" {
        "monitor:write"
    } else {
        "monitor:read"
    };
    require_permission(session, permission).map_err(ApiError::Forbidden)?;
    let execution_id = string_arg(arguments, "execution_id");
    if execution_id.is_empty() {
        return Err(ApiError::BadRequest("execution_id is required".into()));
    }
    let row_visible = app
        .db
        .list_tool_executions(&session.user.id, &session.scope, "", "", 100_000, 0)
        .await?
        .0
        .into_iter()
        .find(|item| item.id == execution_id)
        .ok_or_else(|| ApiError::NotFound("execution not found".into()))?;
    if name == "cancel_tool_execution" {
        let run_id = execution_id.split(':').next().unwrap_or(&execution_id);
        let cancelled = app
            .runtime
            .run(run_id)
            .map(|entry| entry.cancel())
            .unwrap_or(false);
        if !cancelled {
            return Err(ApiError::Conflict(
                "execution is no longer active and cannot be cancelled".into(),
            ));
        }
        return Ok(json!({
            "execution_id": execution_id,
            "cancelled": true,
            "reason": string_arg(arguments, "reason"),
        }));
    }
    if name == "get_tool_execution" {
        return Ok(execution_view(&row_visible, arguments));
    }
    let timeout = integer_arg(arguments, "timeout_seconds", 60).clamp(1, 600);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(timeout as u64);
    loop {
        let latest = app
            .db
            .list_tool_executions(&session.user.id, &session.scope, "", "", 100_000, 0)
            .await?
            .0
            .into_iter()
            .find(|item| item.id == execution_id)
            .ok_or_else(|| ApiError::NotFound("execution not found".into()))?;
        if latest.status != "running" {
            return Ok(execution_view(&latest, arguments));
        }
        if tokio::time::Instant::now() >= deadline {
            let mut value = execution_view(&latest, arguments);
            value["timed_out"] = json!(true);
            return Ok(value);
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

fn execution_view(execution: &crate::operations::ToolExecution, arguments: &Value) -> Value {
    let include_partial = bool_arg(arguments, "include_partial_output", true);
    let max_bytes =
        integer_arg(arguments, "partial_output_max_bytes", 4096).clamp(1, 65536) as usize;
    let partial = if include_partial && !execution.partial_output.is_empty() {
        let bytes = execution.partial_output.as_bytes();
        let start = bytes.len().saturating_sub(max_bytes);
        Some(String::from_utf8_lossy(&bytes[start..]).into_owned())
    } else {
        None
    };
    json!({
        "execution_id": execution.id,
        "tool": execution.tool_name,
        "status": execution.status,
        "started_at": execution.start_time,
        "ended_at": execution.end_time,
        "duration": execution.duration,
        "error": execution.error,
        "result": execution.result,
        "partial_output": partial,
        "partial_output_bytes": execution.partial_output_bytes,
        "partial_output_truncated": execution.partial_output_truncated,
        "partial_output_updated_at": execution.partial_output_updated_at,
    })
}
