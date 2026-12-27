//! The `models` module: `models.structured()` asks one model one question and answers with an object
//! that matches a schema, so a snippet can label or extract without a subagent.

use std::sync::Arc;

use caudra_storage::usage_ledger::LedgerPurpose;
use serde_json::Value;

use super::args::bind;
use super::gateway::Permission;
use super::module::{
    CallFailure, CallRun, HostCallPlan, HostModule, MemberDoc, ModuleDoc, Prepared, Reach,
};
use super::names::MODELS_MODULE;
use super::output::CodeCall;
use super::runner::{ScriptCall, ScriptError, ScriptErrorKind};
use super::types::{Fallback, Param, Type};
use crate::mcp::output::{McpBlock, McpOutput};
use crate::structured::{Caller, Effort, Question, Request, Slot, Target, Verdict, complete};
use crate::tools::ToolContext;
use crate::tools::json_repair::ToolSpend;

const STRUCTURED: &str = "structured";
const OPTIONS: &str = "options";

pub static DOC: ModuleDoc = ModuleDoc {
    cues: &[],
    namespace: MODELS_MODULE,
    reach: Reach::Local,
    summary: "`models`: a model call held to a schema; label, extract",
    page: "Sends one request to a model of the user's accounts and checks the answer against a JSON Schema. The model gets only what you pass: no tools, no conversation, no instructions. It asks no permission and works while planning, but every call costs what the model costs. Use `decisions` for quick probabilities, a subagent for work that needs tools.",
    members: &[MemberDoc {
        name: STRUCTURED,
        params: &[Param::required(
            OPTIONS,
            Type::Object(&[
                Param::required(
                    "input",
                    Type::Any,
                    "The user message: text as is, anything else as JSON.",
                ),
                Param::required(
                    "schema",
                    Type::Dict,
                    "The JSON Schema of the answer, with `type: \"object\"` at its root.",
                ),
                Param::optional(
                    "model",
                    Type::Str,
                    Fallback::Null,
                    "`provider/model`. Defaults to yours.",
                ),
                Param::optional("system", Type::Str, Fallback::Null, "The system prompt."),
                Param::optional(
                    "effort",
                    Type::Str,
                    Fallback::Null,
                    "How much the model thinks: `none`, `low`, `medium`, `high` or another level it has. Defaults to yours.",
                ),
                Param::optional(
                    "temperature",
                    Type::Float,
                    Fallback::Null,
                    "Only for models that take one.",
                ),
                Param::optional(
                    "seed",
                    Type::Int,
                    Fallback::Null,
                    "Only for models that take one.",
                ),
            ]),
            "The question and the shape of its answer.",
        )],
        returns: Type::Dict,
        replay_safe: false,
        read_first: false,
        page: "Returns `{ outcome, structured_output, error, result, reasoning, stop_reason, usage, total_cost_usd, subscription_cost_usd, provider_account }`. `outcome` is `ok`, `schema_failure` or `refusal`; `structured_output` is null unless it is `ok`, and `error` says why. Check it before you use the answer.\n\nMost providers take a schema, custom ones included. Set `additionalProperties: false` and list every property in `required`. A model or schema that cannot do what you ask throws instead of answering freely.\n\nCalls run 8 at a time, so start many with `Promise.all`. A high effort can take minutes: raise `timeoutSec`. For hundreds of rows, tell the user about `caudra batch`, which resumes.",
    }],
};

/// Sends `request` to `model`, or to the model that runs the session.
async fn ask(
    model: Option<String>,
    request: &Request,
    ctx: &ToolContext,
) -> Result<(McpOutput, Value), String> {
    let target = match model {
        Some(spec) => Target::load(&spec, &ctx.model_policy, ctx.timeouts).await?,
        None => Target {
            provider: Arc::clone(&ctx.provider),
            model: Arc::clone(&ctx.model),
        },
    };
    let slot = ctx.cancel.race(Slot::free()).await?;
    let answer = complete(
        &target,
        request,
        Caller {
            cache_key: &slot.cache_key(),
            purpose: LedgerPurpose::Structured,
            space: &ctx.space,
            ledger: None,
            progress: None,
            cancel: &ctx.cancel,
        },
    )
    .await
    .map_err(|error| error.user_message())?;
    ctx.json_repair.record_spend(ToolSpend {
        usage: answer.usage,
        cost: answer.cost,
        billing: answer.billing,
        provider: target.model.provider.to_string(),
        model: target.model.id.clone(),
        purpose: LedgerPurpose::Structured,
        provider_account: answer.provider_account.clone(),
    });
    let value = serde_json::to_value(Verdict::of(answer)).map_err(|error| error.to_string())?;
    let output = McpOutput {
        blocks: vec![McpBlock::Text {
            text: serde_json::to_string_pretty(&value).unwrap_or_default(),
        }],
        ..McpOutput::default()
    };
    Ok((output, value))
}

pub struct ModelsModule;

impl HostModule for ModelsModule {
    fn doc(&self) -> &'static ModuleDoc {
        &DOC
    }

    /// It asks no permission: the accounts are the user's own, and an answer is data that grants
    /// nothing.
    fn prepare(&self, ctx: &ToolContext, call: ScriptCall) -> Prepared {
        Prepared::Plan(plan(ctx, call).map(Box::new))
    }
}

