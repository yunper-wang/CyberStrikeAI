use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;

use crate::asm_upstream;
use crate::assets::Asset;
use crate::db::DatabaseError;
use crate::server::{ApiError, AppState, Authenticated};
use crate::vulnerabilities::Vulnerability;

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct ListQuery {
    page: i64,
    page_size: i64,
    status: String,
    provider: String,
    resource_id: String,
    project_id: String,
    query: String,
    option_id: String,
    kind: String,
}

#[derive(Default)]
pub struct AsmRuntime {
    continuation_delivery_jobs: Mutex<HashSet<String>>,
}

fn now() -> String {
    crate::db::sqlite_time_now()
}

mod continuation_core;
pub use continuation_core::{ContinuationConsumption, consume_continuation_task};
pub(crate) use continuation_core::stop_continuations_for_conversation;
use continuation_core::*;
mod task_helpers;
use task_helpers::*;
mod continuation_runtime;
pub use continuation_runtime::{reconcile_asm_once, start_background_worker};
mod resources_tasks;
pub use resources_tasks::{
    create_resource, create_task, delete_resource, list_resources, task_options, task_profile,
    test_resource, update_resource,
};
use resources_tasks::*;
mod task_queries;
pub use task_queries::{create_template, get_task, list_tasks, stop_task, sync_task};
use task_queries::*;
mod continuation_admin;
pub use continuation_admin::list_continuations;
mod results;
pub use results::{
    import_assets, import_vulnerabilities, request_results_sync, screenshot_content,
    sync_screenshots, task_result_detail, task_results,
};
use results::*;
mod imports_assets;
use imports_assets::*;
mod imports_vulnerabilities;
use imports_vulnerabilities::*;
mod tools;
pub(crate) use tools::execute_tool;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_normalization_accepts_provider_colors_and_numeric_levels() {
        assert_eq!(normalized_severity("red", "vulnerability"), "high");
        assert_eq!(normalized_severity("orange", "vulnerability"), "medium");
        assert_eq!(normalized_severity("yellow", "vulnerability"), "medium");
        assert_eq!(normalized_severity("blue", "vulnerability"), "low");
        assert_eq!(normalized_severity("green", "vulnerability"), "info");
        assert_eq!(normalized_severity("5", "vulnerability"), "critical");
        assert_eq!(normalized_severity("4", "vulnerability"), "critical");
        assert_eq!(normalized_severity("0", "vulnerability"), "info");
        assert_eq!(normalized_severity("", "takeover"), "high");
        assert_eq!(normalized_severity("", "fileleak"), "medium");
        assert_eq!(severity_rank("critical"), 5);
        assert_eq!(severity_rank("high"), 4);
        assert_eq!(severity_rank("medium"), 3);
        assert_eq!(severity_rank("low"), 2);
        assert_eq!(severity_rank("info"), 1);
        assert_eq!(severity_rank(""), 0);
    }

    #[test]
    fn execution_profile_resolves_provider_specific_templates() {
        let profile = task_execution_profile(
            asm_upstream::PROVIDER_ARL,
            &json!({ "policy_id": "policy-1", "policy_name": "Baseline" }),
            &json!({}),
        );
        assert_eq!(profile["kind"], "policy");
        assert_eq!(profile["label"], "ARL 策略");
        assert_eq!(profile["id"], "policy-1");
        assert_eq!(profile["name"], "Baseline");

        let profile = task_execution_profile(
            asm_upstream::PROVIDER_SCOPESENTRY,
            &json!({ "template_id": "tpl-1" }),
            &json!({
                "effective_template": {
                    "template_name": "Deep Scan",
                    "port_scope": "all",
                    "selected_poc_count": 42
                }
            }),
        );
        assert_eq!(profile["kind"], "template");
        assert_eq!(profile["id"], "tpl-1");
        assert_eq!(profile["name"], "Deep Scan");
        assert_eq!(profile["port_scope"], "all");
        assert_eq!(profile["selected_poc_count"], 42);

        let profile = task_execution_profile(
            asm_upstream::PROVIDER_XINGRIN,
            &json!({ "engine_ids": [1, 2], "engine_names": ["nmap", "nuclei"] }),
            &json!({}),
        );
        assert_eq!(profile["kind"], "engine");
        assert_eq!(profile["ids"], json!(["1", "2"]));
        assert_eq!(profile["names"], json!(["nmap", "nuclei"]));
    }

    #[test]
    fn vulnerability_import_types_are_provider_checked_and_lowercased() {
        let types = normalize_import_vulnerability_types(
            asm_upstream::PROVIDER_ARL,
            &[
                " Vulnerability ".into(),
                "takeover".into(),
                "vulnerability".into(),
            ],
            true,
        );
        assert_eq!(types, vec!["vulnerability"]);

        let types =
            normalize_import_vulnerability_types(asm_upstream::PROVIDER_SCOPESENTRY, &[], true);
        assert_eq!(types, vec!["vulnerability", "takeover", "sensitive"]);
    }
}
