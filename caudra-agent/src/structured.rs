//! One model call that carries the caller's system prompt, messages and schema and nothing of
//! Caudra's own: no tools, no session, no instructions. `--bare`, `caudra batch`, the `code`
//! tool's `models` and an app's `ctx.models` all go through [`complete`].

use std::sync::{Arc, LazyLock};

use caudra_config::ModelPolicy;
use caudra_config::spaces::SpaceContext;
use caudra_providers::model::Model;
use caudra_providers::provider::{Provider, WireRequest, from_model_async};
use caudra_providers::{
    AgentError, Billing, CacheKey, ContentBlock, Message, OutputControls, RequestOptions,
    StopReason, StreamResponse, ThinkingConfig, Timeouts, TokenUsage,
};
use caudra_storage::thinking::{EFFORT_LEVELS, EFFORT_NONE};
use caudra_storage::usage_ledger::LedgerPurpose;
use flume::{Receiver, Sender};
use jsonschema::Validator;
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value, json};

use crate::agent::budget::{RequestSpend, record_event};
use crate::agent::stream_silent_with_retry;
use crate::memory::compactor::Ledger;
use crate::{CancelToken, EventSender};

const OBJECT_TYPE: &str = "object";
const EFFORT_SETTING: &str = "effort";
const THINKING_SETTING: &str = "thinking";
const TOKEN_BUDGET: &str = "a thinking budget in tokens";
const ANSWER_NOT_JSON: &str = "the answer is not JSON";
const ANSWER_MISMATCH: &str = "the answer does not match the schema";
pub(crate) const MAX_SCHEMA_ERRORS: usize = 3;
pub const REFUSED: &str = "the model refused to answer";
/// How many calls snippets and apps have under way at once in this process, so one of them never
/// spends an account's whole rate limit.
const MAX_CONCURRENT_CALLS: usize = 8;
/// The numbers of the slots nobody holds.
static FREE_SLOTS: LazyLock<(Sender<usize>, Receiver<usize>)> = LazyLock::new(|| {
    let (free, taken) = flume::unbounded();
    for slot in 0..MAX_CONCURRENT_CALLS {
        let _ = free.send(slot);
    }
    (free, taken)
});

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
    #[error("the schema's root must have type object")]
    Root,
    #[error("{0}")]
    Invalid(String),
}

/// A JSON Schema ready to send and to check answers against. It never fetches what a `$ref`
/// names.
#[derive(Debug)]
pub struct Schema {
    value: Value,
    validator: Validator,
}

impl Schema {
    pub fn compile(value: Value) -> Result<Self, SchemaError> {
        if value.get("type").and_then(Value::as_str) != Some(OBJECT_TYPE) {
            return Err(SchemaError::Root);
        }
        let validator = jsonschema::options()
            .offline()
            .build(&value)
            .map_err(|error| SchemaError::Invalid(error.to_string()))?;
        Ok(Self { value, validator })
    }

    /// The first few ways `value` breaks the schema, one to a line.
    pub fn check(&self, value: &Value) -> Result<(), String> {
        let errors: Vec<String> = self
            .validator
            .iter_errors(value)
            .take(MAX_SCHEMA_ERRORS)
            .map(|error| error.to_string())
            .collect();
        match errors.is_empty() {
            true => Ok(()),
            false => Err(errors.join("\n")),
        }
    }

    /// The object `text` spells, once it matches.
    pub fn parse(&self, text: &str) -> Result<Value, String> {
        let value = serde_json::from_str(text.trim())
            .map_err(|error| format!("{ANSWER_NOT_JSON}: {error}"))?;
        self.check(&value)
            .map_err(|errors| format!("{ANSWER_MISMATCH}: {errors}"))?;
        Ok(value)
    }

    /// The controls that hold a whole conversation's answers to this schema.
    pub fn controls(&self) -> Arc<OutputControls> {
        Arc::new(OutputControls {
            schema: Some(self.value.clone()),
            ..OutputControls::default()
        })
    }
}

/// A model and the provider that serves it.
#[derive(Clone)]
pub struct Target {
    pub provider: Arc<dyn Provider>,
    pub model: Arc<Model>,
}