fn plan(ctx: &ToolContext, call: ScriptCall) -> Result<HostCallPlan, ScriptError> {
    let member = DOC
        .member(&call.name)
        .ok_or_else(|| ScriptError::new(ScriptErrorKind::Attribute, DOC.no_member(&call.name)))?;
    let helper = DOC.qualified(member);
    let mut arguments = bind(&helper, &member.param_names(), &call)?;
    let input = arguments.remove(OPTIONS).unwrap_or_default();
    let mut question: Question = serde_json::from_value(input.clone())
        .map_err(|error| ScriptError::new(ScriptErrorKind::Type, format!("{helper}(): {error}")))?;
    let model = question.model.take();
    let asked = model.clone().unwrap_or_else(|| ctx.model.spec());
    let request = question
        .request(Effort::Nearest(ctx.opts.thinking.clone()))
        .map_err(|error| {
            ScriptError::new(ScriptErrorKind::Value, format!("{helper}(): {error}"))
        })?;
    let run: CallRun = Box::new(move |ctx: ToolContext| {
        Box::pin(async move {
            ask(model, &request, &ctx)
                .await
                .map_err(|error| CallFailure::new(ctx.refusal_failure(), error))
        })
    });
    Ok(HostCallPlan {
        row: CodeCall {
            server: MODELS_MODULE.to_owned(),
            tool: call.name,
            called_as: format!("{STRUCTURED}: {asked}"),
            input,
            ..CodeCall::default()
        },
        permission: Permission::none(),
        read_only: true,
        run,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use caudra_providers::{ContentBlock, Model, StopReason, ThinkingConfig};
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::AgentMode;
    use crate::structured::tests::{HAIKU, HIGH, MATCHING, ScriptedProvider, USAGE, answering};
    use crate::tools::test_support::stub_ctx;

    const PROSE: &str = "Looks good to me.";

    fn call(options: Value) -> ScriptCall {
        ScriptCall {
            namespace: Some(MODELS_MODULE.to_owned()),
            name: STRUCTURED.to_owned(),
            args: vec![options],
            kwargs: Default::default(),
            timeout: None,
            key: None,
        }
    }

    fn labelling(text: &str) -> (Arc<ScriptedProvider>, ToolContext) {
        let provider = Arc::new(ScriptedProvider {
            answers: Mutex::new([answering(text, StopReason::EndTurn)].into()),
            ..ScriptedProvider::default()
        });
        let mut ctx = stub_ctx(&AgentMode::ReadOnly);
        ctx.provider = provider.clone();
        ctx.model = Arc::new(Model::from_spec(HAIKU).unwrap());
        ctx.opts.thinking = ThinkingConfig::Effort(HIGH.into());
        (provider, ctx)
    }

    fn ask(ctx: &ToolContext, options: Value) -> Value {
        let plan = plan(ctx, call(options)).unwrap();
        assert!(plan.read_only);
        let Ok((_, value)) = smol::block_on((plan.run)(ctx.clone())) else {
            panic!("the call failed");
        };
        value
    }

    fn schema() -> Value {
        json!({ "type": "object", "properties": { "label": { "type": "string" } } })
    }

    #[test]
    fn a_snippet_gets_the_object_and_the_session_books_the_spend() {
        let (provider, ctx) = labelling(MATCHING);
        let input = json!({ "title": "A fox" });
        let written = input.to_string();
        let value = ask(&ctx, json!({ "input": input, "schema": schema() }));

        assert_eq!(value["outcome"], "ok");
        assert_eq!(value["structured_output"], json!({ "label": "good" }));
        let sent = provider.sent.lock().unwrap();
        let (messages, system, _, opts) = &sent[0];
        assert!(
            matches!(messages[0].content.as_slice(), [ContentBlock::Text { text }] if *text == written)
        );
        assert_eq!(system, "");
        assert_eq!(opts.thinking, ctx.opts.thinking);
        let booked = ctx.json_repair.take_usage();
        assert_eq!(booked.len(), 1);
        assert_eq!(booked[0].purpose, LedgerPurpose::Structured);
        assert_eq!(booked[0].usage, USAGE);
    }

    #[test]
    fn an_answer_that_breaks_the_schema_says_so() {
        let (_, ctx) = labelling(PROSE);
        let value = ask(&ctx, json!({ "input": "x", "schema": schema() }));
        assert_eq!(value["outcome"], "schema_failure");
        assert_eq!(value["structured_output"], Value::Null);
        assert_eq!(value["result"], PROSE);
        assert!(value["error"].is_string());
    }

    #[test_case(json!({ "input": "x" }), ScriptErrorKind::Type ; "no_schema")]
    #[test_case(json!({ "input": "x", "schema": {}, "tools": [] }), ScriptErrorKind::Type ; "an_unknown_option")]
    #[test_case(json!({ "input": "x", "schema": { "type": "array" } }), ScriptErrorKind::Value ; "a_schema_without_an_object_root")]
    #[test_case(json!({ "input": "x", "schema": { "type": "object" }, "effort": "extreme" }), ScriptErrorKind::Value ; "an_unknown_effort")]
    fn a_call_that_does_not_hold_throws_before_it_is_sent(options: Value, kind: ScriptErrorKind) {
        let (_, ctx) = labelling(MATCHING);
        let Err(error) = plan(&ctx, call(options)) else {
            panic!("expected an error");
        };
        assert_eq!(error.kind, kind);
    }
}
