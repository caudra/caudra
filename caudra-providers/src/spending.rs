//! The gate every request to a model passes, whatever it is for. The space it
//! is sent for says whether it may go out, and is charged what it cost.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use caudra_config::ModelPolicy;
use caudra_config::limits::{LimitPart, ModelUse, Refusal};
use caudra_config::providers::ProvidersConfig;
use caudra_config::spaces::{Price, SpaceContext, SpaceView};
use caudra_storage::spaces::SpaceSpend;
use flume::Receiver;
use serde_json::Value;
use tracing::warn;

use crate::model::{Model, TokenUsage};
use crate::provider::{BoxFuture, CacheWarm, ProviderKind};
use crate::provider_accounts::{RoutedProviderAccount, check_provider};
use crate::providers::custom;
use crate::providers::opencode::answering;
use crate::{AgentError, ContentBlock, Message, RequestOptions};

const NO_SPACE: &str = "a model request needs a space to be sent for";
const BYTES_PER_TOKEN: u64 = 4;
const CHAT_MODEL: LimitPart = LimitPart::Model(ModelUse::Chat);

/// A charge on its way to a space, which arrives whether or not anyone waits
/// for it.
pub struct Charge(Receiver<()>);

impl Charge {
    /// Waits until the charge counts for the next request.
    pub async fn settled(self) {
        let _ = self.0.recv_async().await;
    }
}

/// Charges `spend` to `space`, off the executor.
pub fn charge(space: &SpaceContext, spend: SpaceSpend) -> Charge {
    let space = space.clone();
    let (settle, settled) = flume::bounded(1);
    smol::unblock(move || {
        if let Err(error) = space.charge(spend) {
            warn!(
                %error,
                space = %space.held().space(),
                micros = spend.micros,
                tokens = spend.tokens,
                "a space was not charged for a model request"
            );
        }
        let _ = settle.send(());
    })
    .detach();
    Charge(settled)
}

/// `opts` with the reasoning held to what the limits in `view` allow.
fn held_to(view: &SpaceView, model: &Model, opts: &RequestOptions) -> RequestOptions {
    let mut held = opts.clone();
    if let Some(most) = view.limits().max_effort() {
        held.thinking = opts.thinking.at_most(most, model);
    }
    held
}

/// What a request with `opts` would go out with, by the limits last read.
pub(crate) fn as_sent(model: &Model, opts: &RequestOptions) -> RequestOptions {
    match &opts.space {
        Some(space) => held_to(&space.held(), model, opts),
        None => opts.clone(),
    }
}

/// Asks `space` whether a request to `model` that costs `price` may go out
/// now. One that OpenCode hands on needs both models allowed.
fn ask(space: &SpaceContext, model: &Model, price: Price) -> Result<Arc<SpaceView>, Refusal> {
    let answers = answering(model);
    if let Cow::Owned(_) = answers {
        space.check(CHAT_MODEL, &model.spec())?;
    }
    space.check_request(ModelUse::Chat, &answers.spec(), price)
}

/// Asks the space of `opts` whether `model` may be sent a request now, and
/// returns the options it may go out with.
async fn admit(
    model: &Model,
    opts: &RequestOptions,
) -> Result<(SpaceContext, RequestOptions), AgentError> {
    let space = opts.space.clone().ok_or_else(|| AgentError::Config {
        message: NO_SPACE.into(),
    })?;
    let view = {
        let (space, model) = (space.clone(), model.clone());
        smol::unblock(move || ask(&space, &model, price(&model))).await?
    };
    Ok((space, held_to(&view, model, opts)))
}

/// Why `model` may be sent no request in `space` now. Blocks on storage.
pub fn refusal(space: &SpaceContext, model: &Model) -> Option<Refusal> {
    let refused = |price| ask(space, model, price).err();
    match refused(Price::Known)? {
        Refusal::Spent { .. } => refused(price(model)),
        refusal => Some(refusal),
    }
}

/// The [`refusal`] that requests to `model` wait for in `space`, which is
/// paused or has spent a budget. Any other lasts, so the request that meets it
/// fails instead.
pub fn held_back(space: &SpaceContext, model: &Model) -> Option<Refusal> {
    refusal(space, model).filter(Refusal::is_temporary)
}

/// The model that OpenCode hands a request to `spec` on to, which has to be
/// allowed as well.
pub fn handed_on(spec: &str) -> Option<String> {
    match answering(&Model::from_spec(spec).ok()?) {
        Cow::Owned(answers) => Some(answers.spec()),
        Cow::Borrowed(_) => None,
    }
}

