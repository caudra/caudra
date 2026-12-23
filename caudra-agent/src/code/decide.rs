//! The `decisions` module: `decisions.decide()` and `decisions.rerank()` in a snippet, sent
//! through the session's decision engine under the `code` feature, so a snippet can judge and
//! sort what it gathered before any of it reaches the context.

use serde_json::{Map, Value, json};

use super::args::bind;
use super::gateway::{DECISIONS_ROW, Permission};
use super::module::{
    CallFailure, CallRun, HostCallPlan, HostModule, MemberDoc, ModuleDoc, Prepared, Reach,
};
use super::names::{DECIDE_HELPER, DECISIONS_MODULE, RERANK_HELPER};
use super::output::CodeCall;
use super::runner::{ScriptCall, ScriptError, ScriptErrorKind, ScriptInvocation};
use super::types::{Fallback, Param, Type};
use crate::decisions::Decisions;
use crate::decisions::dialect::{RerankRequest, decide_label, rerank_label};
use crate::decisions::script::{
    CANDIDATES_PARAM, CallError, Decide, INPUT_PARAM, MODEL_PARAM, QUERY_PARAM, QUESTIONS_PARAM,
    THRESHOLD_PARAM, TIMEOUT_PARAM, TOP_K_PARAM, decide, decide_request, rerank, rerank_request,
};
use crate::mcp::output::{DecisionHelper, McpBlock, McpHelper, McpOutput};
use crate::tools::{ToolContext, ToolFailure};

/// The guidance that makes decisions worth having, shown in full by `help("decisions")` and, with
/// an engine, in the `# MCP servers` reminder.
pub const GUIDANCE: &str = "Use these on what a snippet gathered, to keep only what matters before it reaches you or to branch on a judgement without another round trip. They change nothing, and their answers are probabilities.\n\
- `await decisions.decide(input, questions)`: answers every question about `input` in one request. Questions follow the OpenAI Decisions shape: `type`, `name`, `instructions`, as a `predicate`, a `choice` with `choices`, or a `score` with 2 to 10 `levels`, low to high. Read `r.by_name[name]`.\n\
- `await decisions.rerank(query, candidates, { threshold, top_k })`: `[{ index, score }]`, best first, for up to 256 strings or small objects. `score` is the probability of relevance.\n\
For good answers:\n\
- Make `input` an object under 1,500 bytes of only the judged fields, and name them in the questions. `instructions` can be `{ question: ..., focus: \"what counts and what does not\" }`.\n\
- Describe each choice or level by what sets it apart.\n\
- Write `query` as the need, not keywords, and pass short labels as candidates. `index` maps back to the full item.\n\
- Act on about 0.85 or more. Below 0.6 is a guess.\n\
- `decide` judges `input` as one item: call it once per item. A local engine queues overlapping calls, each waiting only `timeout_ms` (10 s by default), so raise it to run many with `Promise.all`.\n\
Examples: `await decisions.decide({ body: b }, [{ type: \"score\", name: \"severity\", instructions: \"How severe is the bug `body` reports?\", levels: [\"cosmetic\", { label: \"blocking\", description: \"no workaround\" }] }])`, `await decisions.rerank(\"issues reporting a crash at startup\", titles, { top_k: 10 })`.";