impl Target {
    pub async fn load(
        spec: &str,
        policy: &ModelPolicy,
        timeouts: Timeouts,
    ) -> Result<Self, String> {
        let mut model =
            Model::from_spec_with_policy(spec, policy).map_err(|error| error.to_string())?;
        let provider = from_model_async(&mut model, timeouts)
            .await
            .map_err(|error| error.to_string())?;
        Ok(Self {
            provider: Arc::from(provider),
            model: Arc::new(model),
        })
    }
}

/// How much the model thinks before it answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effort {
    /// What the call itself asked for, refused where the model has no such setting.
    Exact(ThinkingConfig),
    /// A default nobody chose for this call, moved to the nearest setting the model has.
    Nearest(ThinkingConfig),
}

impl Default for Effort {
    fn default() -> Self {
        Self::Nearest(ThinkingConfig::default())
    }
}

/// Everything one call sends.
#[derive(Debug, Clone, Default)]
pub struct Request {
    pub system: String,
    pub messages: Vec<Message>,
    pub schema: Option<Arc<Schema>>,
    pub effort: Effort,
    pub temperature: Option<Number>,
    pub seed: Option<u64>,
}

impl Request {
    /// Why `target` cannot take this request for `space` as asked. Nothing is sent to find out.
    pub fn check(&self, target: &Target, space: &SpaceContext) -> Result<(), String> {
        if let Effort::Exact(asked) = &self.effort {
            check_effort(asked, &target.model)?;
        }
        let options = self.options(LedgerPurpose::Structured, space);
        match target.provider.refuses_new_call(&target.model, &options) {
            Some(refusal) => Err(refusal),
            None => Ok(()),
        }
    }

    /// The request [`complete`] would send for `space`, without sending it.
    pub fn wire(&self, target: &Target, space: &SpaceContext) -> Result<WireRequest, AgentError> {
        target.provider.wire_request(
            &target.model,
            &self.messages,
            &self.system,
            &no_tools(),
            &self
                .options(LedgerPurpose::Structured, space)
                .clamped(&target.model),
            None,
        )
    }

    fn options(&self, purpose: LedgerPurpose, space: &SpaceContext) -> RequestOptions {
        let (Effort::Exact(thinking) | Effort::Nearest(thinking)) = &self.effort;
        let output = OutputControls {
            schema: self.schema.as_ref().map(|schema| schema.value.clone()),
            temperature: self.temperature.clone(),
            seed: self.seed,
        };
        RequestOptions {
            thinking: thinking.clone(),
            output: (output != OutputControls::default()).then(|| Arc::new(output)),
            ..RequestOptions::for_purpose(purpose.storage_name(), space)
        }
    }
}

/// What a snippet or an app asks one model.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    /// `provider/model`. A snippet's defaults to the session's.
    pub model: Option<String>,
    input: Value,
    schema: Value,
    system: Option<String>,
    effort: Option<String>,
    temperature: Option<Number>,
    seed: Option<u64>,
}

impl Question {
    /// The request this asks for, thinking as `default` says when it names no effort.
    pub fn request(self, default: Effort) -> Result<Request, String> {
        let schema = Schema::compile(self.schema).map_err(|error| format!("schema: {error}"))?;
        let input = match self.input {
            Value::String(text) => text,
            value => value.to_string(),
        };
        Ok(Request {
            system: self.system.unwrap_or_default(),
            messages: vec![Message::user(input)],
            schema: Some(Arc::new(schema)),
            effort: match self.effort {
                Some(level) => Effort::Exact(parse_effort(&level)?),
                None => default,
            },
            temperature: self.temperature,
            seed: self.seed,
        })
    }
}

fn no_tools() -> Value {
    json!([])
}

/// The setting an effort level names, where `none` turns thinking off.
pub fn parse_effort(level: &str) -> Result<ThinkingConfig, String> {
    let level = level.trim().to_ascii_lowercase();
    match level.as_str() {
        EFFORT_NONE => Ok(ThinkingConfig::Off),
        known if EFFORT_LEVELS.contains(&known) => Ok(ThinkingConfig::Effort(level.into())),
        unknown => Err(format!(
            "{unknown} is not an effort level. Use one of: {}",
            EFFORT_LEVELS.join(", ")
        )),
    }
}