/// Whether the space of `policy` lets no request to the model `spec` out. It
/// blocks the model or each account that could pay for it, or it has a budget
/// in dollars and nobody knows the price. By the limits last read.
pub(crate) fn never_admits(policy: &ModelPolicy, spec: &str) -> bool {
    let Some(view) = policy.space().map(SpaceContext::held) else {
        return false;
    };
    let limits = view.limits();
    let in_dollars = || limits.budgets().any(|(_, budget)| budget.usd.is_some());
    policy.space_blocks(spec)
        || handed_on(spec).is_some_and(|answers| !limits.allows(CHAT_MODEL, &answers))
        || Model::from_spec(spec).is_ok_and(|model| {
            let answers = answering(&model);
            let providers = BTreeSet::from([&model.provider, &answers.provider]);
            providers
                .into_iter()
                .any(|provider| check_provider(provider, limits).is_err())
                || in_dollars() && price(&model) == Price::Unknown
        })
}

/// Whether anyone knows what `model` costs. Only one that runs on the user's
/// own hardware, or that a provider lists or the user declares as free, is.
pub fn price(model: &Model) -> Price {
    let model = answering(model);
    if model.billed_cost(&TokenUsage::default(), false).is_some() {
        return Price::Known;
    }
    let runs_here = matches!(
        ProviderKind::from_str(&model.provider),
        Ok(ProviderKind::Ollama | ProviderKind::LlamaCpp)
    );
    if runs_here || model.is_free() || declared_free(&model) {
        Price::Free
    } else {
        Price::Unknown
    }
}

fn declared_free(model: &Model) -> bool {
    custom::own_definition(&model.provider, &ProvidersConfig::load()).is_some_and(|definition| {
        let declared = definition.model_settings(&model.id);
        declared.pricing_input == Some(0.0) && declared.pricing_output == Some(0.0)
    })
}

fn spend(model: &Model, usage: &TokenUsage, fast: bool) -> SpaceSpend {
    let cost = answering(model).billed_cost(usage, fast);
    SpaceSpend::new(cost.unwrap_or_default(), usage.context_tokens())
}

/// A request a space let out, until it is charged.
pub(crate) struct Bill<'a> {
    pub(crate) space: SpaceContext,
    model: &'a Model,
    fast: bool,
    messages: &'a [Message],
    system: &'a str,
    tools: &'a Value,
}

impl<'a> Bill<'a> {
    /// Asks for leave to send the request, and holds `opts` to what the space
    /// allows.
    pub(crate) async fn open(
        model: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a Value,
        opts: &mut RequestOptions,
    ) -> Result<Self, AgentError> {
        let (space, held) = admit(model, opts).await?;
        *opts = held;
        Ok(Self {
            space,
            model,
            fast: opts.clamped(model).fast,
            messages,
            system,
            tools,
        })
    }

    pub(crate) fn charge(&self, usage: &TokenUsage) -> Charge {
        charge(&self.space, spend(self.model, usage, self.fast))
    }

    /// Charges a reply of which `streamed` bytes arrived and whose provider
    /// did not say what it used, because it ended early or never says. The
    /// estimate takes the prompt as read from the cache where the model has a
    /// price for that.
    pub(crate) fn charge_estimate(&self, streamed: u64) -> Charge {
        let prompt = self.prompt_bytes() / BYTES_PER_TOKEN;
        let cached = answering(self.model).pricing.cache_read > 0.0;
        self.charge(&TokenUsage {
            input: if cached { 0 } else { prompt },
            cache_read: if cached { prompt } else { 0 },
            output: streamed / BYTES_PER_TOKEN,
            ..TokenUsage::default()
        })
    }

    fn prompt_bytes(&self) -> u64 {
        let content = self
            .messages
            .iter()
            .flat_map(|message| &message.content)
            .map(|block| match block {
                ContentBlock::Text { text } => text.len(),
                ContentBlock::Thinking { thinking, .. } => thinking.len(),
                ContentBlock::RedactedThinking { data } => data.len(),
                ContentBlock::ToolUse { input, .. } => input.to_string().len(),
                ContentBlock::ToolResult { content, .. } => content.len(),
                ContentBlock::Image { .. } => 0,
            })
            .sum::<usize>();
        (content + self.system.len() + self.tools.to_string().len()) as u64
    }
}

/// A warm that passes the gate each time it is sent.
pub(crate) struct ChargedWarm {
    inner: Box<dyn CacheWarm>,
    model: Model,
    opts: RequestOptions,
}

