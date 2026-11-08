//! What crosses between a workflow's prelude and the engine: the synchronous calls the prelude
//! makes, the requests its host calls carry, and the values that answer them. Only JSON crosses.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use workcell_js_runtime::{HostCall, Stop};

use crate::decision::{
    PROBABILITY, RERANK_CANDIDATES_TYPE, RERANK_QUERY_TYPE, RERANK_THRESHOLD_RANGE,
    RERANK_TOP_K_TYPE, RerankRequest, ScriptQuestions, decide_label, ranked, rerank_batches,
    rerank_label, rerank_scores,
};
use crate::host::{
    AgentRequest, DecisionRequest, HostRequest, UnknownCapabilityMode, UnknownModelJob,
    WorkflowHost,
};
use crate::run::{EngineLimits, PauseKind};

pub(crate) const AGENT: &str = "agent";
pub(crate) const DECIDE: &str = "decide";
pub(crate) const WRITE_SCRATCH_FILE: &str = "write_scratch_file";

const ARGS: &str = "args";
const PHASE: &str = "phase";
const LOG: &str = "log";
const BUDGET: &str = "budget";
const PAUSE: &str = "pause";
const DECISION: &str = "decision";
const ANSWERS: &str = "answers";
const RERANK: &str = "rerank";
const RANKED: &str = "ranked";

const OPT_PROMPT: &str = "prompt";
const OPT_LABEL: &str = "label";
const OPT_CAPABILITY_MODE: &str = "capability_mode";
const OPT_OUTPUT_SCHEMA: &str = "output_schema";
const OPT_PHASE: &str = "phase";
const OPT_PROFILE: &str = "profile";
const OPT_MODEL_JOB: &str = "model_job";
const OPT_MODEL: &str = "model";
const OPT_TIMEOUT_MS: &str = "timeout_ms";
const OPT_THRESHOLD: &str = "threshold";
const OPT_TOP_K: &str = "top_k";
const AGENT_OPTIONS: [&str; 6] = [
    OPT_LABEL,
    OPT_CAPABILITY_MODE,
    OPT_OUTPUT_SCHEMA,
    OPT_PHASE,
    OPT_PROFILE,
    OPT_MODEL_JOB,
];
const RERANK_OPTIONS: [&str; 4] = [OPT_MODEL, OPT_TIMEOUT_MS, OPT_THRESHOLD, OPT_TOP_K];
const DECISION_FUNCTION: &str = "decide()";
const RERANK_FUNCTION: &str = "rerank()";
const RANK_INDEX: &str = "index";
const RANK_SCORE: &str = "score";

pub(crate) const EMPTY_PROMPT: &str = "agent prompt must be a non-empty string";
pub(crate) const PROMPT_CONFLICT: &str =
    "agent option `prompt` conflicts with the positional prompt";
pub(crate) const SCHEMA_TYPE: &str = "agent option `output_schema` must be an object";
const OPTIONS_TYPE: &str = "options must be an object";
pub(crate) const UNKNOWN_RERANK_OPTION: &str = "unknown rerank option";
const NOT_JSON: &str = "the arguments did not arrive as a JSON list";
const PAUSED: &str = "the workflow paused";

/// How a run ended from inside the script, beyond what the runtime reports.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Halt {
    Pause { kind: PauseKind, message: String },
    Fatal(String),
}

/// What the engine and the prelude's synchronous calls share during one attempt.
#[derive(Debug, Default)]
pub(crate) struct Shared {
    /// A resume is feeding back what an earlier attempt already showed, so `phase` and `log`
    /// stay silent.
    pub(crate) replaying: bool,
    pub(crate) halt: Option<Halt>,
    log_entries: u64,
    log_bytes: usize,
}

pub(crate) type SharedState = Arc<Mutex<Shared>>;

impl Shared {
    pub(crate) fn new(replaying: bool) -> SharedState {
        Arc::new(Mutex::new(Self {
            replaying,
            ..Self::default()
        }))
    }
}

