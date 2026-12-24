//! The gate every request to a model passes, whatever it is for. The space it
//! is sent for says whether it may go out, and is charged what it cost.

use std::str::FromStr;
use std::time::Duration;

use caudra_config::limits::ModelUse;
use caudra_config::providers::ProvidersConfig;
use caudra_config::spaces::{Price, SpaceContext, SpaceView};
use caudra_storage::spaces::SpaceSpend;
use serde_json::Value;
use smol::Task;
use tracing::warn;

use crate::model::{Model, TokenUsage};
use crate::provider::{BoxFuture, CacheWarm, ProviderKind};
use crate::provider_accounts::RoutedProviderAccount;
use crate::providers::custom;
use crate::{AgentError, ContentBlock, Message, RequestOptions};

const NO_SPACE: &str = "a model request needs a space to be sent for";
const BYTES_PER_TOKEN: u64 = 4;

/// Charges `spend` to `space`, off the executor.
pub fn charge(space: &SpaceContext, spend: SpaceSpend) -> Task<()> {
    let space = space.clone();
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
    })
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
        smol::unblock(move || space.check_request(ModelUse::Chat, &model.spec(), price(&model)))
            .await?
    };
    Ok((space, held_to(&view, model, opts)))
}

/// Whether anyone knows what `model` costs. Only one that runs on the user's
/// own hardware, or that a provider lists or the user declares as free, is.
pub(crate) fn price(model: &Model) -> Price {
    if model.billed_cost(&TokenUsage::default(), false).is_some() {
        return Price::Known;
    }
    let runs_here = matches!(
        ProviderKind::from_str(&model.provider),
        Ok(ProviderKind::Ollama | ProviderKind::LlamaCpp)
    );
    if runs_here || model.is_free() || declared_free(model) {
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
    SpaceSpend::new(
        model.billed_cost(usage, fast).unwrap_or_default(),
        usage.context_tokens(),
    )
}

/// A request a space let out, until it is charged.
pub(crate) struct Bill<'a> {
    space: SpaceContext,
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

    pub(crate) fn charge(&self, usage: &TokenUsage) -> Task<()> {
        charge(&self.space, spend(self.model, usage, self.fast))
    }

    /// Charges a reply that ended early, of which `streamed` bytes had
    /// arrived. No provider says what it bills for one, so this is an
    /// estimate, with the prompt read from the cache where the model has a
    /// price for that.
    pub(crate) fn charge_unfinished(&self, streamed: u64) -> Task<()> {
        let prompt = self.prompt_bytes() / BYTES_PER_TOKEN;
        let cached = self.model.pricing.cache_read > 0.0;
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
            charge(&space, spend(&self.model, &usage, fast)).await;
            Ok(usage)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use caudra_config::limits::Refusal;
    use caudra_storage::StateDir;
    use caudra_storage::chains::day_of;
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
    const ACTOR: &str = "test";
    const PROMPT: &str = "eight by";
    const USAGE: TokenUsage = TokenUsage {
        input: 1_000,
        output: 100,
        cache_creation: 0,
        cache_read: 0,
        reasoning: 0,
    };

    /// Answers every request with [`USAGE`], or begins to answer and hangs.
    struct Fake {
        sent: Arc<Mutex<Vec<RequestOptions>>>,
        hangs: bool,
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
                if self.hangs {
                    event_tx.send(ProviderEvent::ResponseHead)?;
                    future::pending::<()>().await;
                }
                Ok(StreamResponse {
                    usage: USAGE,
                    ..StreamResponse::default()
                })
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    struct Fixture {
        _directory: TempDir,
        state: StateDir,
        provider: Box<dyn Provider>,
        sent: Arc<Mutex<Vec<RequestOptions>>>,
    }

    impl Fixture {
        fn new(limits: &str, hangs: bool) -> Self {
            let directory = tempdir().unwrap();
            let state = StateDir::from_path(directory.path().to_path_buf());
            let limits: Limits = serde_json::from_str(limits).unwrap();
            SessionDatabase::open_state(&state)
                .unwrap()
                .spaces()
                .update(GENERAL, None, ACTOR, |space| space.limits = limits)
                .unwrap();
            let sent = Arc::<Mutex<Vec<_>>>::default();
            let fake = Fake {
                sent: Arc::clone(&sent),
                hangs,
            };
            Self {
                _directory: directory,
                state,
                provider: timed(SLUG, Box::new(fake)),
                sent,
            }
        }

        fn opts(&self) -> RequestOptions {
            RequestOptions {
                thinking: ThinkingConfig::Effort("high".into()),
                space: Some(SpaceContext::enter(&self.state, None, GENERAL).unwrap()),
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
                .spend(&[GENERAL].into(), day_of(0))
                .unwrap()
        }
    }

    #[test]
    fn a_request_without_a_space_is_never_sent() {
        let fixture = Fixture::new("{}", false);
        let refused = smol::block_on(fixture.send(RequestOptions::default()));
        assert!(matches!(refused, Err(AgentError::Config { message }) if message == NO_SPACE));
        assert!(fixture.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn a_reply_is_charged_what_it_cost_before_the_next_request() {
        let fixture = Fixture::new(r#"{"budget":{"tokens":1100,"per":"day"}}"#, false);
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
    fn a_reply_that_is_given_up_is_charged_an_estimate() {
        let fixture = Fixture::new("{}", true);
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
        let prompt = (PROMPT.len() + Value::Null.to_string().len()) as u64;
        assert_eq!(fixture.spent().tokens, prompt / BYTES_PER_TOKEN);
    }

    #[test]
    fn reasoning_goes_no_deeper_than_the_space_allows() {
        let fixture = Fixture::new(r#"{"effort":"low"}"#, false);
        smol::block_on(fixture.send(fixture.opts())).unwrap();
        let model = Model::from_spec(SPEC).unwrap();
        let low = ThinkingConfig::Effort("low".into());
        let sent = fixture.sent.lock().unwrap()[0].thinking.clone();
        assert_eq!(sent.resolve(&model), low.resolve(&model));
    }

    #[test_case(SPEC, Price::Known; "listed_price")]
    #[test_case("ollama/qwen3", Price::Free; "own_hardware")]
    #[test_case("anthropic/claude-nobody-knows", Price::Unknown; "a_model_nobody_lists")]
    fn a_price_is_known_or_free_or_neither(spec: &str, expected: Price) {
        assert_eq!(price(&Model::from_spec(spec).unwrap()), expected);
    }
}
