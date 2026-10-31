//! Durable workflow scripting: TypeScript scripts orchestrate agents through a small host API,
//! and every host call is journaled so a run can be replayed from its journal.

#![forbid(unsafe_code)]

pub mod catalog;
pub mod decision;
pub mod engine;
pub mod host;
pub mod meta;
pub mod request;
pub mod run;
mod script;
pub mod snapshot;
pub mod validate;

pub const DEEP_RESEARCH_NAME: &str = "deep-research";
pub const DEEP_RESEARCH_SOURCE: &str = include_str!("../builtins/deep-research.ts");
pub const REVIEW_CHANGES_NAME: &str = "review-changes";
pub const REVIEW_CHANGES_SOURCE: &str = include_str!("../builtins/review-changes.ts");
pub const ROOT_CAUSE_NAME: &str = "root-cause";
pub const ROOT_CAUSE_SOURCE: &str = include_str!("../builtins/root-cause.ts");
/// The authoring guide the `skill` tool offers as `caudra-workflow-dev`, with
/// its frontmatter. It lives beside the engine so its examples are tested
/// against the API they describe.
pub const WORKFLOW_SKILL: &str = include_str!("../skill/SKILL.md");

pub use catalog::{
    CatalogEntry, InvalidEntry, LaunchRequest, RHAI_EXTENSION, RHAI_REFUSED, SCRIPT_EXTENSIONS,
    WorkflowCatalog, is_script_file_of,
};
pub use decision::{RerankRequest, ScriptQuestions};
pub use engine::{DECLARATIONS, EngineError, Program, RunParams, warm};
pub use host::{
    AgentRequest, AgentResult, CallKey, CallKind, CapabilityMode, DecisionRequest, DecisionResult,
    HostError, HostReply, HostRequest, ModelJob, UnknownCapabilityMode, UnknownModelJob,
    WorkflowHost,
};
pub use meta::{MetaError, PhaseMeta, WorkflowMeta, is_valid_workflow_name, parse_meta};
pub use request::{WorkflowError, WorkflowRequest, WorkflowResponse};
pub use run::{EngineLimits, PauseKind, PauseKindError, WorkflowOutcome};
pub use snapshot::{
    AgentRosterEntry, CallState, DEFAULT_AGENT_BUDGET, LogLine, MAX_ACTIVE_RUNS, MAX_AGENT_BUDGET,
    MAX_CALL_BODY_BYTES, MAX_CALL_PREVIEW_BYTES, MAX_PHASE_HISTORY, MAX_RUN_LOG_ENTRIES,
    PhaseRecord, RosterState, RunCall, RunCallBody, RunDetail, RunEvent, RunEventKind,
    RunHistoryEntry, RunSnapshot, RunStatus, RunUsage, SourceKind, WORKFLOW_ABI_VERSION,
    WORKFLOW_LANGUAGE_VERSION, WorkflowEvent, WorkflowState, call_body, call_preview,
};
pub use validate::{SmokeResult, ValidationError, ValidationReport, silent, validate};

/// A stable hash of a request, for the run inspector's ledger.
pub fn request_hash(request: &serde_json::Value) -> String {
    workcell_js_runtime::sha256_hex(&[workcell_js_runtime::canonical_json(request).as_bytes()])
}

#[cfg(test)]
mod tests {
    use super::*;

    const TS_FENCE: &str = "```ts";
    const FENCE: &str = "```";
    const EXAMPLES_MSG: &str = "the skill must carry complete examples";

    /// Every fenced `ts` block that starts with a `meta` header. Fragments
    /// without one are illustrations, not scripts.
    fn skill_scripts() -> Vec<String> {
        WORKFLOW_SKILL
            .split(TS_FENCE)
            .skip(1)
            .filter_map(|rest| {
                rest.split_once(FENCE)
                    .map(|(block, _)| block.trim().to_owned())
            })
            .filter(|block| block.starts_with("export const meta"))
            .collect()
    }

    /// The guide promises that its examples run. A change to the API that
    /// breaks one must update the guide in the same change.
    #[test]
    fn every_complete_example_in_the_skill_validates() {
        let scripts = skill_scripts();
        assert!(scripts.len() >= 3, "{EXAMPLES_MSG}");
        smol::block_on(async {
            for script in scripts {
                let name = parse_meta(&script).map(|meta| meta.name);
                let report = validate(&script, &silent())
                    .await
                    .unwrap_or_else(|error| panic!("{name:?}: {error}"));
                assert!(
                    matches!(report.smoke.outcome, WorkflowOutcome::Completed(_)),
                    "{name:?}: {:?}",
                    report.smoke.outcome
                );
            }
        });
    }

    #[test]
    fn bundled_deep_research_header_matches_its_name() {
        let meta = parse_meta(DEEP_RESEARCH_SOURCE).expect("bundled script has a valid header");
        assert_eq!(meta.name, DEEP_RESEARCH_NAME);
        assert_eq!(
            meta.phases
                .iter()
                .map(|phase| phase.title.as_str())
                .collect::<Vec<_>>(),
            ["Plan", "Research", "Verify", "Report"]
        );
    }
}
