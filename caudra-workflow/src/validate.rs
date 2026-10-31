use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_lock::OnceCell;
use serde_json::{Map, Value, json};
use workcell_js_runtime::{
    CallId, Ending, Entry, Image, Journal, JournalSink, Phase, PhaseSink, Settlement, StopHandle,
};

use crate::engine::{EngineError, Program, RunParams};
use crate::host::{AgentResult, CallKey, DecisionRequest, HostReply, HostRequest, WorkflowHost};
use crate::meta::WorkflowMeta;
use crate::run::{EngineLimits, WorkflowOutcome};

const SMOKE_QUERY: &str = "smoke query";
const SMOKE_OBJECTIVE: &str = "smoke objective";
const SMOKE_AGENT_ID: &str = "smoke";
const SMOKE_DECISION_MODEL: &str = "smoke";
const SMOKE_SCRATCH_DIR: &str = "smoke-scratch";
const SMOKE_POLLS: u64 = 5_000;
const SMOKE_MAX_HOST_CALLS: u32 = 64;
/// Enough that a budget-aware script takes its full path during validation
/// rather than the degraded one it keeps for a nearly spent run.
const SMOKE_AGENT_BUDGET: u32 = 128;
const SMOKE_GUEST_TIME: Duration = Duration::from_secs(10);
const SMOKE_SEED: u64 = 0;
const SMOKE_START_UNIX_MS: u64 = 0;

static SMOKE_IMAGE: OnceCell<Image> = OnceCell::new();

#[derive(Debug, Clone, PartialEq)]
pub struct ValidationReport {
    pub meta: WorkflowMeta,
    pub smoke: SmokeResult,
}

/// What one canned run observed. Agents answer `{}` and scratch writes succeed, so this exercises
/// exactly one path through the script; a `Failed` outcome is reported as `ValidationError::Smoke`.
#[derive(Debug, Clone, PartialEq)]
pub struct SmokeResult {
    pub outcome: WorkflowOutcome,
    pub host_calls: u64,
    pub phases_seen: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    #[error(transparent)]
    Engine(#[from] EngineError),
    #[error("smoke run failed: {0}")]
    Smoke(String),
}

#[derive(Default)]
struct Calls {
    replies: VecDeque<(CallKey, HostReply)>,
    count: u64,
    phases: Vec<String>,
}

#[derive(Default)]
struct SmokeHost(Mutex<Calls>);

impl SmokeHost {
    fn calls(&self) -> MutexGuard<'_, Calls> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn inert_result() -> AgentResult {
    AgentResult {
        agent_id: SMOKE_AGENT_ID.into(),
        success: true,
        output: json!({}),
        cancelled: false,
        tokens_used: 0,
        duration_ms: 0,
    }
}

/// Answers every question with its first option and every predicate with 0.
fn inert_answers(request: &DecisionRequest) -> Value {
    let mut answers = Map::new();
    for (id, question) in request.questions.as_object().into_iter().flatten() {
        let answer = match question["type"].as_str() {
            Some("choice") => {
                let options: Vec<&String> = question["criteria"]
                    .as_object()
                    .map(|options| options.keys().collect())
                    .unwrap_or_default();
                let probabilities: Map<String, Value> = options
                    .iter()
                    .enumerate()
                    .map(|(index, option)| {
                        ((*option).clone(), json!(if index == 0 { 1.0 } else { 0.0 }))
                    })
                    .collect();
                json!({ "type": "choice", "choice": options.first(), "probabilities": probabilities, "confidence": 1.0 })
            }
            Some("score") => {
                let mut legend = Map::new();
                let mut probabilities = Map::new();
                for (index, level) in question["criteria"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    legend.insert(index.to_string(), level.clone());
                    probabilities
                        .insert(index.to_string(), json!(if index == 0 { 1.0 } else { 0.0 }));
                }
                json!({ "type": "score", "score": 0.0, "legend": legend, "probabilities": probabilities, "confidence": 1.0 })
            }
            _ => json!({ "type": "noul", "noul": 0.0 }),
        };
        answers.insert(id.clone(), answer);
    }
    json!({
        "answers": answers,
        "model": request.model.clone().unwrap_or_else(|| SMOKE_DECISION_MODEL.into()),
    })
}

impl WorkflowHost for SmokeHost {
    fn start(&self, calls: Vec<(CallKey, HostRequest)>) {
        let mut state = self.calls();
        for (key, request) in calls {
            state.count += 1;
            let reply = match request {
                HostRequest::Agent(_) => Ok(json!(inert_result())),
                HostRequest::Decision { request, .. } => Ok(inert_answers(&request)),
                HostRequest::ScratchFile { name, .. } => {
                    Ok(Value::String(format!("{SMOKE_SCRATCH_DIR}/{name}")))
                }
            };
            state.replies.push_back((key, reply));
        }
    }