/// Refuses a setting `model` does not have, naming the ones it does.
pub fn check_effort(asked: &ThinkingConfig, model: &Model) -> Result<(), String> {
    let Err(error) = asked.resolve_exact(model) else {
        return Ok(());
    };
    let spec = model.spec();
    let asked = match asked {
        ThinkingConfig::Off => format!("{EFFORT_SETTING} {EFFORT_NONE}"),
        ThinkingConfig::Effort(level) => format!("{EFFORT_SETTING} {level}"),
        other => format!("{THINKING_SETTING} {other}"),
    };
    let options = model.reasoning_options();
    let off = (!model.requires_thinking()).then_some(EFFORT_NONE);
    let declared = options.efforts().iter().map(String::as_str);
    let mut taken: Vec<&str> = off
        .into_iter()
        .chain(declared.filter(|level| *level != EFFORT_NONE))
        .collect();
    if options.budget_bounds().is_some() {
        taken.push(TOKEN_BUDGET);
    }
    Err(match taken.is_empty() {
        true => format!("{spec} does not take {asked}: {error}"),
        false => format!(
            "{spec} does not take {asked}. It takes: {}",
            taken.join(", ")
        ),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    /// The answer is not JSON or breaks the schema, which a cut-off answer also does.
    SchemaFailure,
    Refusal,
}

/// What the model answered, and what that cost.
#[derive(Debug)]
pub struct Answer {
    pub outcome: Outcome,
    /// The parsed object. `None` without a schema, or when the answer does not match it.
    pub structured_output: Option<Value>,
    /// How the answer misses the schema.
    pub mismatch: Option<String>,
    pub text: String,
    /// The provider's summary of the model's thinking.
    pub reasoning: String,
    pub stop_reason: Option<StopReason>,
    pub usage: TokenUsage,
    pub cost: Option<f64>,
    pub billing: Billing,
    pub provider_account: Option<String>,
}

impl Answer {
    fn of(response: StreamResponse, schema: Option<&Schema>, spend: RequestSpend) -> Self {
        let (mut text, mut reasoning) = (String::new(), String::new());
        for block in &response.message.content {
            match block {
                ContentBlock::Text { text: part } => text.push_str(part),
                ContentBlock::Thinking { thinking, .. } => reasoning.push_str(thinking),
                _ => {}
            }
        }
        let (outcome, structured_output, mismatch) = match (response.stop_reason, schema) {
            (Some(StopReason::Refusal), _) => (Outcome::Refusal, None, None),
            (_, None) => (Outcome::Ok, None, None),
            (_, Some(schema)) => match schema.parse(&text) {
                Ok(value) => (Outcome::Ok, Some(value), None),
                Err(mismatch) => (Outcome::SchemaFailure, None, Some(mismatch)),
            },
        };
        Self {
            outcome,
            structured_output,
            mismatch,
            text,
            reasoning,
            stop_reason: response.stop_reason,
            usage: spend.usage,
            cost: spend.cost,
            billing: spend.billing,
            provider_account: spend.provider_account,
        }
    }

    /// Why this is not what was asked for.
    pub fn shortfall(&self) -> Option<String> {
        match self.outcome {
            Outcome::Ok => None,
            Outcome::Refusal => Some(REFUSED.to_owned()),
            Outcome::SchemaFailure => self.mismatch.clone(),
        }
    }
}

/// An answer as every caller prints or returns it.
#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub result: String,
    /// Only with a schema: the answer parsed, or null when it does not match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_output: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    pub stop_reason: Option<StopReason>,
    pub usage: TokenUsage,
    pub total_cost_usd: f64,
    /// What a subscription covered, at API list rates.
    pub subscription_cost_usd: f64,
    pub provider_account: Option<String>,
}

impl Report {
    pub fn of(answer: Answer, schema: bool, include_reasoning: bool) -> Self {
        let cost = answer.cost.unwrap_or_default();
        let (total_cost_usd, subscription_cost_usd) = match answer.billing {
            Billing::Api => (cost, 0.0),
            Billing::Subscription => (0.0, cost),
        };
        Self {
            result: answer.text,
            structured_output: schema.then(|| answer.structured_output.unwrap_or_default()),
            reasoning: include_reasoning.then_some(answer.reasoning),
            stop_reason: answer.stop_reason,
            usage: answer.usage,
            total_cost_usd,
            subscription_cost_usd,
            provider_account: answer.provider_account,
        }
    }
}

/// An answer to a schema as a snippet or an app reads it.
#[derive(Debug, Serialize)]
pub struct Verdict {
    outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(flatten)]
    report: Report,
}