impl ChargedWarm {
    pub(crate) fn new(inner: Box<dyn CacheWarm>, model: &Model, opts: RequestOptions) -> Self {
        Self {
            inner,
            model: model.clone(),
            opts,
        }
    }
}

impl CacheWarm for ChargedWarm {
    fn ttl(&self) -> Duration {
        self.inner.ttl()
    }

    fn provider_account(&self) -> Option<&RoutedProviderAccount> {
        self.inner.provider_account()
    }

    fn warm(&self) -> BoxFuture<'_, Result<TokenUsage, AgentError>> {
        Box::pin(async move {
            let (space, opts) = admit(&self.model, &self.opts).await?;
            let usage = self.inner.warm().await?;
            let fast = opts.clamped(&self.model).fast;
            charge(&space, spend(&self.model, &usage, fast))
                .settled()
                .await;
            Ok(usage)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use caudra_config::limits::{Blocked, LevelOwner};
    use caudra_storage::StateDir;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::GENERAL;
    use caudra_storage::spaces::limits::Limits;
    use flume::Sender;
    use futures_lite::future::{self, poll_once};
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::*;
    use crate::model::ModelInfo;
    use crate::provider::Provider;
    use crate::timing::timed;
    use crate::{CacheKey, ProviderEvent, StreamResponse, ThinkingConfig};

    const SLUG: &str = "anthropic";
    const SPEC: &str = "anthropic/claude-sonnet-4-5";
    const LOCAL_SPEC: &str = "ollama/qwen3";
    const UNLISTED_SPEC: &str = "anthropic/claude-nobody-knows";
    const ANSWERING_SPEC: &str = "baseten/openai/gpt-oss-120b";
    /// OpenCode hands it on to [`ANSWERING_SPEC`].
    const HANDED_ON_SPEC: &str = "opencode/baseten/openai/gpt-oss-120b";
    const IN_DOLLARS: &str = r#"{"budget":{"usd":1.0,"per":"day"}}"#;
    const PROMPT: &str = "eight by";
    const USAGE: TokenUsage = TokenUsage {
        input: 1_000,
        output: 100,
        cache_creation: 0,
        cache_read: 0,
        reasoning: 0,
    };

    /// How a [`Fake`] answers.
    #[derive(Clone, Copy)]
    enum Reply {
        Uses(TokenUsage),
        /// Begins to answer and hangs.
        Hangs,
        /// Finds its only account blocked.
        Refuses,
    }

    struct Fake {
        sent: Arc<Mutex<Vec<RequestOptions>>>,
        reply: Reply,
    }

    impl Provider for Fake {
        fn stream_message<'a>(
            &'a self,
            _model: &'a Model,
            _messages: &'a [Message],
            _system: &'a str,
            _tools: &'a Value,
            event_tx: &'a Sender<ProviderEvent>,
            opts: RequestOptions,
            _cache_key: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                self.sent.lock().unwrap().push(opts);
                match self.reply {
                    Reply::Uses(usage) => Ok(StreamResponse {
                        usage,
                        ..StreamResponse::default()
                    }),
                    Reply::Hangs => {
                        event_tx.send(ProviderEvent::ResponseHead)?;
                        future::pending().await
                    }
                    Reply::Refuses => Err(blocked_account().into()),
                }
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        /// Refuses what a provider may refuse only while the model reasons.
        fn refuses(&self, _model: &Model, opts: &RequestOptions) -> Option<String> {
            opts.thinking.is_enabled().then(String::new)
        }
    }

    struct Fixture {
        _directory: TempDir,
        state: StateDir,
        provider: Box<dyn Provider>,
        sent: Arc<Mutex<Vec<RequestOptions>>>,
    }

    impl Fixture {
        fn new(limits: &str, reply: Reply) -> Self {
            let directory = tempdir().unwrap();
            let state = StateDir::from_path(directory.path().to_path_buf());
            let limits: Limits = serde_json::from_str(limits).unwrap();
            let database = SessionDatabase::open_state(&state).unwrap();
            let spaces = database.spaces();
            spaces.changed(GENERAL, |space| space.limits = limits);
            let sent = Arc::<Mutex<Vec<_>>>::default();
            let fake = Fake {
                sent: Arc::clone(&sent),
                reply,
            };
            Self {
                _directory: directory,
                state,
                provider: timed(SLUG, Box::new(fake)),
                sent,
            }
        }

        fn space(&self) -> SpaceContext {
            SpaceContext::enter(&self.state, None, GENERAL).unwrap()
        }

        fn opts(&self) -> RequestOptions {
            RequestOptions {
                thinking: ThinkingConfig::Effort("high".into()),
                space: Some(self.space()),
                ..RequestOptions::default()
            }
        }

        async fn send(&self, opts: RequestOptions) -> Result<StreamResponse, AgentError> {
            self.provider
                .stream_message(
                    &Model::from_spec(SPEC).unwrap(),
                    &[Message::user(PROMPT.into())],
                    "",
                    &Value::Null,
                    &flume::unbounded().0,
                    opts,
                    None,
                )
                .await
        }

        fn spent(&self) -> SpaceSpend {
            SessionDatabase::open_state(&self.state)
                .unwrap()
                .spaces()
                .spend(&[GENERAL].into(), 0..u32::MAX.into())
                .unwrap()
        }
    }

    fn blocked_account() -> Refusal {
        Refusal::Blocked(Blocked {
            part: LimitPart::ProviderAccount,
            item: "anthropic:work".into(),
            by: LevelOwner::Task("scout".into()),
            reads: false,
        })
    }

    fn prompt_estimate() -> u64 {
        (PROMPT.len() + Value::Null.to_string().len()) as u64 / BYTES_PER_TOKEN
    }

    #[test]
    fn a_request_without_a_space_is_never_sent() {
        let fixture = Fixture::new("{}", Reply::Uses(USAGE));
        let refused = smol::block_on(fixture.send(RequestOptions::default()));
        assert!(matches!(refused, Err(AgentError::Config { message }) if message == NO_SPACE));
        assert!(fixture.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn a_reply_is_charged_what_it_cost_before_the_next_request() {
        let budget = r#"{"budget":{"tokens":1100,"per":"day"}}"#;
        let fixture = Fixture::new(budget, Reply::Uses(USAGE));
        smol::block_on(fixture.send(fixture.opts())).unwrap();
        let cost = Model::from_spec(SPEC)
            .unwrap()
            .billed_cost(&USAGE, false)
            .unwrap();
        assert_eq!(fixture.spent(), SpaceSpend::new(cost, 1_100));

        let refused = smol::block_on(fixture.send(fixture.opts()));
        assert!(matches!(
            refused,
            Err(AgentError::Refused(refusal)) if matches!(*refusal, Refusal::Spent { .. })
        ));
        assert_eq!(fixture.sent.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_space_finds_the_blocked_account_a_provider_answered_with() {
        let fixture = Fixture::new("{}", Reply::Refuses);
        let opts = fixture.opts();
        let space = opts.space.clone().unwrap();
        let refused = smol::block_on(fixture.send(opts)).unwrap_err();
        assert_eq!(
            space.refusal_in(&refused.user_message()),
            Some(blocked_account())
        );
    }

    #[test]
    fn a_reply_that_is_given_up_is_charged_an_estimate() {
        let fixture = Fixture::new("{}", Reply::Hangs);
        smol::block_on(async {
            let mut reply = Box::pin(fixture.send(fixture.opts()));
            while fixture.sent.lock().unwrap().is_empty() {
                assert!(poll_once(&mut reply).await.is_none());
                future::yield_now().await;
            }
            assert!(poll_once(&mut reply).await.is_none());
            drop(reply);
            while fixture.spent() == SpaceSpend::default() {
                future::yield_now().await;
            }
        });
        assert_eq!(fixture.spent().tokens, prompt_estimate());
    }

    #[test]
    fn a_reply_whose_usage_nobody_tells_is_charged_an_estimate() {
        let fixture = Fixture::new("{}", Reply::Uses(TokenUsage::default()));
        smol::block_on(fixture.send(fixture.opts())).unwrap();
        assert_eq!(fixture.spent().tokens, prompt_estimate());
    }

    #[test]
    fn reasoning_goes_no_deeper_than_the_space_allows() {
        let fixture = Fixture::new(r#"{"effort":"low"}"#, Reply::Uses(USAGE));
        smol::block_on(fixture.send(fixture.opts())).unwrap();
        let model = Model::from_spec(SPEC).unwrap();
        let low = ThinkingConfig::Effort("low".into());
        let sent = fixture.sent.lock().unwrap()[0].thinking.clone();
        assert_eq!(sent.resolve(&model), low.resolve(&model));
    }

    #[test_case("{}", true; "that_reasons")]
    #[test_case(r#"{"effort":"none"}"#, false; "whose_reasoning_the_space_turns_off")]
    fn a_provider_judges_the_request_that_goes_out(limits: &str, refused: bool) {
        let fixture = Fixture::new(limits, Reply::Uses(USAGE));
        let model = Model::from_spec(SPEC).unwrap();
        let refusal = fixture.provider.refuses(&model, &fixture.opts());
        assert_eq!(refusal.is_some(), refused);
    }

    #[test_case(SPEC, true; "listed_price")]
    #[test_case(LOCAL_SPEC, false; "own_hardware")]
    fn a_free_model_is_not_held_by_a_budget_in_dollars(spec: &str, held: bool) {
        let fixture = Fixture::new(IN_DOLLARS, Reply::Uses(USAGE));
        let space = fixture.space();
        let model = Model::from_spec(spec).unwrap();
        assert_eq!(held_back(&space, &model), None);
        space.charge(SpaceSpend::new(1.0, 1)).unwrap();
        assert_eq!(held_back(&space, &model).is_some(), held);
    }

    #[test]
    fn a_blocked_model_is_not_held() {
        let limits = r#"{"models":{"chat":{"except":["anthropic/*"]}}}"#;
        let fixture = Fixture::new(limits, Reply::Uses(USAGE));
        let space = fixture.space();
        let model = Model::from_spec(SPEC).unwrap();
        assert!(
            space
                .check_request(ModelUse::Chat, SPEC, Price::Known)
                .is_err()
        );
        assert_eq!(held_back(&space, &model), None);
    }

    #[test_case(r#"{"models":{"chat":{"only":["opencode/*"]}}}"#, ANSWERING_SPEC; "a_list_without_the_model_that_answers")]
    #[test_case(r#"{"models":{"chat":{"except":["baseten/*"]}}}"#, ANSWERING_SPEC; "the_model_that_answers")]
    #[test_case(r#"{"models":{"chat":{"except":["opencode/*"]}}}"#, HANDED_ON_SPEC; "the_model_that_was_asked_for")]
    fn a_request_opencode_hands_on_needs_both_models_allowed(limits: &str, blocked: &str) {
        let fixture = Fixture::new(limits, Reply::Uses(USAGE));
        let model = Model::from_spec(HANDED_ON_SPEC).unwrap();
        let refused = refusal(&fixture.space(), &model);
        assert!(
            matches!(&refused, Some(Refusal::Blocked(refused)) if refused.item == blocked),
            "{refused:?}"
        );
    }

    #[test]
    fn a_request_opencode_hands_on_costs_what_the_model_that_answers_costs() {
        let [asked, answers] = [HANDED_ON_SPEC, ANSWERING_SPEC].map(|spec| {
            let model = Model::from_spec(spec).unwrap();
            assert_eq!(price(&model), Price::Known);
            spend(&model, &USAGE, false)
        });
        assert_eq!(asked, answers);
    }

    #[test_case(r#"{"models":{"chat":{"except":["ollama/*"]}}}"#, LOCAL_SPEC, true; "a_blocked_model")]
    #[test_case(r#"{"models":{"chat":{"except":["baseten/*"]}}}"#, HANDED_ON_SPEC, true; "a_blocked_model_opencode_hands_on_to")]
    #[test_case(r#"{"models":{"chat":{"only":["opencode/*"]}}}"#, HANDED_ON_SPEC, true; "a_list_without_the_model_opencode_hands_on_to")]
    #[test_case(r#"{"provider_accounts":{"except":["ollama:*"]}}"#, LOCAL_SPEC, true; "blocked_accounts")]
    #[test_case(IN_DOLLARS, UNLISTED_SPEC, true; "a_price_nobody_knows")]
    #[test_case(IN_DOLLARS, SPEC, false; "a_listed_price")]
    #[test_case(IN_DOLLARS, LOCAL_SPEC, false; "own_hardware")]
    #[test_case(r#"{"budget":{"tokens":1,"per":"day"}}"#, UNLISTED_SPEC, false; "a_budget_in_tokens")]
    fn a_space_never_admits_what_it_blocks_or_cannot_price(
        limits: &str,
        spec: &str,
        expected: bool,
    ) {
        let fixture = Fixture::new(limits, Reply::Uses(USAGE));
        let policy = ModelPolicy::default().within(&fixture.space());
        assert_eq!(never_admits(&policy, spec), expected);
    }

    #[test_case(SPEC, Price::Known; "listed_price")]
    #[test_case(LOCAL_SPEC, Price::Free; "own_hardware")]
    #[test_case(UNLISTED_SPEC, Price::Unknown; "a_model_nobody_lists")]
    fn a_price_is_known_or_free_or_neither(spec: &str, expected: Price) {
        assert_eq!(price(&Model::from_spec(spec).unwrap()), expected);
    }
}