pub static DOC: ModuleDoc = ModuleDoc {
    cues: &[],
    namespace: DECISIONS_MODULE,
    reach: Reach::Local,
    summary: "`decisions`: the session's decision engine, when one is set up; judge, classify, score or rerank what a snippet gathered",
    page: GUIDANCE,
    members: &[
        MemberDoc {
            name: DECIDE_HELPER,
            params: &[
                Param::required(
                    INPUT_PARAM,
                    Type::Any,
                    "The one item every question judges.",
                ),
                Param::required(
                    QUESTIONS_PARAM,
                    Type::List(&Type::Dict),
                    "Each a `predicate`, a `choice` with `choices`, or a `score` with `levels`, with its `name` and `instructions`.",
                ),
                MODEL_OPTION,
                TIMEOUT_OPTION,
            ],
            returns: Type::Dict,
            replay_safe: false,
            read_first: false,
            page: "Returns `{ answers: [...], by_name: { [name]: answer }, model }`: a predicate answers `probability`, a choice `choice` with `probabilities`, a score `score` with `probabilities`. It asks no permission, and works while planning.",
        },
        MemberDoc {
            name: RERANK_HELPER,
            params: &[
                Param::required(
                    QUERY_PARAM,
                    Type::Str,
                    "The need the candidates are judged against.",
                ),
                Param::required(
                    CANDIDATES_PARAM,
                    Type::List(&Type::Any),
                    "Up to 256 strings or small objects.",
                ),
                Param::optional(
                    THRESHOLD_PARAM,
                    Type::Float,
                    Fallback::Null,
                    "Keeps only scores at or above this.",
                ),
                Param::optional(
                    TOP_K_PARAM,
                    Type::Int,
                    Fallback::Null,
                    "Keeps at most this many.",
                ),
                MODEL_OPTION,
                TIMEOUT_OPTION,
            ],
            returns: Type::List(&Type::Dict),
            replay_safe: false,
            read_first: false,
            page: "Returns `[{ index, score }]` best first, keeping only scores at or above `threshold` and at most `top_k`. Judges up to 256 strings or small objects, 64 to a request. Without `timeout_ms` each request waits the engine's rerank budget once per 16 candidates.",
        },
    ],
};
const MODEL_OPTION: Param = Param::optional(
    MODEL_PARAM,
    Type::Str,
    Fallback::Null,
    "The engine's model to ask instead of its default.",
);
const TIMEOUT_OPTION: Param = Param::optional(
    TIMEOUT_PARAM,
    Type::Int,
    Fallback::Null,
    "How long each request waits, in milliseconds.",
);
const DECIDE_CALL: &str = "decisions.decide";
const RERANK_CALL: &str = "decisions.rerank";
const NO_ENGINE: &str =
    "decisions is unavailable: no decision engine is set up. Choose one with /decisions model";
const DECIDE_PARAMS: &[&str] = &[INPUT_PARAM, QUESTIONS_PARAM, MODEL_PARAM, TIMEOUT_PARAM];
const RERANK_PARAMS: &[&str] = &[
    QUERY_PARAM,
    CANDIDATES_PARAM,
    THRESHOLD_PARAM,
    TOP_K_PARAM,
    MODEL_PARAM,
    TIMEOUT_PARAM,
];

impl From<CallError> for ScriptError {
    fn from(error: CallError) -> Self {
        let kind = match &error {
            CallError::Type(_) => ScriptErrorKind::Type,
            CallError::Value(_) => ScriptErrorKind::Value,
            CallError::Failed { .. } => ScriptErrorKind::Runtime,
        };
        Self::new(kind, error.message())
    }
}

/// The session's decision engine as a module, which exists in every run so `help()` can say why
/// it is unavailable.
pub struct DecisionsModule {
    decisions: Option<Decisions>,
}

impl DecisionsModule {
    pub fn new(decisions: Option<Decisions>) -> Self {
        Self { decisions }
    }
}

impl HostModule for DecisionsModule {
    fn doc(&self) -> &'static ModuleDoc {
        &DOC
    }

    fn unavailable(&self) -> Option<String> {
        self.decisions.is_none().then(|| NO_ENGINE.to_owned())
    }

    /// A call shown as a row like any other. It asks no permission: the engine is the user's own,
    /// and an answer is data that grants nothing.
    fn prepare(&self, _ctx: &ToolContext, call: ScriptCall) -> Prepared {
        let Some(decisions) = self.decisions.clone() else {
            return Prepared::Plan(Err(runtime_error(NO_ENGINE)));
        };
        match pending(&call) {
            Ok((Pending::Rerank(request), _)) if request.candidates.is_empty() => {
                Prepared::Answer(ScriptInvocation::Ready(Ok(Value::Array(Vec::new()))))
            }
            Ok((pending, arguments)) => {
                Prepared::Plan(Ok(Box::new(pending.plan(arguments, decisions))))
            }
            Err(error) => Prepared::Plan(Err(error)),
        }
    }
}