impl Verdict {
    pub fn of(answer: Answer) -> Self {
        Self {
            outcome: answer.outcome,
            error: answer.shortfall(),
            report: Report::of(answer, true, true),
        }
    }
}

/// Leave to make one call, given back when dropped.
pub struct Slot(usize);

impl Slot {
    /// Waits until a slot is free.
    pub async fn free() -> Self {
        match FREE_SLOTS.1.recv_async().await {
            Ok(slot) => Self(slot),
            Err(_) => unreachable!("the static holds a sender"),
        }
    }

    /// A key no other call under way has.
    pub fn cache_key(&self) -> CacheKey {
        CacheKey::structured(&self.0.to_string())
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let _ = FREE_SLOTS.0.send(self.0);
    }
}

/// Who makes a call and who pays for it.
pub struct Caller<'a> {
    /// The conversation the provider routes and tracks accounts by. Calls that run at the same
    /// time need keys of their own.
    pub cache_key: &'a CacheKey,
    pub purpose: LedgerPurpose,
    /// Whose limits hold for the call, and which pays for it.
    pub space: &'a SpaceContext,
    pub ledger: Option<&'a Ledger>,
    /// Hears about waits, retries and spent accounts.
    pub progress: Option<&'a EventSender>,
    pub cancel: &'a CancelToken,
}