pub(crate) fn lock(shared: &SharedState) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The prelude's synchronous calls. Each answers `{"ok": …}` or `{"err": "…"}` identically on
/// every attempt, except `budget`, whose limit a resume may raise, and the emissions, which a
/// replay keeps quiet.
pub(crate) struct Session {
    pub(crate) args: String,
    pub(crate) agent_budget: u32,
    pub(crate) limits: EngineLimits,
    pub(crate) host: Arc<dyn WorkflowHost>,
    pub(crate) shared: SharedState,
}

impl Session {
    pub(crate) fn call(&mut self, name: &str, args: &str) -> Result<String, Stop> {
        let args: Vec<Value> = serde_json::from_str(args).map_err(|error| Stop {
            reason: format!("the prelude sent {name} arguments that are not JSON: {error}"),
        })?;
        let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
        let reply = match name {
            ARGS => Ok(serde_json::from_str(&self.args).unwrap_or(Value::Null)),
            PHASE | LOG => {
                let text = arg(0).as_str().unwrap_or_default();
                self.emit(text)?;
                if !lock(&self.shared).replaying {
                    match name {
                        PHASE => self.host.phase(text),
                        _ => self.host.log(text),
                    }
                }
                Ok(Value::Null)
            }
            BUDGET => Ok(json!(self.agent_budget)),
            PAUSE => return self.pause(arg(0), arg(1)),
            AGENT => agent_request(arg(0), arg(1)).map(|request| json!(request)),
            DECISION => decision_request(arg(0), arg(1), arg(2)).map(|request| json!(request)),
            ANSWERS => {
                ScriptQuestions::parse(arg(0)).and_then(|(questions, _)| questions.answers(arg(1)))
            }
            RERANK => rerank_plan(arg(0), arg(1), arg(2)),
            RANKED => ranking(arg(0), arg(1)),
            _ => {
                return Err(Stop {
                    reason: format!("the prelude made an unknown synchronous call {name}"),
                });
            }
        };
        Ok(match reply {
            Ok(value) => json!({ "ok": value }),
            Err(message) => json!({ "err": message }),
        }
        .to_string())
    }

    /// Counts an emission against the log limits, which end the run once passed.
    fn emit(&self, text: &str) -> Result<(), Stop> {
        let mut shared = lock(&self.shared);
        shared.log_entries += 1;
        shared.log_bytes = shared.log_bytes.saturating_add(text.len());
        if shared.log_entries > self.limits.max_log_entries
            || shared.log_bytes > self.limits.max_log_bytes
        {
            let reason = format!(
                "workflow exceeded its log limits ({} entries, {} bytes)",
                self.limits.max_log_entries, self.limits.max_log_bytes
            );
            shared.halt = Some(Halt::Fatal(reason.clone()));
            return Err(Stop { reason });
        }
        Ok(())
    }

    fn pause(&self, kind: &Value, message: &Value) -> Result<String, Stop> {
        let kind = match PauseKind::new(kind.as_str().unwrap_or_default()) {
            Ok(kind) => kind,
            Err(error) => return Ok(json!({ "err": error.to_string() }).to_string()),
        };
        let message = message.as_str().unwrap_or_default().to_owned();
        lock(&self.shared).halt = Some(Halt::Pause { kind, message });
        Err(Stop {
            reason: PAUSED.to_owned(),
        })
    }
}