/// What a call asks, with the arguments its row keeps.
fn pending(call: &ScriptCall) -> Result<(Pending, Map<String, Value>), ScriptError> {
    match call.name.as_str() {
        RERANK_HELPER => {
            let arguments = bind(RERANK_CALL, RERANK_PARAMS, call)?;
            Ok((Pending::Rerank(rerank_request(&arguments)?), arguments))
        }
        DECIDE_HELPER => {
            let arguments = bind(DECIDE_CALL, DECIDE_PARAMS, call)?;
            Ok((Pending::Decide(decide_request(&arguments)?), arguments))
        }
        name => Err(ScriptError::new(
            ScriptErrorKind::Attribute,
            DOC.no_member(name),
        )),
    }
}

/// A decision call whose arguments were read.
enum Pending {
    Decide(Decide),
    Rerank(RerankRequest),
}

impl Pending {
    fn plan(self, arguments: Map<String, Value>, decisions: Decisions) -> HostCallPlan {
        let (helper, marked, called_as) = match &self {
            Self::Decide(decide) => (
                DECIDE_HELPER,
                McpHelper::Decision(DecisionHelper::Decide),
                decide_label(&decide.request.questions),
            ),
            Self::Rerank(request) => (
                RERANK_HELPER,
                McpHelper::Decision(DecisionHelper::Rerank),
                rerank_label(request.candidates.len(), 1, 1),
            ),
        };
        let row = CodeCall {
            server: DECISIONS_ROW.to_owned(),
            tool: helper.to_owned(),
            called_as,
            input: Value::Object(arguments),
            helper: Some(marked),
            ..CodeCall::default()
        };
        let run: CallRun = Box::new(move |ctx: ToolContext| {
            Box::pin(async move { self.answer(&decisions, &ctx).await })
        });
        HostCallPlan {
            row,
            permission: Permission::none(),
            read_only: true,
            run,
        }
    }

    async fn answer(
        &self,
        decisions: &Decisions,
        ctx: &ToolContext,
    ) -> Result<(McpOutput, Value), CallFailure> {
        let context = ctx.permissions.decision_context(json!({
            "tool_use_id": ctx.tool_use_id,
        }));
        let answered = match self {
            Self::Decide(request) => decide(decisions, &context, request, &ctx.cancel).await,
            Self::Rerank(request) => rerank(decisions, &context, request, &ctx.cancel).await,
        };
        match answered {
            Ok(value) => {
                let output = McpOutput {
                    blocks: vec![McpBlock::Text {
                        text: serde_json::to_string_pretty(&value).unwrap_or_default(),
                    }],
                    ..McpOutput::default()
                };
                Ok((output, value))
            }
            Err(error) => {
                let failure = match ctx.cancel.is_cancelled() {
                    true => ToolFailure::Cancelled,
                    false => ToolFailure::Other,
                };
                Err(CallFailure::new(failure, error.message().to_owned()))
            }
        }
    }
}

fn runtime_error(message: &str) -> ScriptError {
    ScriptError::new(ScriptErrorKind::Runtime, message.to_owned())
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case(json!({"questions": []}), ScriptErrorKind::Type ; "missing_input")]
    #[test_case(json!({"input": "x", "questions": {"bug": {}}}), ScriptErrorKind::Value ; "internal_question_map")]
    fn a_malformed_decide_raises_its_script_error_kind(value: Value, kind: ScriptErrorKind) {
        let Err(error) = decide_request(value.as_object().unwrap()) else {
            panic!("expected an error");
        };
        assert_eq!(ScriptError::from(error).kind, kind);
    }
}