    fn next(&self) -> Option<(CallKey, HostReply)> {
        self.calls().replies.pop_front()
    }

    fn phase(&self, title: &str) {
        self.calls().phases.push(title.to_owned());
    }

    fn log(&self, _message: &str) {}

    fn watch(&self, _stop: StopHandle) {}
}

/// Keeps the smoke run's journal in memory only.
struct Unrecorded;

impl JournalSink for Unrecorded {
    type Error = std::convert::Infallible;

    fn issued(&mut self, _calls: &[(CallId, Entry)]) -> Result<(), Self::Error> {
        Ok(())
    }

    fn settled(&mut self, _call: CallId, _settlement: &Settlement) -> Result<(), Self::Error> {
        Ok(())
    }

    fn finish(&mut self, _ending: &Ending) -> Result<(), Self::Error> {
        Ok(())
    }
}

fn smoke_args() -> Value {
    json!({ "query": SMOKE_QUERY, "objective": SMOKE_OBJECTIVE })
}

fn smoke_limits() -> EngineLimits {
    EngineLimits {
        polls: SMOKE_POLLS,
        max_host_calls: SMOKE_MAX_HOST_CALLS,
        guest_time: SMOKE_GUEST_TIME,
        ..EngineLimits::default()
    }
}

/// Reads the header, type checks the script, then smoke-runs it once against a canned host.
pub async fn validate(
    source: &str,
    progress: &Arc<dyn PhaseSink>,
) -> Result<ValidationReport, ValidationError> {
    let program = Program::check(source, progress)
        .await?
        .rebased(&SMOKE_IMAGE, smoke_limits())
        .await?;
    let host = Arc::new(SmokeHost::default());
    let smoke_host = Arc::clone(&host);
    let (program, outcome) = smol::unblock(move || {
        let journal = Journal::new(program.start_record(SMOKE_SEED, SMOKE_START_UNIX_MS));
        let outcome = program.run(RunParams {
            args: smoke_args(),
            journal,
            sink: Unrecorded,
            host: smoke_host,
            agent_budget: SMOKE_AGENT_BUDGET,
        });
        (program, outcome)
    })
    .await;
    if let WorkflowOutcome::Failed(error) = outcome {
        return Err(ValidationError::Smoke(error));
    }
    let calls = host.calls();
    Ok(ValidationReport {
        meta: program.meta().clone(),
        smoke: SmokeResult {
            outcome,
            host_calls: calls.count,
            phases_seen: calls.phases.clone(),
        },
    })
}

/// A phase sink for callers with no status line.
pub fn silent() -> Arc<dyn PhaseSink> {
    Arc::new(|_: Phase| {})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision::MAX_RERANK_BATCH;
    use crate::meta::MetaError;
    use crate::{
        DEEP_RESEARCH_NAME, DEEP_RESEARCH_SOURCE, REVIEW_CHANGES_NAME, REVIEW_CHANGES_SOURCE,
        ROOT_CAUSE_NAME, ROOT_CAUSE_SOURCE,
    };

    const META: &str = r#"export const meta = { name: "t", description: "d" };"#;
    const RERANK_CANDIDATES: usize = MAX_RERANK_BATCH + 1;
    const RERANK_BATCHES: u64 = 2;
    const TYPE_ERROR: &str = "TS2322";

    fn check(source: &str) -> Result<ValidationReport, ValidationError> {
        smol::block_on(validate(source, &silent()))
    }

    #[test]
    fn decisions_smoke_run_with_deterministic_typed_answers() {
        let source = format!(
            r#"{META}
            const result = await decide(args, [
                {{ type: "predicate", name: "ready", instructions: "Ready?" }},
                {{ type: "choice", name: "route", instructions: "Route?", choices: [{{ value: "a", description: "first" }}, "b"] }},
                {{ type: "score", name: "level", instructions: "Level?", levels: ["low", "high"] }},
            ]);
            return [result.by_name.ready, result.by_name.route.choice, result.by_name.level.score, result.model];"#
        );
        let report = check(&source).expect("validates");
        assert_eq!(report.smoke.host_calls, 1);
        assert_eq!(
            report.smoke.outcome,
            WorkflowOutcome::Completed(json!([
                {"type": "predicate", "name": "ready", "probability": 0},
                "a",
                0,
                SMOKE_DECISION_MODEL
            ]))
        );
        assert_eq!(
            check(&source).expect("validates").smoke.outcome,
            report.smoke.outcome
        );
    }

    #[test]
    fn rerank_smoke_runs_one_host_call_per_batch() {
        let source = format!(
            r#"{META}
            const candidates = Array.from({{ length: {RERANK_CANDIDATES} }}, (_, index) => `candidate ${{index}}`);
            return (await rerank(args.query, candidates)).map((entry) => entry.index);"#
        );
        let report = check(&source).expect("validates");
        assert_eq!(report.smoke.host_calls, RERANK_BATCHES);
        assert_eq!(
            report.smoke.outcome,
            WorkflowOutcome::Completed(json!((0..RERANK_CANDIDATES).collect::<Vec<_>>()))
        );
    }

    #[test]
    fn deep_research_validates_on_the_inert_path() {
        let report = check(DEEP_RESEARCH_SOURCE).expect("deep-research validates");
        assert_eq!(report.meta.name, DEEP_RESEARCH_NAME);
        assert_eq!(report.smoke.phases_seen, ["Plan", "Research"]);
        assert!(report.smoke.host_calls > 0);
        assert!(matches!(
            report.smoke.outcome,
            WorkflowOutcome::Completed(_)
        ));
    }

    /// Agents answer `{}` on the smoke path, so `readable` reads as false and this pins the
    /// earliest exit: a survey that read nothing still reaches a written artifact instead of
    /// dispatching reviewers over it.
    #[test]
    fn review_changes_validates_on_the_inert_path() {
        let report = check(REVIEW_CHANGES_SOURCE).expect("review-changes validates");
        assert_eq!(report.meta.name, REVIEW_CHANGES_NAME);
        assert_eq!(report.smoke.phases_seen, ["Survey"]);
        assert!(matches!(
            report.smoke.outcome,
            WorkflowOutcome::Completed(_)
        ));
    }

    /// An inert host yields no observations, so this pins the earliest exit: a run that saw
    /// nothing still writes an artifact rather than failing.
    #[test]
    fn root_cause_validates_on_the_inert_path() {
        let report = check(ROOT_CAUSE_SOURCE).expect("root-cause validates");
        assert_eq!(report.meta.name, ROOT_CAUSE_NAME);
        assert_eq!(report.smoke.phases_seen, ["Evidence"]);
        assert!(matches!(
            report.smoke.outcome,
            WorkflowOutcome::Completed(_)
        ));
    }

    #[test]
    fn runtime_error_on_the_smoke_path_is_reported() {
        let source = format!(
            "{META}\nconst result = await agent(\"go\");\nreturn result.output.missing.deeper;\n"
        );
        match check(&source) {
            Err(ValidationError::Smoke(message)) => {
                assert!(message.contains("deeper"), "{message}")
            }
            other => panic!("expected smoke failure, got {other:?}"),
        }
    }

    #[test]
    fn type_errors_are_reported_before_the_smoke_run() {
        let source = format!("{META}\nconst count: number = \"three\";\nreturn count;\n");
        match check(&source) {
            Err(ValidationError::Engine(EngineError::Check(diagnostics))) => {
                assert!(diagnostics.contains(TYPE_ERROR), "{diagnostics}")
            }
            other => panic!("expected a type error, got {other:?}"),
        }
    }

    #[test]
    fn meta_errors_take_precedence() {
        assert_eq!(
            check("const x = 1;"),
            Err(ValidationError::Engine(EngineError::Meta(
                MetaError::MetaNotFirst
            )))
        );
    }

    #[test]
    fn paused_smoke_runs_are_reported_not_failed() {
        let source = format!("{META}\npause(\"user\", \"need input\");\n");
        let report = check(&source).expect("pause is a valid outcome");
        assert!(matches!(
            report.smoke.outcome,
            WorkflowOutcome::Paused { .. }
        ));
        assert_eq!(report.smoke.host_calls, 0);
    }
}