/// The host request a guest host call stands for.
pub(crate) fn host_request(call: &HostCall) -> Result<HostRequest, String> {
    let args: Vec<Value> = serde_json::from_str(&call.args).map_err(|_| NOT_JSON.to_owned())?;
    let arg = |index: usize| args.get(index).cloned().unwrap_or(Value::Null);
    let invalid = |error: serde_json::Error| format!("invalid {} request: {error}", call.name);
    match call.name.as_str() {
        AGENT => serde_json::from_value(arg(0))
            .map(HostRequest::Agent)
            .map_err(invalid),
        DECIDE => {
            let request: DecisionRequest = serde_json::from_value(arg(0)).map_err(invalid)?;
            let batch: Option<RerankBatch> = serde_json::from_value(arg(1)).map_err(invalid)?;
            let label = match batch {
                Some(batch) => rerank_label(batch.candidates, batch.batch, batch.of),
                None => decide_label(&request.questions),
            };
            Ok(HostRequest::Decision { request, label })
        }
        WRITE_SCRATCH_FILE => Ok(HostRequest::ScratchFile {
            name: arg(0).as_str().unwrap_or_default().to_owned(),
            content: arg(1).as_str().unwrap_or_default().to_owned(),
        }),
        other => Err(format!("{other} is not a workflow host call")),
    }
}

/// Which rerank batch a decision is, for its label.
#[derive(Deserialize)]
struct RerankBatch {
    batch: usize,
    of: usize,
    candidates: usize,
}

/// The entries of an options object, none for `null`.
fn options(value: &Value) -> Result<impl Iterator<Item = (&String, &Value)>, String> {
    match value {
        Value::Null => Ok(None.into_iter().flatten()),
        Value::Object(options) => Ok(Some(options).into_iter().flatten()),
        _ => Err(OPTIONS_TYPE.to_owned()),
    }
}

fn string_option(key: &str, value: &Value) -> Result<String, String> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("agent option `{key}` must be a string, got {value}"))
}

fn agent_request(prompt: &Value, options_value: &Value) -> Result<AgentRequest, String> {
    let prompt = prompt
        .as_str()
        .filter(|prompt| !prompt.trim().is_empty())
        .ok_or_else(|| EMPTY_PROMPT.to_owned())?;
    let mut request = AgentRequest::new(prompt);
    for (key, value) in options(options_value)? {
        match key.as_str() {
            OPT_PROMPT => return Err(PROMPT_CONFLICT.to_owned()),
            OPT_LABEL => request.label = Some(string_option(key, value)?),
            OPT_CAPABILITY_MODE => {
                request.capability_mode = string_option(key, value)?
                    .parse()
                    .map_err(|error: UnknownCapabilityMode| error.to_string())?;
            }
            OPT_OUTPUT_SCHEMA if value.is_object() => request.output_schema = Some(value.clone()),
            OPT_OUTPUT_SCHEMA => return Err(SCHEMA_TYPE.to_owned()),
            OPT_PHASE => request.phase = Some(string_option(key, value)?),
            OPT_PROFILE => request.profile = Some(string_option(key, value)?),
            OPT_MODEL_JOB => {
                request.model_job = Some(
                    string_option(key, value)?
                        .parse()
                        .map_err(|error: UnknownModelJob| error.to_string())?,
                );
            }
            other => {
                return Err(format!(
                    "unknown agent option `{other}`; expected one of {}",
                    AGENT_OPTIONS.join(", ")
                ));
            }
        }
    }
    Ok(request)
}

fn model_option(function: &str, value: &Value) -> Result<String, String> {
    value
        .as_str()
        .filter(|model| !model.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("{function} model must be a non-empty string"))
}

fn timeout_option(function: &str, value: &Value) -> Result<u64, String> {
    value
        .as_u64()
        .filter(|value| *value > 0)
        .ok_or_else(|| format!("{function} timeout_ms must be a positive integer"))
}

/// The script's `decide()` as the internal request, validated before any call is made.
fn decision_request(
    input: &Value,
    questions: &Value,
    options_value: &Value,
) -> Result<DecisionRequest, String> {
    let (_, internal) = ScriptQuestions::parse(questions)?;
    let mut request = DecisionRequest {
        state: input.clone(),
        questions: internal,
        model: None,
        timeout_ms: None,
    };
    for (key, value) in options(options_value)? {
        match key.as_str() {
            OPT_MODEL => request.model = Some(model_option(DECISION_FUNCTION, value)?),
            OPT_TIMEOUT_MS => request.timeout_ms = Some(timeout_option(DECISION_FUNCTION, value)?),
            other => {
                return Err(format!(
                    "unknown decision option `{other}`; expected model or timeout_ms"
                ));
            }
        }
    }
    request.validate().map_err(|error| error.to_string())?;
    Ok(request)
}