/// Sends `request` once and checks the answer. The spend goes to the caller's ledger, and
/// nothing else is stored.
pub async fn complete(
    target: &Target,
    request: &Request,
    caller: Caller<'_>,
) -> Result<Answer, AgentError> {
    request
        .check(target, caller.space)
        .map_err(|message| AgentError::Config { message })?;
    let model = &target.model;
    let response = stream_silent_with_retry(
        &*target.provider,
        model,
        &request.messages,
        &request.system,
        &no_tools(),
        caller.progress,
        caller.cancel,
        None,
        request.options(caller.purpose, caller.space),
        Some(caller.cache_key),
    )
    .await?;
    let spend = RequestSpend::of(model, &response, false);
    if let Some(ledger) = caller.ledger {
        record_event(ledger, &spend.event(model, caller.purpose)).await;
    }
    Ok(Answer::of(response, request.schema.as_deref(), spend))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::{HashSet, VecDeque};
    use std::pin::pin;
    use std::sync::Mutex;

    use caudra_providers::provider::BoxFuture;
    use caudra_providers::timing::timed_for_tests;
    use caudra_providers::{ModelInfo, ProviderEvent};
    use caudra_storage::StateDir;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::GENERAL;
    use caudra_storage::usage_ledger::UsageLedger;
    use futures_lite::future;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::hold::tests::{Hold, limit};

    const PROVIDER: &str = "anthropic";
    pub(crate) const HAIKU: &str = "anthropic/claude-haiku-5-5";
    const OPUS: &str = "anthropic/claude-opus-5-6";
    const BUDGETED: &str = "anthropic/claude-haiku-4-5";
    pub(crate) const SYSTEM: &str = "Judge the item.";
    pub(crate) const ITEM: &str = "The item to judge.";
    pub(crate) const REASONING: &str = "It reads well.";
    pub(crate) const MATCHING: &str = r#"{"label":"good"}"#;
    const REFUSED: &str = "this provider takes no controls";
    const CWD: &str = "/project";
    const SPACE: &str = "Release";
    pub(crate) const HIGH: &str = "high";
    const MINIMAL: &str = "minimal";
    pub(crate) const USAGE: TokenUsage = TokenUsage {
        input: 100,
        output: 10,
        cache_creation: 0,
        cache_read: 0,
        reasoning: 0,
    };

    pub(crate) type Sent = (Vec<Message>, String, Value, RequestOptions);

    #[derive(Default)]
    pub(crate) struct ScriptedProvider {
        pub(crate) answers: Mutex<VecDeque<StreamResponse>>,
        pub(crate) sent: Mutex<Vec<Sent>>,
        pub(crate) refuses: bool,
    }

    impl Provider for ScriptedProvider {
        fn stream_message<'a>(
            &'a self,
            _: &'a Model,
            messages: &'a [Message],
            system: &'a str,
            tools: &'a Value,
            _: &'a flume::Sender<ProviderEvent>,
            opts: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                self.sent.lock().unwrap().push((
                    messages.to_vec(),
                    system.to_owned(),
                    tools.clone(),
                    opts,
                ));
                Ok(self.answers.lock().unwrap().pop_front().unwrap())
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn refuses(&self, _: &Model, _: &RequestOptions) -> Option<String> {
            self.refuses.then(|| REFUSED.to_owned())
        }
    }

    fn schema() -> Arc<Schema> {
        Arc::new(
            Schema::compile(json!({
                "type": "object",
                "properties": { "label": { "type": "string" } },
                "required": ["label"],
                "additionalProperties": false,
            }))
            .unwrap(),
        )
    }

    pub(crate) fn answering(text: &str, stop_reason: StopReason) -> StreamResponse {
        StreamResponse {
            message: Message {
                content: vec![
                    ContentBlock::thinking(REASONING.into(), None),
                    ContentBlock::Text { text: text.into() },
                ],
                ..Message::default()
            },
            usage: USAGE,
            stop_reason: Some(stop_reason),
            ..StreamResponse::default()
        }
    }

    fn target(provider: Arc<ScriptedProvider>, spec: &str) -> Target {
        Target {
            provider,
            model: Arc::new(Model::from_spec(spec).unwrap()),
        }
    }

    fn request() -> Request {
        Request {
            system: SYSTEM.into(),
            messages: vec![Message::user(ITEM.into())],
            schema: Some(schema()),
            effort: Effort::Exact(parse_effort(HIGH).unwrap()),
            ..Request::default()
        }
    }

    fn run(
        target: &Target,
        request: &Request,
        ledger: Option<&Ledger>,
    ) -> Result<Answer, AgentError> {
        run_in(&SpaceContext::detached(), target, request, ledger)
    }

    fn run_in(
        space: &SpaceContext,
        target: &Target,
        request: &Request,
        ledger: Option<&Ledger>,
    ) -> Result<Answer, AgentError> {
        smol::block_on(complete(
            target,
            request,
            Caller {
                cache_key: &CacheKey::structured(CWD),
                purpose: LedgerPurpose::Structured,
                space,
                ledger,
                progress: None,
                cancel: &CancelToken::none(),
            },
        ))
    }

    /// [`HAIKU`] behind the gate that holds every request to its space.
    pub(crate) fn gated(answers: impl IntoIterator<Item = StreamResponse>) -> Target {
        let provider = ScriptedProvider {
            answers: Mutex::new(answers.into_iter().collect()),
            ..ScriptedProvider::default()
        };
        Target {
            provider: timed_for_tests(PROVIDER, Box::new(provider)).into(),
            ..target(Arc::default(), HAIKU)
        }
    }

    fn state() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        (temp, state)
    }

    #[test_case(json!({ "type": "array" }) ; "array_root")]
    #[test_case(json!({ "anyOf": [] }) ; "no_root_type")]
    #[test_case(json!("object") ; "not_a_schema")]
    fn a_schema_needs_an_object_root(value: Value) {
        assert_eq!(Schema::compile(value).unwrap_err(), SchemaError::Root);
    }

    #[test_case(json!({ "type": "object", "properties": { "a": { "type": "strin" } } }) ; "unknown_type")]
    #[test_case(json!({ "type": "object", "properties": { "a": { "$ref": "https://example.com/a.json" } } }) ; "a_ref_is_never_fetched")]
    fn a_broken_schema_does_not_compile(value: Value) {
        assert!(matches!(
            Schema::compile(value).unwrap_err(),
            SchemaError::Invalid(_)
        ));
    }

    #[test_case(MATCHING, StopReason::EndTurn, Outcome::Ok ; "matching")]
    #[test_case(r#"{"label":1}"#, StopReason::EndTurn, Outcome::SchemaFailure ; "wrong_type")]
    #[test_case("Looks good to me.", StopReason::EndTurn, Outcome::SchemaFailure ; "prose")]
    #[test_case(r#"{"label":"go"#, StopReason::MaxTokens, Outcome::SchemaFailure ; "cut_off")]
    #[test_case("I cannot help.", StopReason::Refusal, Outcome::Refusal ; "refused")]
    fn an_answer_is_judged_against_the_schema(text: &str, stop: StopReason, outcome: Outcome) {
        let provider = Arc::new(ScriptedProvider {
            answers: Mutex::new([answering(text, stop)].into()),
            ..ScriptedProvider::default()
        });
        let answer = run(&target(provider, HAIKU), &request(), None).unwrap();

        assert_eq!(answer.outcome, outcome);
        assert_eq!(answer.text, text);
        assert_eq!(answer.reasoning, REASONING);
        assert_eq!(answer.stop_reason, Some(stop));
        assert_eq!(answer.structured_output.is_some(), outcome == Outcome::Ok);
        assert_eq!(answer.mismatch.is_some(), outcome == Outcome::SchemaFailure);
    }

    #[test]
    fn a_request_carries_only_what_the_caller_gave_and_leaves_one_ledger_row() {
        let provider = Arc::new(ScriptedProvider {
            answers: Mutex::new([answering(MATCHING, StopReason::EndTurn)].into()),
            ..ScriptedProvider::default()
        });
        let temp = TempDir::new().unwrap();
        let ledger = Ledger {
            state: StateDir::from_path(temp.path().to_path_buf()),
            cwd: CWD.into(),
        };
        run(
            &target(Arc::clone(&provider), HAIKU),
            &request(),
            Some(&ledger),
        )
        .unwrap();

        let sent = provider.sent.lock().unwrap();
        let [(messages, system, tools, opts)] = sent.as_slice() else {
            panic!("one request expected, {} sent", sent.len());
        };
        assert!(matches!(
            messages.as_slice(),
            [Message { content, .. }]
                if matches!(content.as_slice(), [ContentBlock::Text { text }] if text == ITEM)
        ));
        assert_eq!(system, SYSTEM);
        assert_eq!(tools, &no_tools());
        assert_eq!(opts.thinking, ThinkingConfig::Effort(HIGH.into()));
        assert_eq!(opts.schema(), Some(&schema().value));

        let rows = UsageLedger::open(&ledger.state)
            .unwrap()
            .buckets(None)
            .unwrap();
        let [row] = rows.as_slice() else {
            panic!("one ledger row expected, {} found", rows.len());
        };
        assert_eq!(row.purpose, LedgerPurpose::Structured.storage_name());
        assert_eq!((row.input, row.cwd.as_str()), (USAGE.input, CWD));
    }

    /// The provider has no answer to give, so a request that reached it would panic.
    #[test_case(|state| Hold::Pause.begin(state, GENERAL) ; "a_paused_space")]
    #[test_case(|state| Hold::SpentBudget.begin(state, GENERAL) ; "a_spent_budget")]
    #[test_case(|state| limit(state, GENERAL, json!({ "models": { "chat": { "except": [HAIKU] } } })) ; "a_blocked_model")]
    fn a_space_refuses_a_call_unsent_and_says_why(restrict: fn(&StateDir)) {
        let (_temp, state) = state();
        let space = SpaceContext::enter(&state, None, GENERAL).unwrap();
        restrict(&state);

        let error = run_in(&space, &gated([]), &request(), None).unwrap_err();

        assert!(matches!(error, AgentError::Refused(_)), "{error}");
        assert!(space.refusal_in(&error.user_message()).is_some(), "{error}");
    }

    #[test]
    fn a_call_is_paid_by_the_space_it_is_made_in() {
        let (_temp, state) = state();
        let database = SessionDatabase::open_state(&state).unwrap();
        let spaces = database.spaces();
        let payer = spaces.made(SPACE);
        let space = SpaceContext::enter(&state, None, payer).unwrap();
        let target = gated([answering(MATCHING, StopReason::EndTurn)]);

        run_in(&space, &target, &request(), None).unwrap();

        let spent = |space| {
            let every_day = 0..u32::MAX.into();
            spaces.spend(&[space].into(), every_day).unwrap().tokens
        };
        assert_eq!([payer, GENERAL].map(spent), [USAGE.context_tokens(), 0]);
    }

    #[test_case(OPUS, ThinkingConfig::Off ; "a_model_that_always_thinks")]
    #[test_case(BUDGETED, ThinkingConfig::Effort(HIGH.into()) ; "a_model_without_levels")]
    fn an_effort_the_model_lacks_is_refused_unsent(spec: &str, asked: ThinkingConfig) {
        let provider = Arc::new(ScriptedProvider::default());
        let request = Request {
            effort: Effort::Exact(asked.clone()),
            ..request()
        };
        let target = target(Arc::clone(&provider), spec);

        let error = run(&target, &request, None).unwrap_err();

        let expected = check_effort(&asked, &target.model).unwrap_err();
        assert!(matches!(error, AgentError::Config { message } if message == expected));
        assert!(provider.sent.lock().unwrap().is_empty());
    }

    #[test_case(OPUS, ThinkingConfig::Off, "It takes: low, medium, high, xhigh, max" ; "levels_only")]
    #[test_case(BUDGETED, ThinkingConfig::Effort(HIGH.into()), "It takes: a thinking budget in tokens" ; "budget_only")]
    #[test_case(HAIKU, ThinkingConfig::Effort(MINIMAL.into()), "It takes: none, low, medium, high, xhigh, max" ; "levels_or_off")]
    fn a_refused_effort_names_what_the_model_takes(
        spec: &str,
        asked: ThinkingConfig,
        expected: &str,
    ) {
        let model = Model::from_spec(spec).unwrap();
        let error = check_effort(&asked, &model).unwrap_err();
        assert!(error.ends_with(expected), "{error}");
    }

    #[test]
    fn a_default_effort_moves_to_what_the_model_has() {
        let request = Request {
            effort: Effort::Nearest(ThinkingConfig::Off),
            ..request()
        };
        let target = target(Arc::new(ScriptedProvider::default()), OPUS);
        assert_eq!(request.check(&target, &SpaceContext::detached()), Ok(()));
    }

    #[test]
    fn controls_the_provider_lacks_are_refused_unsent() {
        let provider = Arc::new(ScriptedProvider {
            refuses: true,
            ..ScriptedProvider::default()
        });
        let error = run(&target(Arc::clone(&provider), HAIKU), &request(), None).unwrap_err();
        assert!(matches!(error, AgentError::Config { message } if message == REFUSED));
        assert!(provider.sent.lock().unwrap().is_empty());
    }

    #[test_case("HIGH", Ok(ThinkingConfig::Effort(HIGH.into())) ; "any_case")]
    #[test_case("none", Ok(ThinkingConfig::Off) ; "none_is_off")]
    fn an_effort_level_parses(text: &str, expected: Result<ThinkingConfig, String>) {
        assert_eq!(parse_effort(text), expected);
    }

    #[test]
    fn an_unknown_effort_level_is_an_error() {
        assert!(parse_effort("extreme").is_err());
    }

    /// Each call under way has a slot of its own, and one that ends makes room for the next.
    #[test]
    fn a_slot_is_held_by_one_call_at_a_time() {
        smol::block_on(async {
            let mut held = Vec::new();
            for _ in 0..MAX_CONCURRENT_CALLS {
                held.push(Slot::free().await);
            }
            let keys: HashSet<CacheKey> = held.iter().map(Slot::cache_key).collect();
            assert_eq!(keys.len(), MAX_CONCURRENT_CALLS);

            let mut next = pin!(Slot::free());
            assert!(future::poll_once(next.as_mut()).await.is_none());
            held.pop();
            assert!(future::poll_once(next).await.is_some());
        });
    }

    #[test_case(Billing::Api, (1.0, 0.0) ; "an_api_key_pays")]
    #[test_case(Billing::Subscription, (0.0, 1.0) ; "a_subscription_covers_it")]
    fn a_report_says_who_paid(billing: Billing, expected: (f64, f64)) {
        let spend = RequestSpend {
            usage: USAGE,
            cost: Some(1.0),
            billing,
            provider_account: None,
        };
        let answer = Answer::of(answering(MATCHING, StopReason::EndTurn), None, spend);
        let report = Report::of(answer, false, false);
        assert_eq!(
            (report.total_cost_usd, report.subscription_cost_usd),
            expected
        );
        assert_eq!((report.structured_output, report.reasoning), (None, None));
    }
}