fn rerank_request(
    query: &Value,
    candidates: &Value,
    options_value: &Value,
) -> Result<RerankRequest, String> {
    let query = query
        .as_str()
        .filter(|query| !query.trim().is_empty())
        .ok_or_else(|| RERANK_QUERY_TYPE.to_owned())?;
    let candidates = candidates
        .as_array()
        .filter(|candidates| {
            candidates
                .iter()
                .all(|candidate| candidate.is_string() || candidate.is_object())
        })
        .ok_or_else(|| RERANK_CANDIDATES_TYPE.to_owned())?;
    let mut request = RerankRequest {
        query: query.to_owned(),
        candidates: candidates.clone(),
        model: None,
        timeout_ms: None,
        threshold: None,
        top_k: None,
    };
    for (key, value) in options(options_value)? {
        match key.as_str() {
            OPT_MODEL => request.model = Some(model_option(RERANK_FUNCTION, value)?),
            OPT_TIMEOUT_MS => request.timeout_ms = Some(timeout_option(RERANK_FUNCTION, value)?),
            OPT_THRESHOLD => {
                request.threshold = Some(
                    value
                        .as_f64()
                        .filter(|threshold| PROBABILITY.contains(threshold))
                        .ok_or_else(|| RERANK_THRESHOLD_RANGE.to_owned())?,
                );
            }
            OPT_TOP_K => {
                request.top_k = Some(
                    value
                        .as_u64()
                        .and_then(|value| usize::try_from(value).ok())
                        .filter(|value| *value > 0)
                        .ok_or_else(|| RERANK_TOP_K_TYPE.to_owned())?,
                );
            }
            other => {
                return Err(format!(
                    "{UNKNOWN_RERANK_OPTION} `{other}`; expected one of {}",
                    RERANK_OPTIONS.join(", ")
                ));
            }
        }
    }
    Ok(request)
}

/// The decision requests a rerank makes, one per batch, and what ranking their answers needs.
fn rerank_plan(query: &Value, candidates: &Value, options: &Value) -> Result<Value, String> {
    let request = rerank_request(query, candidates, options)?;
    let (batches, sizes): (Vec<DecisionRequest>, Vec<usize>) = rerank_batches(&request)
        .into_iter()
        .map(|(batch, _)| {
            let size = batch.questions.as_object().map_or(0, Map::len);
            (batch, size)
        })
        .unzip();
    Ok(json!({
        "batches": batches,
        "sizes": sizes,
        "candidates": request.candidates.len(),
        OPT_THRESHOLD: request.threshold,
        OPT_TOP_K: request.top_k,
    }))
}

#[derive(Deserialize)]
struct RankingPlan {
    sizes: Vec<usize>,
    threshold: Option<f64>,
    top_k: Option<usize>,
}

/// `[{index, score}]` from each batch's answers, best first.
fn ranking(plan: &Value, results: &Value) -> Result<Value, String> {
    let plan: RankingPlan =
        serde_json::from_value(plan.clone()).map_err(|error| error.to_string())?;
    let results = results.as_array().map(Vec::as_slice).unwrap_or_default();
    let mut scores = Vec::new();
    for (size, result) in plan.sizes.iter().zip(results) {
        scores.extend(rerank_scores(result, *size, scores.len())?);
    }
    Ok(Value::Array(
        ranked(&scores, plan.threshold, plan.top_k)
            .into_iter()
            .map(|(index, score)| json!({ RANK_INDEX: index, RANK_SCORE: score }))
            .collect(),
    ))
}
